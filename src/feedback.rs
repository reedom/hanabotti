//! Reads what others wrote on GitHub, for a machine on which the GitHub app in Slack does not tell it.
pub mod inbox;

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::classify::{Activity, describe, is_automated, is_ignored};
use crate::config::Config;
use crate::github::Gh;
use crate::ledger::{Ledger, PullKey};
use crate::slack::catchup::{DAY_MS, date};
use crate::standing::{Access, FIELDS, Standing};
use crate::store::{Action, NewEvent, Source, Store};

/// How far the first look at something goes back.
pub(crate) const FIRST_LOOK_MS: i64 = DAY_MS;
/// `updatedAt` counts whole seconds, so another comment may still get the same one.
const SETTLE_MS: i64 = 5_000;

const AUTHOR: &str = "author{login __typename}";
const COMMENT: &str = "databaseId body url viewerDidAuthor";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    ChangesRequested,
    Approved,
    Commented,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Comment,
    /// A comment on a line of the changes.
    LineComment,
    Review(Verdict),
}

/// Something that somebody else has published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remark {
    pub written: Written,
    pub id: u64,
    /// The login. That of a bot ends with "[bot]".
    pub author: String,
    pub body: String,
    pub url: String,
    pub at_ms: i64,
    /// None when agents may read it.
    pub standing: Option<Standing>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    /// The pull request or issue, with the repository as GitHub spells it.
    pub subject: PullKey,
    pub title: String,
    /// None when agents may read the title.
    pub title_standing: Option<Standing>,
    /// Who opened it, and with that chose the title.
    pub author: String,
    /// The login of the user of `gh`.
    pub viewer: String,
    pub remarks: Vec<Remark>,
}

pub trait Comments {
    /// What others published on a pull request or an issue since then. An error when not all of it could be read.
    fn conversation(&self, subject: &PullKey, since_ms: i64) -> impl Future<Output = Result<Conversation>> + Send;
}

/// Times as GitHub writes them, like "2026-12-22T01:02:03Z".
pub(crate) fn parse_time(text: &str) -> Result<i64> {
    let number = |from: usize, to: usize| text.get(from..to).and_then(|part| part.parse::<i64>().ok());
    let parts = [number(0, 4), number(5, 7), number(8, 10), number(11, 13), number(14, 16), number(17, 19)];
    let [Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)] = parts else {
        bail!("not a time of GitHub: {text:?}");
    };
    // Counts years from March so that the leap day comes last.
    let year = year - i64::from(month <= 2);
    let (era, year_of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Ok((days * 86_400 + hour * 3_600 + minute * 60 + second) * 1_000)
}

pub(crate) fn format_time(ms: i64) -> String {
    let seconds = ms.rem_euclid(DAY_MS) / 1_000;
    format!("{}T{:02}:{:02}:{:02}Z", date(ms), seconds / 3_600, seconds / 60 % 60, seconds % 60)
}

/// Whether the text names the account as a whole, not as a part of an address, a longer name or a team.
fn mentions(text: &str, login: &str) -> bool {
    let is_part = |letter: char| letter.is_ascii_alphanumeric() || letter == '-' || letter == '_';
    let (text, name) = (text.to_ascii_lowercase(), format!("@{}", login.to_ascii_lowercase()));
    text.match_indices(&name).any(|(start, found)| {
        let before = text[..start].chars().next_back();
        let after = text[start + found.len()..].chars().next();
        !before.is_some_and(is_part) && !after.is_some_and(|letter| is_part(letter) || letter == '/')
    })
}

pub(crate) fn item_key(subject: &PullKey) -> String {
    format!("github:{subject}")
}

pub(crate) fn title(subject: &PullKey, title: &str) -> String {
    let name = subject.repo.split_once('/').map_or(subject.repo.as_str(), |(_, name)| name);
    format!("{name}#{} {title}", subject.number)
}

