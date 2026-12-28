//! Looks on GitHub for what concerns no registered pull request: comments elsewhere, and requests for a review.
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use super::{
    Comments, Direct, FIRST_LOOK_MS, events, format_time, item_key, list, login, page, parse_time, text, title,
};
use crate::classify::{Activity, describe, is_ignored};
use crate::github::Gh;
use crate::ledger::{Ledger, PullKey};
use crate::serve::now_ms;
use crate::standing::Standing;
use crate::store::{Action, NewEvent, Source};

/// GitHub asks not to look at the notifications more often.
const LOOK_INTERVAL: Duration = Duration::from_secs(60);
/// A notification may show up a while after what it is about, and the clock of the Mac may be off.
const OVERLAP_MS: i64 = 5 * 60_000;
/// Looks after which something that cannot be read no longer holds back everything else.
const ATTEMPTS_LIMIT: u32 = 5;
const MARK: &str = "github:notifications";
const PER_PAGE: usize = 50;
/// GitHub lists no more results of a search.
const SEARCH_LIMIT: u64 = 1_000;
/// Why GitHub tells of something in which the user takes part.
const REASONS: [&str; 7] = ["assign", "author", "comment", "manual", "mention", "review_requested", "team_mention"];

const REQUESTS: &str = "query($after:String){viewer{login} search(query:\"is:pr is:open user-review-requested:@me\",\
    type:ISSUE,first:50,after:$after){issueCount pageInfo{hasNextPage endCursor} nodes{... on PullRequest{\
    number title url createdAt repository{nameWithOwner} \
    timelineItems(last:100,itemTypes:[REVIEW_REQUESTED_EVENT]){nodes{... on ReviewRequestedEvent{createdAt \
    actor{login __typename} requestedReviewer{... on User{login}}}}}}}}}";

struct ReviewRequest {
    subject: PullKey,
    title: String,
    url: String,
    /// Who asked. Empty when GitHub does not tell.
    actor: String,
    at_ms: i64,
}

struct ReviewRequests {
    found: Vec<ReviewRequest>,
    /// Whether these are all, so that the others are over.
    is_complete: bool,
}

