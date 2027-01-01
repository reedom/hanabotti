//! What an agent answers to an instruction that the user wrote in the app.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Params, TransactionBehavior, params};
use serde::Serialize;

use crate::build::{self, Told};
use crate::closing;
use crate::documents::{self, DocumentRef};
use crate::ledger::Ledger;
use crate::projects::WorkKind;
use crate::questions::{self, Panel, QuestionKind};
use crate::range::{self, Card};
use crate::topics::{self, IS_SHELVED};

/// `instruction` is the `source_id` of the delivery, whose number can come again after a work is removed. So could the
/// number of a reply, and its documents outlive it. Nobody asked for a reply to what was read before.
pub(crate) const CHANGES: &str = "
CREATE TABLE replies (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work INTEGER NOT NULL REFERENCES works (id),
    instruction TEXT NOT NULL,
    text TEXT NOT NULL,
    panels TEXT NOT NULL,
    question INTEGER REFERENCES questions (id),
    created_at INTEGER NOT NULL
);
CREATE INDEX replies_to_instruction ON replies (instruction);
ALTER TABLE documents ADD COLUMN reply INTEGER;
CREATE INDEX documents_of_reply ON documents (reply);
ALTER TABLE deliveries ADD COLUMN is_reminded INTEGER NOT NULL DEFAULT 0;
UPDATE deliveries SET is_reminded = 1 WHERE is_from_user AND read_at IS NOT NULL;
";

/// Null until the user has seen it in the conversation, in any window.
pub(crate) const SEEN_CHANGES: &str = "ALTER TABLE replies ADD COLUMN seen_at INTEGER;";

/// Those from before it would all come at once.
pub(crate) const NOTICE_CHANGES: &str = "
ALTER TABLE replies ADD COLUMN notified_at INTEGER;
UPDATE replies SET notified_at = created_at;
";

/// Brings a new database back to the version before replies, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "
ALTER TABLE deliveries DROP COLUMN is_reminded;
DROP INDEX documents_of_reply;
ALTER TABLE documents DROP COLUMN reply;
DROP TABLE replies;
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Reply {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    /// The number of the instruction among what agents were told.
    #[cfg_attr(test, ts(type = "number"))]
    pub instruction: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    pub text: String,
    pub panels: Vec<Panel>,
    pub documents: Vec<DocumentRef>,
    /// What the user has to decide before the agent can go on.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub question: Option<i64>,
    /// The work whose range the user can change here.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub range_card: Option<i64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at: i64,
}

#[derive(Default)]
pub struct NewReply<'a> {
    pub text: &'a str,
    pub panels: &'a [Panel],
    pub documents: &'a [i64],
    pub question: Option<i64>,
    /// Names the thread, if it has no name yet.
    pub thread_title: Option<&'a str>,
    /// The work whose range the user may want to change.
    pub range_card: Option<i64>,
}

impl<'a> NewReply<'a> {
    pub fn of(text: &'a str) -> Self {
        NewReply { text, ..NewReply::default() }
    }
}

/// How much of a conversation comes at once.
const PAGE: i64 = 50;

/// All of a conversation from the time of the first one that the page shows, or the latest ones without that. With
/// `older`, some that came before. One answer has no gap and nothing twice, whatever arrived since the page asked before.
#[derive(Debug, Clone, Copy)]
pub struct Window {
    /// The thread.
    pub topic: i64,
    pub from: Option<i64>,
    pub older: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Said {
    Instruction(Told),
    Reply(Reply),
}

impl Said {
    /// What the user wrote comes before an answer of the same moment.
    fn place(&self) -> (i64, bool, i64) {
        match self {
            Said::Instruction(told) => (told.created_at, false, told.id),
            Said::Reply(reply) => (reply.created_at, true, reply.id),
        }
    }
}

/// What the user wrote to an agent in one thread in the app, and what the agent answered. The earliest first.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Conversation {
    #[cfg_attr(test, ts(type = "number"))]
    pub topic: i64,
    pub title: String,
    /// The user has put it away.
    pub is_shelved: bool,
    /// The last ones of the whole thread, and not only of the part in `said`, for `Ledger::shelve_topic`.
    #[cfg_attr(test, ts(type = "number"))]
    pub last_instruction: i64,
    /// 0 without a reply.
    #[cfg_attr(test, ts(type = "number"))]
    pub last_reply: i64,
    /// How many of the replies in the thread the user has not seen.
    #[cfg_attr(test, ts(type = "number"))]
    pub unseen: i64,
    pub said: Vec<Said>,
    /// Of the works that the user asked for in the thread, as far back as `said` goes.
    pub cards: Vec<Card>,
    /// How many came before.
    #[cfg_attr(test, ts(type = "number"))]
    pub left: i64,
}

