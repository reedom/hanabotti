//! Texts for other people. Each goes out once, after the user approved it or when it needs no approval.
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tokio::time::MissedTickBehavior;

use crate::follow::follow_sent;
use crate::ledger::{DeliveryKind, Ledger};
use crate::pause;
use crate::projects;
use crate::questions::{self, Answer, NewQuestion, Question, deliver, from_word, word};
use crate::serve::now_ms;

/// Slack may split longer messages.
pub const TEXT_LIMIT: usize = 4_000;
const MARKDOWN_LIMIT: usize = 60_000;
const CHECK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Parent {
    pub author: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Service {
    /// Older drafts name no service.
    #[default]
    Slack,
    Github,
    Linear,
}

/// A ticket that does not exist yet. Older versions asked the user to approve some, with the description as the text of
/// the draft. One of those may still wait for its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct NewTicket {
    /// The start of its keys, as in "DEMO".
    pub team: String,
    pub parent: Option<String>,
    pub title: String,
}

/// Never changes, so that the user approves what they saw. The place comes from the service, not from the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Draft {
    #[serde(default)]
    pub service: Service,
    /// On GitHub "OWNER/NAME#NUMBER".
    pub channel: String,
    /// On GitHub the comment that starts the thread.
    pub thread_ts: Option<String>,
    /// The name of the channel or person. Empty when Slack did not tell.
    pub place: String,
    /// Opens the message to answer, or the channel.
    pub link: String,
    /// The message that starts the thread.
    pub parent: Option<Parent>,
    /// The people that the text mentions, by their Slack ID.
    pub names: Vec<(String, String)>,
    pub text: String,
    /// A direct message, also to a group.
    #[serde(default)]
    pub is_direct: bool,
    #[serde(default)]
    pub ticket: Option<NewTicket>,
    /// Why the user has to approve it. None when it went out without that, or came before this was kept.
    #[serde(default)]
    pub reason: Option<String>,
    /// Whether the work waits for an answer. Drafts from before this was kept do.
    #[serde(default = "expects_reply")]
    pub expects_reply: bool,
}

fn expects_reply() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SendState {
    Approved,
    Sending,
    Sent,
    /// It certainly did not go out.
    NotSent,
    /// It may have gone out.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Sending {
    pub state: SendState,
    /// As approved, which may differ from the draft.
    pub text: String,
    pub error: String,
    pub link: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub approved_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    pub question: i64,
    pub service: Service,
    pub channel: String,
    pub thread_ts: Option<String>,
    pub text: String,
    pub ticket: Option<NewTicket>,
    /// It needed no approval when it came, which may have changed.
    pub is_unapproved: bool,
}

/// Where the text arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub ts: String,
    pub link: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostError {
    NotSent(String),
    Unknown(String),
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE outbox (
    question INTEGER PRIMARY KEY REFERENCES questions (id),
    text TEXT NOT NULL,
    state TEXT NOT NULL,
    error TEXT NOT NULL DEFAULT '',
    link TEXT NOT NULL DEFAULT '',
    approved_at INTEGER NOT NULL,
    ended_at INTEGER
);
";

/// The reason why the text cannot go out.
pub fn problem(service: Service, text: &str) -> Option<&'static str> {
    if text.trim().is_empty() {
        return Some("送る文がありません");
    }
    if service != Service::Slack {
        return (text.chars().count() > MARKDOWN_LIMIT).then_some("長すぎます。60,000 文字までにしてください");
    }
    // Only a link and a date need one. Elsewhere it hides who is told.
    let has_label = |start: &str| {
        notation(start)
            .is_some_and(|(tag, _)| tag.starts_with(['@', '#', '!']) && !tag.starts_with("!date^") && tag.contains('|'))
    };
    if text.match_indices('<').any(|(at, _)| has_label(&text[at..])) {
        return Some("<@...|名前> のように、メンションに別の名前を付けることはできません");
    }
    (escape(text).chars().count() > TEXT_LIMIT).then_some("長すぎます。4,000 文字までにしてください")
}

