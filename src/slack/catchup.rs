//! Stores messages, both live ones and those that arrived while the service was not listening.
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use super::api::{SlackApi, SlackError, User};
use super::{Message, sent_at};
use crate::classify::{classify, source_id};
use crate::config::{Config, SlackSettings};
use crate::store::{Action, NewEvent, Store};

#[allow(async_fn_in_trait, reason = "only used inside this crate, on one task")]
pub trait History {
    async fn history(&self, channel: &str, oldest: &str) -> Result<Vec<Message>, SlackError>;
    async fn message(&self, channel: &str, ts: &str) -> Result<Option<Message>, SlackError>;
    async fn search(&self, query: &str) -> Result<Vec<Message>, SlackError>;
    /// A thread after `oldest`. Its first message always comes along.
    async fn replies(&self, channel: &str, thread_ts: &str, oldest: &str) -> Result<Vec<Message>, SlackError>;
    async fn user(&self, id: &str) -> Result<User, SlackError>;
}

impl History for SlackApi {
    async fn history(&self, channel: &str, oldest: &str) -> Result<Vec<Message>, SlackError> {
        SlackApi::history(self, channel, oldest).await
    }
    async fn message(&self, channel: &str, ts: &str) -> Result<Option<Message>, SlackError> {
        SlackApi::message(self, channel, ts).await
    }
    async fn search(&self, query: &str) -> Result<Vec<Message>, SlackError> {
        SlackApi::search(self, query).await
    }
    async fn replies(&self, channel: &str, thread_ts: &str, oldest: &str) -> Result<Vec<Message>, SlackError> {
        SlackApi::replies(self, channel, thread_ts, oldest).await
    }
    async fn user(&self, id: &str) -> Result<User, SlackError> {
        SlackApi::user(self, id).await
    }
}

pub(crate) const DAY_MS: i64 = 86_400_000;
const FIRST_RUN_MS: i64 = DAY_MS;
/// Search can list a message a while after it was sent, so each run looks a little further back.
pub(crate) const SEARCH_OVERLAP_MS: i64 = 10 * 60_000;
const SEARCH_CURSOR: &str = "search";
/// For all lookups of one message. Slack expects an ack within 3 seconds, so slow lookups must not hold up storing.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

/// Classifies and stores one message. `cursor` names the position to advance; live messages have none,
/// because moving it past messages that were missed would lose them.
pub async fn store_message<S: History>(
    api: &S,
    store: &Mutex<Store>,
    slack: &SlackSettings,
    config: &Config,
    mut message: Message,
    cursor: Option<&str>,
    now: i64,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    if message.bot_id.is_some() && is_person(api, slack, &message, deadline).await {
        message.bot_id = None;
    }
    let mut actions = classify(&message, slack, config);
    for action in &mut actions {
        if let Action::Record(event) = action {
            show_names(api, event, deadline).await;
        }
    }
    let mut store = store.lock().expect("no panics while locked");
    let Some((last, first)) = actions.split_last() else { return Ok(()) };
    for action in first {
        store.apply(action, now)?;
    }
    match cursor {
        Some(cursor) => store.apply_with_cursor(last, cursor, &message.ts, now),
        None => store.apply(last, now),
    }
}

/// People can post through an app, for example with their own token.
async fn is_person<S: History>(api: &S, slack: &SlackSettings, message: &Message, deadline: Instant) -> bool {
    let is_app_dm = slack.is_app_dm(&message.channel);
    let is_direct = matches!(message.channel_type.as_str(), "im" | "mpim");
    let Some(user) = message.user.as_deref().filter(|_| is_direct && !is_app_dm) else { return false };
    lookup(api, user, deadline).await.is_some_and(|user| !user.is_bot)
}

pub(crate) async fn lookup<S: History>(api: &S, id: &str, deadline: Instant) -> Option<User> {
    tokio::time::timeout_at(deadline, api.user(id)).await.ok()?.ok()
}

async fn show_names<S: History>(api: &S, event: &mut NewEvent, deadline: Instant) {
    event.actor = replace_mentions(api, &event.actor, "", deadline).await;
    event.title = replace_mentions(api, &event.title, "@", deadline).await;
    event.summary = replace_mentions(api, &event.summary, "@", deadline).await;
    event.text = replace_mentions(api, &event.text, "@", deadline).await;
}

