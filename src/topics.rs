//! The threads into which the user splits what they talk about with one agent. A reply is in that of its instruction.
//! The page calls them スレッド and the agents hear of a `thread`. `threads` in the database are those with other people.
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::build::INSTRUCTION;
use crate::ledger::Ledger;

/// All that was said before goes into one thread for each agent, which keeps its name.
pub(crate) const CHANGES: &str = "
CREATE TABLE topics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work INTEGER NOT NULL REFERENCES works (id),
    title TEXT NOT NULL,
    is_named INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
ALTER TABLE deliveries ADD COLUMN topic INTEGER;
CREATE INDEX deliveries_of_topic ON deliveries (topic);
INSERT INTO topics (work, title, is_named, created_at)
    SELECT work, 'これまでの会話', 1, min(created_at) FROM deliveries WHERE is_from_user GROUP BY work;
UPDATE deliveries SET topic = (SELECT id FROM topics WHERE topics.work = deliveries.work) WHERE is_from_user;
";

/// The last instruction and the last reply that the user saw in a thread when they put it away. What comes later brings
/// the thread back, so nothing gets lost that arrives at the same moment.
pub(crate) const SHELF_CHANGES: &str = "
ALTER TABLE topics ADD COLUMN shelved_instruction INTEGER;
ALTER TABLE topics ADD COLUMN shelved_reply INTEGER;
";

/// Whether a row of `topics` is put away.
pub(crate) const IS_SHELVED: &str = "(shelved_instruction IS NOT NULL
    AND NOT EXISTS (SELECT 1 FROM deliveries AS later WHERE later.topic = topics.id AND later.id > shelved_instruction)
    AND NOT EXISTS (SELECT 1 FROM replies AS later JOIN deliveries AS its ON its.source_id = later.instruction
                    WHERE its.topic = topics.id AND later.id > shelved_reply))";

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str =
    "DROP INDEX deliveries_of_topic; ALTER TABLE deliveries DROP COLUMN topic; DROP TABLE topics;";

/// In characters.
const MAX_TITLE: usize = 40;
const MAX_START: usize = 100;
const MAX_EARLIER_TEXT: usize = 300;
const MAX_EARLIER: usize = 6;

/// Which thread an instruction goes on with. The page does not learn the number of one that it has just begun, but it
/// knows what it called the first instruction in it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopicRef {
    Id(i64),
    BegunWith(String),
}

/// The last instruction of a thread, while it has no answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Unanswered {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub is_read: bool,
}

/// A thread in the list of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Topic {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub title: String,
    /// The start of what was said last.
    pub last: String,
    pub is_last_from_user: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
    /// How many of the replies in it the user has not seen.
    #[cfg_attr(test, ts(type = "number"))]
    pub unseen: i64,
    pub unanswered: Option<Unanswered>,
    pub is_shelved: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_instruction: i64,
    /// 0 without a reply.
    #[cfg_attr(test, ts(type = "number"))]
    pub last_reply: i64,
}

/// What was said in a thread before, for an agent that may have forgotten it or never knew.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Earlier {
    pub from: &'static str,
    pub text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_cut: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_pictures: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_quote: bool,
    /// None for a reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_answered: Option<bool>,
    pub at: i64,
}

/// The thread of an instruction, for the agent that gets it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicContext {
    pub id: i64,
    pub title: String,
    /// Whether an agent has given the title, or the thread has one that stays.
    pub is_named: bool,
    /// The latest ones before the instruction, the earliest first.
    pub earlier: Vec<Earlier>,
    /// How many came before those.
    pub left: usize,
}

/// The first `limit` characters on one line, and whether there are more.
fn start_of(text: &str, limit: usize) -> (String, bool) {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let is_cut = line.chars().count() > limit;
    (line.chars().take(limit).collect(), is_cut)
}

fn shortened(text: &str, limit: usize) -> String {
    let (start, is_cut) = start_of(text, limit);
    match (start.is_empty(), is_cut) {
        (true, _) => "画像".into(),
        (_, true) => format!("{start}…"),
        (_, false) => start,
    }
}