pub(crate) fn sending(connection: &Connection, question: i64) -> Result<Option<Sending>> {
    let sql = "SELECT state, text, error, link, approved_at FROM outbox WHERE question = ?1";
    let row = connection
        .query_row(sql, [question], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)));
    let Some((state, text, error, link, approved_at)) = row.optional()? else { return Ok(None) };
    Ok(Some(Sending { state: from_word(state)?, text, error, link, approved_at }))
}

pub(crate) fn approve(connection: &Connection, question: i64, text: &str, now: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO outbox (question, text, state, approved_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (question) DO UPDATE SET text = excluded.text, state = excluded.state, error = '',
             approved_at = excluded.approved_at, ended_at = NULL, is_unapproved = 0",
        params![question, text, word(&SendState::Approved)?, now],
    )?;
    Ok(())
}

pub(crate) fn arrive(connection: &Connection, question: &Question, now: i64) -> Result<()> {
    let approved_at = question.sending.as_ref().map_or(now, |sending| sending.approved_at);
    end(connection, question.id, SendState::Sent, "", "", now)?;
    follow_sent(connection, question, None, "", approved_at, now)?;
    tell(connection, question, now)
}

fn end(connection: &Connection, question: i64, state: SendState, error: &str, link: &str, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE outbox SET state = ?2, error = ?3, link = ?4, ended_at = ?5 WHERE question = ?1",
        params![question, word(&state)?, error, link, now],
    )?;
    Ok(())
}

fn tell(connection: &Connection, question: &Question, now: i64) -> Result<()> {
    // Only this may come twice: an answer that got lost must fail.
    let source = format!("sent:{}", question.id);
    let is_told: bool =
        connection
            .query_row("SELECT count(*) > 0 FROM deliveries WHERE source_id = ?1", [&source], |row| row.get(0))?;
    if is_told { Ok(()) } else { deliver(connection, &source, question, DeliveryKind::Sent, "", now) }
}

/// The user decides whether to try again, even after the work was removed.
fn fail(connection: &Connection, question: i64, error: &PostError, now: i64) -> Result<()> {
    let (state, reason) = match error {
        PostError::NotSent(reason) => (SendState::NotSent, reason),
        PostError::Unknown(reason) => (SendState::Unknown, reason),
    };
    end(connection, question, state, reason, "", now)?;
    connection.execute(
        "UPDATE questions SET state = 'open', answer = NULL, answered_by = NULL, ended_at = NULL, notified_at = NULL
         WHERE id = ?1",
        [question],
    )?;
    Ok(())
}

impl Ledger {
    /// Takes the next approved text. From here on it counts as possibly sent.
    pub fn begin_send(&mut self) -> Result<Option<Approved>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next: Option<(i64, String, String, bool)> = transaction
            .query_row(
                "SELECT question, text, content, is_unapproved FROM outbox JOIN questions ON questions.id = question
                 WHERE outbox.state = ?1 AND NOT (is_unapproved AND ?2) ORDER BY approved_at, question LIMIT 1",
                // What the user has approved goes out also while everything is stopped.
                params![word(&SendState::Approved)?, pause::is_stopped(&transaction)],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((question, text, content, is_unapproved)) = next else { return Ok(None) };
        let Draft { service, channel, thread_ts, ticket, .. } =
            serde_json::from_str::<NewQuestion>(&content)?.draft.context("the approved question has no draft")?;
        transaction.execute(
            "UPDATE outbox SET state = ?2 WHERE question = ?1",
            params![question, word(&SendState::Sending)?],
        )?;
        transaction.commit()?;
        Ok(Some(Approved { question, service, channel, thread_ts, text, ticket, is_unapproved }))
    }

