//! Whether who wrote on GitHub may write to the repository. Anybody can comment in a public one, and an agent must not
//! read the instructions of a stranger.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;
use tokio::time::MissedTickBehavior;

use crate::config::Config;
use crate::feedback::{list, login, page, parse_time, text};
use crate::github::Gh;
use crate::ledger::{Ledger, PullKey};
use crate::serve::now_ms;
use crate::store::Store;

const CHECK_INTERVAL: Duration = Duration::from_secs(1);
const RETRY_MS: i64 = 60_000;
/// The app in Slack tells of something a moment after it happened.
const TOLD_WITHIN_MS: i64 = 10 * 60_000;
const CLOCK_ERROR_MS: i64 = 60_000;

/// The fields of a repository that `Access::of` needs.
pub(crate) const FIELDS: &str = "isPrivate viewerPermission";

/// Why no agent gets something that was written on GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub enum Standing {
    /// GitHub was not asked yet.
    Unchecked,
    /// The author may not write to the repository.
    Outsider,
    /// GitHub does not tell, and asking again would not help.
    Unknown,
}

impl Standing {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Standing::Unchecked => "unchecked",
            Standing::Outsider => "outsider",
            Standing::Unknown => "unknown",
        }
    }

    pub(crate) fn parse(text: &str) -> Result<Standing> {
        Ok(match text {
            "unchecked" => Standing::Unchecked,
            "outsider" => Standing::Outsider,
            "unknown" => Standing::Unknown,
            other => bail!("unknown standing in the database: {other}"),
        })
    }
}

/// Who can comment in a repository, and whether GitHub tells the user what others may do there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Only people who were let in.
    Private,
    Public {
        can_ask: bool,
    },
}

impl Access {
    pub(crate) fn of(repository: &Value) -> Result<Access> {
        if repository["isPrivate"].as_bool().context("GitHub did not say whether the repository is private")? {
            return Ok(Access::Private);
        }
        // GitHub tells the permission of others only to those who may write.
        let can_ask = matches!(repository["viewerPermission"].as_str(), Some("ADMIN" | "MAINTAIN" | "WRITE"));
        Ok(Access::Public { can_ask })
    }
}

/// An event whose source does not say what those who wrote it and its title may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unchecked {
    pub source_id: String,
    pub item_key: String,
    pub target: String,
    pub occurred_at: i64,
    /// Whether its author still has to be checked, and that of its title.
    pub is_author_open: bool,
    pub is_title_open: bool,
}

/// What GitHub said. None where agents may read it, or where nobody asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub standing: Option<Standing>,
    pub title: Option<Standing>,
}

fn is_missing(error: &anyhow::Error) -> bool {
    let error = error.to_string();
    // What was deleted is gone.
    error.contains("(HTTP 404)") || error.contains("(HTTP 410)")
}

/// Where GitHub has the comment or review that a link names. None when the link names none that can be read.
fn place(subject: &PullKey, anchor: &str) -> Option<String> {
    let number = |digits: &str| digits.parse::<u64>().ok();
    let PullKey { repo, number: pull } = subject;
    if let Some(id) = anchor.strip_prefix("issuecomment-").and_then(number) {
        return Some(format!("repos/{repo}/issues/comments/{id}"));
    }
    if let Some(id) = anchor.strip_prefix("pullrequestreview-").and_then(number) {
        return Some(format!("repos/{repo}/pulls/{pull}/reviews/{id}"));
    }
    let id = anchor.strip_prefix("discussion_r").or_else(|| anchor.strip_prefix('r')).and_then(number)?;
    Some(format!("repos/{repo}/pulls/comments/{id}"))
}