/// The events of a conversation. The same thing always has the same `source_id`, so that it shows once.
pub fn events(conversation: &Conversation, config: &Config) -> Vec<NewEvent> {
    let subject = &conversation.subject;
    let event = |remark: &Remark| {
        if is_ignored(&remark.author, config) {
            return None;
        }
        let is_mention = mentions(&remark.body, &conversation.viewer);
        let activity = match remark.written {
            Written::Review(Verdict::ChangesRequested) => Activity::ChangesRequested,
            // An approval with words is a comment as well, which the agent has to read before a merge.
            Written::Review(Verdict::Approved) if remark.body.is_empty() => Activity::Approved,
            _ if is_mention => Activity::Mention,
            _ => Activity::Comment,
        };
        let thing = match remark.written {
            Written::Comment => "issue_comment",
            Written::LineComment => "review_comment",
            Written::Review(_) => "review",
        };
        let (level, kind, summary) = describe(activity, &remark.author, &remark.body, config);
        Some(NewEvent {
            source_id: format!("github:{thing}:{}", remark.id),
            item_key: item_key(subject),
            source: Source::Github,
            level,
            kind: kind.to_string(),
            actor: remark.author.clone(),
            title: title(subject, &conversation.title),
            // The agent gets the text only, which has to say what was done.
            text: summary.clone(),
            summary,
            target: remark.url.clone(),
            occurred_at: remark.at_ms,
            unclassified: false,
            // The rules for reviews by an AI do not depend on what its account may do.
            standing: remark.standing.filter(|_| !is_automated(&remark.author, config)),
            title_standing: conversation.title_standing,
        })
    };
    conversation.remarks.iter().filter_map(event).collect()
}

/// What reads GitHub in place of the GitHub app in Slack.
pub struct Direct<'a> {
    pub store: &'a Mutex<Store>,
    pub config: &'a Config,
}

fn cursor_name(pull: &PullKey) -> String {
    format!("github:updated:{pull}")
}

impl<'a> Direct<'a> {
    /// None when the GitHub app in Slack brings what is written, so that nothing is read twice.
    pub fn when_needed(store: &'a Mutex<Store>, config: &'a Config) -> Option<Direct<'a>> {
        config.reads_github().then_some(Direct { store, config })
    }

    pub(crate) fn cursor(&self, name: &str) -> Result<Option<String>> {
        self.store.lock().expect("no panics while locked").cursor(name)
    }

    pub(crate) fn set_cursor(&self, name: &str, value: &str) -> Result<()> {
        self.store.lock().expect("no panics while locked").set_cursor(name, value)
    }

    /// Records the events and hands them to their agents at once, so that a merge sees them.
    pub(crate) fn record(&self, ledger: &Mutex<Ledger>, events: Vec<NewEvent>, now: i64) -> Result<()> {
        let lock = || ledger.lock().expect("no panics while locked");
        // The first look of the router only marks where it starts, so it has to be over before anything arrives.
        lock().route(self.config, now)?;
        let ids: Vec<String> = events.iter().map(|event| event.source_id.clone()).collect();
        for event in events {
            self.store.lock().expect("no panics while locked").apply(&Action::Record(event), now)?;
        }
        // One may have been recorded before its pull request was registered, and the router does not look again.
        lock().route_events(self.config, &ids, now)
    }

    /// Reads the comments of a registered pull request that changed since the last reading.
    pub(crate) async fn catch_up<S: Comments>(
        &self,
        source: &S,
        ledger: &Mutex<Ledger>,
        pull: &PullKey,
        updated_at: &str,
        now: i64,
    ) -> Result<()> {
        let name = cursor_name(pull);
        let last = self.cursor(&name)?;
        if last.as_deref() == Some(updated_at) {
            return Ok(());
        }
        let updated = parse_time(updated_at).context("GitHub did not say when it changed")?;
        let since = last.map_or(Ok(now - FIRST_LOOK_MS), |last| parse_time(&last))?;
        let conversation = source.conversation(pull, since).await?;
        self.record(ledger, events(&conversation, self.config), now)?;
        if now - updated >= SETTLE_MS {
            self.set_cursor(&name, updated_at)?;
        }
        Ok(())
    }
}

pub(crate) fn text<'a>(node: &'a Value, key: &str) -> Result<&'a str> {
    node[key].as_str().with_context(|| format!("GitHub left out {key}"))
}

pub(crate) fn list(connection: &Value) -> Result<&Vec<Value>> {
    let nodes = connection["nodes"].as_array().context("GitHub left out a list")?;
    if nodes.iter().any(Value::is_null) {
        bail!("GitHub left out a part of a list");
    }
    Ok(nodes)
}

/// The cursor of the next page in that direction. None when there is no other page.
pub(crate) fn page(connection: &Value, has_more: &str, cursor: &str) -> Result<Option<String>> {
    let info = &connection["pageInfo"];
    match info[has_more].as_bool().context("GitHub did not say whether there is more")? {
        true => Ok(Some(text(info, cursor)?.to_string())),
        false => Ok(None),
    }
}