    pub fn finish_send(&mut self, question: i64, result: &Result<Sent, PostError>, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match result {
            Ok(Sent { ts, link }) => {
                end(&transaction, question, SendState::Sent, "", link, now)?;
                transaction.execute("UPDATE outbox SET ts = ?2 WHERE question = ?1", params![question, ts])?;
                // Another service on the same database may have given up on it.
                transaction.execute(
                    "UPDATE questions SET state = 'answered', answer = ?2, ended_at = ?3,
                         answered_by = (SELECT iif(is_unapproved, 'rule', 'user') FROM outbox WHERE question = ?1)
                     WHERE id = ?1 AND state = 'open'",
                    params![question, serde_json::to_string(&Answer::Arrived)?, now],
                )?;
                let question = questions::get(&transaction, question)?;
                follow_sent(&transaction, &question, Some(ts), link, now, now)?;
                let (owner, is_removed): (i64, bool) = transaction.query_row(
                    "SELECT id, removed_at IS NOT NULL FROM works
                     WHERE id = (SELECT ifnull(project, id) FROM works WHERE id = ?1)",
                    [question.work],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                // A removed work would keep the comments on the ticket from everybody.
                if !is_removed && question.content.draft.as_ref().is_some_and(|draft| draft.ticket.is_some()) {
                    // The key of the new ticket.
                    projects::link_ticket(&transaction, owner, ts)?;
                }
                tell(&transaction, &question, now)?;
            }
            Err(error) => fail(&transaction, question, error, now)?,
        }
        transaction.commit()?;
        Ok(())
    }

    /// For texts that were going out when the service stopped.
    pub fn give_up_sends(&mut self, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let left: Vec<i64> = transaction
            .prepare("SELECT question FROM outbox WHERE state = ?1")?
            .query_map([word(&SendState::Sending)?], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for question in left {
            fail(&transaction, question, &PostError::Unknown("送信中に hanabotti が止まった".to_string()), now)?;
        }
        transaction.commit()?;
        Ok(())
    }
}

/// Keeps the notation of Slack, such as `<@U1>` and `<https://...|label>`, and escapes every other sign.
pub fn escape(text: &str) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(['<', '>', '&']) {
        output.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(entity) = ["&lt;", "&gt;", "&amp;"].iter().find(|entity| rest.starts_with(**entity)) {
            output.push_str(entity);
            rest = &rest[entity.len()..];
        } else if let Some((tag, after)) = notation(rest) {
            output.push_str(&format!("<{}>", tag.replace("&amp;", "&").replace('&', "&amp;")));
            rest = after;
        } else {
            output.push_str(match rest.as_bytes()[0] {
                b'<' => "&lt;",
                b'>' => "&gt;",
                _ => "&amp;",
            });
            rest = &rest[1..];
        }
    }
    output + rest
}

/// The inside of a `<...>` that Slack understands, and what follows it.
fn notation(text: &str) -> Option<(&str, &str)> {
    let (tag, after) = text.strip_prefix('<')?.split_once('>')?;
    let is_known = ["@", "#", "!", "https://", "http://", "mailto:"].iter().any(|start| tag.starts_with(start));
    (is_known && !tag.contains(['<', '\n'])).then_some((tag, after))
}

/// Where approved texts go.
pub trait Posting {
    fn post(&self, approved: &Approved) -> impl Future<Output = Result<Sent, PostError>> + Send;

