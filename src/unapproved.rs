//! Comments that go out without the approval of the user: new ones, on a ticket of the work that is assigned to the user,
//! and that call nobody. Whatever is not certain needs the approval.
use anyhow::{Context, Result};
use rusqlite::{Connection, Params, TransactionBehavior, params};
use serde::Serialize;

use crate::ledger::Ledger;
use crate::linear::{self, Linear};
use crate::outbox::{self, Draft, Service};
use crate::questions::{self, Answer, AnsweredBy, NewQuestion, QuestionState, word};

pub(crate) const CHANGES: &str = "ALTER TABLE outbox ADD COLUMN is_unapproved INTEGER NOT NULL DEFAULT 0;";

pub const CALLS_PERSON: &str = "人へのメンションになりうる文";

/// A comment that went out without the approval of the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Posted {
    #[cfg_attr(test, ts(type = "number"))]
    pub question: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    /// The ticket.
    pub place: String,
    pub text: String,
    /// Opens the comment.
    pub link: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
}

/// The mail addresses in the text. Everything else with an `@` may be the name of a person.
fn addresses(text: &str) -> Vec<&str> {
    let is_local = |letter: char| letter.is_ascii_alphanumeric() || "._%+-".contains(letter);
    let is_domain = |letter: char| letter.is_ascii_alphanumeric() || ".-".contains(letter);
    let address = |at: usize| {
        let (before, after) = (&text[..at], &text[at + 1..]);
        let local = &before[before.trim_end_matches(is_local).len()..];
        // `o'hana@` and `a\.hana@` begin earlier, so nobody could tell whose they are.
        let is_whole = !before[..before.len() - local.len()].ends_with(['\'', '\\']);
        let domain = &after[..after.find(|letter| !is_domain(letter)).unwrap_or(after.len())];
        // The end of a sentence.
        let domain = domain.trim_end_matches(['.', '-']);
        // Markdown drops the signs around `_@hana.sato_`, and leaves a name.
        let is_address = local.starts_with(|letter: char| letter.is_ascii_alphanumeric())
            || local.ends_with(|letter: char| letter.is_ascii_alphanumeric());
        let is_host = domain.contains('.') && domain.split('.').all(|label| !label.is_empty());
        let end = at + 1 + domain.len();
        (is_address && is_whole && is_host && !text[end..].starts_with('@')).then(|| &text[at - local.len()..end])
    };
    text.match_indices('@').filter_map(|(at, _)| address(at)).collect()
}

/// The parts of the text that may call a person, for the agent to write in another way.
pub fn calling_parts(text: &str) -> Vec<String> {
    if !may_call_person(text) {
        return vec![];
    }
    let calling = |parts: Vec<&str>| -> Vec<String> {
        let mut found: Vec<String> = vec![];
        for part in parts.into_iter().filter(|part| may_call_person(part)) {
            let part = part.trim().to_string();
            if !found.contains(&part) {
                found.push(part);
            }
        }
        found
    };
    // A sign can reach over several words, or over several lines.
    [text.split_whitespace().collect(), text.lines().collect(), vec![text]]
        .into_iter()
        .map(calling)
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

/// Linear may turn more than its own notation into a mention, so every sign of one counts.
fn may_call_person(text: &str) -> bool {
    // Markdown resolves these before Linear looks for a link or a name.
    let is_entity = |rest: &str| {
        rest.split_once(';').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|letter| letter.is_ascii_alphanumeric() || letter == '#')
        })
    };
    let is_plain_host = |rest: &str| {
        let host = rest.split(|letter: char| letter.is_ascii_whitespace() || "/?#)>]\"`".contains(letter)).next();
        let host = host.unwrap_or_default();
        !host.is_empty() && host.chars().all(|letter| letter.is_ascii_alphanumeric() || ".-:".contains(letter))
    };
    let lower = text.to_lowercase();
    // `//host` and `/acme/profiles/hana` lead to Linear as well when they stand in a link.
    let parts: Vec<&str> = lower.split("//").collect();
    let has_unclear_address = parts
        .windows(2)
        .any(|pair| !["http:", "https:"].iter().any(|scheme| pair[0].ends_with(scheme)) || !is_plain_host(pair[1]));
    let is_unclear_target = |rest: &str| {
        let target = rest.trim_start().trim_start_matches('<');
        !["http://", "https://"].iter().any(|scheme| target.starts_with(scheme))
    };
    let has_unclear_link = ["](", "]:"].iter().any(|start| lower.split(start).skip(1).any(is_unclear_target));
    // The attributes of an HTML tag may name a link or a person.
    let has_attribute = lower.split('<').skip(1).any(|rest| {
        rest.starts_with(|letter: char| letter.is_ascii_alphabetic())
            && rest.split('>').next().is_some_and(|tag| tag.contains('='))
    });
    text.contains('＠')
        || text.matches('@').count() > addresses(text).len()
        || has_attribute
        || text.split('&').skip(1).any(is_entity)
        || has_unclear_address
        || has_unclear_link
        || ["<linear-", "<user", "<mention"].iter().any(|tag| lower.contains(tag))
        || linear::may_mention_person(text)
        || linear::may_mention_person(&text.replace('\\', ""))
}

