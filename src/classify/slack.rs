//! Direct messages and channel mentions.
use super::{github, source_id, unclassified};
use crate::config::SlackSettings;
use crate::slack::Message;
use crate::store::{Action, Level, NewEvent, Source};

const GROUP_MENTIONS: [&str; 4] = ["<!here", "<!channel", "<!everyone", "<!subteam^"];

pub fn classify(message: &Message, settings: &SlackSettings) -> Vec<Action> {
    let is_direct = matches!(message.channel_type.as_str(), "im" | "mpim");
    if message.user.as_deref() == Some(&settings.self_user_id) {
        return resolve_answered(message, is_direct);
    }
    if github::is_reminder(message) {
        return vec![Action::Ignore];
    }
    let is_app = message.bot_id.is_some() || message.user.as_deref() == Some("USLACKBOT");
    let (level, kind, title) = if is_direct {
        let title = if message.channel_type == "im" { "DM" } else { "グループ DM" };
        if is_app { (Level::Info, "app", title) } else { (Level::Attention, "dm", title) }
    } else if message.text.contains(&format!("<@{}", settings.self_user_id)) {
        (Level::Attention, "mention", "メンション")
    } else if GROUP_MENTIONS.iter().any(|mention| message.text.contains(mention)) {
        (Level::Info, "group_mention", "グループへのメンション")
    } else {
        return vec![Action::Ignore];
    };
    vec![Action::Record(NewEvent {
        item_key: item_key(message, is_direct),
        level,
        kind: kind.to_string(),
        actor: message.user.as_ref().map(|user| format!("<@{user}>")).unwrap_or_default(),
        title: title.to_string(),
        unclassified: false,
        ..unclassified(message, settings, Source::Slack)
    })]
}

/// A thread, or the whole conversation for direct messages outside threads.
fn item_key(message: &Message, is_direct: bool) -> String {
    match &message.thread_ts {
        Some(thread_ts) => source_id(&message.channel, thread_ts),
        None if is_direct => format!("slack:{}", message.channel),
        None => source_id(&message.channel, &message.ts),
    }
}

fn resolve_answered(message: &Message, is_direct: bool) -> Vec<Action> {
    if !is_direct && message.thread_ts.is_none() {
        return vec![Action::Ignore];
    }
    let mut actions = vec![Action::ResolveItem {
        item_key: item_key(message, is_direct),
        kind_prefix: None,
        until: message.sent_at(),
    }];
    if let (true, Some(thread_ts)) = (is_direct, &message.thread_ts) {
        // The first message of the thread belongs to the conversation's item.
        actions.push(Action::ResolveEvent { source_id: source_id(&message.channel, thread_ts) });
    }
    actions
}