/// How many replies of an agent the user has not seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Unseen {
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub count: i64,
}

/// The replies of one agent that the user has neither seen nor heard of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuietReplies {
    pub work: i64,
    pub name: String,
    pub kind: WorkKind,
    /// The earliest first.
    pub ids: Vec<i64>,
    /// The threads that have them.
    pub topics: BTreeSet<i64>,
    /// The last one.
    pub text: String,
    /// When the first one came.
    pub since: i64,
}

/// `condition` is SQL about `replies` and `deliveries`. The earliest first.
fn read(connection: &Connection, condition: &str, params: impl Params) -> Result<Vec<Reply>> {
    let mut statement = connection.prepare(&format!(
        "SELECT replies.id, deliveries.id, replies.work, text, panels, replies.question, replies.created_at, range_card
         FROM replies JOIN deliveries ON deliveries.source_id = instruction WHERE {condition} ORDER BY replies.id"
    ))?;
    let mut rows = statement.query(params)?;
    let mut replies = vec![];
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        replies.push(Reply {
            id,
            instruction: row.get(1)?,
            work: row.get(2)?,
            text: row.get(3)?,
            panels: serde_json::from_str(&row.get::<_, String>(4)?)?,
            documents: documents::among(connection, "reply = ?1", [id])?,
            question: row.get(5)?,
            created_at: row.get(6)?,
            range_card: row.get(7)?,
        });
    }
    Ok(replies)
}

