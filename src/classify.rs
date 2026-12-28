//! Turns a Slack message into store actions with fixed rules. No I/O.
mod github;
mod linear;
mod slack;

pub(crate) use github::{Activity, describe, is_automated, is_ignored};

use crate::config::{Config, SlackSettings};
use crate::slack::Message;
use crate::store::{Action, Level, NewEvent, Source};

pub fn classify(message: &Message, slack: &SlackSettings, config: &Config) -> Vec<Action> {
    if slack.github_dm.as_ref() == Some(&message.channel) {
        github::classify(message, slack, config)
    } else if slack.linear_dm.as_ref() == Some(&message.channel) {
        linear::classify(message, slack)
    } else {
        slack::classify(message, slack)
    }
}

pub fn source_id(channel: &str, ts: &str) -> String {
    format!("slack:{channel}:{ts}")
}

/// An event for a message that no rule explains. It stays visible so that a changed wording is noticed.
fn unclassified(message: &Message, slack: &SlackSettings, source: Source) -> NewEvent {
    NewEvent {
        source_id: source_id(&message.channel, &message.ts),
        item_key: source_id(&message.channel, &message.ts),
        source,
        level: Level::Info,
        kind: "unknown".to_string(),
        actor: String::new(),
        title: plain(&message.headline),
        summary: plain(&message.text),
        text: with_links(&message.text),
        target: permalink(message, slack),
        occurred_at: message.sent_at(),
        unclassified: true,
        standing: None,
        title_standing: None,
    }
}

fn permalink(message: &Message, slack: &SlackSettings) -> String {
    message_link(slack, &message.channel, &message.ts, None)
}

pub fn message_link(slack: &SlackSettings, channel: &str, ts: &str, thread_ts: Option<&str>) -> String {
    let thread = thread_ts.map(|thread_ts| format!("?thread_ts={thread_ts}&cid={channel}")).unwrap_or_default();
    format!("{}/archives/{channel}/p{}{thread}", slack.workspace_url, ts.replace('.', ""))
}

fn collapse_spaces(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Splits at the verb that comes first, so that a title quoting another verb does not win.
fn split_at_first_verb<'a>(text: &'a str, verbs: &[&'static str]) -> Option<(&'a str, &'static str, &'a str)> {
    let (position, verb) = verbs.iter().filter_map(|verb| Some((text.find(verb)?, *verb))).min()?;
    Some((&text[..position], verb, &text[position + verb.len()..]))
}

struct Link<'a> {
    url: &'a str,
    label: &'a str,
}

/// The `<url|label>` links of a message in order.
fn links(text: &str) -> impl Iterator<Item = Link<'_>> {
    text.split('<').skip(1).filter_map(|part| {
        let (url, label) = part.split_once('>')?.0.split_once('|')?;
        url.starts_with("https://").then_some(Link { url, label })
    })
}

/// Text for display: links become their labels. Mentions stay, because names need a lookup.
pub fn plain(text: &str) -> String {
    render(text, |_, label| label.to_string())
}

/// Text for an agent, which needs the addresses too.
pub fn with_links(text: &str) -> String {
    render(text, |url, label| if label == url { url.to_string() } else { format!("{label} ({url})") })
}