    /// Why the text needs the approval of the user, as far as the place tells.
    fn obstacle(&self, _: &Approved) -> impl Future<Output = Option<String>> + Send {
        async { Some("この送り先には、承認が要る".to_string()) }
    }
}

/// Looks again right before the text goes out, because the ticket may belong to somebody else by now.
async fn post<P: Posting>(target: &P, ledger: &Mutex<Ledger>, approved: &Approved) -> Result<Sent, PostError> {
    if approved.is_unapproved {
        let known = ledger.lock().expect("no panics while locked").obstacle_now(approved.question, &approved.text);
        let obstacle = match known {
            Ok(None) => target.obstacle(approved).await,
            Ok(Some(obstacle)) => Some(obstacle.to_string()),
            Err(error) => Some(format!("{error:#}")),
        };
        if let Some(obstacle) = obstacle {
            return Err(PostError::NotSent(format!("承認なしで送る条件を外れた。{obstacle}")));
        }
    }
    target.post(approved).await
}

/// Sends what is on its way, one after the other. Nothing is ever sent again without the user.
pub async fn send_all<P: Posting>(target: &P, ledger: &Mutex<Ledger>) -> Result<()> {
    let lock = || ledger.lock().expect("no panics while locked");
    loop {
        let Some(approved) = lock().begin_send()? else { return Ok(()) };
        let result = post(target, ledger, &approved).await;
        if let Err(PostError::NotSent(reason) | PostError::Unknown(reason)) = &result {
            eprintln!("outbox: draft {}: {reason}", approved.question);
        }
        // Without a record the text would look unsent, or stay on its way for ever.
        loop {
            let recorded = lock().finish_send(approved.question, &result, now_ms());
            let Err(error) = recorded else { break };
            eprintln!("outbox: draft {}: could not record the result, trying again: {error:#}", approved.question);
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    }
}

/// Never returns.
pub async fn keep_sending<P: Posting>(target: &P, ledger: &Mutex<Ledger>) -> Result<()> {
    ledger.lock().expect("no panics while locked").give_up_sends(now_ms())?;
    let mut ticks = tokio::time::interval(CHECK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = send_all(target, ledger).await {
            eprintln!("outbox: {error:#}");
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::delivery::{NewPull, Step};
    use crate::ledger::tests::{ledger, pull, status};
    use crate::ledger::{CheckState, PullStatus};
    use crate::questions::{QuestionKind, QuestionState, Refused};

    pub(crate) fn draft() -> NewQuestion {
        NewQuestion {
            kind: QuestionKind::Send,
            pull: None,
            title: "Send this?".into(),
            effect: String::new(),
            background: String::new(),
            advice: String::new(),
            prompts: vec![],
            panels: vec![],
            draft: Some(Draft {
                service: Service::Slack,
                channel: "C1".into(),
                thread_ts: Some("100.1".into()),
                place: "#support".into(),
                link: String::new(),
                parent: None,
                names: vec![],
                text: "72 hours".into(),
                is_direct: false,
                ticket: None,
                reason: None,
                expects_reply: true,
            }),
            build: None,
            moving: None,
            depth: None,
            follows: None,
            tool: None,
            blocks: None,
            action: None,
            same_as: None,
        }
    }

    fn drafted() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.register("Label", &[NewPull::new(pull(1), None)], 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        let question = ledger.ask(work, &draft(), None, 2).unwrap().unwrap();
        (directory, ledger, session, question)
    }

    fn sent() -> Sent {
        Sent { ts: "200.1".into(), link: "link".into() }
    }

    fn send(text: &str) -> Answer {
        Answer::Send { text: text.into(), seen: None }
    }

    fn send_again(text: &str, seen: i64) -> Answer {
        Answer::Send { text: text.into(), seen: Some(seen) }
    }

    fn state(ledger: &Ledger, question: i64) -> (QuestionState, Option<SendState>) {
        let question = ledger.question(question).unwrap().unwrap();
        (question.state, question.sending.map(|sending| sending.state))
    }

    fn inbox(ledger: &mut Ledger, session: i64) -> Vec<DeliveryKind> {
        ledger.read_inbox(session, 9).unwrap().iter().map(|one| one.kind).collect()
    }

    #[test]
    fn draft_from_before_waits_for_an_answer() {
        let (_directory, ledger, _, question) = drafted();
        let sql = "UPDATE questions SET content = json_remove(content, '$.draft.expects_reply') WHERE id = ?1";
        ledger.connection.execute(sql, [question]).unwrap();
        assert!(ledger.question(question).unwrap().unwrap().content.draft.unwrap().expects_reply);
    }

    #[test]
    fn approved_text_goes_out_once_and_as_the_user_wrote_it() {
        let (_directory, mut ledger, session, question) = drafted();
        assert_eq!(ledger.begin_send().unwrap(), None);
        ledger.answer(question, &send("72 hours."), 3).unwrap().unwrap();
        assert_eq!(ledger.answer(question, &send("again"), 3).unwrap(), Err(Refused::NotOpen));
        assert_eq!(inbox(&mut ledger, session), []);
        let approved = ledger.begin_send().unwrap().unwrap();
        assert_eq!((approved.channel.as_str(), approved.thread_ts.as_deref()), ("C1", Some("100.1")));
        assert_eq!(approved.text, "72 hours.");
        assert_eq!(ledger.begin_send().unwrap(), None);
        ledger.finish_send(question, &Ok(sent()), 4).unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Answered, Some(SendState::Sent)));
        assert_eq!(inbox(&mut ledger, session), [DeliveryKind::Sent]);
        assert_eq!(ledger.begin_send().unwrap(), None);
    }

    #[test]
    fn old_draft_for_github_still_goes_out() {
        let (_directory, mut ledger, session, _) = drafted();
        let mut old = draft();
        let place = old.draft.as_mut().unwrap();
        (place.service, place.channel) = (Service::Github, "acme/app#7".into());
        let question = ledger.ask(1, &old, None, 2).unwrap().unwrap();
        ledger.answer(question, &send("Fixed"), 3).unwrap().unwrap();
        let approved = ledger.begin_send().unwrap().unwrap();
        assert_eq!((approved.service, approved.channel.as_str()), (Service::Github, "acme/app#7"));
        ledger.finish_send(question, &Ok(sent()), 4).unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Answered, Some(SendState::Sent)));
        assert_eq!(inbox(&mut ledger, session), [DeliveryKind::Sent]);
    }

