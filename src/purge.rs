//! Forgets the content that nobody needs any more. The rows stay: they say that something was there, and what is told
//! once is known by its `source_id`.
use rusqlite::{Connection, params};

use crate::ledger::DeliveryKind;
use crate::projects::WorkKind;

pub(crate) const LIFETIME_MS: i64 = 14 * 86_400_000;

/// `is_purged` tells what lost its content from what never had any.
pub(crate) const CHANGES: &str = "
ALTER TABLE deliveries ADD COLUMN is_purged INTEGER NOT NULL DEFAULT 0;
ALTER TABLE documents ADD COLUMN is_purged INTEGER NOT NULL DEFAULT 0;
";

/// Runs in the transaction of the caller. Nothing brings the content back, so both conditions name what may go.
pub(crate) fn purge(connection: &Connection, now: i64) -> rusqlite::Result<()> {
    let limit = now - LIFETIME_MS;
    // Without `handled_at`, the turn that read it still goes on, or its tab closed and the next agent reads it again.
    connection.execute(
        "UPDATE deliveries SET detail = '', quote = NULL, is_purged = 1
         WHERE kind = ?2 AND read_at <= ?1 AND handled_at IS NOT NULL AND (detail <> '' OR quote IS NOT NULL)",
        params![limit, serde_json::to_string(&DeliveryKind::Told).expect("a word")],
    )?;
    // A build can end long before its project, which still shows its documents. The user may not have read a lesson yet.
    connection.execute(
        "UPDATE documents SET body = x'', is_purged = 1
         WHERE NOT is_purged AND work IN (
             SELECT works.id FROM works JOIN works AS home ON home.id = ifnull(works.project, works.id)
             WHERE home.kind <> ?2 AND (home.removed_at <= ?1 OR home.closed_at <= ?1))
         AND NOT EXISTS (SELECT 1 FROM questions WHERE questions.id = documents.question AND state = 'unread')",
        params![limit, WorkKind::Concierge],
    )?;
    // The rows of a removed work have gone with it.
    for table in [
        "task_changes WHERE task IN (SELECT tasks.id FROM tasks JOIN works ON works.id = work",
        "pull_changes WHERE (repo, number) IN (SELECT repo, number FROM pulls JOIN works ON works.id = work",
    ] {
        connection.execute(&format!("DELETE FROM {table} WHERE closed_at <= ?1)"), [limit])?;
    }
    connection.execute(
        "DELETE FROM subagents WHERE session IN (SELECT sessions.id FROM sessions JOIN works ON works.id = work
             WHERE closed_at <= ?1 OR removed_at <= ?1)",
        [limit],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::Message;
    use crate::documents::Media;
    use crate::ledger::Ledger;
    use crate::questions::{Depth, about_lesson};
    use crate::replies::NewReply;
    use crate::store::Store;
    use std::path::Path;

    const PAGE: &[u8] = b"<!doctype html><p>Hello";
    const PROJECT: i64 = 1;
    const BUILD: i64 = 2;

    /// The project with its build, as the service has them: two connections to one database.
    struct Scene {
        _directory: tempfile::TempDir,
        store: Store,
        ledger: Ledger,
        project_session: i64,
        build_session: i64,
    }

    fn scene() -> Scene {
        let (directory, ledger, project_session, build_session) = crate::build::tests::building();
        let path = ledger.connection.path().unwrap().to_string();
        let store = Store::open(Path::new(&path)).unwrap();
        Scene { _directory: directory, store, ledger, project_session, build_session }
    }

    impl Scene {
        fn tell(&mut self, text: &str) {
            let message = Message {
                text: text.into(),
                user_request: Some("Sort it".into()),
                is_spec_change: Some(false),
                ..Message::default()
            };
            self.ledger.tell(self.project_session, &message, 1).unwrap();
        }

        fn texts(&self) -> Vec<(String, bool)> {
            self.ledger.told().unwrap().into_iter().map(|told| (told.text, told.is_purged)).collect()
        }

        /// Every row, to see that nothing else changes.
        fn deliveries(&self) -> Vec<String> {
            let sql = "SELECT json_array(id, source_id, work, kind, detail, created_at, read_at, sender, user_request)
                       FROM deliveries ORDER BY id";
            let mut statement = self.ledger.connection.prepare(sql).unwrap();
            statement.query_map([], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
        }

        fn body(&self, document: i64) -> Vec<u8> {
            self.ledger.document(document).unwrap().unwrap().1
        }
    }

    #[test]
    fn told_text_goes_14_days_after_it_was_read() {
        let mut scene = scene();
        scene.ledger.read_inbox(scene.build_session, 1).unwrap();
        scene.ledger.finish_told(scene.build_session, 1).unwrap();
        scene.tell("Use CSV");
        scene.ledger.read_inbox(scene.build_session, 10).unwrap();
        scene.ledger.finish_told(scene.build_session, 20).unwrap();
        let before = scene.ledger.told().unwrap();

        scene.store.purge(10 + LIFETIME_MS - 1).unwrap();
        assert_eq!(scene.texts()[0], ("Use CSV".into(), false));
        scene.store.purge(10 + LIFETIME_MS).unwrap();
        let after = scene.ledger.told().unwrap();
        let mut expected = before[0].clone();
        (expected.text, expected.is_purged) = (String::new(), true);
        assert_eq!(after[0], expected, "the sender, the time and the words of the user stay");

        let rows = scene.deliveries();
        scene.store.purge(20 + LIFETIME_MS).unwrap();
        assert_eq!(scene.deliveries(), rows);
    }

    /// An agent or somebody outside wrote it, like the text of what agents tell each other.
    #[test]
    fn quote_of_an_instruction_goes_and_the_words_of_the_user_stay() {
        use crate::build::Instruction;
        use crate::quotes::tests::quote;
        let mut scene = scene();
        let (marked, text) = (quote("Exports"), "What?");
        let instruction = Instruction { text, quote: Some(&marked), ..Instruction::default() };
        scene.ledger.instruct_with(PROJECT, &instruction, "a", 1).unwrap().unwrap();
        let topic = scene.ledger.topics(PROJECT).unwrap().remove(0);
        scene.ledger.shelve_topic(topic.id, topic.last_instruction, topic.last_reply, 2).unwrap();
        scene.ledger.read_inbox(scene.project_session, 10).unwrap();
        scene.ledger.finish_news(scene.project_session, 20).unwrap();
        scene.store.purge(10 + LIFETIME_MS - 1).unwrap();
        assert_eq!(scene.ledger.told().unwrap()[0].quote, Some(Box::new(marked)));
        scene.store.purge(10 + LIFETIME_MS).unwrap();
        let told = scene.ledger.told().unwrap().remove(0);
        assert_eq!((told.quote, told.is_purged, told.user_request.as_deref()), (None, true, Some(text)));
        assert!(scene.ledger.topics(PROJECT).unwrap()[0].is_shelved, "its thread stays put away");
    }

    #[test]
    fn told_text_stays_until_the_turn_that_read_it_ends() {
        let mut scene = scene();
        scene.ledger.read_inbox(scene.build_session, 1).unwrap();
        scene.ledger.finish_told(scene.build_session, 1).unwrap();
        scene.tell("Read, in a turn that goes on");
        scene.ledger.read_inbox(scene.build_session, 10).unwrap();
        scene.tell("Unread");
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        let kept = [("Unread".to_string(), false), ("Read, in a turn that goes on".to_string(), false)];
        assert_eq!(scene.texts()[..2], kept);
        scene.ledger.finish_told(scene.build_session, 20).unwrap();
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        assert_eq!(scene.texts()[..2], [("Unread".into(), false), (String::new(), true)]);
    }

    #[test]
    fn other_deliveries_and_empty_ones_stay_as_they_are() {
        let mut scene = scene();
        scene.ledger.instruct(PROJECT, "Sort it", &[], "one", 1).unwrap().unwrap();
        let sql = "INSERT INTO deliveries (source_id, work, kind, detail, created_at, read_at, handled_at)
                   VALUES ('e', 1, '\"event\"', 'Beta', 1, 2, 3), ('r', 1, '\"resume\"', 'Go on', 1, 2, 3)";
        scene.ledger.connection.execute(sql, []).unwrap();
        scene.ledger.read_inbox(scene.project_session, 2).unwrap();
        scene.ledger.finish_news(scene.project_session, 3).unwrap();
        let rows = scene.deliveries();
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        assert_eq!(scene.deliveries(), rows);
        let told = scene.ledger.told().unwrap();
        assert!(told.iter().any(|told| told.is_from_user && !told.is_purged), "it never had a text of its own");
    }

    #[test]
    fn purged_message_is_not_told_again() {
        let mut scene = scene();
        scene.tell("Use CSV");
        scene.ledger.read_inbox(scene.build_session, 1).unwrap();
        scene.ledger.finish_told(scene.build_session, 1).unwrap();
        scene.store.purge(1 + LIFETIME_MS).unwrap();
        let rows = scene.deliveries();
        let again = "INSERT INTO deliveries (source_id, work, kind, detail, created_at)
                     SELECT source_id, work, kind, 'Use CSV', 5 FROM deliveries WHERE is_purged
                     ON CONFLICT (source_id) DO NOTHING";
        assert_eq!(scene.ledger.connection.execute(again, []).unwrap(), 0);
        assert_eq!(scene.deliveries(), rows);
        assert!(scene.ledger.read_inbox(scene.build_session, 6).unwrap().is_empty());
    }

    #[test]
    fn documents_go_14_days_after_their_project_was_removed() {
        let mut scene = scene();
        let single = scene.ledger.add_work("Label", 1).unwrap();
        let other = scene.ledger.add_project("Import", "All", &[], crate::questions::Author::User, 1).unwrap();
        let [of_project, of_build, of_single, of_other] =
            [PROJECT, BUILD, single, other].map(|work| scene.ledger.add_document(work, "Page", PAGE, 1).unwrap());
        let lesson = about_lesson(Depth::Must, "Expires".into(), "Text".into(), "Users see it".into());
        let lesson = scene.ledger.ask_with(BUILD, &lesson, &[of_build], 2).unwrap();
        scene.ledger.mark_lesson_read(lesson, 3).unwrap();
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        assert_eq!(scene.body(of_project), PAGE, "the project goes on");

        scene.ledger.remove_work(PROJECT, 10).unwrap();
        scene.ledger.remove_work(single, 10).unwrap();
        scene.store.purge(10 + LIFETIME_MS - 1).unwrap();
        assert_eq!((scene.body(of_project), scene.body(of_build)), (PAGE.to_vec(), PAGE.to_vec()));
        for _ in 0..2 {
            scene.store.purge(10 + LIFETIME_MS).unwrap();
            for document in [of_project, of_build, of_single] {
                let (media, body) = scene.ledger.document(document).unwrap().unwrap();
                assert_eq!(media, Media::Html);
                assert!(String::from_utf8(body).unwrap().contains("14 日"));
            }
            assert_eq!(scene.body(of_other), PAGE);
        }
        let stored = scene.ledger.question(lesson).unwrap().unwrap();
        assert_eq!((stored.documents[0].title.as_str(), stored.documents[0].is_purged), ("Page", true));
        assert_eq!(stored.content.background, "Text");
    }

    #[test]
    fn documents_of_a_removed_build_stay_while_its_project_goes_on() {
        let mut scene = scene();
        let document = scene.ledger.add_document(BUILD, "Page", PAGE, 1).unwrap();
        scene.ledger.remove_work(BUILD, 10).unwrap();
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        assert_eq!(scene.body(document), PAGE);
    }

    #[test]
    fn documents_go_14_days_after_the_last_end() {
        let mut scene = scene();
        let single = scene.ledger.add_work("Label", 1).unwrap();
        let concierge = scene.ledger.start_concierge(1).unwrap();
        let [of_project, of_build, of_single, of_concierge] =
            [PROJECT, BUILD, single, concierge].map(|work| scene.ledger.add_document(work, "Page", PAGE, 1).unwrap());
        scene.ledger.instruct(PROJECT, "Sort", &[], "a", 2).unwrap().unwrap();
        let instruction = scene.ledger.told().unwrap()[0].id;
        let reply = NewReply {
            text: "Done",
            panels: &[],
            documents: &[of_project],
            question: None,
            thread_title: None,
            range_card: None,
        };
        scene.ledger.say(scene.project_session, instruction, &reply, 3).unwrap();
        for work in [PROJECT, single] {
            scene.ledger.close_work(work, 10).unwrap().unwrap();
        }
        scene.store.purge(10 + LIFETIME_MS - 1).unwrap();
        scene.ledger.reopen_work(PROJECT, 20).unwrap().unwrap();
        scene.store.purge(10 + LIFETIME_MS).unwrap();
        assert_ne!(scene.body(of_single), PAGE);
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        assert_eq!((scene.body(of_project), scene.body(of_build)), (PAGE.to_vec(), PAGE.to_vec()), "it goes on");
        scene.ledger.close_work(PROJECT, 100 * LIFETIME_MS).unwrap().unwrap();
        scene.store.purge(101 * LIFETIME_MS - 1).unwrap();
        assert_eq!(scene.body(of_project), PAGE);
        scene.store.purge(101 * LIFETIME_MS).unwrap();
        assert!(scene.body(of_project) != PAGE && scene.body(of_build) != PAGE);
        assert_eq!(scene.body(of_concierge), PAGE);
    }

    #[test]
    fn document_of_a_lesson_stays_until_the_user_has_read_it() {
        let mut scene = scene();
        let document = scene.ledger.add_document(BUILD, "Page", PAGE, 1).unwrap();
        let lesson = about_lesson(Depth::Must, "Expires".into(), "Text".into(), "Users see it".into());
        let lesson = scene.ledger.ask_with(BUILD, &lesson, &[document], 2).unwrap();
        scene.ledger.close_work(PROJECT, 10).unwrap().unwrap();
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        assert_eq!(scene.body(document), PAGE);
        scene.ledger.mark_lesson_read(lesson, 20).unwrap();
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        assert_ne!(scene.body(document), PAGE);
    }

    #[test]
    fn failed_purge_changes_nothing() {
        let mut scene = scene();
        scene.tell("Use CSV");
        scene.ledger.read_inbox(scene.build_session, 1).unwrap();
        scene.ledger.finish_told(scene.build_session, 1).unwrap();
        let other = scene.ledger.add_project("Import", "All", &[], crate::questions::Author::User, 1).unwrap();
        let document = scene.ledger.add_document(other, "Page", PAGE, 1).unwrap();
        scene.ledger.remove_work(other, 1).unwrap();
        let events = "INSERT INTO events (source_id, item_key, source, level, kind, actor, title, summary, target,
                          occurred_at, unclassified, resolved_at)
                      VALUES ('1', 'k', 'github', 'info', 'comment', 'alice', 't', '', 'u', 1, 0, 1)";
        scene.ledger.connection.execute(events, []).unwrap();
        let fail = "CREATE TRIGGER fail BEFORE UPDATE ON documents BEGIN SELECT raise(ABORT, 'full'); END";
        scene.ledger.connection.execute_batch(fail).unwrap();
        let rows = scene.deliveries();
        assert!(scene.store.purge(100 * LIFETIME_MS).is_err());
        assert_eq!(scene.deliveries(), rows);
        assert_eq!(scene.body(document), PAGE);
        let count = |scene: &Scene| -> i64 {
            scene.ledger.connection.query_row("SELECT count(*) FROM events", [], |row| row.get(0)).unwrap()
        };
        assert_eq!(count(&scene), 1);
        scene.ledger.connection.execute_batch("DROP TRIGGER fail").unwrap();
        scene.store.purge(100 * LIFETIME_MS).unwrap();
        assert_eq!((count(&scene), scene.texts()[0].1), (0, true));
    }
}
