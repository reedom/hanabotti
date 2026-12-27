//! Slack messages, reduced to what classification needs.
pub mod api;
pub mod catchup;
pub mod socket;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub channel: String,
    /// "im", "mpim", "channel" or "group".
    pub channel_type: String,
    pub ts: String,
    pub thread_ts: Option<String>,
    pub user: Option<String>,
    pub bot_id: Option<String>,
    /// The first line as plain text. GitHub and Linear put the event here, without the comment body.
    pub headline: String,
    /// The whole message with links kept as `<url|label>`.
    pub text: String,
    /// The part after the headline, such as a quoted comment.
    pub body: String,
    /// The whole message is struck through. The GitHub app does this to requests that no longer apply.
    pub struck: bool,
}

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn list<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

fn join_lines(parts: impl Iterator<Item = String>) -> String {
    parts.filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n")
}

/// Text of one block or rich text element, with links and mentions in Slack's `<...>` notation.
fn flatten(element: &Value) -> String {
    match text_of(element, "type") {
        // Buttons and menus are controls, not content.
        "actions" => String::new(),
        "link" if text_of(element, "text").is_empty() => format!("<{}>", text_of(element, "url")),
        "link" => format!("<{}|{}>", text_of(element, "url"), text_of(element, "text")),
        "user" => format!("<@{}>", text_of(element, "user_id")),
        "usergroup" => format!("<!subteam^{}>", text_of(element, "usergroup_id")),
        "broadcast" => format!("<!{}>", text_of(element, "range")),
        "rich_text_section" | "rich_text_preformatted" | "rich_text_quote" => {
            list(element, "elements").map(flatten).collect()
        }
        "section" => join_lines(
            std::iter::once(text_of(&element["text"], "text").to_string())
                .chain(list(element, "fields").map(|field| text_of(field, "text").to_string())),
        ),
        _ if element["elements"].is_array() => join_lines(list(element, "elements").map(flatten)),
        _ => text_of(element, "text").to_string(),
    }
}

fn flatten_attachment(attachment: &Value) -> String {
    let blocks = join_lines(list(attachment, "blocks").map(flatten));
    if !blocks.is_empty() {
        return blocks;
    }
    let text = text_of(attachment, "text");
    if text.is_empty() { text_of(attachment, "fallback").to_string() } else { text.to_string() }
}

fn is_struck(text: &str) -> bool {
    let text = text.trim();
    // The GitHub app writes "~_..._~"; the title inside may contain its own tildes.
    if text.starts_with("~_") && text.ends_with("_~") {
        return true;
    }
    text.strip_prefix('~')
        .and_then(|rest| rest.strip_suffix('~'))
        .is_some_and(|inner| !inner.is_empty() && !inner.contains('~'))
}

impl Message {
    pub fn from_json(channel: &str, channel_type: &str, value: &Value) -> Option<Message> {
        let ts = value["ts"].as_str()?.to_string();
        let plain = text_of(value, "text");
        let blocks = join_lines(list(value, "blocks").map(flatten));
        let main = if blocks.is_empty() { plain.to_string() } else { blocks };
        let attachments = join_lines(list(value, "attachments").map(flatten_attachment));
        let headline = plain.trim().lines().next().unwrap_or_default().to_string();
        let body = if attachments.is_empty() {
            main.trim().split_once('\n').map(|(_, rest)| rest.trim().to_string()).unwrap_or_default()
        } else {
            attachments.clone()
        };
        let optional = |key: &str| value[key].as_str().map(str::to_string);
        Some(Message {
            channel: channel.to_string(),
            channel_type: channel_type.to_string(),
            ts,
            thread_ts: optional("thread_ts"),
            user: optional("user"),
            bot_id: optional("bot_id"),
            headline,
            text: join_lines([main, attachments].into_iter()),
            body,
            struck: is_struck(plain),
        })
    }

    pub fn from_search_match(value: &Value) -> Option<Message> {
        let channel = &value["channel"];
        let channel_type = if channel["is_im"] == true {
            "im"
        } else if channel["is_mpim"] == true {
            "mpim"
        } else {
            "channel"
        };
        let mut message = Message::from_json(channel["id"].as_str()?, channel_type, value)?;
        // Search results name the thread only in the permalink.
        if message.thread_ts.is_none() {
            message.thread_ts = text_of(value, "permalink")
                .split_once("thread_ts=")
                .map(|(_, rest)| rest.split('&').next().unwrap_or_default().to_string());
        }
        Some(message)
    }

    /// Milliseconds since the epoch.
    pub fn sent_at(&self) -> i64 {
        sent_at(&self.ts)
    }
}

/// Converts a Slack timestamp to milliseconds since the epoch.
pub(crate) fn sent_at(ts: &str) -> i64 {
    let (seconds, fraction) = ts.split_once('.').unwrap_or((ts, ""));
    let milliseconds: String = fraction.chars().chain("000".chars()).take(3).collect();
    seconds.parse::<i64>().unwrap_or(0) * 1_000 + milliseconds.parse::<i64>().unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn fixture(name: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!("../tests/fixtures/messages.json")).unwrap();
    all.get(name).unwrap_or_else(|| panic!("no fixture {name}")).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(name: &str) -> Message {
        Message::from_json("D1", "im", &fixture(name)).unwrap()
    }

    #[test]
    fn github_link_comes_from_blocks_and_the_body_from_attachments() {
        let message = message("github_human_comment");
        assert_eq!(message.headline, "<@U_HANAKO> commented on [shop#12] Add cart (DEMO-1)");
        assert!(message.text.contains("<https://github.com/acme/shop/pull/12#issuecomment-1|Add cart (DEMO-1)>"));
        assert_eq!(message.body, "ここは意図どおりですか");
    }

    #[test]
    fn linear_comment_body_follows_the_headline() {
        let message = message("linear_comment");
        assert_eq!(message.headline, "Hanako Test commented on DEMO-1 Add cart");
        assert_eq!(message.body, "A でお願いします");
        assert!(!message.text.contains("Reply"));
    }

    #[test]
    fn text_includes_attachment_blocks_and_fields() {
        assert!(
            message("linear_done").text.contains("<https://linear.app/acme/issue/DEMO-1/add-cart|DEMO-1 Add cart>")
        );
        assert!(message("linear_blocking").text.contains("/issue/DEMO-1/"));
    }

    #[test]
    fn struck_message_is_detected() {
        assert!(message("github_review_request_struck").struck);
        assert!(!message("github_review_request").struck);
        assert!(!message("slack_partly_struck").struck);
    }

    #[test]
    fn message_without_blocks_uses_text() {
        let message = message("slack_human_dm");
        assert_eq!((message.text.as_str(), message.body.as_str()), ("今いいですか", ""));
    }

    #[test]
    fn sent_at_is_in_milliseconds() {
        let mut message = message("slack_human_dm");
        message.ts = "1797926785.830279".into();
        assert_eq!(message.sent_at(), 1_797_926_785_830);
    }

    #[test]
    fn search_match_carries_its_channel_and_thread() {
        let message = Message::from_search_match(&fixture("slack_search_match")).unwrap();
        assert_eq!((message.channel.as_str(), message.channel_type.as_str()), ("C1", "channel"));
        assert_eq!(message.thread_ts.as_deref(), Some("100.1"));
    }
}
