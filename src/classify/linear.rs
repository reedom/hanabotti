//! Messages from the Linear app.
use super::{collapse_spaces, links, plain, split_at_first_verb, unclassified, unescape};
use crate::config::SlackSettings;
use crate::slack::Message;
use crate::store::{Action, Level, NewEvent, Source};

/// A comment followed by "Done" within this time is a report, not a question.
const DONE_AFTER_COMMENT_MS: i64 = 60_000;

const VERBS: [&str; 5] =
    [" commented on ", " mentioned you", " assigned ", " changed issue status to ", " has marked "];

struct Issue {
    id: String,
    title: String,
    url: String,
}

fn issue(text: &str) -> Option<Issue> {
    links(text).find_map(|link| {
        let (_, path) = link.url.strip_prefix("https://linear.app/")?.split_once("/issue/")?;
        let id = path.split(['/', '#', '?']).next().filter(|id| !id.is_empty())?;
        Some(Issue { id: id.to_string(), title: unescape(link.label), url: unescape(link.url) })
    })
}

pub fn classify(message: &Message, slack: &SlackSettings) -> Vec<Action> {
    let base = unclassified(message, slack, Source::Linear);
    let Some(issue) = issue(&message.text) else {
        return vec![Action::Record(base)];
    };
    let headline = collapse_spaces(&message.headline);
    let (actor, verb, rest) = split_at_first_verb(&headline, &VERBS).unwrap_or(("", "", &headline));
    let body = plain(&message.body);
    let is_to_me = rest.starts_with("you") || rest.ends_with(" to you") || rest.contains(" to you ");
    let (level, kind, summary) = match verb.trim() {
        "commented on" => (Level::Attention, "comment", format!("コメント: {body}")),
        "mentioned you" => (Level::Attention, "mention", format!("メンション: {body}")),
        "assigned" if is_to_me => (Level::Attention, "assigned", "担当に割り当て".to_string()),
        "changed issue status to" => (Level::Info, "status", format!("状態: {rest}")),
        _ => (Level::Info, "other", plain(&message.headline)),
    };
    let item_key = format!("linear:{}", issue.id);
    let mut actions = Vec::new();
    if kind == "status" && rest == "Done" {
        actions.push(Action::LowerToInfo {
            item_key: item_key.clone(),
            actor: actor.to_string(),
            since: message.sent_at() - DONE_AFTER_COMMENT_MS,
        });
    }
    actions.push(Action::Record(NewEvent {
        item_key,
        level,
        kind: kind.to_string(),
        actor: actor.to_string(),
        title: issue.title,
        summary: summary.trim_end_matches([' ', ':']).to_string(),
        target: issue.url,
        unclassified: false,
        ..base
    }));
    actions
}