/// None when the work has no such thread.
pub(crate) fn find(connection: &Connection, work: i64, topic: &TopicRef) -> Result<Option<i64>> {
    let found = match topic {
        TopicRef::Id(id) => {
            connection.query_row("SELECT id FROM topics WHERE id = ?1 AND work = ?2", [*id, work], |row| row.get(0))
        }
        TopicRef::BegunWith(page_id) => connection.query_row(
            "SELECT topic FROM deliveries WHERE source_id = ?1 AND work = ?2 AND topic IS NOT NULL",
            params![format!("{INSTRUCTION}{page_id}"), work],
            |row| row.get(0),
        ),
    };
    Ok(found.optional()?)
}

/// `text` is the first instruction in it.
pub(crate) fn begin(connection: &Connection, work: i64, text: &str, now: i64) -> Result<i64> {
    let sql = "INSERT INTO topics (work, title, is_named, created_at) VALUES (?1, ?2, 0, ?3)";
    connection.execute(sql, params![work, shortened(text, MAX_TITLE), now])?;
    Ok(connection.last_insert_rowid())
}

/// Names the thread of an instruction, unless it has a name already. The user looks for the one that they know.
pub(crate) fn name(connection: &Connection, instruction: &str, title: &str) -> Result<()> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE || title.contains(char::is_control) {
        bail!("thread_title is one line of up to {MAX_TITLE} characters");
    }
    connection.execute(
        "UPDATE topics SET title = ?2, is_named = 1
         WHERE NOT is_named AND id = (SELECT topic FROM deliveries WHERE source_id = ?1)",
        [instruction, title],
    )?;
    Ok(())
}

pub(crate) fn forget(connection: &Connection, work: i64) -> Result<()> {
    connection.execute("DELETE FROM topics WHERE work = ?1", [work])?;
    Ok(())
}