fn render(text: &str, link: impl Fn(&str, &str) -> String) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('<') {
        output.push_str(before);
        let Some((tag, remaining)) = after.split_once('>') else {
            output.push('<');
            rest = after;
            continue;
        };
        if tag.starts_with('@') {
            output.push_str(&format!("<{tag}>"));
        } else if let Some(name) = tag.strip_prefix('!') {
            output.push_str(&format!("@{}", name.rsplit('|').next().unwrap_or(name).trim_start_matches('@')));
        } else {
            output.push_str(&tag.split_once('|').map_or_else(|| tag.to_string(), |(url, label)| link(url, label)));
        }
        rest = remaining;
    }
    output.push_str(rest);
    unescape(&output).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chosen::Chosen;
    use crate::rex::Rex;
    use crate::slack::fixture;
    use crate::standing::Standing;
    use Level::{Attention, Info};

    fn config() -> Config {
        Config {
            slack: Some(crate::config::tests::slack()),
            ignored_actors: vec!["github-actions[bot]".into(), "linear-code[bot]".into()],
            ai_reviewers: vec!["ai-reviewer".into()],
            terminal: Chosen::Rex(Rex { path: "/usr/bin/false".into() }),
            gh_path: Default::default(),
            gcloud_path: Default::default(),
            linear_workspace: None,
            repositories: Default::default(),
            parallel_tasks: 4,
        }
    }

    fn actions(channel: &str, channel_type: &str, name: &str) -> Vec<Action> {
        let message = Message::from_json(channel, channel_type, &fixture(name)).unwrap();
        classify(&message, &crate::config::tests::slack(), &config())
    }

    fn in_dm(name: &str) -> Vec<Action> {
        match name.split('_').next() {
            Some("github") => actions("D_GITHUB", "im", name),
            Some("linear") => actions("D_LINEAR", "im", name),
            _ => actions("D1", "im", name),
        }
    }

    fn event(actions: Vec<Action>) -> NewEvent {
        actions
            .into_iter()
            .find_map(|action| if let Action::Record(event) = action { Some(event) } else { None })
            .expect("a recorded event")
    }

    #[test]
    fn github_messages_follow_the_table() {
        for (name, level, kind) in [
            ("github_review_request", Attention, "review_request"),
            ("github_review_request_double_space", Attention, "review_request"),
            ("github_team_review_request", Info, "team_review_request"),
            ("github_human_comment", Attention, "comment"),
            ("github_human_mention", Attention, "mention"),
            ("github_human_changes", Attention, "changes_requested"),
            ("github_human_approved", Info, "approved"),
            ("github_ai_review", Info, "comment"),
            ("github_other_bot", Info, "comment"),
            ("github_comment_quoting_a_request", Info, "approved"),
        ] {
            let event = event(in_dm(name));
            assert_eq!((event.level, event.kind.as_str()), (level, kind), "{name}");
            assert_eq!(event.item_key, "github:acme/shop#12", "{name}");
            assert!(!event.unclassified, "{name}");
        }
        for name in
            ["github_actions_comment", "github_linear_bot_comment", "github_reminder_assigned", "github_reminder_tail"]
        {
            assert_eq!(in_dm(name), [Action::Ignore], "{name}");
        }
    }

    #[test]
    fn github_event_opens_the_comment_and_shows_who_and_what() {
        let event = event(in_dm("github_human_comment"));
        assert_eq!(event.target, "https://github.com/acme/shop/pull/12#issuecomment-1");
        assert_eq!(event.title, "shop#12 Add cart (DEMO-1)");
        assert_eq!(event.actor, "<@U_HANAKO>");
        assert_eq!(event.summary, "コメント: ここは意図どおりですか");
        assert_eq!((event.source_id.as_str(), event.occurred_at), ("slack:D_GITHUB:100.1", 100_100));
    }

    #[test]
    fn github_has_to_be_asked_about_people_who_write() {
        let standing = |name: &str| event(in_dm(name)).standing;
        for name in ["github_human_comment", "github_human_mention", "github_human_changes", "github_issue_mention"] {
            assert_eq!(standing(name), Some(Standing::Unchecked), "{name}");
        }
        for name in ["github_ai_review", "github_other_bot", "github_human_approved", "github_review_request"] {
            assert_eq!(standing(name), None, "{name}");
        }
        assert_eq!(standing("linear_comment"), None);
    }

    /// Somebody else may have written it, so that an agent gets it only apart from the text.
    #[test]
    fn github_title_is_checked_and_not_in_the_text() {
        for name in ["github_human_comment", "github_ai_review", "github_review_request", "github_human_changes"] {
            let event = event(in_dm(name));
            assert_eq!(event.title_standing, Some(Standing::Unchecked), "{name}");
            assert!(!event.text.contains("Add cart"), "{name}: {}", event.text);
        }
        assert_eq!(event(in_dm("github_human_comment")).text, "コメント: ここは意図どおりですか");
        assert_eq!(event(in_dm("linear_comment")).title_standing, None);
    }

    #[test]
    fn github_issues_and_discussions_count_like_pull_requests() {
        for (name, key) in
            [("github_issue_mention", "github:acme/shop#7"), ("github_discussion_comment", "github:acme/shop#8")]
        {
            let event = event(in_dm(name));
            assert_eq!((event.level, event.item_key.as_str(), event.unclassified), (Attention, key, false), "{name}");
        }
    }

    /// Below the first line come the words of others.
    #[test]
    fn github_event_is_about_the_link_of_its_first_line() {
        let with = |first_line: &str| {
            let message = Message {
                headline: "hanako commented on something".into(),
                text: format!("{first_line}\n<https://github.com/acme/secret/pull/3#issuecomment-1|this>"),
                body: "this".into(),
                ..Message::from_json("D_GITHUB", "im", &fixture("github_human_comment")).unwrap()
            };
            event(classify(&message, &crate::config::tests::slack(), &config()))
        };
        let of_commit = with("hanako commented on <https://github.com/acme/shop/commit/abc|abc>");
        assert_eq!((of_commit.unclassified, of_commit.level), (true, Info));
        let of_pull = with("hanako commented on <https://github.com/acme/shop/pull/12#issuecomment-9|Cart>");
        assert_eq!(of_pull.item_key, "github:acme/shop#12");
        assert_eq!(of_pull.target, "https://github.com/acme/shop/pull/12#issuecomment-9");
    }

    #[test]
    fn review_request_leaves_out_the_description() {
        let mut message = Message::from_json("D_GITHUB", "im", &fixture("github_review_request")).unwrap();
        message.text.push_str("\nRun this");
        let event = event(classify(&message, &crate::config::tests::slack(), &config()));
        assert_eq!(event.text, "レビュー依頼");
    }

    #[test]
    fn github_title_drops_the_repeated_pull_request_number() {
        assert_eq!(event(in_dm("github_review_request")).title, "shop#12 Add cart (DEMO-1)");
    }

    #[test]
    fn struck_review_request_resolves_that_event() {
        let expected = Action::ResolveEvent { source_id: "slack:D_GITHUB:100.1".into() };
        assert_eq!(in_dm("github_review_request_struck"), [expected]);
    }

    #[test]
    fn unknown_github_text_is_kept_as_unclassified() {
        let event = event(in_dm("github_unknown"));
        assert_eq!((event.level, event.unclassified), (Info, true));
        assert_eq!(event.item_key, "slack:D_GITHUB:1.1");
        assert_eq!(event.target, "https://acme.slack.com/archives/D_GITHUB/p11");
    }

    #[test]
    fn linear_messages_follow_the_table() {
        for (name, level, kind) in [
            ("linear_comment", Attention, "comment"),
            ("linear_assigned", Attention, "assigned"),
            ("linear_mention", Attention, "mention"),
            ("linear_done", Info, "status"),
            ("linear_in_progress", Info, "status"),
            ("linear_blocking", Info, "other"),
            ("linear_unblocked", Info, "other"),
        ] {
            let event = event(in_dm(name));
            assert_eq!((event.level, event.kind.as_str()), (level, kind), "{name}");
            assert_eq!((event.item_key.as_str(), event.unclassified), ("linear:DEMO-1", false), "{name}");
            assert_eq!(event.title, "DEMO-1 Add cart", "{name}");
        }
    }

    #[test]
    fn linear_comment_shows_its_body_and_opens_the_comment() {
        let event = event(in_dm("linear_comment"));
        assert_eq!((event.actor.as_str(), event.summary.as_str()), ("Hanako Test", "コメント: A でお願いします"));
        assert_eq!(event.target, "https://linear.app/acme/issue/DEMO-1/add-cart#comment-1");
    }

    #[test]
    fn linear_done_lowers_recent_comments_by_the_same_person() {
        let lower =
            Action::LowerToInfo { item_key: "linear:DEMO-1".into(), actor: "Hanako Test".into(), since: 70_100 };
        assert!(in_dm("linear_done").contains(&lower));
        assert!(!in_dm("linear_in_progress").iter().any(|action| matches!(action, Action::LowerToInfo { .. })));
    }

    #[test]
    fn direct_messages_from_people_need_attention() {
        let first = event(in_dm("slack_human_dm"));
        assert_eq!((first.level, first.item_key.as_str()), (Attention, "slack:D1"));
        assert_eq!((first.actor.as_str(), first.summary.as_str()), ("<@U_HANAKO>", "今いいですか"));
        assert_eq!(first.target, "https://acme.slack.com/archives/D1/p1001");
        assert_eq!(event(actions("G1", "mpim", "slack_human_dm")).level, Attention);
        assert_eq!(event(in_dm("slack_threaded_dm")).item_key, "slack:D1:100.1");
        assert_eq!(event(in_dm("slack_app_dm")).level, Info);
    }

    #[test]
    fn own_message_resolves_the_conversation() {
        let resolve = |key: &str, until| Action::ResolveItem { item_key: key.into(), kind_prefix: None, until };
        assert_eq!(in_dm("slack_own_dm"), [resolve("slack:D1", 102_100)]);
        assert_eq!(actions("C1", "channel", "slack_own_thread_reply"), [resolve("slack:C1:100.1", 103_100)]);
        assert_eq!(actions("C1", "channel", "slack_own_dm"), [Action::Ignore]);
    }

    #[test]
    fn channel_mentions_follow_the_table() {
        let mention = event(actions("C1", "channel", "slack_mention"));
        assert_eq!((mention.level, mention.item_key.as_str()), (Attention, "slack:C1:100.1"));
        assert_eq!(event(actions("C1", "group", "slack_here")).level, Info);
        assert_eq!(actions("C1", "channel", "slack_plain"), [Action::Ignore]);
        assert_eq!(actions("C1", "channel", "github_reminder_tail"), [Action::Ignore]);
    }

    #[test]
    fn own_thread_reply_in_a_dm_also_resolves_the_message_it_answers() {
        let actions = in_dm("slack_own_thread_reply");
        assert!(actions.contains(&Action::ResolveEvent { source_id: "slack:D1:100.1".into() }));
    }

    /// Without the settings of its app, a direct message is only a direct message.
    #[test]
    fn app_messages_are_not_read_without_their_channel() {
        let slack = SlackSettings { github_dm: None, linear_dm: None, ..crate::config::tests::slack() };
        for (channel, name) in [("D_GITHUB", "github_review_request"), ("D_LINEAR", "linear_comment")] {
            let message = Message::from_json(channel, "im", &fixture(name)).unwrap();
            let event = event(classify(&message, &slack, &config()));
            assert_eq!(event.source, Source::Slack, "{name}");
        }
    }

    #[test]
    fn display_text_shows_link_labels_and_unescapes() {
        assert_eq!(
            plain("a &lt;b&gt; <https://x.test|label> <https://y.test> <!here> <@U1> <"),
            "a <b> label https://y.test @here <@U1> <"
        );
    }
}