/// Why the user has to approve the draft whatever it says, as far as the draft itself tells.
fn obstacle_in(draft: &Draft) -> Option<&'static str> {
    match draft.service {
        Service::Slack => return Some("Slack への投稿"),
        Service::Github => return Some("GitHub への投稿"),
        Service::Linear => {}
    }
    if draft.ticket.is_some() {
        return Some("チケットの作成");
    }
    draft.thread_ts.is_some().then_some("コメントへの返信")
}

/// Why the user has to approve this comment on this ticket, as far as Linear tells.
pub async fn obstacle_in_linear(linear: &Linear, ticket: &str, text: &str) -> Option<String> {
    match linear.is_assigned_to_me(ticket).await {
        Ok(true) => {}
        Ok(false) => return Some("オーナーが担当のチケットではない".to_string()),
        Err(error) => return Some(format!("チケットの担当を確かめられなかった（{error:#}）")),
    }
    let mut addresses = addresses(text);
    if addresses.is_empty() {
        return None;
    }
    // `_a@example.com_` is either the address of `_a`, or that of `a` in italics.
    let bare: Vec<&str> =
        addresses.iter().map(|address| address.trim_start_matches(['_', '.', '-', '%', '+'])).collect();
    addresses.extend(bare);
    addresses.sort_unstable();
    addresses.dedup();
    match linear.has_person_at(&addresses).await {
        Ok(false) => None,
        Ok(true) => Some("Linear のワークスペースにいる人のメールアドレスがある".to_string()),
        Err(error) => Some(format!("メールアドレスがだれのものか確かめられなかった（{error:#}）")),
    }
}

fn obstacle_before(connection: &Connection, question: &NewQuestion, draft: &Draft) -> Result<Option<&'static str>> {
    let to_ticket = "kind = 'send' AND json_extract(content, '$.draft.service') = ?1
                     AND json_extract(content, '$.draft.channel') = ?2";
    let same = format!(
        "SELECT count(*) > 0 FROM questions LEFT JOIN outbox ON outbox.question = questions.id
         WHERE {to_ticket}
            AND ?3 IN (trim(outbox.text, char(9, 10, 13, 32)),
                trim(json_extract(content, '$.draft.text'), char(9, 10, 13, 32)))
            AND (questions.state = ?4 OR json_extract(answer, '$.deny') IS NOT NULL
                OR outbox.state IN ('approved', 'sending', 'sent', 'unknown'))"
    );
    // The user may have changed the words before they went out, so both versions count.
    let service = word(&draft.service)?;
    let key = params![service, draft.channel, draft.text.trim(), word(&QuestionState::Open)?];
    if connection.query_row(&same, key, |row| row.get(0))? {
        return Ok(Some("同じ文を、このチケットにもう出している"));
    }
    // Only an approval by the user ends an objection, and only one that came later: the user can also write about a
    // draft that went out. Drafts that wait or were withdrawn since then do not end it.
    let objected = format!(
        "SELECT count(*) > 0 FROM questions AS objected
         WHERE kind = 'send' AND (json_extract(answer, '$.deny') IS NOT NULL
                OR EXISTS (SELECT 1 FROM messages WHERE question = objected.id AND author = 'user'))
            AND (id = ?3 OR {to_ticket} AND NOT EXISTS (
                SELECT 1 FROM questions AS approved
                WHERE {to_ticket} AND approved.id >= objected.id AND approved.state = 'answered'
                    AND approved.answered_by = 'user' AND json_extract(approved.answer, '$.deny') IS NULL
                    AND (json_extract(objected.answer, '$.deny') IS NULL OR approved.ended_at >= objected.ended_at)
                    AND NOT EXISTS (SELECT 1 FROM messages WHERE question = objected.id AND author = 'user'
                        AND at > approved.ended_at)))"
    );
    let is_objected: bool =
        connection.query_row(&objected, params![service, draft.channel, question.follows], |row| row.get(0))?;
    Ok(is_objected.then_some("前の文面にオーナーが答えたので、直した文も見てもらう"))
}