/// The pull request or issue of a notification in which the user takes part.
fn notified_subject(notification: &Value) -> Option<PullKey> {
    let reason = notification["reason"].as_str()?;
    let kind = notification["subject"]["type"].as_str()?;
    if !REASONS.contains(&reason) || !["PullRequest", "Issue"].contains(&kind) {
        return None;
    }
    let url = notification["subject"]["url"].as_str()?;
    let mut parts = url.split_once("/repos/")?.1.split('/');
    let (owner, name, _, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    format!("{owner}/{name}#{number}").parse().ok()
}

fn review_request(node: &Value, viewer: &str) -> Result<ReviewRequest> {
    let subject = PullKey {
        repo: text(&node["repository"], "nameWithOwner")?.to_string(),
        number: node["number"].as_u64().and_then(|number| number.try_into().ok()).context("no number")?,
    };
    let asked = list(&node["timelineItems"])?
        .iter()
        .rfind(|asked| asked["requestedReviewer"]["login"].as_str().is_some_and(|login| login == viewer));
    // Without the request among the latest ones, the pull request says the least wrong time.
    let (actor, at) = match asked {
        Some(asked) => (login(&asked["actor"])?, text(asked, "createdAt")?),
        None => (String::new(), text(node, "createdAt")?),
    };
    Ok(ReviewRequest {
        title: text(node, "title")?.to_string(),
        url: text(node, "url")?.to_string(),
        actor,
        at_ms: parse_time(at)?,
        subject,
    })
}

impl Gh {
    /// What the notifications since then are about, each one once.
    async fn notified(&self, since_ms: i64) -> Result<Vec<PullKey>> {
        let since = format_time(since_ms);
        let mut subjects: Vec<PullKey> = vec![];
        for number in 1.. {
            let path = format!("notifications?all=true&per_page={PER_PAGE}&since={since}&page={number}");
            let answer: Value = serde_json::from_slice(&self.run(&["api", &path]).await?)?;
            let found = answer.as_array().context("GitHub did not list the notifications")?;
            for subject in found.iter().filter_map(notified_subject) {
                if !subjects.contains(&subject) {
                    subjects.push(subject);
                }
            }
            if found.len() < PER_PAGE {
                break;
            }
        }
        Ok(subjects)
    }

    /// The open pull requests that ask the user for a review.
    async fn review_requests(&self) -> Result<ReviewRequests> {
        let mut found = vec![];
        let mut after: Option<String> = None;
        loop {
            let variables: Vec<(&str, &str)> = after.iter().map(|after| ("after", after.as_str())).collect();
            let data = self.graphql(REQUESTS, &variables).await?;
            let viewer = text(&data["viewer"], "login")?;
            let search = &data["search"];
            for node in list(search)? {
                found.push(review_request(node, viewer)?);
            }
            after = page(search, "hasNextPage", "endCursor")?;
            if after.is_none() {
                let count = search["issueCount"].as_u64().context("GitHub did not count the results")?;
                return Ok(ReviewRequests { found, is_complete: count <= SEARCH_LIMIT });
            }
        }
    }
}

/// Records the requests, and closes those that are over.
async fn look_for_requests(direct: &Direct<'_>, github: &Gh, ledger: &Mutex<Ledger>, now: i64) -> Result<()> {
    let requests = github.review_requests().await?;
    let mut current = HashSet::new();
    let mut new = vec![];
    for request in requests.found {
        // Asking again is a new request, so that it shows again.
        let source_id = format!("github:review_request:{}:{}", request.subject, request.at_ms);
        current.insert(source_id.clone());
        if is_ignored(&request.actor, direct.config) {
            continue;
        }
        let (level, kind, summary) = describe(Activity::ReviewRequest, &request.actor, "", direct.config);
        new.push(NewEvent {
            source_id,
            item_key: item_key(&request.subject),
            source: Source::Github,
            level,
            kind: kind.to_string(),
            actor: request.actor,
            title: title(&request.subject, &request.title),
            text: summary.clone(),
            summary,
            target: request.url,
            occurred_at: request.at_ms,
            unclassified: false,
            standing: None,
            // GitHub is asked once for each request, and not at every look.
            title_standing: Some(Standing::Unchecked),
        });
    }
    direct.record(ledger, new, now)?;
    if !requests.is_complete {
        bail!("there are too many review requests to tell which ones are over");
    }
    let mut store = direct.store.lock().expect("no panics while locked");
    for source_id in store.open_events(Activity::ReviewRequest.kind())? {
        // The requests of the GitHub app in Slack are not ours to close.
        if source_id.starts_with("github:") && !current.contains(&source_id) {
            store.apply(&Action::ResolveEvent { source_id }, now)?;
        }
    }
    Ok(())
}

/// Reads what the notifications point to. The registered open pull requests are read with their state.
/// `attempts` counts how often something could not be read while GitHub answered otherwise.
async fn look_at_notifications(
    direct: &Direct<'_>,
    github: &Gh,
    ledger: &Mutex<Ledger>,
    attempts: &mut HashMap<PullKey, u32>,
    is_github_answering: bool,
    now: i64,
) -> Result<()> {
    let mark = direct.cursor(MARK)?.map(|mark| parse_time(&mark)).transpose()?;
    let since = mark.map_or(now - FIRST_LOOK_MS, |mark| mark - OVERLAP_MS);
    let subjects = github.notified(since).await?;
    let open = ledger.lock().expect("no panics while locked").open_pulls()?;
    let is_registered = |subject: &PullKey| {
        open.iter().any(|(pull, _)| pull.number == subject.number && pull.repo.eq_ignore_ascii_case(&subject.repo))
    };
    let mut is_held_back = false;
    for subject in subjects.iter().filter(|subject| !is_registered(subject)) {
        match github.conversation(subject, since).await {
            Ok(conversation) => {
                direct.record(ledger, events(&conversation, direct.config), now)?;
                attempts.remove(subject);
            }
            Err(error) => {
                let count = attempts.entry(subject.clone()).or_default();
                *count += u32::from(is_github_answering);
                if *count < ATTEMPTS_LIMIT {
                    eprintln!("github: could not read {subject}, trying again: {error:#}");
                    is_held_back = true;
                } else {
                    eprintln!("github: giving up on {subject}: {error:#}");
                }
            }
        }
    }
    if is_held_back {
        bail!("something that GitHub told of could not be read");
    }
    attempts.clear();
    direct.set_cursor(MARK, &format_time(now))
}

/// Returns whether all of it worked.
async fn look(
    direct: &Direct<'_>,
    github: &Gh,
    ledger: &Mutex<Ledger>,
    attempts: &mut HashMap<PullKey, u32>,
    now: i64,
) -> bool {
    let requests = look_for_requests(direct, github, ledger, now).await;
    if let Err(error) = &requests {
        eprintln!("github: could not look for review requests: {error:#}");
    }
    let notifications = look_at_notifications(direct, github, ledger, attempts, requests.is_ok(), now).await;
    if let Err(error) = &notifications {
        eprintln!("github: could not look at the notifications: {error:#}");
    }
    requests.is_ok() && notifications.is_ok()
}

/// Never returns. A trial run without its own `gh` must not read the notifications of the user.
pub async fn keep_looking(
    direct: Option<&Direct<'_>>,
    github: &Gh,
    ledger: &Mutex<Ledger>,
    failing: &watch::Sender<bool>,
) -> Result<()> {
    let Some(direct) = direct.filter(|_| github.can_write) else {
        return std::future::pending().await;
    };
    let mut attempts = HashMap::new();
    let mut ticks = tokio::time::interval(LOOK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let is_failing = !look(direct, github, ledger, &mut attempts, now_ms()).await;
        failing.send_if_modified(|failing| std::mem::replace(failing, is_failing) != is_failing);
    }
}

#[cfg(test)]
mod tests;