/// Replaces `<@ID>` and `<@ID|name>` with names. An ID that cannot be looked up is shown as it is.
pub(crate) async fn replace_mentions<S: History>(api: &S, text: &str, prefix: &str, deadline: Instant) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("<@") {
        let Some((id, remaining)) = after.split_once('>') else { break };
        let id = id.split('|').next().unwrap_or(id);
        let name = lookup(api, id, deadline).await.map_or_else(|| id.to_string(), |user| user.name);
        output.push_str(&format!("{before}{prefix}{name}"));
        rest = remaining;
    }
    output + rest
}

/// Stores what arrived since the last run. Running it twice changes nothing.
/// Every source is tried. The error is one that ends receiving, if there is one, or else the first.
pub async fn catch_up<S: History>(
    api: &S,
    store: &Mutex<Store>,
    slack: &SlackSettings,
    config: &Config,
    now: i64,
) -> anyhow::Result<()> {
    let mut results = vec![];
    for channel in [&slack.github_dm, &slack.linear_dm].into_iter().flatten() {
        results.push(catch_up_app_dm(api, store, slack, config, channel, now).await);
    }
    results.push(catch_up_conversations(api, store, slack, config, now).await);
    results.push(check_review_requests(api, store, slack, config, now).await);
    let mut errors: Vec<anyhow::Error> = results.into_iter().filter_map(Result::err).collect();
    if errors.is_empty() {
        return Ok(());
    }
    let is_auth = |error: &anyhow::Error| matches!(error.downcast_ref(), Some(SlackError::Auth(_)));
    let index = errors.iter().position(is_auth).unwrap_or(0);
    Err(errors.swap_remove(index))
}

fn cursor(store: &Mutex<Store>, name: &str) -> anyhow::Result<Option<String>> {
    store.lock().expect("no panics while locked").cursor(name)
}

async fn catch_up_app_dm<S: History>(
    api: &S,
    store: &Mutex<Store>,
    slack: &SlackSettings,
    config: &Config,
    channel: &str,
    now: i64,
) -> anyhow::Result<()> {
    let oldest = cursor(store, channel)?.unwrap_or_else(|| format!("{}.000000", (now - FIRST_RUN_MS) / 1_000));
    for message in api.history(channel, &oldest).await? {
        store_message(api, store, slack, config, message, Some(channel), now).await?;
    }
    Ok(())
}

/// Direct messages and mentions. Searching avoids one request per conversation.
async fn catch_up_conversations<S: History>(
    api: &S,
    store: &Mutex<Store>,
    slack: &SlackSettings,
    config: &Config,
    now: i64,
) -> anyhow::Result<()> {
    let since = match cursor(store, SEARCH_CURSOR)? {
        Some(ts) => sent_at(&ts) - SEARCH_OVERLAP_MS,
        None => now - FIRST_RUN_MS,
    };
    // "after:" excludes the day it names.
    let day = date(since - DAY_MS);
    let mut found = Vec::new();
    for query in [
        format!("is:dm after:{day}"),
        format!("<@{}> after:{day}", slack.self_user_id),
        // Own replies tell which mentions were answered on another device.
        format!("from:me after:{day}"),
    ] {
        found.extend(api.search(&query).await?);
    }
    found.retain(|message| message.sent_at() > since && !slack.is_app_dm(&message.channel));
    found.sort_by_key(Message::sent_at);
    for message in found {
        store_message(api, store, slack, config, message, Some(SEARCH_CURSOR), now).await?;
    }
    Ok(())
}

/// The GitHub app strikes a request through when it no longer applies.
async fn check_review_requests<S: History>(
    api: &S,
    store: &Mutex<Store>,
    slack: &SlackSettings,
    config: &Config,
    now: i64,
) -> anyhow::Result<()> {
    let requests = store.lock().expect("no panics while locked").open_events("review_request")?;
    for id in requests {
        let Some((channel, ts)) = id.strip_prefix("slack:").and_then(|rest| rest.split_once(':')) else { continue };
        match api.message(channel, ts).await? {
            Some(message) if message.struck => store_message(api, store, slack, config, message, None, now).await?,
            Some(_) => {}
            None => {
                let resolve = Action::ResolveEvent { source_id: source_id(channel, ts) };
                store.lock().expect("no panics while locked").apply(&resolve, now)?;
            }
        }
    }
    Ok(())
}