impl Ledger {
    fn obstacle_of_place(&self, work: i64, draft: &Draft) -> Result<Option<&'static str>> {
        if let Some(obstacle) = obstacle_in(draft) {
            return Ok(Some(obstacle));
        }
        Ok((!self.may_change_ticket(work, &draft.channel)?).then_some("この仕事のチケットではない"))
    }

    /// Why the user has to approve the draft whatever words the agent finds for it, without asking Linear.
    pub fn obstacle(&self, work: i64, question: &NewQuestion) -> Result<Option<&'static str>> {
        let draft = question.draft.as_ref().context("the question has no draft")?;
        match self.obstacle_of_place(work, draft)? {
            Some(obstacle) => Ok(Some(obstacle)),
            None => obstacle_before(&self.connection, question, draft),
        }
    }

    /// Why a text that is about to go out needs the approval after all.
    pub fn obstacle_now(&self, question: i64, text: &str) -> Result<Option<&'static str>> {
        let question = questions::get(&self.connection, question)?;
        let Some(draft) = &question.content.draft else { return Ok(Some("下書きが無い")) };
        let obstacle = self.obstacle_of_place(question.work, draft)?;
        Ok(obstacle.or_else(|| may_call_person(text).then_some(CALLS_PERSON)))
    }

    /// Puts the draft on its way at once, or returns why the user has to approve it because of what came before.
    pub fn post_unapproved(
        &mut self,
        work: i64,
        question: &NewQuestion,
        now: i64,
    ) -> Result<Result<i64, &'static str>> {
        let draft = question.draft.as_ref().context("the question has no draft")?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(obstacle) = obstacle_before(&transaction, question, draft)? {
            return Ok(Err(obstacle));
        }
        let id = questions::insert(&transaction, work, None, question, None, now)?;
        let id = id.expect("a question without a source is always new");
        let answer = Answer::Send { text: draft.text.clone(), seen: None };
        transaction.execute(
            "UPDATE questions SET state = 'answered', answer = ?2, answered_by = ?3, ended_at = ?4 WHERE id = ?1",
            params![id, serde_json::to_string(&answer)?, word(&AnsweredBy::Rule)?, now],
        )?;
        outbox::approve(&transaction, id, &draft.text, now)?;
        transaction.execute("UPDATE outbox SET is_unapproved = 1 WHERE question = ?1", [id])?;
        transaction.commit()?;
        Ok(Ok(id))
    }
}