/// A deleted account has no author.
pub(crate) fn login(author: &Value) -> Result<String> {
    if author.is_null() {
        return Ok("ghost".to_string());
    }
    let login = text(author, "login")?;
    // The other ways to read GitHub give a bot with this end, and the rules expect it.
    Ok(if author["__typename"] == "Bot" { format!("{login}[bot]") } else { login.to_string() })
}

/// None for what the user of `gh` wrote. Agents write under that name too.
fn remark(node: &Value, written: Written, published_at: &str) -> Result<Option<Remark>> {
    if node["viewerDidAuthor"].as_bool().context("GitHub did not say who wrote")? {
        return Ok(None);
    }
    Ok(Some(Remark {
        written,
        id: node["databaseId"].as_u64().context("GitHub left out databaseId")?,
        author: login(&node["author"])?,
        body: text(node, "body")?.trim().to_string(),
        url: text(node, "url")?.to_string(),
        at_ms: parse_time(text(node, published_at)?)?,
        standing: None,
    }))
}

/// Line comments that are part of an unpublished review have no time of publication.
fn line_comments(connection: &Value, remarks: &mut Vec<Remark>) -> Result<()> {
    for node in list(connection)? {
        if !node["publishedAt"].is_null() {
            remarks.extend(remark(node, Written::LineComment, "publishedAt")?);
        }
    }
    Ok(())
}

impl Gh {
    pub(crate) async fn graphql(&self, query: &str, variables: &[(&str, &str)]) -> Result<Value> {
        let mut arguments = vec!["api".to_string(), "graphql".to_string(), "-f".to_string(), format!("query={query}")];
        for (name, value) in variables {
            // `-F` turns digits into a number, and `-f` keeps a name of digits a string.
            let flag = if *name == "number" { "-F" } else { "-f" };
            arguments.extend([flag.to_string(), format!("{name}={value}")]);
        }
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        // `gh` fails when a part of the answer has errors, so that a part that is missing never looks like nothing.
        let mut answer: Value = serde_json::from_slice(&self.run(&arguments).await?)?;
        if !answer["errors"].is_null() || !answer["data"].is_object() {
            bail!("GitHub answered with an error");
        }
        Ok(answer["data"].take())
    }

    /// The pages of one list of a pull request or issue, the newest first. `before` is where the next one ends.
    async fn subject_page(&self, subject: &PullKey, fields: &str, before: Option<&str>) -> Result<Value> {
        let (owner, name) = subject.repo.split_once('/').context("a repository without an owner")?;
        let number = subject.number.to_string();
        let declaration = if before.is_some() { ",$before:String" } else { "" };
        let query = format!(
            "query($owner:String!,$name:String!,$number:Int!{declaration}){{viewer{{login}} \
             repository(owner:$owner,name:$name){{nameWithOwner {FIELDS} issueOrPullRequest(number:$number){{{fields}}}}}}}"
        );
        let mut variables = vec![("owner", owner), ("name", name), ("number", number.as_str())];
        variables.extend(before.map(|before| ("before", before)));
        let data = self.graphql(&query, &variables).await?;
        if data["repository"]["issueOrPullRequest"].is_null() {
            bail!("GitHub did not return {subject}");
        }
        Ok(data)
    }

    async fn comments_of(&self, subject: &PullKey, since_ms: i64) -> Result<(Conversation, Access)> {
        let before_variable = |before: &Option<String>| if before.is_some() { ",before:$before" } else { "" };
        let mut before = None;
        let mut remarks = vec![];
        loop {
            let comments = format!(
                "comments(last:50{}){{pageInfo{{hasPreviousPage startCursor}} \
                 nodes{{{COMMENT} createdAt {AUTHOR}}}}}",
                before_variable(&before)
            );
            let fields = format!(
                "__typename ... on Issue{{title {AUTHOR} {comments}}} ... on PullRequest{{title {AUTHOR} {comments}}}"
            );
            let data = self.subject_page(subject, &fields, before.as_deref()).await?;
            let node = &data["repository"]["issueOrPullRequest"];
            let nodes = list(&node["comments"])?;
            let mut is_older = false;
            for comment in nodes {
                // An issue comment has no draft, so it was published when it was created.
                if parse_time(text(comment, "createdAt")?)? < since_ms {
                    is_older = true;
                    continue;
                }
                remarks.extend(remark(comment, Written::Comment, "createdAt")?);
            }
            before = page(&node["comments"], "hasPreviousPage", "startCursor")?;
            if is_older || before.is_none() {
                let repository = text(&data["repository"], "nameWithOwner")?;
                let conversation = Conversation {
                    subject: PullKey { repo: repository.to_string(), number: subject.number },
                    title: text(node, "title")?.to_string(),
                    title_standing: None,
                    author: login(&node["author"])?,
                    viewer: text(&data["viewer"], "login")?.to_string(),
                    remarks,
                };
                return Ok((conversation, Access::of(&data["repository"])?));
            }
        }
    }