impl Ledger {
    /// Answers an instruction that the user wrote to the work of the session. It holds and resumes nothing.
    pub fn say(&mut self, session: i64, instruction: i64, reply: &NewReply, now: i64) -> Result<()> {
        if reply.text.trim().is_empty() {
            bail!("text is empty");
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "SELECT source_id FROM deliveries JOIN sessions USING (work)
                   WHERE deliveries.id = ?1 AND sessions.id = ?2 AND ended_at IS NULL AND is_from_user";
        let source: String = transaction
            .query_row(sql, [instruction, session], |row| row.get(0))
            .optional()?
            .with_context(|| format!("the user has not written instruction {instruction} to this work in the app"))?;
        if let Some(question) = reply.question
            && questions::check_owner(&transaction, session, question)?.content.kind == QuestionKind::Lesson
        {
            bail!("{question} is a lesson. question names what the user has to answer");
        }
        if let Some(work) = reply.range_card
            && (range::of(&transaction, work)?.is_none() || closing::is_closed(&transaction, work)?)
        {
            bail!(
                "work {work} has no range that the user can choose. range_card is the number of a project, or of a work of its own"
            );
        }
        transaction.execute(
            "INSERT INTO replies (work, instruction, text, panels, question, created_at, range_card)
             SELECT work, source_id, ?2, ?3, ?4, ?5, ?6 FROM deliveries WHERE source_id = ?1",
            params![source, reply.text, serde_json::to_string(reply.panels)?, reply.question, now, reply.range_card],
        )?;
        let id = transaction.last_insert_rowid();
        if let Some(title) = reply.thread_title {
            topics::name(&transaction, &source, title)?;
        }
        documents::attach_to_reply(&transaction, id, reply.documents)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn conversation(&self, Window { topic, from, older }: Window) -> Result<Conversation> {
        const TIMES: &str = "SELECT created_at AS at FROM deliveries WHERE topic = ?1
                             UNION ALL SELECT replies.created_at FROM replies
                                 JOIN deliveries ON source_id = instruction WHERE topic = ?1";
        let start = match from {
            Some(from) if !older => from,
            _ => {
                let sql = format!(
                    "SELECT min(at) FROM (SELECT at FROM ({TIMES}) WHERE ?2 IS NULL OR at < ?2 ORDER BY at DESC LIMIT ?3)"
                );
                let first: Option<i64> =
                    self.connection.query_row(&sql, params![topic, from, PAGE], |row| row.get(0))?;
                first.or(from).unwrap_or(0)
            }
        };
        let ids = "SELECT id FROM deliveries WHERE topic = ?1 AND created_at >= ?2";
        let told = build::told_among(&self.connection, ids, [topic, start])?;
        let replies = read(&self.connection, "topic = ?1 AND replies.created_at >= ?2", [topic, start])?;
        let mut said: Vec<Said> =
            told.into_iter().map(Said::Instruction).chain(replies.into_iter().map(Said::Reply)).collect();
        said.sort_by_key(Said::place);
        let sql = format!("SELECT count(*) FROM ({TIMES}) WHERE at < ?2");
        let left: i64 = self.connection.query_row(&sql, [topic, start], |row| row.get(0))?;
        let cards = range::cards_in(&self.connection, topic, start)?;
        let sql = format!(
            "SELECT title, (SELECT count(*) FROM replies JOIN deliveries ON source_id = instruction
                            WHERE topic = topics.id AND seen_at IS NULL), {IS_SHELVED},
                 (SELECT max(id) FROM deliveries WHERE topic = topics.id),
                 (SELECT ifnull(max(replies.id), 0) FROM replies JOIN deliveries ON source_id = instruction
                  WHERE topic = topics.id)
             FROM topics WHERE id = ?1"
        );
        Ok(self.connection.query_row(&sql, [topic], |row| {
            Ok(Conversation {
                topic,
                title: row.get(0)?,
                unseen: row.get(1)?,
                is_shelved: row.get(2)?,
                last_instruction: row.get(3)?,
                last_reply: row.get(4)?,
                said,
                cards,
                left,
            })
        })?)
    }

    pub fn unseen_replies(&self) -> Result<Vec<Unseen>> {
        let sql = "SELECT work, count(*) FROM replies WHERE seen_at IS NULL GROUP BY work ORDER BY work";
        let mut statement = self.connection.prepare(sql)?;
        let rows = statement.query_map([], |row| Ok(Unseen { work: row.get(0)?, count: row.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The numbers of all replies that the user has not seen.
    pub fn unseen_reply_ids(&self) -> Result<Vec<i64>> {
        let sql = "SELECT replies.id FROM replies JOIN works ON works.id = work
                   WHERE seen_at IS NULL AND removed_at IS NULL ORDER BY replies.id";
        let mut statement = self.connection.prepare(sql)?;
        let ids = statement.query_map([], |row| row.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// One for each agent.
    pub fn quiet_replies(&self) -> Result<Vec<QuietReplies>> {
        let sql = "SELECT works.id, name, works.kind, replies.id, text, replies.created_at, topic
                   FROM replies JOIN works ON works.id = replies.work JOIN deliveries ON source_id = instruction
                   WHERE seen_at IS NULL AND notified_at IS NULL AND removed_at IS NULL ORDER BY works.id, replies.id";
        let mut statement = self.connection.prepare(sql)?;
        let mut rows = statement.query([])?;
        let mut all: Vec<QuietReplies> = vec![];
        while let Some(row) = rows.next()? {
            let (work, id, text) = (row.get(0)?, row.get(3)?, row.get(4)?);
            match all.last_mut().filter(|last| last.work == work) {
                Some(last) => {
                    last.ids.push(id);
                    last.topics.insert(row.get(6)?);
                    last.text = text;
                }
                None => all.push(QuietReplies {
                    work,
                    name: row.get(1)?,
                    kind: row.get(2)?,
                    ids: vec![id],
                    topics: BTreeSet::from([row.get(6)?]),
                    text,
                    since: row.get(5)?,
                }),
            }
        }
        Ok(all)
    }

    pub fn mark_replies_notified(&mut self, ids: &[i64], now: i64) -> Result<()> {
        let sql = "UPDATE replies SET notified_at = ?2 WHERE id IN (SELECT value FROM json_each(?1))";
        self.connection.execute(sql, params![serde_json::to_string(ids)?, now])?;
        Ok(())
    }

    /// `last` is the latest one of the thread that the page shows. A later one may have come since.
    pub fn mark_replies_seen(&mut self, topic: i64, last: i64, now: i64) -> Result<()> {
        let sql = "UPDATE replies SET seen_at = ?3 WHERE id <= ?2 AND seen_at IS NULL
                   AND instruction IN (SELECT source_id FROM deliveries WHERE topic = ?1)";
        self.connection.execute(sql, [topic, last, now])?;
        Ok(())
    }

    /// The reply that a document explains.
    pub fn reply_of_document(&self, document: i64) -> Result<Option<Reply>> {
        let of_document = "replies.id = (SELECT reply FROM documents WHERE id = ?1)";
        Ok(read(&self.connection, of_document, [document])?.pop())
    }

    /// The instructions that the agent has read and not answered. Each comes once, because the agent may have a reason.
    pub fn take_unanswered(&mut self, session: i64) -> Result<Vec<i64>> {
        let sql = "UPDATE deliveries SET is_reminded = 1
                   WHERE is_from_user AND read_at IS NOT NULL AND NOT is_reminded
                       AND work = (SELECT work FROM sessions WHERE id = ?1 AND ended_at IS NULL)
                       AND NOT EXISTS (SELECT 1 FROM replies WHERE instruction = source_id)
                   RETURNING id";
        let mut ids: Vec<i64> =
            self.connection.prepare(sql)?.query_map([session], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        ids.sort_unstable();
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::build::{Instruction, Message};
    use crate::questions::tests::sorting;
    use crate::questions::{Depth, about_lesson};
    use crate::topics::TopicRef;

    const PAGE_BODY: &[u8] = b"<!doctype html><p>Hello";
    const PROJECT: i64 = 1;
    const BUILD: i64 = 2;

    fn with<'a>(text: &'a str, documents: &'a [i64], question: Option<i64>) -> NewReply<'a> {
        NewReply { text, panels: &[], documents, question, thread_title: None, range_card: None }
    }

    fn replies(ledger: &Ledger) -> Vec<Reply> {
        read(&ledger.connection, "true", []).unwrap()
    }

    /// Writes into the thread that began with "a".
    fn go_on(ledger: &mut Ledger, text: &str, id: &str, now: i64) -> i64 {
        let topic = (id != "a").then(|| TopicRef::BegunWith("a".into()));
        let instruction = Instruction { text, topic: topic.as_ref(), ..Instruction::default() };
        ledger.instruct_with(PROJECT, &instruction, id, now).unwrap().unwrap();
        ledger.told().unwrap()[0].id
    }

    fn instruct(ledger: &mut Ledger, id: &str) -> i64 {
        ledger.instruct(PROJECT, "Sort it", &[], id, 2).unwrap().unwrap();
        ledger.told().unwrap()[0].id
    }

    #[test]
    fn instruction_takes_any_number_of_replies() {
        let (_directory, mut ledger, session, _) = building();
        let instruction = instruct(&mut ledger, "a");
        ledger.read_inbox(session, 3).unwrap();
        let page = ledger.add_document(PROJECT, "Page", PAGE_BODY, 3).unwrap();
        let question = ledger.ask(PROJECT, &sorting(), None, 3).unwrap().unwrap();
        ledger.say(session, instruction, &with("I look at it", &[], None), 4).unwrap();
        let panels = [Panel { title: "Rows".into(), rows: vec![("Skipped".into(), "3".into())] }];
        let pages = [page];
        let last = NewReply { panels: &panels, ..with("Which one?", &pages, Some(question)) };
        ledger.say(session, instruction, &last, 5).unwrap();

        let replies = replies(&ledger);
        assert_eq!(replies.iter().map(|one| one.text.as_str()).collect::<Vec<_>>(), ["I look at it", "Which one?"]);
        assert_eq!(
            (replies[1].instruction, replies[1].work, replies[1].question),
            (instruction, PROJECT, Some(question))
        );
        assert_eq!((&replies[1].panels[..], replies[1].documents[0].id), (&panels[..], page));
        assert_eq!(ledger.reply_of_document(page).unwrap().as_ref(), Some(&replies[1]));
        assert!(ledger.told().unwrap()[0].pictures.is_empty(), "the user has not sent it");
        ledger.open_document(session, page, 6).unwrap();
        assert_eq!(ledger.take_openings(6).unwrap(), [page]);
        assert!(ledger.read_inbox(session, 7).unwrap().is_empty(), "a reply is no news for the agent");
    }

    #[test]
    fn only_the_agent_that_got_the_instruction_can_reply() {
        let (_directory, mut ledger, session, builder) = building();
        let instruction = instruct(&mut ledger, "a");
        ledger
            .tell(
                builder,
                &Message { to: None, text: "Done".into(), user_request: None, is_spec_change: None, stops: None },
                3,
            )
            .unwrap();
        let told = ledger.told().unwrap()[0].id;
        assert_ne!(told, instruction);
        let foreign = ledger.ask(BUILD, &sorting(), None, 3).unwrap();
        let lesson = about_lesson(Depth::Must, "Rows".into(), "Text".into(), String::new());
        let lesson = ledger.ask_with(PROJECT, &lesson, &[], 3).unwrap();
        let page = ledger.add_document(BUILD, "Page", PAGE_BODY, 3).unwrap();
        for (session, instruction, reply) in [
            (builder, instruction, with("Hello", &[], None)),
            (session, told, with("Hello", &[], None)),
            (session, 99, with("Hello", &[], None)),
            (session, instruction, with(" \n", &[], None)),
            (session, instruction, with("Hello", &[], foreign)),
            (session, instruction, with("Hello", &[], Some(lesson))),
            (session, instruction, with("Hello", &[page], None)),
        ] {
            assert!(ledger.say(session, instruction, &reply, 4).is_err());
        }
        assert!(replies(&ledger).is_empty(), "nothing of a failed reply stays");
        ledger.end_session(session, 5).unwrap();
        assert!(ledger.say(session, instruction, &with("Hello", &[], None), 6).is_err());
    }

    #[test]
    fn document_explains_one_thing() {
        let (_directory, mut ledger, session, _) = building();
        let instruction = instruct(&mut ledger, "a");
        let page = ledger.add_document(PROJECT, "Page", PAGE_BODY, 3).unwrap();
        ledger.say(session, instruction, &with("Look", &[page], None), 4).unwrap();
        assert!(ledger.say(session, instruction, &with("Again", &[page], None), 5).is_err());
        assert!(ledger.ask_with(PROJECT, &sorting(), &[page], 5).is_err());
        assert_eq!(ledger.question_of_document(page).unwrap(), None);
        assert_eq!(ledger.document_for(session, page).unwrap().1, PAGE_BODY);
    }

    #[test]
    fn agent_hears_once_of_an_instruction_without_a_reply() {
        let (_directory, mut ledger, session, builder) = building();
        let [first, second] = ["a", "b"].map(|id| instruct(&mut ledger, id));
        assert!(ledger.take_unanswered(session).unwrap().is_empty(), "it has not read them");
        ledger.read_inbox(session, 3).unwrap();
        ledger.say(session, first, &with("Done", &[], None), 4).unwrap();
        assert!(ledger.take_unanswered(builder).unwrap().is_empty(), "another agent got it");
        assert_eq!(ledger.take_unanswered(session).unwrap(), [second]);
        assert!(ledger.take_unanswered(session).unwrap().is_empty());
        let third = instruct(&mut ledger, "c");
        ledger.read_inbox(session, 5).unwrap();
        assert_eq!(ledger.take_unanswered(session).unwrap(), [third]);
    }

    /// The first letter of the kind and the time of each.
    fn times(conversation: &Conversation) -> Vec<(char, i64)> {
        let kind = |said: &Said| if matches!(said, Said::Reply(_)) { 'r' } else { 'i' };
        conversation.said.iter().map(|said| (kind(said), said.place().0)).collect()
    }

    #[test]
    fn conversation_has_both_sides_in_their_order() {
        let (_directory, mut ledger, session, builder) = building();
        let first = go_on(&mut ledger, "First", "a", 10);
        go_on(&mut ledger, "Second", "b", 20);
        ledger.say(session, first, &with("Late", &[], None), 30).unwrap();
        go_on(&mut ledger, "Third", "c", 30);
        ledger.instruct(PROJECT, "Something else", &[], "d", 35).unwrap().unwrap();
        let news = Message { to: None, text: "News".into(), user_request: None, is_spec_change: None, stops: None };
        ledger.tell(builder, &news, 40).unwrap();
        let topic = ledger.find_topic(PROJECT, &TopicRef::BegunWith("a".into())).unwrap().unwrap();
        let window = Window { topic, from: None, older: false };
        let all = ledger.conversation(window).unwrap();
        assert_eq!(
            times(&all),
            [('i', 10), ('i', 20), ('i', 30), ('r', 30)],
            "what agents told each other is elsewhere, and so is another thread"
        );
        assert_eq!(all.left, 0);
        assert_eq!((all.title.as_str(), all.unseen), ("First", 1));
        ledger.close_work(PROJECT, 50).unwrap().unwrap();
        assert_eq!(ledger.conversation(window).unwrap(), all, "it stays readable");
    }

    #[test]
    fn older_parts_of_a_conversation_leave_no_gap() {
        let (_directory, mut ledger, session, _) = building();
        // Two at each time, so that a page would end between them.
        for at in 1..=PAGE {
            let id = if at == 1 { "a".to_string() } else { at.to_string() };
            let instruction = go_on(&mut ledger, "Sort", &id, at);
            ledger.say(session, instruction, &with("Done", &[], None), at + 1).unwrap();
        }
        let window = Window { topic: ledger.topics(PROJECT).unwrap()[0].id, from: None, older: false };
        let latest = ledger.conversation(window).unwrap();
        let from = latest.said[0].place().0;
        assert_eq!((latest.said.len() as i64 + latest.left, latest.left > 0), (2 * PAGE, true));
        go_on(&mut ledger, "New", "new", 1000);
        let same = ledger.conversation(Window { from: Some(from), ..window }).unwrap();
        assert_eq!((same.said.len(), same.left), (latest.said.len() + 1, latest.left), "it only grows at the end");
        let more = ledger.conversation(Window { from: Some(from), older: true, ..window }).unwrap();
        assert_eq!((more.said.len() as i64, more.left), (2 * PAGE + 1, 0));
        assert!(more.said.ends_with(&same.said));
        let none = ledger.conversation(Window { from: Some(1), older: true, ..window }).unwrap();
        assert_eq!(none, more, "nothing is older");
    }

    /// A link from the search opens a thread at its last words, without what came before.
    #[test]
    fn part_of_a_thread_is_enough_to_put_it_away() {
        let (_directory, mut ledger, session, _) = building();
        let first = go_on(&mut ledger, "Sort", "a", 1);
        ledger.say(session, first, &with("Done", &[], None), 2).unwrap();
        let topic = ledger.topics(PROJECT).unwrap()[0].id;
        let shelve_from = |ledger: &mut Ledger, from| {
            let part = ledger.conversation(Window { topic, from: Some(from), older: false }).unwrap();
            assert_eq!(part.said.len(), 1);
            ledger.shelve_topic(topic, part.last_instruction, part.last_reply, 9).unwrap();
            assert!(ledger.topics(PROJECT).unwrap()[0].is_shelved, "from {from}");
        };
        shelve_from(&mut ledger, 2);
        go_on(&mut ledger, "Export", "b", 3);
        shelve_from(&mut ledger, 3);
    }

    #[test]
    fn replies_count_until_the_user_has_seen_them() {
        let (_directory, mut ledger, session, _) = building();
        let instruction = instruct(&mut ledger, "a");
        for text in ["One", "Two", "Three"] {
            ledger.say(session, instruction, &with(text, &[], None), 3).unwrap();
        }
        let last = replies(&ledger)[1].id;
        assert_eq!(ledger.unseen_replies().unwrap(), [Unseen { work: PROJECT, count: 3 }]);
        let topic = ledger.topics(PROJECT).unwrap()[0].id;
        ledger.mark_replies_seen(topic + 1, last, 4).unwrap();
        assert_eq!(ledger.unseen_replies().unwrap(), [Unseen { work: PROJECT, count: 3 }]);
        ledger.mark_replies_seen(topic, last, 4).unwrap();
        assert_eq!(ledger.unseen_replies().unwrap(), [Unseen { work: PROJECT, count: 1 }], "a later one is still new");
        ledger.mark_replies_seen(topic, last + 1, 5).unwrap();
        assert!(ledger.unseen_replies().unwrap().is_empty());
    }

    #[test]
    fn update_brings_no_notice_of_earlier_replies() {
        let (_directory, mut ledger, session, _) = building();
        let instruction = instruct(&mut ledger, "a");
        ledger.say(session, instruction, &with("Before", &[], None), 3).unwrap();
        let path = ledger.connection.path().unwrap().to_string();
        let undo = "ALTER TABLE replies DROP COLUMN notified_at; PRAGMA user_version = 33;";
        ledger
            .connection
            .execute_batch(
                &[
                    crate::last_step::UNDO,
                    crate::waits::UNDO,
                    crate::failures::UNDO,
                    crate::topics::UNDO,
                    crate::away::UNDO,
                    crate::limits::UNDO,
                    crate::usage::UNDO,
                    crate::changes::UNDO,
                    crate::pause::UNDO,
                    crate::quotes::INSTRUCTION_UNDO,
                    crate::delivery::UNDO,
                    crate::resume::UNDO,
                    crate::claude::UNDO,
                    undo,
                ]
                .concat(),
            )
            .unwrap();
        drop(ledger);
        let mut ledger = Ledger::open(std::path::Path::new(&path)).unwrap();
        assert_eq!(ledger.quiet_replies().unwrap(), []);
        assert_eq!(ledger.unseen_reply_ids().unwrap().len(), 1);
        ledger.say(session, instruction, &with("After", &[], None), 4).unwrap();
        assert_eq!(ledger.quiet_replies().unwrap()[0].text, "After");
    }

    #[test]
    fn replies_go_with_their_work() {
        let (_directory, mut ledger, _, _) = building();
        let single = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(single, std::path::Path::new("/w"), 1).unwrap();
        ledger.instruct(single, "Sort", &[], "a", 2).unwrap().unwrap();
        let instruction = ledger.told().unwrap()[0].id;
        let page = ledger.add_document(single, "Page", PAGE_BODY, 3).unwrap();
        ledger.say(session, instruction, &with("Done", &[page], None), 3).unwrap();
        ledger.remove_work(single, 4).unwrap();
        assert!(ledger.reply_of_document(page).unwrap().is_none());
        instruct(&mut ledger, "a");
        assert!(replies(&ledger).is_empty(), "the app may send the same number again");
    }

    #[test]
    fn update_asks_for_no_reply_to_what_was_read_before() {
        let (_directory, mut ledger, session, _) = building();
        instruct(&mut ledger, "a");
        ledger.read_inbox(session, 3).unwrap();
        let waiting = instruct(&mut ledger, "b");
        let path = ledger.connection.path().unwrap().to_string();
        ledger
            .connection
            .execute_batch(&format!(
                "{} {} {} {} {} {} {} {} {} {} {} {} {} {UNDO} PRAGMA user_version = 31;",
                crate::last_step::UNDO,
                crate::waits::UNDO,
                crate::failures::UNDO,
                crate::topics::UNDO,
                crate::away::UNDO,
                crate::limits::UNDO,
                crate::usage::UNDO,
                crate::changes::UNDO,
                crate::pause::UNDO,
                crate::quotes::INSTRUCTION_UNDO,
                crate::delivery::UNDO,
                crate::resume::UNDO,
                crate::claude::UNDO
            ))
            .unwrap();
        drop(ledger);
        let mut ledger = Ledger::open(std::path::Path::new(&path)).unwrap();
        ledger.read_inbox(session, 4).unwrap();
        assert_eq!(ledger.take_unanswered(session).unwrap(), [waiting]);
    }
}
