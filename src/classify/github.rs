//! Messages from the GitHub app.
use super::{collapse_spaces, links, plain, source_id, split_at_first_verb, unclassified, unescape, with_links};
use crate::config::{Config, SlackSettings};
use crate::slack::Message;
use crate::standing::Standing;
use crate::store::{Action, Level, NewEvent, Source};

const VERBS: [&str; 8] = [
    " requested your review on ",
    " requested your team's review on ",
    " requested changes on ",
    " commented on ",
    " mentioned you in ",
    " approved ",
    " merged ",
    " closed ",
];

/// What somebody did on GitHub, however hanabotti heard of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Activity {
    ReviewRequest,
    TeamReviewRequest,
    ChangesRequested,
    Comment,
    Mention,
    Approved,
    Merged,
    Closed,
}

impl Activity {
    /// The kind of the events.
    pub(crate) fn kind(self) -> &'static str {
        self.rules().1
    }

    /// The level when a person did it, the kind of the event and its name in the list.
    fn rules(self) -> (Level, &'static str, &'static str) {
        match self {
            Activity::ReviewRequest => (Level::Attention, "review_request", "レビュー依頼"),
            Activity::TeamReviewRequest => (Level::Info, "team_review_request", "チームへのレビュー依頼"),
            Activity::ChangesRequested => (Level::Attention, "changes_requested", "変更の依頼"),
            Activity::Comment => (Level::Attention, "comment", "コメント"),
            Activity::Mention => (Level::Attention, "mention", "メンション"),
            Activity::Approved => (Level::Info, "approved", "承認"),
            Activity::Merged => (Level::Info, "merged", "マージ"),
            Activity::Closed => (Level::Info, "closed", "クローズ"),
        }
    }
}

/// Whether nothing of this account is ever shown.
pub(crate) fn is_ignored(actor: &str, config: &Config) -> bool {
    config.ignored_actors.iter().any(|ignored| ignored == actor)
}

/// Whether it is a bot, or an account under which an AI writes reviews.
pub(crate) fn is_automated(actor: &str, config: &Config) -> bool {
    actor.ends_with("[bot]") || config.ai_reviewers.iter().any(|reviewer| reviewer == actor)
}

/// The level, the kind and the summary of the event.
pub(crate) fn describe(activity: Activity, actor: &str, body: &str, config: &Config) -> (Level, &'static str, String) {
    let (level, kind, label) = activity.rules();
    // A request for a personal review counts whoever triggers it.
    let level = if is_automated(actor, config) && activity != Activity::ReviewRequest { Level::Info } else { level };
    let summary = if body.is_empty() { label.to_string() } else { format!("{label}: {body}") };
    (level, kind, summary)
}

/// The scheduled list of waiting reviews. The app splits it into several messages.
pub fn is_reminder(message: &Message) -> bool {
    message.bot_id.is_some()
        && (message.text.contains("Reviews assigned to")
            || message.text.contains("Manage reminder")
            || (message.headline.contains(" old ·") && message.headline.contains("Waiting on")))
}

/// A pull request, an issue or a discussion. They share one number sequence per repository.
struct Subject {
    repository: String,
    number: String,
    url: String,
    title: String,
}

fn subject(text: &str) -> Option<Subject> {
    links(text).find_map(|link| {
        let mut parts = link.url.strip_prefix("https://github.com/")?.split('/');
        let (owner, repository, kind, last) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let number: String = last.chars().take_while(char::is_ascii_digit).collect();
        if !["pull", "issues", "discussions"].contains(&kind) || number.is_empty() {
            return None;
        }
        let label = unescape(link.label);
        // Some messages repeat "(owner/repository#number)" at the end of the title.
        let title = label.strip_suffix(&format!(" ({owner}/{repository}#{number})")).unwrap_or(&label);
        Some(Subject {
            repository: format!("{owner}/{repository}"),
            title: format!("{repository}#{number} {title}"),
            number,
            url: unescape(link.url),
        })
    })
}

pub fn classify(message: &Message, slack: &SlackSettings, config: &Config) -> Vec<Action> {
    if is_reminder(message) {
        return vec![Action::Ignore];
    }
    if message.struck {
        return vec![Action::ResolveEvent { source_id: source_id(&message.channel, &message.ts) }];
    }
    let headline = collapse_spaces(&message.headline);
    let verb = split_at_first_verb(&headline, &VERBS);
    let actor = verb.map(|(actor, ..)| actor).unwrap_or_default();
    if is_ignored(actor, config) {
        return vec![Action::Ignore];
    }
    let base = unclassified(message, slack, Source::Github);
    // Below the first line come the words of others, whose links say nothing about where this happened.
    let first_line = message.text.lines().next().unwrap_or_default();
    let Some(subject) = subject(first_line) else {
        return vec![Action::Record(base)];
    };
    let base = NewEvent {
        item_key: format!("github:{}#{}", subject.repository, subject.number),
        title: subject.title,
        target: subject.url,
        actor: actor.to_string(),
        title_standing: Some(Standing::Unchecked),
        ..base
    };
    let Some((_, verb, _)) = verb else {
        return vec![Action::Record(base)];
    };
    let activity = match verb.trim() {
        "requested your review on" => Activity::ReviewRequest,
        "requested your team's review on" => Activity::TeamReviewRequest,
        "requested changes on" => Activity::ChangesRequested,
        "commented on" => Activity::Comment,
        "mentioned you in" => Activity::Mention,
        "approved" => Activity::Approved,
        "merged" => Activity::Merged,
        _ => Activity::Closed,
    };
    let (level, kind, summary) = describe(activity, actor, &plain(&message.body), config);
    // The app does not say what the author may do in the repository.
    let is_written = matches!(activity, Activity::ChangesRequested | Activity::Comment | Activity::Mention);
    let standing = (is_written && !is_automated(actor, config)).then_some(Standing::Unchecked);
    // An agent gets the title apart from the text, if at all. The message has the description of the pull request below a
    // request, and nobody was asked who wrote that.
    let body = if activity == Activity::ReviewRequest { String::new() } else { with_links(&message.body) };
    let (_, _, text) = describe(activity, actor, &body, config);
    vec![Action::Record(NewEvent {
        level,
        kind: kind.to_string(),
        summary,
        unclassified: false,
        standing,
        text,
        ..base
    })]
}