/// The UTC date as YYYY-MM-DD.
pub(crate) fn date(ms: i64) -> String {
    // Counts years from March so that the leap day comes last.
    let days = ms.div_euclid(DAY_MS) + 719_468;
    let (era, day_of_era) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 { march_month + 3 } else { march_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{config, slack};
    use crate::slack::fixture;
    use crate::store::{Item, Level};
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    #[derive(Default)]
    struct Fake {
        /// Answers for the GitHub DM.
        history: Vec<Message>,
        message: Option<Message>,
        /// Answers per query prefix.
        search: Vec<(&'static str, Message)>,
        requests: Mutex<Vec<String>>,
        /// A channel whose history cannot be read.
        broken: &'static str,
    }

    impl History for Fake {
        async fn history(&self, channel: &str, oldest: &str) -> Result<Vec<Message>, SlackError> {
            self.requests.lock().unwrap().push(format!("{channel} {oldest}"));
            if channel == self.broken {
                return Err(SlackError::Other("channel_not_found".into()));
            }
            Ok(if channel == "D_GITHUB" { self.history.clone() } else { vec![] })
        }
        async fn message(&self, _: &str, _: &str) -> Result<Option<Message>, SlackError> {
            Ok(self.message.clone())
        }
        async fn search(&self, query: &str) -> Result<Vec<Message>, SlackError> {
            self.requests.lock().unwrap().push(query.to_string());
            Ok(self
                .search
                .iter()
                .filter(|(prefix, _)| query.starts_with(prefix))
                .map(|(_, found)| found.clone())
                .collect())
        }
        async fn replies(&self, _: &str, _: &str, _: &str) -> Result<Vec<Message>, SlackError> {
            Ok(vec![])
        }
        async fn user(&self, id: &str) -> Result<User, SlackError> {
            if id.starts_with("U_SLOW") {
                std::future::pending::<()>().await;
            }
            Ok(User { name: format!("name of {id}"), is_bot: id == "U_APP" })
        }
    }

    fn store() -> (tempfile::TempDir, Mutex<Store>) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data/test.db")).unwrap();
        (directory, Mutex::new(store))
    }

    /// A fixture sent `seconds_ago` before NOW.
    fn sent(name: &str, channel: &str, channel_type: &str, seconds_ago: i64) -> Message {
        let mut message = Message::from_json(channel, channel_type, &fixture(name)).unwrap();
        message.ts = ts(seconds_ago);
        message
    }

    fn ts(seconds_ago: i64) -> String {
        format!("{}.000100", NOW / 1_000 - seconds_ago)
    }

    fn items(store: &Mutex<Store>) -> Vec<Item> {
        store.lock().unwrap().items(true).unwrap()
    }

    #[tokio::test]
    async fn first_run_reads_24_hours() {
        let (api, (_directory, store)) = (Fake::default(), store());
        catch_up(&api, &store, &slack(), &config(), NOW).await.unwrap();
        let requests = api.requests.lock().unwrap();
        assert!(requests.contains(&format!("D_GITHUB {}.000000", NOW / 1_000 - 86_400)));
        // The day before the first wanted day, because "after:" excludes the day itself. NOW is 2027-01-15.
        assert!(requests.contains(&"is:dm after:2027-01-13".to_string()), "{requests:?}");
    }

    #[tokio::test]
    async fn later_run_starts_from_the_cursor() {
        let (_directory, store) = store();
        let api = Fake { history: vec![sent("github_human_comment", "D_GITHUB", "im", 60)], ..Fake::default() };
        catch_up(&api, &store, &slack(), &config(), NOW).await.unwrap();
        api.requests.lock().unwrap().clear();
        catch_up(&api, &store, &slack(), &config(), NOW).await.unwrap();
        assert!(api.requests.lock().unwrap().contains(&format!("D_GITHUB {}", ts(60))));
    }

    #[tokio::test]
    async fn live_messages_do_not_move_the_cursor() {
        let (_directory, store) = store();
        let live = sent("github_human_comment", "D_GITHUB", "im", 0);
        store_message(&Fake::default(), &store, &slack(), &config(), live, None, NOW).await.unwrap();
        assert_eq!(items(&store).len(), 1);
        assert_eq!(store.lock().unwrap().cursor("D_GITHUB").unwrap(), None);
    }

    #[tokio::test]
    async fn message_seen_live_and_in_history_is_stored_once() {
        let (_directory, store) = store();
        let message = sent("github_human_comment", "D_GITHUB", "im", 60);
        let api = Fake { history: vec![message.clone()], ..Fake::default() };
        store_message(&api, &store, &slack(), &config(), message, None, NOW).await.unwrap();
        catch_up(&api, &store, &slack(), &config(), NOW).await.unwrap();
        assert_eq!(items(&store)[0].open_events, 1);
    }

    #[tokio::test]
    async fn review_request_struck_while_offline_is_resolved() {
        let (_directory, store) = store();
        let request = sent("github_review_request", "D_GITHUB", "im", 60);
        store_message(&Fake::default(), &store, &slack(), &config(), request, None, NOW).await.unwrap();
        let struck = sent("github_review_request_struck", "D_GITHUB", "im", 60);
        let api = Fake { message: Some(struck), ..Fake::default() };
        catch_up(&api, &store, &slack(), &config(), NOW).await.unwrap();
        assert!(items(&store)[0].done);
    }

    #[tokio::test]
    async fn cursor_does_not_move_when_storing_fails() {
        let (directory, store) = store();
        let breaker = rusqlite::Connection::open(directory.path().join("data/test.db")).unwrap();
        breaker
            .execute_batch("CREATE TRIGGER fail BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'no'); END;")
            .unwrap();
        let api = Fake { history: vec![sent("github_human_comment", "D_GITHUB", "im", 60)], ..Fake::default() };
        assert!(catch_up(&api, &store, &slack(), &config(), NOW).await.is_err());
        assert_eq!(store.lock().unwrap().cursor("D_GITHUB").unwrap(), None);
    }

    #[tokio::test]
    async fn one_broken_source_does_not_stop_the_others() {
        let (_directory, store) = store();
        let search = vec![("is:dm", sent("slack_human_dm", "D1", "im", 60))];
        let api = Fake { broken: "D_GITHUB", search, ..Fake::default() };
        let error = catch_up(&api, &store, &slack(), &config(), NOW).await.unwrap_err();
        assert!(error.to_string().contains("channel_not_found"), "{error}");
        assert_eq!(items(&store).len(), 1);
    }

    #[tokio::test]
    async fn answer_given_elsewhere_resolves_the_mention() {
        let (_directory, store) = store();
        let mention = sent("slack_mention", "C1", "channel", 120);
        let mut answer = sent("slack_own_thread_reply", "C1", "channel", 60);
        answer.thread_ts = Some(mention.ts.clone());
        let api = Fake { search: vec![("from:me", answer), ("<@U_SELF>", mention)], ..Fake::default() };
        catch_up(&api, &store, &slack(), &config(), NOW).await.unwrap();
        assert!(items(&store)[0].done);
    }

    #[tokio::test]
    async fn search_skips_messages_from_before_the_first_day() {
        let (_directory, store) = store();
        let api = Fake { search: vec![("is:dm", sent("slack_human_dm", "D1", "im", 90_000))], ..Fake::default() };
        catch_up(&api, &store, &slack(), &config(), NOW).await.unwrap();
        assert!(items(&store).is_empty());
    }

    #[tokio::test]
    async fn mentions_are_shown_as_names() {
        let (_directory, store) = store();
        let mut message = sent("slack_human_dm", "D1", "im", 0);
        message.text = "<@U_OTHER> に聞いてください".into();
        store_message(&Fake::default(), &store, &slack(), &config(), message, None, NOW).await.unwrap();
        let item = &items(&store)[0];
        assert_eq!(
            (item.actor.as_str(), item.summary.as_str()),
            ("name of U_HANAKO", "@name of U_OTHER に聞いてください")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn slow_lookups_share_one_deadline() {
        let (_directory, store) = store();
        let mut message = sent("slack_human_dm", "D1", "im", 0);
        message.text = (0..50).map(|number| format!("<@U_SLOW{number}> ")).collect();
        let start = tokio::time::Instant::now();
        store_message(&Fake::default(), &store, &slack(), &config(), message, None, NOW).await.unwrap();
        assert!(start.elapsed() < Duration::from_millis(2_500), "{:?}", start.elapsed());
        assert!(items(&store)[0].summary.starts_with("@U_SLOW0 @U_SLOW1"));
    }

    #[tokio::test]
    async fn person_posting_through_an_app_counts_as_a_person() {
        let (_directory, store) = store();
        let mut value = fixture("slack_human_dm");
        value["bot_id"] = json!("B1");
        value["ts"] = json!(ts(0));
        let message = Message::from_json("D1", "im", &value).unwrap();
        store_message(&Fake::default(), &store, &slack(), &config(), message, None, NOW).await.unwrap();
        assert_eq!(items(&store)[0].level, Level::Attention);
        let app = sent("slack_app_dm", "D2", "im", 0);
        store_message(&Fake::default(), &store, &slack(), &config(), app, None, NOW).await.unwrap();
        assert!(items(&store).iter().any(|item| item.level == Level::Info));
    }

    #[test]
    fn dates_follow_the_calendar() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_709_164_800_000), "2024-02-29");
        assert_eq!(date(NOW), "2027-01-15");
    }
}