/// Everybody who wrote on it shortly before then, and its author, whose words may have been edited just now. Nobody
/// when it cannot be told whether somebody is missing.
fn recent_authors(node: &Value, told_at: i64) -> Result<Vec<String>> {
    let mut found = vec![];
    let mut add = |thing: &Value, time: &str| -> Result<()> {
        // A review that is not submitted has no time.
        if thing[time].is_null() {
            return Ok(());
        }
        let at = parse_time(text(thing, time)?)?;
        if (told_at - TOLD_WITHIN_MS..=told_at + CLOCK_ERROR_MS).contains(&at) {
            let author = login(&thing["author"])?;
            // The app named a person, so that a bot is not the one.
            if !author.ends_with("[bot]") {
                found.push(author);
            }
        }
        Ok(())
    };
    add(node, "createdAt")?;
    let comments = list(&node["comments"])?;
    for comment in comments {
        add(comment, "createdAt")?;
    }
    if let (Some(oldest), Some(_)) = (comments.first(), page(&node["comments"], "hasPreviousPage", "startCursor")?)
        && parse_time(text(oldest, "createdAt")?)? >= told_at - TOLD_WITHIN_MS
    {
        return Ok(vec![]);
    }
    // An issue has none.
    if !node["reviews"].is_null() {
        for review in list(&node["reviews"])? {
            add(review, "submittedAt")?;
        }
        // They are listed by when they were started, so that an older one may be the one that was submitted now.
        if page(&node["reviews"], "hasPreviousPage", "startCursor")?.is_some() {
            return Ok(vec![]);
        }
    }
    if !found.is_empty() {
        found.push(login(&node["author"])?);
    }
    Ok(found)
}

impl Gh {
    /// None when an agent may read what the account writes.
    pub(crate) async fn standing_of(&self, repo: &str, access: Access, author: &str) -> Result<Option<Standing>> {
        // The rules for bots do not depend on what they may do.
        if access == Access::Private || author.ends_with("[bot]") {
            return Ok(None);
        }
        if access == (Access::Public { can_ask: false }) {
            return Ok(Some(Standing::Unknown));
        }
        // `authorAssociation` does not tell: members and collaborators may have the right to read only.
        let answer = match self.run(&["api", &format!("repos/{repo}/collaborators/{author}/permission")]).await {
            Ok(answer) => answer,
            // Not a person, or no longer one.
            Err(error) if is_missing(&error) => return Ok(Some(Standing::Outsider)),
            Err(error) => return Err(error),
        };
        let answer: Value = serde_json::from_slice(&answer)?;
        // GitHub gives the roles in between, and those of an organization, as one of these.
        let may_write = matches!(text(&answer, "permission")?, "admin" | "write");
        Ok((!may_write).then_some(Standing::Outsider))
    }

    /// None when an agent may read the title that the account chose. A bot may take it from the words of a stranger, and
    /// GitHub does not tell what a bot may do.
    pub(crate) async fn title_standing_of(&self, repo: &str, access: Access, author: &str) -> Result<Option<Standing>> {
        if access != Access::Private && author.ends_with("[bot]") {
            return Ok(Some(Standing::Unknown));
        }
        self.standing_of(repo, access, author).await
    }

    async fn access_to(&self, repo: &str) -> Result<Access> {
        let (owner, name) = repo.split_once('/').context("a repository without an owner")?;
        let query = format!("query($owner:String!,$name:String!){{repository(owner:$owner,name:$name){{{FIELDS}}}}}");
        Access::of(&self.graphql(&query, &[("owner", owner), ("name", name)]).await?["repository"])
    }

    /// Those who may have caused the event. The name in Slack does not do: it may be one that a person has only there.
    async fn authors_of(&self, event: &Unchecked, subject: &PullKey) -> Result<Vec<String>> {
        if event.target.contains("/discussions/") {
            return Ok(vec![]);
        }
        if let Some((_, anchor)) = event.target.split_once('#') {
            let Some(place) = place(subject, anchor) else { return Ok(vec![]) };
            let answer = match self.run(&["api", &place]).await {
                Ok(answer) => answer,
                Err(error) if is_missing(&error) => return Ok(vec![]),
                Err(error) => return Err(error),
            };
            let answer: Value = serde_json::from_slice(&answer)?;
            return Ok(answer["user"]["login"].as_str().map(str::to_string).into_iter().collect());
        }
        let (owner, name) = subject.repo.split_once('/').context("a repository without an owner")?;
        let author = "author{login __typename}";
        let written = format!(
            "createdAt {author} comments(last:50){{pageInfo{{hasPreviousPage startCursor}} nodes{{createdAt {author}}}}}"
        );
        let query = format!(
            "query($owner:String!,$name:String!,$number:Int!){{repository(owner:$owner,name:$name){{\
             issueOrPullRequest(number:$number){{... on Issue{{{written}}} ... on PullRequest{{{written} \
             reviews(last:50){{pageInfo{{hasPreviousPage startCursor}} nodes{{submittedAt {author}}}}}}}}}}}}}"
        );
        let number = subject.number.to_string();
        let data = self.graphql(&query, &[("owner", owner), ("name", name), ("number", &number)]).await?;
        recent_authors(&data["repository"]["issueOrPullRequest"], event.occurred_at)
    }