/// `questions` is SQL for the ones to read. The latest first.
pub(crate) fn posted_among(connection: &Connection, questions: &str, params: impl Params) -> Result<Vec<Posted>> {
    let mut statement = connection.prepare(&format!(
        "SELECT question, work, json_extract(content, '$.draft.place'), text, link, outbox.ended_at
         FROM outbox JOIN questions ON questions.id = question
         WHERE question IN ({questions}) ORDER BY outbox.ended_at DESC, question DESC"
    ))?;
    let rows = statement.query_map(params, |row| {
        Ok(Posted {
            question: row.get(0)?,
            work: row.get(1)?,
            place: row.get(2)?,
            text: row.get(3)?,
            link: row.get(4)?,
            at: row.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::ledger::DeliveryKind;
    use crate::ledger::tests::ledger;
    use crate::outbox::tests::draft;
    use crate::outbox::{Approved, PostError, Posting, SendState, Sent, send_all};
    use crate::questions::Author;

    fn comment(text: &str) -> NewQuestion {
        let mut question = draft();
        let draft = question.draft.as_mut().unwrap();
        draft.service = Service::Linear;
        draft.channel = "DEMO-1".into();
        draft.thread_ts = None;
        draft.place = "Linear DEMO-1「Export」".into();
        draft.text = text.into();
        question
    }

    fn project() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.add_project("Exports", "Goal", &["DEMO-1".into()], Author::User, 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        (directory, ledger, work, session)
    }

    /// Linear, which finds this obstacle and counts what arrives.
    #[derive(Default)]
    struct Target {
        obstacle: Option<String>,
        posts: AtomicUsize,
    }

    impl Posting for Target {
        async fn post(&self, _: &Approved) -> Result<Sent, PostError> {
            self.posts.fetch_add(1, Ordering::SeqCst);
            Ok(Sent { ts: "c1".into(), link: "https://linear.app/c1".into() })
        }

        async fn obstacle(&self, _: &Approved) -> Option<String> {
            self.obstacle.clone()
        }
    }

    fn state(ledger: &Ledger, question: i64) -> (QuestionState, Option<SendState>, Option<AnsweredBy>) {
        let question = ledger.question(question).unwrap().unwrap();
        (question.state, question.sending.map(|sending| sending.state), question.answered_by)
    }

    #[test]
    fn comment_waits_while_everything_is_stopped_and_what_the_user_approved_does_not() {
        let (_directory, mut ledger, work, _) = project();
        ledger.post_unapproved(work, &comment("Merged"), 2).unwrap().unwrap();
        let approved = ledger.ask(work, &draft(), None, 3).unwrap().unwrap();
        ledger.answer(approved, &Answer::Send { text: "Yes".into(), seen: None }, 4).unwrap().unwrap();
        ledger.stop_all(5).unwrap();
        assert_eq!(ledger.begin_send().unwrap().unwrap().text, "Yes");
        assert_eq!(ledger.begin_send().unwrap(), None);
        let stopped = ledger.stopped().unwrap().unwrap();
        assert_eq!((stopped.sending.len(), stopped.next.comments), (1, 1));
        ledger.go_on(stopped.round, 6).unwrap().unwrap();
        assert_eq!(ledger.begin_send().unwrap().unwrap().text, "Merged");
    }

    #[test]
    fn every_sign_of_a_mention_needs_the_approval() {
        for text in [
            "@hana 確認しました",
            "＠hana 確認しました",
            "a@hana 確認しました",
            "a@example.com を @hana が見た",
            "sales@example.com@hana",
            r"sales\@example.com",
            r"a\.sales@example.com",
            "o'sales@example.com",
            "_@hana.sato_",
            "@hana.sato",
            "名前@example.com",
            "sales＠example.com",
            "sales&#64;example.com",
            "sales@example。com",
            "sales@.com",
            "https://sales@example.com/a",
            "sales@linear.app",
            "`@Test` を付けた",
            "&#64;hana",
            "&commat;hana",
            "https://linear.app/acme/profiles/hana",
            r"[Hana](https://linear\.app/acme/profiles/hana)",
            "[Hana](https://linear&period;app/acme/profiles/hana)",
            "https://linear。app/acme/profiles/hana",
            "https://linear%2eapp/acme/profiles/hana",
            "[Hana](//linear。app/acme/profiles/hana)",
            "[Hana](//example.com/a)",
            "[Hana](/acme/profiles/hana)",
            "[Hana]( <//linear.app/acme/profiles/hana>)",
            "[Hana][1]\n\n[1]: /acme/profiles/hana",
            "https://ｌｉｎｅａｒ.app/acme/profiles/hana",
            r#"<linear-mention id="1">Hana</linear-mention>"#,
            r#"<user id="1">Hana</user>"#,
            r#"<a href="/acme/profiles/hana">Hana</a>"#,
            "<A\nHREF = /acme/profiles/hana>Hana</A>",
        ] {
            assert!(may_call_person(text), "{text}");
        }
        for text in [
            "dev で確かめた。\n\n1. 一覧を開く\n2. `a && b` を押す; 終わり",
            "https://linear.app/acme/issue/DEMO-1/export と http://localhost:3000/a?b=1&c=2 を見た",
            "sales@example.com でログインした",
            "「sales.a+1%b_c-d@mail.example.com」と、_b@example.com_ と <c@example.com> を使った。d@example.com.",
            "https://example.com/list?mail=sales@example.com を開いた",
            "[PR](https://github.com/acme/app/pull/1) <u>下線</u> Vec<String> R&D",
        ] {
            assert!(!may_call_person(text), "{text}");
            assert!(calling_parts(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn agent_hears_which_parts_may_call_a_person() {
        let text = "a@example.com で入った。\n`@Test` を付け、 @hana と @hana に聞いた";
        assert_eq!(calling_parts(text), ["`@Test`", "@hana"]);
        // Japanese has no spaces, so what counts can stand far behind the start of the part.
        let long = format!("{}@hana", "確かめた。".repeat(50));
        assert!(calling_parts(&long)[0].ends_with("@hana"));
        // The sign reaches over two words.
        assert_eq!(calling_parts("Done\n<A HREF = /hana>Hana</A>"), ["<A HREF = /hana>Hana</A>"]);
        assert_eq!(calling_parts("<A\nHREF = /hana>Hana</A>"), ["<A\nHREF = /hana>Hana</A>"]);
    }

    #[test]
    fn addresses_are_read_without_what_stands_around_them() {
        let found = addresses;
        assert_eq!(found("_a@example.com_、b.c+1@mail.example.com。"), ["_a@example.com", "b.c+1@mail.example.com"]);
        assert_eq!(found("@hana a@hana"), Vec::<&str>::new());
    }

    #[test]
    fn only_a_new_comment_on_a_ticket_of_the_work_goes_out() {
        let (_directory, mut ledger, work, _) = project();
        let obstacle = |ledger: &Ledger, change: &dyn Fn(&mut Draft)| {
            let mut question = comment("Done");
            change(question.draft.as_mut().unwrap());
            ledger.obstacle(work, &question).unwrap()
        };
        assert_eq!(obstacle(&ledger, &|_| {}), None);
        assert!(obstacle(&ledger, &|draft| draft.thread_ts = Some("c1".into())).unwrap().contains("返信"));
        assert!(obstacle(&ledger, &|draft| draft.service = Service::Slack).unwrap().contains("Slack"));
        assert!(obstacle(&ledger, &|draft| draft.service = Service::Github).unwrap().contains("GitHub"));
        assert_eq!(
            obstacle(&ledger, &|draft| draft.text = "@hana".into()),
            None,
            "the agent can write it in another way"
        );
        assert!(obstacle(&ledger, &|draft| draft.channel = "DEMO-9".into()).unwrap().contains("この仕事"));
        ledger.add_project("Other", "Goal", &["DEMO-9".into()], Author::User, 1).unwrap();
        assert!(obstacle(&ledger, &|draft| draft.channel = "DEMO-9".into()).is_some(), "it belongs to another work");
    }

    #[tokio::test]
    async fn comment_goes_out_once_and_is_not_an_answer_of_the_user() {
        let (_directory, mut ledger, work, session) = project();
        let question = ledger.post_unapproved(work, &comment("Done"), 2).unwrap().unwrap();
        assert_eq!(
            state(&ledger, question),
            (QuestionState::Answered, Some(SendState::Approved), Some(AnsweredBy::Rule))
        );
        assert!(ledger.quiet_questions().unwrap().is_empty(), "nobody is told");
        assert!(ledger.talks().unwrap().posted.is_empty(), "it has not gone out yet");
        let (target, ledger) = (Target::default(), Mutex::new(ledger));
        send_all(&target, &ledger).await.unwrap();
        send_all(&target, &ledger).await.unwrap();
        assert_eq!(target.posts.load(Ordering::SeqCst), 1);
        let mut ledger = ledger.into_inner().unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Answered, Some(SendState::Sent), Some(AnsweredBy::Rule)));
        let posted = ledger.talks().unwrap().posted;
        assert_eq!((posted.len(), posted[0].work, posted[0].text.as_str()), (1, work, "Done"));
        assert_eq!(
            (posted[0].place.as_str(), posted[0].link.as_str()),
            ("Linear DEMO-1「Export」", "https://linear.app/c1")
        );
        let inbox = ledger.read_inbox(session, 9).unwrap();
        assert_eq!(inbox.iter().map(|one| one.kind).collect::<Vec<_>>(), [DeliveryKind::Sent]);
    }

    #[tokio::test]
    async fn what_changed_since_then_needs_the_approval() {
        for (obstacle, is_ticket_removed) in [(Some("担当が違う"), false), (None, true)] {
            let (_directory, mut ledger, work, session) = project();
            let question = ledger.post_unapproved(work, &comment("Done"), 2).unwrap().unwrap();
            if is_ticket_removed {
                ledger.connection.execute("DELETE FROM work_tickets", []).unwrap();
            }
            let target = Target { obstacle: obstacle.map(str::to_string), ..Target::default() };
            let ledger = Mutex::new(ledger);
            send_all(&target, &ledger).await.unwrap();
            assert_eq!(target.posts.load(Ordering::SeqCst), 0);
            let mut ledger = ledger.into_inner().unwrap();
            assert_eq!(state(&ledger, question), (QuestionState::Open, Some(SendState::NotSent), None));
            assert_eq!(ledger.quiet_questions().unwrap().len(), 1, "now the user has to look");
            assert!(ledger.read_inbox(session, 9).unwrap().is_empty());
            // The approval of the user counts, whatever stood against going out without it.
            let seen = ledger.question(question).unwrap().unwrap().sending.unwrap().approved_at;
            ledger.answer(question, &Answer::Send { text: "Done".into(), seen: Some(seen) }, 5).unwrap().unwrap();
            let ledger = Mutex::new(ledger);
            send_all(&target, &ledger).await.unwrap();
            assert_eq!(target.posts.load(Ordering::SeqCst), 1);
            let ledger = ledger.into_inner().unwrap();
            assert_eq!(state(&ledger, question).2, Some(AnsweredBy::User));
            assert!(ledger.talks().unwrap().posted.is_empty(), "the user approved this one");
        }
    }

    #[test]
    fn restart_does_not_repeat_a_comment() {
        let (_directory, mut ledger, work, _) = project();
        let question = ledger.post_unapproved(work, &comment("Done"), 2).unwrap().unwrap();
        ledger.begin_send().unwrap().unwrap();
        ledger.give_up_sends(3).unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Open, Some(SendState::Unknown), None));
        assert_eq!(ledger.begin_send().unwrap(), None);
        assert!(ledger.post_unapproved(work, &comment("Done"), 4).unwrap().is_err(), "it may have arrived");
        // The other service on the same database hears later that it arrived.
        ledger.finish_send(question, &Ok(Sent { ts: "c1".into(), link: "link".into() }), 5).unwrap();
        assert_eq!(state(&ledger, question), (QuestionState::Answered, Some(SendState::Sent), Some(AnsweredBy::Rule)));
    }

    #[test]
    fn same_text_goes_to_a_ticket_once() {
        let (_directory, mut ledger, work, session) = project();
        let waiting = ledger.ask_with(work, &comment("Waiting"), &[], 2).unwrap();
        assert!(ledger.post_unapproved(work, &comment("Waiting"), 3).unwrap().is_err());
        assert_eq!(state(&ledger, waiting), (QuestionState::Open, None, None), "old drafts stay with the user");
        ledger.withdraw(session, waiting, 4).unwrap();
        assert!(ledger.post_unapproved(work, &comment("Waiting"), 5).unwrap().is_ok());
        assert!(ledger.post_unapproved(work, &comment(" Waiting\n"), 6).unwrap().is_err());
        assert!(ledger.post_unapproved(work, &comment("Something else"), 7).unwrap().is_ok());
    }

    #[test]
    fn answer_of_the_user_to_a_draft_holds_for_the_next_one() {
        let deny = Answer::Deny { reason: "Shorter".into() };
        let (_directory, mut ledger, work, _) = project();
        let denied = ledger.ask_with(work, &comment("Long"), &[], 2).unwrap();
        ledger.answer(denied, &deny, 3).unwrap().unwrap();
        assert!(ledger.post_unapproved(work, &comment("Long"), 4).unwrap().unwrap_err().contains("同じ文"));
        assert!(ledger.post_unapproved(work, &comment("Short"), 4).unwrap().unwrap_err().contains("オーナーが答えた"));
        // Once the user has approved a text for the ticket, the next one is a new matter.
        let approved = ledger.ask_with(work, &comment("Short"), &[], 5).unwrap();
        ledger.answer(approved, &Answer::Send { text: "Short".into(), seen: None }, 6).unwrap().unwrap();
        assert!(ledger.post_unapproved(work, &comment("Done"), 7).unwrap().is_ok());
        assert!(ledger.post_unapproved(work, &comment("Long"), 8).unwrap().is_err(), "the user refused these words");
        let follows = NewQuestion { follows: Some(denied), ..comment("Short again") };
        assert!(ledger.post_unapproved(work, &follows, 9).unwrap().is_err());
    }

    #[test]
    fn draft_that_waits_does_not_end_an_objection() {
        for is_withdrawn in [false, true] {
            let (_directory, mut ledger, work, session) = project();
            let denied = ledger.ask_with(work, &comment("Long"), &[], 2).unwrap();
            ledger.answer(denied, &Answer::Deny { reason: "Shorter".into() }, 3).unwrap().unwrap();
            let waiting = ledger.ask_with(work, &comment("Short"), &[], 4).unwrap();
            if is_withdrawn {
                ledger.withdraw(session, waiting, 5).unwrap();
            }
            assert!(ledger.post_unapproved(work, &comment("Shorter"), 6).unwrap().is_err(), "{is_withdrawn}");
        }
    }

    #[test]
    fn words_that_the_user_changed_need_the_approval() {
        let (_directory, mut ledger, work, _) = project();
        let question = ledger.ask_with(work, &comment("Draft"), &[], 2).unwrap();
        ledger.answer(question, &Answer::Send { text: "Changed".into(), seen: None }, 3).unwrap().unwrap();
        for text in ["Draft", "Changed"] {
            assert!(ledger.post_unapproved(work, &comment(text), 4).unwrap().is_err(), "{text}");
        }
        assert!(ledger.post_unapproved(work, &comment("Something else"), 5).unwrap().is_ok());
    }

    #[test]
    fn remark_about_a_draft_holds_after_it_was_withdrawn() {
        let (_directory, mut ledger, work, session) = project();
        let question = ledger.ask_with(work, &comment("Long"), &[], 2).unwrap();
        ledger.comment(question, "Shorter", None, 3).unwrap().unwrap();
        ledger.withdraw(session, question, 4).unwrap();
        assert!(ledger.post_unapproved(work, &comment("Short"), 5).unwrap().is_err());
    }

    #[test]
    fn remark_after_the_approval_holds_until_the_next_one() {
        let (_directory, mut ledger, work, _) = project();
        let approve = |ledger: &mut Ledger, text: &str, at: i64| {
            let question = ledger.ask_with(work, &comment(text), &[], at).unwrap();
            ledger.answer(question, &Answer::Send { text: text.into(), seen: None }, at + 1).unwrap().unwrap();
            question
        };
        let first = approve(&mut ledger, "First", 2);
        ledger.comment(first, "No more of these", None, 5).unwrap().unwrap();
        assert!(ledger.post_unapproved(work, &comment("Second"), 6).unwrap().is_err());
        approve(&mut ledger, "Third", 7);
        assert!(ledger.post_unapproved(work, &comment("Fourth"), 9).unwrap().is_ok());
    }

    #[test]
    fn refusal_after_a_later_draft_was_approved_holds() {
        let (_directory, mut ledger, work, _) = project();
        let [older, newer] = ["Older", "Newer"].map(|text| ledger.ask_with(work, &comment(text), &[], 2).unwrap());
        ledger.answer(newer, &Answer::Send { text: "Newer".into(), seen: None }, 3).unwrap().unwrap();
        ledger.answer(older, &Answer::Deny { reason: "No".into() }, 4).unwrap().unwrap();
        assert!(ledger.post_unapproved(work, &comment("Next"), 5).unwrap().is_err());
    }

    #[test]
    fn many_comments_leave_the_answers_of_the_user_in_the_history() {
        let (_directory, mut ledger, work, _) = project();
        let refused = ledger.ask_with(work, &draft(), &[], 2).unwrap();
        ledger.answer(refused, &Answer::Deny { reason: "No".into() }, 3).unwrap().unwrap();
        for number in 0..30 {
            ledger.post_unapproved(work, &comment(&format!("Done {number}")), 4 + number).unwrap().unwrap();
        }
        for ended in [ledger.history(work).unwrap(), ledger.questions().unwrap()] {
            assert_eq!(ended.iter().map(|question| question.id).collect::<Vec<_>>(), [refused]);
        }
    }
}