impl Ledger {
    /// The ones with an agent, the one with the latest word first.
    pub fn topics(&self, work: i64) -> Result<Vec<Topic>> {
        // SQLite takes the other columns from the row that has the maximum.
        let sql = format!(
            "WITH said AS (
                 SELECT topic, user_request AS text, created_at AS at, 0 AS is_reply, 0 AS is_unseen, 0 AS reply
                 FROM deliveries WHERE work = ?1 AND topic IS NOT NULL
                 UNION ALL
                 SELECT topic, text, replies.created_at, 1, seen_at IS NULL, replies.id
                 FROM replies JOIN deliveries ON source_id = instruction WHERE replies.work = ?1
             ), latest AS (
                 SELECT topic, max(deliveries.id) AS id, read_at IS NOT NULL AS is_read,
                     EXISTS (SELECT 1 FROM replies WHERE instruction = source_id) AS is_answered
                 FROM deliveries WHERE work = ?1 AND topic IS NOT NULL GROUP BY topic
             )
             SELECT topics.id, title, text, is_reply, at, sum(is_unseen), latest.id, is_read, is_answered,
                 max(at * 2 + is_reply) AS place, {IS_SHELVED},
                 (SELECT max(reply) FROM said AS one WHERE one.topic = topics.id)
             FROM topics JOIN said ON said.topic = topics.id JOIN latest ON latest.topic = topics.id
             GROUP BY topics.id ORDER BY place DESC, topics.id DESC"
        );
        let mut statement = self.connection.prepare_cached(&sql)?;
        let rows = statement.query_map([work], |row| {
            let unanswered = Unanswered { id: row.get(6)?, is_read: row.get(7)? };
            Ok(Topic {
                id: row.get(0)?,
                title: row.get(1)?,
                last: shortened(&row.get::<_, Option<String>>(2)?.unwrap_or_default(), MAX_START),
                is_last_from_user: !row.get::<_, bool>(3)?,
                at: row.get(4)?,
                unseen: row.get(5)?,
                last_instruction: unanswered.id,
                unanswered: (!row.get::<_, bool>(8)?).then_some(unanswered),
                is_shelved: row.get(10)?,
                last_reply: row.get(11)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Puts a thread away. `instruction` and `reply` are the last ones that the page shows, which count as seen.
    pub fn shelve_topic(&mut self, topic: i64, instruction: i64, reply: i64, now: i64) -> Result<()> {
        let sql = "UPDATE topics SET shelved_instruction = ?2, shelved_reply = ?3 WHERE id = ?1";
        if self.connection.execute(sql, [topic, instruction, reply])? == 0 {
            bail!("no thread {topic}");
        }
        self.mark_replies_seen(topic, reply, now)
    }

    pub fn unshelve_topic(&mut self, topic: i64) -> Result<()> {
        let sql = "UPDATE topics SET shelved_instruction = NULL, shelved_reply = NULL WHERE id = ?1";
        self.connection.execute(sql, [topic])?;
        Ok(())
    }

    pub fn find_topic(&self, work: i64, topic: &TopicRef) -> Result<Option<i64>> {
        find(&self.connection, work, topic)
    }

    /// The thread, if it is with the agent of the session.
    pub fn topic_of(&self, session: i64, topic: i64) -> Result<String> {
        let sql = "SELECT title FROM topics JOIN sessions USING (work)
                   WHERE topics.id = ?1 AND sessions.id = ?2 AND ended_at IS NULL";
        let title = self.connection.query_row(sql, [topic, session], |row| row.get(0)).optional()?;
        title.with_context(|| format!("the user has no thread {topic} with you"))
    }

    /// What an agent needs to understand an instruction. What came in the same reading is news itself, so it is not among
    /// the earlier ones. A new agent gets an instruction again, with what the last one has answered to it.
    pub fn thread_of(&self, instruction: i64) -> Result<Option<TopicContext>> {
        let sql = "SELECT topics.id, title, is_named FROM deliveries JOIN topics ON topics.id = topic WHERE deliveries.id = ?1";
        let found = self
            .connection
            .query_row(sql, [instruction], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?;
        let Some((id, title, is_named)) = found else { return Ok(None) };
        let mut statement = self.connection.prepare_cached(
            "WITH earlier AS (
                 SELECT earlier.* FROM deliveries AS earlier JOIN deliveries AS this ON this.id = ?1
                 WHERE earlier.topic = this.topic AND earlier.id < this.id
                     AND earlier.read_at IS NOT NULL AND earlier.read_at IS NOT this.read_at
             )
             SELECT 'user', user_request, created_at, quote IS NOT NULL OR is_purged,
                 EXISTS (SELECT 1 FROM documents WHERE delivery = source_id),
                 EXISTS (SELECT 1 FROM replies WHERE instruction = source_id), id
             FROM earlier
             UNION ALL
             SELECT 'agent', text, created_at, 0, EXISTS (SELECT 1 FROM documents WHERE reply = replies.id), NULL, id
             FROM replies WHERE instruction IN
                 (SELECT source_id FROM earlier UNION SELECT source_id FROM deliveries WHERE id = ?1)
             ORDER BY 3, 1 DESC, 7",
        )?;
        let rows = statement.query_map([instruction], |row| {
            let is_reply = row.get::<_, String>(0)? == "agent";
            let text: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let is_cut = text.chars().count() > MAX_EARLIER_TEXT;
            Ok(Earlier {
                from: if is_reply { "you" } else { "user" },
                text: text.chars().take(MAX_EARLIER_TEXT).collect(),
                is_cut,
                has_quote: row.get(3)?,
                has_pictures: row.get(4)?,
                is_answered: row.get(5)?,
                at: row.get(2)?,
            })
        })?;
        let mut earlier: Vec<Earlier> = rows.collect::<rusqlite::Result<_>>()?;
        let left = earlier.len().saturating_sub(MAX_EARLIER);
        earlier.drain(..left);
        Ok(Some(TopicContext { id, title, is_named, earlier, left }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::build::{Instruction, Message};
    use crate::replies::{NewReply, Window};

    const PROJECT: i64 = 1;
    const BUILD: i64 = 2;

    fn with(text: &str) -> NewReply<'_> {
        NewReply { text, panels: &[], documents: &[], question: None, thread_title: None, range_card: None }
    }

    /// Returns the number of the instruction. `begun_with` is the id of the first one in the thread.
    fn write(ledger: &mut Ledger, text: &str, id: &str, begun_with: Option<&str>, now: i64) -> i64 {
        let topic = begun_with.map(|id| TopicRef::BegunWith(id.into()));
        let instruction = Instruction { text, topic: topic.as_ref(), ..Instruction::default() };
        ledger.instruct_with(PROJECT, &instruction, id, now).unwrap().unwrap();
        ledger.told().unwrap()[0].id
    }

    fn titles(ledger: &Ledger) -> Vec<String> {
        ledger.topics(PROJECT).unwrap().into_iter().map(|topic| topic.title).collect()
    }

    #[test]
    fn replies_stay_in_the_thread_of_their_instruction() {
        let (_directory, mut ledger, session, _) = building();
        let sort = write(&mut ledger, "Sort it", "a", None, 10);
        let export = write(&mut ledger, "Export it", "b", None, 11);
        ledger.read_inbox(session, 12).unwrap();
        ledger.say(session, sort, &with("Sorted"), 13).unwrap();
        ledger.say(session, export, &with("Exported"), 14).unwrap();
        let [second, first] = &ledger.topics(PROJECT).unwrap()[..] else { panic!("two threads") };
        assert_eq!((first.title.as_str(), first.last.as_str(), first.unseen, first.at), ("Sort it", "Sorted", 1, 13));
        assert_eq!((second.title.as_str(), second.last.as_str(), second.unseen), ("Export it", "Exported", 1));
        assert!(!first.is_last_from_user && first.unanswered.is_none());

        ledger.mark_replies_seen(second.id, i64::MAX, 15).unwrap();
        let unseen = ledger.topics(PROJECT).unwrap().iter().map(|topic| topic.unseen).collect::<Vec<_>>();
        assert_eq!(unseen, [0, 1], "the one that nobody has opened stays new");

        let more = write(&mut ledger, "And by date", "c", Some("a"), 16);
        let first = &ledger.topics(PROJECT).unwrap()[0];
        assert_eq!(
            (first.title.as_str(), first.last.as_str()),
            ("Sort it", "And by date"),
            "the latest word comes first"
        );
        assert_eq!(first.unanswered, Some(Unanswered { id: more, is_read: false }));
        let said = ledger.conversation(Window { topic: first.id, from: None, older: false }).unwrap().said;
        assert_eq!(said.len(), 3);
    }

    #[test]
    fn thread_stays_away_until_something_new_comes() {
        let (_directory, mut ledger, session, _) = building();
        let first = write(&mut ledger, "Sort it", "a", None, 10);
        write(&mut ledger, "Export it", "b", None, 11);
        ledger.read_inbox(session, 12).unwrap();
        ledger.say(session, first, &with("Sorted"), 13).unwrap();
        let look = |ledger: &Ledger| {
            let topics = ledger.topics(PROJECT).unwrap();
            topics.into_iter().find(|topic| topic.title == "Sort it").unwrap()
        };
        let shelve = |ledger: &mut Ledger, seen: &Topic| {
            ledger.shelve_topic(seen.id, seen.last_instruction, seen.last_reply, 14).unwrap();
        };
        let seen = look(&ledger);
        assert!(!seen.is_shelved && seen.unseen == 1);
        shelve(&mut ledger, &seen);
        let away = look(&ledger);
        assert_eq!((away.is_shelved, away.unseen, away.at), (true, 0, seen.at));
        assert_eq!(ledger.topics(PROJECT).unwrap().iter().filter(|topic| topic.is_shelved).count(), 1);
        ledger.unshelve_topic(seen.id).unwrap();
        assert!(!look(&ledger).is_shelved);

        // The page did not show this one when the user put the thread away.
        ledger.say(session, first, &with("Checked"), 15).unwrap();
        shelve(&mut ledger, &seen);
        assert_eq!((look(&ledger).is_shelved, look(&ledger).unseen), (false, 1));

        let seen = look(&ledger);
        shelve(&mut ledger, &seen);
        write(&mut ledger, "Go on", "c", Some("a"), 16);
        assert!(!look(&ledger).is_shelved, "the user goes on with it");

        // One without an answer yet comes back with it.
        let seen = look(&ledger);
        shelve(&mut ledger, &seen);
        assert!(look(&ledger).is_shelved && look(&ledger).unanswered.is_some());
        ledger.say(session, seen.last_instruction, &with("Done"), 17).unwrap();
        assert_eq!((look(&ledger).is_shelved, look(&ledger).unseen), (false, 1));
        assert!(ledger.shelve_topic(99, 1, 1, 18).is_err());
    }

    #[test]
    fn same_words_again_begin_no_second_thread() {
        let (_directory, mut ledger, ..) = building();
        for now in [10, 11] {
            write(&mut ledger, "Sort it", "a", None, now);
        }
        assert_eq!(titles(&ledger), ["Sort it"]);
        assert_eq!(ledger.told().unwrap().len(), 1);
    }

    #[test]
    fn threads_of_others_are_out_of_reach() {
        let (_directory, mut ledger, session, builder) = building();
        write(&mut ledger, "Sort it", "a", None, 10);
        let topic = ledger.topics(PROJECT).unwrap()[0].id;
        let other = ledger.add_work("Label", 1).unwrap();
        ledger.add_session(other, std::path::Path::new("/w"), 1).unwrap();
        for wanted in [TopicRef::Id(topic), TopicRef::BegunWith("a".into()), TopicRef::Id(99)] {
            let instruction = Instruction { text: "Go on", topic: Some(&wanted), ..Instruction::default() };
            assert!(ledger.instruct_with(other, &instruction, "b", 11).unwrap().is_err(), "{wanted:?}");
        }
        assert!(ledger.topics(other).unwrap().is_empty() && ledger.told().unwrap().len() == 1);
        assert!(ledger.topics(BUILD).unwrap().is_empty());
        assert_eq!(ledger.topic_of(session, topic).unwrap(), "Sort it");
        assert!(ledger.topic_of(builder, topic).is_err());
    }

    #[test]
    fn first_name_from_the_agent_stays() {
        let (_directory, mut ledger, session, _) = building();
        let long = format!("{}\n  second line", "a".repeat(MAX_TITLE));
        let instruction = write(&mut ledger, &long, "a", None, 10);
        assert_eq!(titles(&ledger), [format!("{}…", "a".repeat(MAX_TITLE))]);
        for title in [" ", "two\nlines", &"a".repeat(MAX_TITLE + 1)] {
            assert!(
                ledger.say(session, instruction, &NewReply { thread_title: Some(title), ..with("Yes") }, 11).is_err()
            );
        }
        assert!(ledger.topics(PROJECT).unwrap()[0].is_last_from_user, "nothing of a failed reply stays");
        for title in ["Order of the list", "Something else"] {
            ledger.say(session, instruction, &NewReply { thread_title: Some(title), ..with("Yes") }, 12).unwrap();
        }
        assert_eq!(titles(&ledger), ["Order of the list"]);
    }

    #[test]
    fn agent_hears_what_came_before_in_the_thread() {
        let (_directory, mut ledger, session, _) = building();
        let first = write(&mut ledger, "Sort it by name or by date?", "a", None, 10);
        write(&mut ledger, "Export it", "b", None, 11);
        ledger.read_inbox(session, 12).unwrap();
        ledger.say(session, first, &with("By date"), 13).unwrap();
        write(&mut ledger, "Not answered", "c", Some("a"), 14);
        ledger.read_inbox(session, 15).unwrap();
        write(&mut ledger, "In the same reading", "d", Some("a"), 16);
        let last = write(&mut ledger, "Go ahead", "e", Some("a"), 17);
        ledger.read_inbox(session, 18).unwrap();
        let thread = ledger.thread_of(last).unwrap().unwrap();
        let earlier: Vec<_> = thread.earlier.iter().map(|one| (one.from, one.text.as_str(), one.is_answered)).collect();
        assert_eq!(
            earlier,
            [
                ("user", "Sort it by name or by date?", Some(true)),
                ("you", "By date", None),
                ("user", "Not answered", Some(false))
            ]
        );
        assert_eq!((thread.title.as_str(), thread.is_named, thread.left), ("Sort it by name or by date?", false, 0));

        for at in 0..8 {
            ledger.say(session, last, &with(&"b".repeat(400)), 20 + at).unwrap();
        }
        let thread = ledger.thread_of(last).unwrap().unwrap();
        assert_eq!((thread.earlier.len(), thread.left), (MAX_EARLIER, 5));
        assert!(thread.earlier[0].is_cut && thread.earlier[0].text.len() == MAX_EARLIER_TEXT);
    }

    #[test]
    fn earlier_talks_become_one_thread_each() {
        let (_directory, mut ledger, session, builder) = building();
        let first = write(&mut ledger, "Sort it", "a", None, 10);
        write(&mut ledger, "Export it", "b", None, 11);
        ledger.tell(builder, &Message { text: "News".into(), ..Message::default() }, 12).unwrap();
        ledger.say(session, first, &with("Sorted"), 13).unwrap();
        let sorting = ledger.find_topic(PROJECT, &TopicRef::BegunWith("a".into())).unwrap().unwrap();
        ledger.mark_replies_seen(sorting, i64::MAX, 14).unwrap();
        ledger.say(session, first, &with("Checked"), 15).unwrap();
        let other = ledger.add_work("Label", 1).unwrap();
        ledger.add_session(other, std::path::Path::new("/w"), 1).unwrap();
        let instruction = Instruction { text: "Label it", ..Instruction::default() };
        ledger.instruct_with(other, &instruction, "o", 12).unwrap().unwrap();
        let path = ledger.connection.path().unwrap().to_string();
        ledger
            .connection
            .execute_batch(&format!(
                "{} {} {} {UNDO} PRAGMA user_version = 43;",
                crate::last_step::UNDO,
                crate::waits::UNDO,
                crate::failures::UNDO
            ))
            .unwrap();
        drop(ledger);
        let mut ledger = Ledger::open(std::path::Path::new(&path)).unwrap();
        let topics = ledger.topics(PROJECT).unwrap();
        let [topic] = &topics[..] else { panic!("one thread") };
        assert_eq!((topic.title.as_str(), topic.unseen), ("これまでの会話", 1), "what the user has seen stays seen");
        let all = ledger.conversation(Window { topic: topic.id, from: None, older: false }).unwrap();
        assert_eq!(all.said.len(), 4, "what agents told each other is no part of it");
        let [theirs] = &ledger.topics(other).unwrap()[..] else { panic!("one thread") };
        assert_eq!((theirs.title.as_str(), theirs.last.as_str()), ("これまでの会話", "Label it"));
        ledger.say(session, first, &NewReply { thread_title: Some("Order"), ..with("More") }, 16).unwrap();
        write(&mut ledger, "Go on", "c", Some("a"), 17);
        assert_eq!(titles(&ledger), ["これまでの会話"]);
    }

    #[test]
    fn threads_go_with_their_work() {
        let (_directory, mut ledger, ..) = building();
        let single = ledger.add_work("Label", 1).unwrap();
        ledger.add_session(single, std::path::Path::new("/w"), 1).unwrap();
        ledger.instruct(single, "Sort", &[], "a", 2).unwrap().unwrap();
        ledger.remove_work(single, 3).unwrap();
        let left: i64 = ledger.connection.query_row("SELECT count(*) FROM topics", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}