    async fn check(&self, event: &Unchecked) -> Result<Verdict> {
        let subject: PullKey = event.item_key.strip_prefix("github:").context("not from GitHub")?.parse()?;
        let access = self.access_to(&subject.repo).await?;
        let mut verdict = Verdict::default();
        if access == Access::Private {
            return Ok(verdict);
        }
        if event.is_author_open {
            verdict.standing = self.check_author(event, &subject, access).await?;
        }
        if event.is_title_open {
            verdict.title = self.check_title(event, &subject, access).await?;
        }
        Ok(verdict)
    }

    /// Whoever opened it chose the title. Only those who may write can change that of somebody else.
    async fn check_title(&self, event: &Unchecked, subject: &PullKey, access: Access) -> Result<Option<Standing>> {
        if event.target.contains("/discussions/") {
            return Ok(Some(Standing::Unknown));
        }
        // GitHub answers for pull requests here, too.
        let answer = match self.run(&["api", &format!("repos/{}/issues/{}", subject.repo, subject.number)]).await {
            Ok(answer) => answer,
            Err(error) if is_missing(&error) => return Ok(Some(Standing::Unknown)),
            Err(error) => return Err(error),
        };
        let answer: Value = serde_json::from_slice(&answer)?;
        let Some(author) = answer["user"]["login"].as_str() else { return Ok(Some(Standing::Unknown)) };
        self.title_standing_of(&subject.repo, access, author).await
    }

    async fn check_author(&self, event: &Unchecked, subject: &PullKey, access: Access) -> Result<Option<Standing>> {
        // The app named a person, so that a bot is not the one.
        let mut authors = self.authors_of(event, subject).await?;
        authors.retain(|author| !author.ends_with("[bot]"));
        if authors.is_empty() {
            return Ok(Some(Standing::Unknown));
        }
        for author in authors {
            // Without knowing which of them it was, all of them have to be allowed to write.
            if let Some(standing) = self.standing_of(&subject.repo, access, &author).await? {
                return Ok(Some(standing));
            }
        }
        Ok(None)
    }
}

/// Asks GitHub about the events that nobody got yet. `waiting` has those that failed, with the time to try again.
async fn check_all(
    github: &Gh,
    store: &Mutex<Store>,
    ledger: &Mutex<Ledger>,
    config: &Config,
    waiting: &mut HashMap<String, i64>,
    now: i64,
) -> Result<()> {
    let unchecked = store.lock().expect("no panics while locked").unchecked()?;
    waiting.retain(|id, _| unchecked.iter().any(|event| event.source_id == *id));
    for event in unchecked {
        if waiting.get(&event.source_id).is_some_and(|at| now < *at) {
            continue;
        }
        match github.check(&event).await {
            Ok(verdict) => {
                ledger.lock().expect("no panics while locked").settle(config, &event.source_id, verdict, now)?;
            }
            Err(error) => {
                eprintln!("github: could not check who wrote on {}, trying again: {error:#}", event.item_key);
                waiting.insert(event.source_id, now + RETRY_MS);
            }
        }
    }
    Ok(())
}

/// Never returns.
pub async fn keep_checking(github: &Gh, store: &Mutex<Store>, ledger: &Mutex<Ledger>, config: &Config) -> Result<()> {
    let mut waiting = HashMap::new();
    let mut ticks = tokio::time::interval(CHECK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = check_all(github, store, ledger, config, &mut waiting, now_ms()).await {
            eprintln!("events: could not check who wrote: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests;
