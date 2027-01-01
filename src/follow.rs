//! Posts in the Slack places that works follow. Posts anywhere else leave no trace here.
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::classify::{message_link, with_links};
use crate::closing;
use crate::config::SlackSettings;
use crate::delivery;
use crate::ledger::{DeliveryKind, Ledger, PullState, WorkCard};
use crate::look_again;
use crate::outbox::{SendState, Service};
use crate::projects::{self, Spot, Turn, WorkKind};
use crate::questions::Question;
use crate::slack::api::SlackError;
use crate::slack::catchup::{DAY_MS, History, SEARCH_OVERLAP_MS, date, lookup, replace_mentions};
use crate::slack::{Message, sent_at};

/// Receiving a message has a few seconds for everything, and this is only for names.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
const TITLE_LENGTH: usize = 60;
/// Slack will not show these places any more. Trying again does not help.
const GONE: [&str; 4] = ["thread_not_found", "channel_not_found", "not_in_channel", "is_archived"];

/// What a delivery keeps of a post. All of it except the link and the owner is text from outside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    /// The user wrote it in Slack.
    pub is_own: bool,
    pub link: String,
    pub place: String,
    pub author: String,
    pub text: String,
}

struct Follower {
    work: i64,
    place: String,
    /// A thread or a direct message. Posts there are for the user, unlike most of a channel.
    is_close: bool,
    is_thread: bool,
}

struct Followed {
    channel: String,
    thread_ts: String,
    /// Everything later than this may be new.
    oldest: i64,
}

/// Nothing is left to do. A project ends when the user removes it.
fn is_over(work: &WorkCard) -> bool {
    matches!(work.about.kind, WorkKind::Single | WorkKind::Build)
        && work.about.project.is_none()
        && !work.about.is_unfinished
        && work
            .pulls
            .iter()
            .all(|pull| pull.state == PullState::Closed || (pull.state == PullState::Merged && pull.done >= pull.reach))
}

fn source_id(message: &Message, work: i64) -> String {
    format!("message:{}:{}:{work}", message.channel, message.ts)
}

impl Ledger {
    /// The works that have not got the message yet. A work never hears its own drafts: while one is on its way,
    /// posts of the user in that channel wait for the next catch-up, which knows which one it was. When the user
    /// had to look for it in Slack, it is one of the posts between the two answers.
    fn followers(&self, message: &Message, is_own: bool) -> Result<Vec<Follower>> {
        let mut statement = self.connection.prepare(
            "SELECT work, place, thread_ts <> '' OR is_direct AS is_close, thread_ts <> '' FROM watches
             WHERE channel = ?1 AND thread_ts IN ('', ?2) AND since < ?3
                AND (SELECT closed_at FROM works WHERE id = work) IS NULL
                AND NOT EXISTS (SELECT 1 FROM deliveries
                    WHERE source_id IN ('message:' || ?1 || ':' || ?4 || ':' || watches.work,
                        'event:slack:' || ?1 || ':' || ?4 || ':' || watches.work))
                AND NOT (?5 AND EXISTS (SELECT 1 FROM outbox JOIN questions ON questions.id = question
                    WHERE questions.work = watches.work AND json_extract(content, '$.draft.channel') = ?1
                        AND (outbox.state = ?6 OR outbox.ts = ?4 OR (outbox.state = ?7 AND outbox.ts IS NULL
                            AND ?3 BETWEEN outbox.approved_at AND outbox.ended_at))))
             ORDER BY work, is_close DESC",
        )?;
        let thread_ts = message.thread_ts.as_ref().unwrap_or(&message.ts);
        let rows = statement.query_map(
            params![
                message.channel,
                thread_ts,
                message.sent_at(),
                message.ts,
                is_own,
                crate::questions::word(&SendState::Sending)?,
                crate::questions::word(&SendState::Sent)?
            ],
            |row| Ok(Follower { work: row.get(0)?, place: row.get(1)?, is_close: row.get(2)?, is_thread: row.get(3)? }),
        )?;
        let mut followers = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        // A work may follow both the channel and the thread.
        followers.dedup_by_key(|follower| follower.work);
        Ok(followers)
    }