    /// Reads every review, because they are listed by when they were started, and an old draft may be published now.
    async fn reviews_of(&self, subject: &PullKey, since_ms: i64) -> Result<Vec<Remark>> {
        let line = format!("pageInfo{{hasNextPage endCursor}} nodes{{{COMMENT} publishedAt {AUTHOR}}}");
        let mut before: Option<String> = None;
        let mut remarks = vec![];
        loop {
            let variable = if before.is_some() { ",before:$before" } else { "" };
            let fields = format!(
                "__typename ... on PullRequest{{reviews(last:50{variable}){{pageInfo{{hasPreviousPage startCursor}} \
                 nodes{{id state submittedAt {COMMENT} {AUTHOR} comments(first:50){{{line}}}}}}}}}"
            );
            let data = self.subject_page(subject, &fields, before.as_deref()).await?;
            let node = &data["repository"]["issueOrPullRequest"];
            // An issue has none.
            if node["__typename"] == "Issue" {
                return Ok(remarks);
            }
            for review in list(&node["reviews"])? {
                let verdict = match text(review, "state")? {
                    "PENDING" => continue,
                    "CHANGES_REQUESTED" => Verdict::ChangesRequested,
                    "APPROVED" => Verdict::Approved,
                    _ => Verdict::Commented,
                };
                // Its comments were published with it.
                if parse_time(text(review, "submittedAt")?)? < since_ms {
                    continue;
                }
                let is_empty = verdict == Verdict::Commented && text(review, "body")?.trim().is_empty();
                if !is_empty {
                    remarks.extend(remark(review, Written::Review(verdict), "submittedAt")?);
                }
                line_comments(&review["comments"], &mut remarks)?;
                let mut after = page(&review["comments"], "hasNextPage", "endCursor")?;
                while let Some(cursor) = after {
                    let query = format!(
                        "query($id:ID!,$after:String){{node(id:$id){{... on PullRequestReview\
                         {{comments(first:50,after:$after){{{line}}}}}}}}}"
                    );
                    let data = self.graphql(&query, &[("id", text(review, "id")?), ("after", &cursor)]).await?;
                    line_comments(&data["node"]["comments"], &mut remarks)?;
                    after = page(&data["node"]["comments"], "hasNextPage", "endCursor")?;
                }
            }
            before = page(&node["reviews"], "hasPreviousPage", "startCursor")?;
            if before.is_none() {
                return Ok(remarks);
            }
        }
    }
}

impl Comments for Gh {
    async fn conversation(&self, subject: &PullKey, since_ms: i64) -> Result<Conversation> {
        let (mut conversation, access) = self.comments_of(subject, since_ms).await?;
        conversation.remarks.extend(self.reviews_of(subject, since_ms).await?);
        conversation.remarks.retain(|remark| remark.at_ms >= since_ms);
        conversation.remarks.sort_by_key(|remark| (remark.at_ms, remark.id));
        let mut standings: HashMap<String, Option<Standing>> = HashMap::new();
        for remark in &mut conversation.remarks {
            if !standings.contains_key(&remark.author) {
                let standing = self.standing_of(&conversation.subject.repo, access, &remark.author).await?;
                standings.insert(remark.author.clone(), standing);
            }
            remark.standing = standings[&remark.author];
        }
        // The user may take part where GitHub does not tell what they may do.
        if conversation.author != conversation.viewer {
            conversation.title_standing = match standings.get(&conversation.author) {
                Some(standing) => *standing,
                None => self.standing_of(&conversation.subject.repo, access, &conversation.author).await?,
            };
        }
        Ok(conversation)
    }
}

#[cfg(test)]
pub(crate) mod tests;