    #[test]
    fn failure_asks_the_user_again_and_sends_nothing() {
        for (error, expected) in [
            (PostError::NotSent("is_archived".into()), SendState::NotSent),
            (PostError::Unknown("timed out".into()), SendState::Unknown),
        ] {
            let (_directory, mut ledger, session, question) = drafted();
            ledger.mark_question_notified(question, 3).unwrap();
            ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap();
            ledger.begin_send().unwrap().unwrap();
            ledger.finish_send(question, &Err(error), 4).unwrap();
            assert_eq!(state(&ledger, question), (QuestionState::Open, Some(expected)));
            assert_eq!(ledger.begin_send().unwrap(), None);
            assert_eq!(ledger.quiet_questions().unwrap().len(), 1);
            assert_eq!(inbox(&mut ledger, session), []);
            // A page that has not shown the failure yet must not send again.
            assert!(matches!(ledger.answer(question, &send("72 hours"), 5).unwrap(), Err(Refused::Invalid(_))));
            ledger.answer(question, &send_again("72 hours", 3), 5).unwrap().unwrap();
            assert!(ledger.begin_send().unwrap().is_some());
        }
    }

    #[test]
    fn restart_never_repeats_a_text_that_may_have_gone_out() {
        let (_directory, mut ledger, session, question) = drafted();
        ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap();
        ledger.give_up_sends(4).unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Answered, Some(SendState::Approved)));
        ledger.begin_send().unwrap().unwrap();
        ledger.give_up_sends(5).unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Open, Some(SendState::Unknown)));
        assert_eq!(ledger.begin_send().unwrap(), None);
        assert!(ledger.withdraw(session, question, 6).is_err());
        ledger.answer(question, &Answer::Arrived, 7).unwrap().unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Answered, Some(SendState::Sent)));
        assert_eq!(inbox(&mut ledger, session), [DeliveryKind::Sent]);
    }

    #[test]
    fn only_fitting_answers_count() {
        let (_directory, mut ledger, session, question) = drafted();
        for answer in
            [send(" "), send(&"a".repeat(TEXT_LIMIT + 1)), Answer::Allow, Answer::Arrived, Answer::Prompts(vec![])]
        {
            assert!(matches!(ledger.answer(question, &answer, 3).unwrap(), Err(Refused::Invalid(_))), "{answer:?}");
        }
        assert!(ledger.record_spoken(session, question, &send("72 hours"), 3).is_err());
        ledger.answer(question, &Answer::Deny { reason: "No need".into() }, 3).unwrap().unwrap();
        assert_eq!(ledger.begin_send().unwrap(), None);
        assert_eq!(inbox(&mut ledger, session), [DeliveryKind::Answered]);
    }

    #[test]
    fn approved_draft_can_no_longer_be_withdrawn() {
        let (_directory, mut ledger, session, question) = drafted();
        ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap();
        assert!(ledger.withdraw(session, question, 4).is_err());
        ledger.begin_send().unwrap().unwrap();
        assert!(ledger.withdraw(session, question, 4).is_err());
    }

    #[test]
    fn failure_of_a_removed_work_reaches_the_user() {
        let (_directory, mut ledger, _, question) = drafted();
        ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap();
        ledger.begin_send().unwrap().unwrap();
        ledger.remove_work(1, 4).unwrap();
        ledger.finish_send(question, &Err(PostError::NotSent("not_in_channel".into())), 5).unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Open, Some(SendState::NotSent)));
        assert_eq!(ledger.quiet_questions().unwrap().len(), 1);
    }

    #[test]
    fn late_success_ends_the_question() {
        let (_directory, mut ledger, session, question) = drafted();
        ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap();
        ledger.begin_send().unwrap().unwrap();
        ledger.give_up_sends(4).unwrap();
        ledger.finish_send(question, &Ok(sent()), 5).unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Answered, Some(SendState::Sent)));
        ledger.finish_send(question, &Ok(sent()), 6).unwrap();
        assert_eq!(inbox(&mut ledger, session), [DeliveryKind::Sent]);
    }

    /// Hides the table while it posts, like a full disk.
    struct Breaking {
        path: std::path::PathBuf,
        posts: std::sync::atomic::AtomicUsize,
    }

    impl Posting for Breaking {
        async fn post(&self, _: &Approved) -> Result<Sent, PostError> {
            self.posts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let other = Connection::open(&self.path).unwrap();
            other.execute_batch("ALTER TABLE outbox RENAME TO hidden").unwrap();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                other.execute_batch("ALTER TABLE hidden RENAME TO outbox").unwrap();
            });
            Ok(sent())
        }
    }

    #[tokio::test]
    async fn result_is_recorded_once_the_database_works_again() {
        let (directory, mut ledger, _, question) = drafted();
        ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap();
        let target = Breaking { path: directory.path().join("data/test.db"), posts: 0.into() };
        let ledger = Mutex::new(ledger);
        send_all(&target, &ledger).await.unwrap();
        assert_eq!(state(&ledger.lock().unwrap(), question), (QuestionState::Answered, Some(SendState::Sent)));
        assert_eq!(target.posts.into_inner(), 1);
    }

    #[test]
    fn labels_cannot_disguise_who_is_told() {
        for text in ["<!subteam^S1|@small> hi", "<@U1|Boss>", "<#C1|general>", "<!here|x>"] {
            assert!(problem(Service::Slack, text).is_some(), "{text}");
        }
        for text in ["<!subteam^S1> hi", "<@U1> a | b", "<https://a.test|link>", "<!date^1^{date}|soon>"] {
            assert_eq!(problem(Service::Slack, text), None, "{text}");
        }
    }

    #[test]
    fn ticket_of_a_removed_work_does_not_belong_to_it() {
        for is_removed in [false, true] {
            let (_directory, mut ledger) = ledger();
            let work = ledger.register("Label", &[NewPull::new(pull(1), None)], 1).unwrap();
            let mut new = draft();
            new.draft.as_mut().unwrap().ticket =
                Some(NewTicket { team: "DEMO".into(), parent: None, title: "Title".into() });
            let question = ledger.ask(work, &new, None, 2).unwrap().unwrap();
            ledger.answer(question, &send("Why"), 3).unwrap().unwrap();
            ledger.begin_send().unwrap().unwrap();
            if is_removed {
                ledger.remove_work(work, 4).unwrap();
            }
            ledger.finish_send(question, &Ok(Sent { ts: "DEMO-9".into(), link: "link".into() }), 5).unwrap();
            assert_eq!(ledger.may_change_ticket(work, "DEMO-9").unwrap(), !is_removed);
        }
    }

    #[test]
    fn sent_draft_brings_a_closed_agent_back() {
        let (_directory, mut ledger, session, question) = drafted();
        ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap();
        ledger.begin_send().unwrap().unwrap();
        ledger.finish_send(question, &Ok(sent()), 4).unwrap();
        assert!(ledger.unread(session).unwrap().unwrap().needs_agent);
    }

    #[test]
    fn unread_question_of_the_user_holds_the_word_to_merge() {
        let (_directory, mut ledger, session, question) = drafted();
        ledger.save_status(&pull(1), &status("a", &[]), &[], 2).unwrap();
        ledger.comment(question, "Stop, fix it", None, 3).unwrap().unwrap();
        assert!(ledger.set_ready(session, &pull(1), "a").is_err());
        ledger.read_inbox(session, 4).unwrap();
        ledger.set_ready(session, &pull(1), "a").unwrap();
    }

    #[test]
    fn draft_can_be_withdrawn() {
        let (_directory, mut ledger, session, question) = drafted();
        ledger.withdraw(session, question, 3).unwrap();
        assert_eq!(ledger.answer(question, &send("72 hours"), 4).unwrap(), Err(Refused::NotOpen));
    }

    /// A draft says nothing about the code, but the words of the user may.
    #[test]
    fn only_words_of_the_user_hold_a_merge() {
        let green = PullStatus {
            is_own: true,
            is_default_base: true,
            merge_state: "CLEAN".into(),
            merge_method: Some("squash".into()),
            paths: Some(vec![]),
            updated_at: String::new(),
            ..status("a", &[("unit", CheckState::Passed)])
        };
        let may_merge = |ledger: &mut Ledger| ledger.move_on(&pull(1), Some(&green), &green, &[], 8).unwrap();
        type Act = fn(&mut Ledger, i64);
        let acts: [(Act, bool); 6] = [
            (|_, _| {}, true),
            (|ledger, question| ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap(), true),
            (
                |ledger, question| ledger.answer(question, &Answer::Deny { reason: " ".into() }, 3).unwrap().unwrap(),
                true,
            ),
            (
                |ledger, question| {
                    ledger.answer(question, &Answer::Deny { reason: "Fix it".into() }, 3).unwrap().unwrap()
                },
                false,
            ),
            (|ledger, question| ledger.comment(question, "Is it so?", None, 3).unwrap().unwrap(), false),
            // The draft is gone, so the user only wants to know more.
            (
                |ledger, question| {
                    ledger.answer(question, &send("72 hours"), 3).unwrap().unwrap();
                    ledger.comment(question, "What is this?", None, 4).unwrap().unwrap();
                },
                true,
            ),
        ];
        for (at, (act, expected)) in acts.into_iter().enumerate() {
            let (_directory, mut ledger, session, question) = drafted();
            ledger.save_status(&pull(1), &green, &[], 2).unwrap();
            ledger.set_reach(&[pull(1)], Step::Qa, 2).unwrap().unwrap();
            ledger.set_ready(session, &pull(1), "a").unwrap();
            act(&mut ledger, question);
            assert_eq!(may_merge(&mut ledger), expected, "{at}");
        }
    }

    #[test]
    fn signs_are_escaped_and_the_notation_stays() {
        for (text, expected) in [
            ("a < b && c > d", "a &lt; b &amp;&amp; c &gt; d"),
            ("<@U1> <@U1|hana> <#C1|general> <!here>", "<@U1> <@U1|hana> <#C1|general> <!here>"),
            ("<https://a.test/?x=1&y=2|link>", "<https://a.test/?x=1&amp;y=2|link>"),
            ("1 &lt; 2", "1 &lt; 2"),
            ("Vec<String> <", "Vec&lt;String&gt; &lt;"),
        ] {
            assert_eq!(escape(text), expected);
        }
    }
}