    fn deliver_post(&mut self, message: &Message, follower: &Follower, post: &Post, now: i64) -> Result<()> {
        // People go on talking to the user about other things after the work.
        let is_quiet =
            !follower.is_thread && self.board()?.iter().any(|work| work.id == follower.work && is_over(work));
        let is_reply = follower.is_close && !post.is_own && !is_quiet;
        let kind = if is_reply { DeliveryKind::Reply } else { DeliveryKind::Post };
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The user may have ended the work while Slack told who wrote it.
        if closing::is_closed(&transaction, follower.work)? {
            return Ok(());
        }
        let added = transaction.execute(
            "INSERT INTO deliveries (source_id, work, kind, detail, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (source_id) DO NOTHING",
            params![
                source_id(message, follower.work),
                follower.work,
                serde_json::to_string(&kind)?,
                serde_json::to_string(post)?,
                now
            ],
        )?;
        if added > 0 && is_reply {
            delivery::take_ready_back(&transaction, follower.work, None)?;
        }
        transaction.commit()?;
        Ok(())
    }

    fn followed(&self) -> Result<Vec<Followed>> {
        let mut statement = self.connection.prepare(
            "SELECT channel, thread_ts, min(max(since, seen - ?1)) FROM watches
             WHERE (SELECT closed_at FROM works WHERE id = work) IS NULL GROUP BY channel, thread_ts",
        )?;
        let rows = statement.query_map([SEARCH_OVERLAP_MS], |row| {
            Ok(Followed { channel: row.get(0)?, thread_ts: row.get(1)?, oldest: row.get(2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A work that began to follow the place in the meantime may need older posts, so it waits for the next run.
    fn set_seen(&mut self, place: &Followed, seen: i64) -> Result<()> {
        self.connection.execute(
            "UPDATE watches SET seen = ?3 WHERE channel = ?1 AND thread_ts = ?2 AND seen < ?3
                AND max(since, seen - ?4) >= ?5",
            params![place.channel, place.thread_ts, seen, SEARCH_OVERLAP_MS, place.oldest],
        )?;
        Ok(())
    }
}

/// The answer to a sent draft matters to the work. `ts` is None when nobody saw where it arrived.
pub(crate) fn follow_sent(
    connection: &Connection,
    question: &Question,
    ts: Option<&str>,
    link: &str,
    approved_at: i64,
    now: i64,
) -> Result<()> {
    // The comments of GitHub come with its own notifications.
    let Some(draft) = question.content.draft.as_ref().filter(|draft| draft.service == Service::Slack) else {
        return Ok(());
    };
    let is_removed: Option<bool> = connection
        .query_row("SELECT removed_at IS NOT NULL FROM works WHERE id = ?1", [question.work], |row| row.get(0))
        .optional()?;
    let thread_ts = draft.thread_ts.clone().or_else(|| ts.map(str::to_string));
    if is_removed != Some(false) || (thread_ts.is_none() && !draft.is_direct) {
        return Ok(());
    }
    let spot = Spot {
        channel: draft.channel.clone(),
        thread_ts,
        place: draft.place.clone(),
        link: if link.is_empty() { draft.link.clone() } else { link.to_string() },
        is_direct: draft.is_direct,
    };
    let since = ts.map_or(approved_at, sent_at);
    projects::watch(connection, question.work, &spot, since)?;
    let Some(thread_ts) = &spot.thread_ts else { return Ok(()) };
    if !draft.expects_reply {
        // While the others have the turn, an earlier question still waits for its answer.
        connection.execute(
            "UPDATE threads SET turn = ?4, updated_at = ?5 WHERE work = ?1 AND channel = ?2 AND thread_ts = ?3 AND turn = ?6",
            params![question.work, spot.channel, thread_ts, Turn::Done, now, Turn::Me],
        )?;
        return Ok(());
    }
    let about = draft.parent.as_ref().map_or(&draft.text, |parent| &parent.text);
    let title: String = about.trim().lines().next().unwrap_or_default().chars().take(TITLE_LENGTH).collect();
    let look_again = look_again::usual_day(connection, now)?;
    // What the agent wrote about the conversation stays. The day to look again does so until it has come, but not the day
    // until which the user had to answer.
    connection.execute(
        "INSERT INTO threads (work, channel, thread_ts, title, turn, next, place, link, updated_at, waiting_since, due)
         VALUES (?1, ?2, ?3, ?4, ?5, '', ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (work, channel, thread_ts) DO UPDATE SET turn = excluded.turn, updated_at = excluded.updated_at,
             due = iif(turn = ?5 AND due > date(?8 / 1000, 'unixepoch', 'localtime'), due, excluded.due), is_looked_at = 0,
             waiting_since = coalesce(waiting_since, excluded.waiting_since)",
        params![
            question.work,
            spot.channel,
            thread_ts,
            title,
            Turn::Them,
            spot.place,
            spot.link,
            now,
            since,
            look_again
        ],
    )?;
    Ok(())
}

/// Hands one message to the works that follow its place.
pub async fn receive<S: History>(
    api: &S,
    ledger: &Mutex<Ledger>,
    slack: &SlackSettings,
    message: &Message,
    now: i64,
) -> Result<()> {
    let is_own = message.user.as_deref() == Some(&slack.self_user_id);
    let mut followers = ledger.lock().expect("no panics while locked").followers(message, is_own)?;
    let thread_ts = message.thread_ts.as_ref().unwrap_or(&message.ts);
    // A work may have the message already, as something that is for the user.
    let is_awaited = !is_own && {
        let ledger = ledger.lock().expect("no panics while locked");
        projects::is_awaited(&ledger.connection, &message.channel, thread_ts, message.sent_at())?
    };
    if followers.is_empty() && !is_awaited {
        return Ok(());
    }
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    let user = match &message.user {
        Some(id) => lookup(api, id, deadline).await,
        None => None,
    };
    // People can post through an app, for example with their own token.
    let is_app =
        !is_own && user.as_ref().map_or(message.bot_id.is_some() || message.user.is_none(), |user| user.is_bot);
    if is_app {
        followers.retain(|follower| follower.is_close);
    }
    let author = user.map(|user| user.name).or_else(|| message.user.clone()).unwrap_or_else(|| "アプリ".to_string());
    let text = replace_mentions(api, &with_links(&message.text), "@", deadline).await;
    let link = message_link(slack, &message.channel, &message.ts, message.thread_ts.as_deref());
    let mut ledger = ledger.lock().expect("no panics while locked");
    if is_awaited && !is_app {
        projects::end_wait(&ledger.connection, &message.channel, thread_ts, message.sent_at())?;
    }
    for follower in &followers {
        let post = Post {
            is_own,
            link: link.clone(),
            place: follower.place.clone(),
            author: author.clone(),
            text: text.clone(),
        };
        ledger.deliver_post(message, follower, &post, now)?;
    }
    Ok(())
}

/// Delivers what arrived while nobody was listening. Running it twice changes nothing.
/// Every place is tried, and the first error is returned.
pub async fn catch_up<S: History>(api: &S, ledger: &Mutex<Ledger>, slack: &SlackSettings, now: i64) -> Result<()> {
    let places = ledger.lock().expect("no panics while locked").followed()?;
    let mut result = Ok(());
    for place in &places {
        let Err(error) = catch_up_place(api, ledger, slack, place, now).await else { continue };
        match error.downcast_ref() {
            Some(SlackError::Auth(_)) => return Err(error),
            Some(SlackError::Other(reason)) if GONE.iter().any(|code| reason.ends_with(code)) => {
                eprintln!("slack: a followed place is gone: {reason}");
            }
            _ => result = result.and(Err(error)),
        }
    }
    result
}

async fn catch_up_place<S: History>(
    api: &S,
    ledger: &Mutex<Ledger>,
    slack: &SlackSettings,
    place: &Followed,
    now: i64,
) -> Result<()> {
    let mut found = if place.thread_ts.is_empty() {
        // The history of a channel leaves out the answers in its threads. "after:" excludes the day it names.
        api.search(&format!("in:<#{}> after:{}", place.channel, date(place.oldest - DAY_MS))).await?
    } else {
        let oldest = format!("{}.{:03}000", place.oldest.div_euclid(1_000), place.oldest.rem_euclid(1_000));
        api.replies(&place.channel, &place.thread_ts, &oldest).await?
    };
    found.retain(|message| message.channel == place.channel && message.sent_at() > place.oldest);
    found.sort_by_key(Message::sent_at);
    for message in &found {
        receive(api, ledger, slack, message, now).await?;
    }
    if let Some(last) = found.last() {
        ledger.lock().expect("no panics while locked").set_seen(place, last.sent_at())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::Step;
    use crate::ledger::PullState;
    use crate::ledger::tests::ledger;
    use crate::outbox::{Draft, Sent};
    use crate::projects::{NewTask, TaskState};
    use crate::questions::{Answer, Author, NewQuestion, QuestionKind};
    use crate::slack::api::User;

    const NOW: i64 = 1_800_000_000_000;

    #[derive(Default)]
    struct Fake {
        found: Vec<Message>,
        replies: Vec<Message>,
        /// The answer to every request.
        refuses: Option<&'static str>,
        requests: Mutex<Vec<String>>,
    }

    impl Fake {
        fn answer(&self, request: String, messages: &[Message]) -> Result<Vec<Message>, SlackError> {
            self.requests.lock().unwrap().push(request);
            self.refuses.map_or(Ok(messages.to_vec()), |reason| Err(SlackError::Other(reason.into())))
        }
    }

    impl History for Fake {
        async fn history(&self, _: &str, _: &str) -> Result<Vec<Message>, SlackError> {
            unreachable!("it leaves out answers in threads")
        }
        async fn message(&self, _: &str, _: &str) -> Result<Option<Message>, SlackError> {
            Ok(None)
        }
        async fn search(&self, query: &str) -> Result<Vec<Message>, SlackError> {
            self.answer(query.to_string(), &self.found)
        }
        async fn replies(&self, channel: &str, thread_ts: &str, _: &str) -> Result<Vec<Message>, SlackError> {
            self.answer(format!("{channel} {thread_ts}"), &self.replies)
        }
        async fn user(&self, id: &str) -> Result<User, SlackError> {
            Ok(User { name: format!("name of {id}"), is_bot: id == "U_APP" })
        }
    }

    fn config() -> SlackSettings {
        crate::config::tests::slack()
    }

    fn message(channel: &str, ts: &str, thread_ts: Option<&str>, user: &str) -> Message {
        Message {
            channel: channel.into(),
            channel_type: "channel".into(),
            ts: ts.into(),
            thread_ts: thread_ts.map(str::to_string),
            user: Some(user.into()),
            bot_id: None,
            headline: "Hello".into(),
            text: "Hello <@U2>".into(),
            body: String::new(),
            struck: false,
        }
    }

    #[test]
    fn work_from_a_ticket_is_over_when_nothing_is_left_to_do() {
        let (_directory, mut ledger, work, session) = crate::build::tests::alone(Step::Qa);
        let is_over = |ledger: &Ledger| super::is_over(&ledger.board().unwrap()[0]);
        assert!(!is_over(&ledger));
        let research = NewTask { title: "Compare".into(), paths: Some(vec![]), ..NewTask::default() };
        let task = ledger.add_task(work, &research, 2).unwrap();
        ledger.start_task(session, task, 1, 3).unwrap();
        assert!(!is_over(&ledger));
        ledger.set_task(work, task, TaskState::Done, None, 4).unwrap();
        assert!(is_over(&ledger));
    }

    fn spot(channel: &str, thread_ts: Option<&str>, is_direct: bool) -> Spot {
        Spot {
            channel: channel.into(),
            thread_ts: thread_ts.map(str::to_string),
            place: "#support".into(),
            link: "link".into(),
            is_direct,
        }
    }

    struct Scene {
        _directory: tempfile::TempDir,
        ledger: Mutex<Ledger>,
        works: Vec<(i64, i64)>,
    }

    /// Projects that follow `spots`, one each, since the time 100 s.
    fn scene(spots: &[Spot]) -> Scene {
        let (directory, mut ledger) = ledger();
        let works = spots
            .iter()
            .map(|spot| {
                let work = ledger.add_project("Exports", "Goal", &[], Author::User, 1).unwrap();
                ledger.watch(work, spot, 100_000).unwrap();
                (work, ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap())
            })
            .collect();
        Scene { _directory: directory, ledger: Mutex::new(ledger), works }
    }

    impl Scene {
        async fn receive(&self, message: &Message) {
            receive(&Fake::default(), &self.ledger, &config(), message, NOW).await.unwrap();
        }

        /// What the agent of the project at `index` reads.
        fn inbox(&self, index: usize) -> Vec<(DeliveryKind, Post)> {
            let unread = self.ledger.lock().unwrap().read_inbox(self.works[index].1, NOW).unwrap();
            unread.into_iter().map(|one| (one.kind, serde_json::from_str(&one.detail).unwrap())).collect()
        }

        fn draft(&self, index: usize, spot: &Spot) -> i64 {
            self.draft_that(index, spot, true)
        }

        fn draft_that(&self, index: usize, spot: &Spot, expects_reply: bool) -> i64 {
            let draft = Draft {
                service: Service::Slack,
                channel: spot.channel.clone(),
                thread_ts: spot.thread_ts.clone(),
                place: spot.place.clone(),
                link: String::new(),
                parent: None,
                names: vec![],
                text: "72 hours".into(),
                is_direct: spot.is_direct,
                ticket: None,
                reason: None,
                expects_reply,
            };
            let question = NewQuestion {
                kind: QuestionKind::Send,
                pull: None,
                title: "Send?".into(),
                effect: String::new(),
                background: String::new(),
                advice: String::new(),
                prompts: vec![],
                panels: vec![],
                draft: Some(draft),
                build: None,
                moving: None,
                depth: None,
                follows: None,
                tool: None,
                blocks: None,
                action: None,
                same_as: None,
            };
            let mut ledger = self.ledger.lock().unwrap();
            let question = ledger.ask(self.works[index].0, &question, None, 2).unwrap().unwrap();
            ledger.answer(question, &Answer::Send { text: "72 hours".into(), seen: None }, 3).unwrap().unwrap();
            ledger.begin_send().unwrap().unwrap();
            question
        }

        fn arrive(&self, question: i64, ts: &str) {
            let sent = Sent { ts: ts.into(), link: "sent link".into() };
            self.ledger.lock().unwrap().finish_send(question, &Ok(sent), 200_000).unwrap();
        }

        /// Reads the notice that the draft was sent.
        fn skip_sent(&self, index: usize) {
            let unread = self.ledger.lock().unwrap().read_inbox(self.works[index].1, NOW).unwrap();
            assert_eq!(unread.iter().map(|one| one.kind).collect::<Vec<_>>(), [DeliveryKind::Sent]);
        }
    }

    #[tokio::test]
    async fn answer_reaches_every_project_that_follows_the_thread_once() {
        let thread = spot("C1", Some("100.0"), false);
        let scene = scene(&[thread.clone(), thread, spot("C1", Some("90.0"), false)]);
        for _ in 0..2 {
            scene.receive(&message("C1", "101.5", Some("100.0"), "U1")).await;
        }
        for index in [0, 1] {
            let [(kind, post)] = &scene.inbox(index)[..] else { panic!() };
            assert_eq!((*kind, post.is_own), (DeliveryKind::Reply, false));
            assert_eq!((post.author.as_str(), post.text.as_str()), ("name of U1", "Hello @name of U2"));
            assert!(post.link.ends_with("/archives/C1/p1015?thread_ts=100.0&cid=C1"), "{}", post.link);
        }
        assert_eq!(scene.inbox(2), []);
    }

    #[tokio::test]
    async fn channel_brings_posts_and_answers_of_people_but_not_of_apps() {
        let scene = scene(&[spot("C1", None, false)]);
        scene.receive(&message("C1", "101.0", None, "U1")).await;
        scene.receive(&message("C1", "102.0", Some("50.0"), "U1")).await;
        scene.receive(&message("C1", "103.0", None, "U_APP")).await;
        scene.receive(&message("C2", "104.0", None, "U1")).await;
        // Edits of old posts arrive as new messages with the old time.
        scene.receive(&message("C1", "99.0", None, "U1")).await;
        assert_eq!(scene.inbox(0).iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [DeliveryKind::Post; 2]);
    }

    #[tokio::test]
    async fn both_the_channel_and_the_thread_deliver_once_as_an_answer() {
        let scene = scene(&[spot("C1", None, false)]);
        let work = scene.works[0].0;
        scene.ledger.lock().unwrap().watch(work, &spot("C1", Some("100.0"), false), 100_000).unwrap();
        scene.receive(&message("C1", "101.0", Some("100.0"), "U_APP")).await;
        assert_eq!(scene.inbox(0).iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [DeliveryKind::Reply]);
    }

    #[tokio::test]
    async fn catch_up_brings_what_was_missed_and_repeats_nothing() {
        let scene = scene(&[spot("C1", None, false), spot("C2", Some("100.0"), false)]);
        let live = message("C1", "101.0", None, "U1");
        scene.receive(&live).await;
        let api = Fake {
            found: vec![message("C1", "102.0", Some("50.0"), "U1"), live],
            // Slack always lists the first message of the thread.
            replies: vec![message("C2", "100.0", None, "U1"), message("C2", "103.0", Some("100.0"), "U1")],
            ..Fake::default()
        };
        for _ in 0..2 {
            catch_up(&api, &scene.ledger, &config(), NOW).await.unwrap();
        }
        assert_eq!(scene.inbox(0).len(), 2);
        assert_eq!(scene.inbox(1).len(), 1);
        assert_eq!(api.requests.lock().unwrap()[..2], ["in:<#C1> after:1969-12-31", "C2 100.0"]);
    }

    #[tokio::test]
    async fn gone_place_does_not_count_as_an_outage() {
        let scene = scene(&[spot("C1", Some("100.0"), false)]);
        for (reason, is_outage) in
            [("conversations.replies: thread_not_found", false), ("conversations.replies: fatal_error", true)]
        {
            let api = Fake { refuses: Some(reason), ..Fake::default() };
            assert_eq!(catch_up(&api, &scene.ledger, &config(), NOW).await.is_err(), is_outage, "{reason}");
        }
    }

    #[tokio::test]
    async fn own_draft_wakes_other_projects_only() {
        let thread = spot("C1", Some("100.0"), false);
        let scene = scene(&[thread.clone(), thread.clone()]);
        let question = scene.draft(0, &thread);
        let own = message("C1", "101.0", Some("100.0"), &config().self_user_id);
        // Slack may tell about the message before it answers the request.
        scene.receive(&own).await;
        scene.arrive(question, "101.0");
        scene.receive(&own).await;
        scene.skip_sent(0);
        let [(_, post)] = &scene.inbox(1)[..] else { panic!() };
        assert!(post.is_own);
        scene.receive(&message("C1", "102.0", Some("100.0"), &config().self_user_id)).await;
        assert!(scene.inbox(0)[0].1.is_own);
    }

    #[tokio::test]
    async fn sent_draft_keeps_the_day_to_look_again_but_not_the_one_of_the_user() {
        let scene = scene(&[spot("C1", None, false)]);
        for (ts, turn) in [("90.0", Turn::Me), ("91.0", Turn::Them)] {
            let thread = spot("C9", Some(ts), false);
            let talk =
                projects::Talk { title: "The limit".into(), turn, next: String::new(), due: Some("2999-01-29".into()) };
            scene.ledger.lock().unwrap().set_thread(scene.works[0].0, &thread, &talk, 80_000, 2).unwrap();
            scene.arrive(scene.draft(0, &thread), "101.0");
        }
        let ledger = scene.ledger.lock().unwrap();
        let days: Vec<_> = ledger.board().unwrap().remove(0).about.threads.into_iter().map(|one| one.due).collect();
        assert!(days[0].as_deref().is_some_and(|day| day < "2999"), "{days:?}");
        assert_eq!(days[1].as_deref(), Some("2999-01-29"));
    }

    #[tokio::test]
    async fn sent_news_waits_for_nobody_but_an_answer_still_arrives() {
        let scene = scene(&[spot("C1", None, false)]);
        let places = [("90.0", Turn::Me), ("91.0", Turn::Them)].map(|(ts, turn)| (spot("C9", Some(ts), false), turn));
        for (thread, turn) in &places {
            let (title, due) = ("The limit".into(), Some("2999-01-29".into()));
            let talk = projects::Talk { title, turn: *turn, next: String::new(), due };
            scene.ledger.lock().unwrap().set_thread(scene.works[0].0, thread, &talk, 80_000, 2).unwrap();
            scene.arrive(scene.draft_that(0, thread, false), "101.0");
        }
        scene.arrive(scene.draft_that(0, &spot("C8", None, false), false), "101.0");
        let threads = scene.ledger.lock().unwrap().board().unwrap().remove(0).about.threads;
        let turns: Vec<_> = threads.iter().map(|one| (one.turn, one.waiting_since.is_some())).collect();
        assert_eq!(turns, [(Turn::Done, false), (Turn::Them, true)], "the news itself is no conversation");
        scene.ledger.lock().unwrap().read_inbox(scene.works[0].1, NOW).unwrap();
        scene.receive(&message("C8", "102.0", Some("101.0"), "U2")).await;
        assert!(matches!(&scene.inbox(0)[..], [(DeliveryKind::Reply, _)]));
    }

    #[tokio::test]
    async fn sent_draft_is_followed_and_keeps_the_words_of_the_agent() {
        let thread = spot("C9", Some("90.0"), false);
        let scene = scene(&[spot("C1", None, false)]);
        let work = scene.works[0].0;
        let talk = projects::Talk { title: "The limit".into(), turn: Turn::Me, next: "Ask".into(), due: None };
        scene.ledger.lock().unwrap().set_thread(work, &thread, &talk, 95_000, 2).unwrap();
        scene.arrive(scene.draft(0, &thread), "101.0");
        scene.arrive(scene.draft(0, &spot("C8", None, false)), "101.0");
        let about = scene.ledger.lock().unwrap().board().unwrap().remove(0).about;
        let threads: Vec<_> = about.threads.iter().map(|one| (one.title.as_str(), one.turn)).collect();
        assert_eq!(threads, [("The limit", Turn::Them), ("72 hours", Turn::Them)]);
        assert!(about.threads.iter().all(|one| one.due.is_some()), "somebody looks at them again");
        scene.ledger.lock().unwrap().read_inbox(scene.works[0].1, NOW).unwrap();
        scene.receive(&message("C8", "105.0", Some("101.0"), "U1")).await;
        assert_eq!(scene.inbox(0).len(), 1);
        let thread = scene.ledger.lock().unwrap().board().unwrap().remove(0).about.threads.remove(1);
        assert_eq!(thread.waiting_since, None, "it came before the user found the message in Slack");
    }

    #[tokio::test]
    async fn answer_of_somebody_else_ends_the_wait() {
        let thread = spot("C1", Some("100.0"), false);
        let scene = scene(&[thread.clone(), spot("D1", Some("100.0"), true)]);
        let wait = |index: usize, spot: &Spot, now| {
            let talk = projects::Talk {
                title: "The limit".into(),
                turn: Turn::Them,
                next: String::new(),
                due: Some("2026-12-25".into()),
            };
            scene.ledger.lock().unwrap().set_thread(scene.works[index].0, spot, &talk, 100_000, now).unwrap();
        };
        let since = |index: usize| {
            let thread = scene.ledger.lock().unwrap().board().unwrap().remove(index).about.threads.remove(0);
            (thread.turn, thread.waiting_since)
        };
        wait(0, &thread, 101_000);
        scene.receive(&message("C1", "102.0", Some("100.0"), &config().self_user_id)).await;
        scene.receive(&message("C1", "103.0", Some("100.0"), "U_APP")).await;
        scene.receive(&message("C1", "104.0", Some("99.0"), "U2")).await;
        scene.receive(&message("C1", "100.5", Some("100.0"), "U2")).await;
        assert_eq!(since(0), (Turn::Them, Some(101_000)));
        let sql = "INSERT INTO deliveries (source_id, work, kind, detail, created_at)
                   VALUES ('event:slack:C1:105.0:' || ?1, ?1, '\"event\"', '{}', 1)";
        scene.ledger.lock().unwrap().connection.execute(sql, [scene.works[0].0]).unwrap();
        scene.receive(&message("C1", "105.0", Some("100.0"), "U2")).await;
        assert_eq!(since(0), (Turn::Them, None), "it came as an event before");
        wait(0, &thread, 106_000);
        scene.receive(&message("C1", "105.0", Some("100.0"), "U2")).await;
        assert_eq!(since(0), (Turn::Them, Some(106_000)), "the same answer does not end the next wait");
        wait(1, &spot("D1", Some("100.0"), true), 101_000);
        scene.receive(&message("D1", "102.0", None, "U2")).await;
        assert_eq!(since(1), (Turn::Them, None));
    }

    #[tokio::test]
    async fn answer_to_a_direct_message_needs_no_thread() {
        let scene = scene(&[spot("C1", None, false)]);
        scene.arrive(scene.draft(0, &spot("D1", Some("90.0"), true)), "101.0");
        scene.skip_sent(0);
        scene.receive(&message("D1", "105.0", None, "U1")).await;
        assert_eq!(scene.inbox(0).iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [DeliveryKind::Reply]);
    }

    #[tokio::test]
    async fn posts_of_the_user_and_talk_after_the_end_of_a_work_open_no_agent() {
        let scene = scene(&[spot("C1", Some("100.0"), false)]);
        scene.receive(&message("C1", "101.0", Some("100.0"), &config().self_user_id)).await;
        assert_eq!(scene.inbox(0)[0].0, DeliveryKind::Post);

        let pull = crate::ledger::tests::pull(1);
        let session = {
            let mut ledger = scene.ledger.lock().unwrap();
            let work = ledger.register("Label", &[crate::delivery::NewPull::new(pull.clone(), None)], 1).unwrap();
            ledger.watch(work, &spot("D1", None, true), 100_000).unwrap();
            ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap()
        };
        let kinds = || {
            let unread = scene.ledger.lock().unwrap().read_inbox(session, NOW).unwrap();
            unread.into_iter().map(|one| one.kind).collect::<Vec<_>>()
        };
        scene.receive(&message("D1", "101.0", None, "U1")).await;
        assert_eq!(kinds(), [DeliveryKind::Reply]);
        let closed = crate::ledger::PullStatus { state: PullState::Closed, ..crate::ledger::tests::status("a", &[]) };
        scene.ledger.lock().unwrap().save_status(&pull, &closed, &[], 2).unwrap();
        scene.receive(&message("D1", "102.0", None, "U1")).await;
        assert_eq!(kinds(), [DeliveryKind::Post]);
    }

    #[tokio::test]
    async fn draft_that_the_user_found_in_slack_is_not_news() {
        let thread = spot("C1", Some("100.0"), false);
        let scene = scene(std::slice::from_ref(&thread));
        let question = scene.draft(0, &thread);
        {
            let mut ledger = scene.ledger.lock().unwrap();
            let error = crate::outbox::PostError::Unknown("timeout".into());
            ledger.finish_send(question, &Err(error), 4).unwrap();
            ledger.answer(question, &Answer::Arrived, 150_000).unwrap().unwrap();
        }
        scene.skip_sent(0);
        scene.receive(&message("C1", "101.0", Some("100.0"), &config().self_user_id)).await;
        assert_eq!(scene.inbox(0), []);
        scene.receive(&message("C1", "151.0", Some("100.0"), &config().self_user_id)).await;
        assert_eq!(scene.inbox(0).len(), 1);
    }

    #[test]
    fn place_that_is_added_during_catch_up_keeps_its_own_start() {
        let thread = spot("C1", Some("100.0"), false);
        let scene = scene(&[thread.clone(), spot("C2", None, false)]);
        let mut ledger = scene.ledger.lock().unwrap();
        let places = ledger.followed().unwrap();
        ledger.watch(scene.works[1].0, &thread, 50_000).unwrap();
        ledger.set_seen(&places[0], 5_000_000).unwrap();
        assert_eq!(ledger.followed().unwrap()[0].oldest, 50_000);
    }

    #[tokio::test]
    async fn message_that_came_as_an_event_does_not_come_again() {
        let scene = scene(&[spot("D1", None, true)]);
        let sql = "INSERT INTO deliveries (source_id, work, kind, detail, created_at, read_at)
                   VALUES ('event:slack:D1:101.0:1', 1, '\"event\"', '{}', 1, 1)";
        scene.ledger.lock().unwrap().connection.execute(sql, []).unwrap();
        scene.receive(&message("D1", "101.0", None, "U1")).await;
        assert_eq!(scene.inbox(0), []);
    }

    #[tokio::test]
    async fn ended_project_hears_nothing_and_not_later_either() {
        let scene = scene(&[spot("C1", Some("100.0"), false), spot("C2", Some("100.0"), false)]);
        let work = scene.works[0].0;
        scene.ledger.lock().unwrap().close_work(work, 200_000).unwrap().unwrap();
        let answer = message("C1", "210.0", Some("100.0"), "U2");
        scene.receive(&answer).await;
        let places: Vec<String> =
            scene.ledger.lock().unwrap().followed().unwrap().into_iter().map(|place| place.channel).collect();
        assert_eq!(places, ["C2"]);
        let session = {
            let mut ledger = scene.ledger.lock().unwrap();
            ledger.reopen_work(work, 300_000).unwrap().unwrap();
            ledger.sessions().unwrap().pop().unwrap().id
        };
        scene.receive(&answer).await;
        scene.receive(&message("C1", "310.0", Some("100.0"), "U2")).await;
        let unread = scene.ledger.lock().unwrap().read_inbox(session, NOW).unwrap();
        assert_eq!(unread.iter().filter(|one| one.kind == DeliveryKind::Reply).count(), 1);
    }

    /// Nobody else has an answer in a thread that is not in the inbox of the user.
    #[tokio::test]
    async fn unread_answer_waits_for_the_agent_that_goes_on() {
        let scene = scene(&[spot("C1", Some("100.0"), false)]);
        scene.receive(&message("C1", "150.0", Some("100.0"), "U2")).await;
        let mut ledger = scene.ledger.lock().unwrap();
        // Its inbox shares the database.
        crate::store::Store::open(std::path::Path::new(ledger.connection.path().unwrap())).unwrap();
        ledger.close_work(scene.works[0].0, 200_000).unwrap().unwrap();
        ledger.reopen_work(scene.works[0].0, 300_000).unwrap().unwrap();
        let session = ledger.sessions().unwrap()[0].id;
        let unread = ledger.read_inbox(session, NOW).unwrap();
        assert_eq!(unread.iter().filter(|one| one.kind == DeliveryKind::Reply).count(), 1);
    }
}
