//! Pictures that the user pastes next to their words: into an answer, a question to an agent or an instruction.
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use crate::documents::{self, DocumentRef, MAX_BYTES, Media};
use crate::ledger::Ledger;
use crate::questions::word;

/// `delivery` is the `source_id` of what brought the picture to an agent, for an answer or an instruction. The number
/// of a delivery would not do, because it can come again after a work is removed.
pub(crate) const CHANGES: &str = "
ALTER TABLE documents ADD COLUMN delivery TEXT;
CREATE INDEX documents_of_delivery ON documents (delivery);
";

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "DROP INDEX documents_of_delivery; ALTER TABLE documents DROP COLUMN delivery;";

/// How many can go out at once. `web/src/pictures.ts` has the same number.
pub(crate) const MAX_COUNT: usize = 5;

/// Why the service does not take the pictures.
pub(crate) fn problem(pictures: &[Vec<u8>]) -> Option<&'static str> {
    if pictures.len() > MAX_COUNT {
        return Some("一度に送れる画像は 5 枚までです");
    }
    pictures.iter().find_map(|picture| {
        if picture.len() > MAX_BYTES {
            Some("画像は 1 枚 5 MB までです")
        } else if !matches!(Media::of(picture), Ok(Media::Png | Media::Jpeg)) {
            Some("送れる画像は PNG と JPEG だけです")
        } else {
            None
        }
    })
}

/// The part of a picture that the user marked, with an instruction that was just delivered.
pub(crate) fn add_part_to_delivery(connection: &Connection, source_id: &str, part: &[u8], now: i64) -> Result<()> {
    add_titled(connection, source_id, documents::PART, part, now)
}

fn title(at: usize, count: usize) -> String {
    if count == 1 { "貼り付けた画像".into() } else { format!("貼り付けた画像 {}", at + 1) }
}

/// Stores them with a message of the user.
pub(crate) fn add_to_message(
    connection: &Connection,
    question: i64,
    message: i64,
    pictures: &[Vec<u8>],
    now: i64,
) -> Result<()> {
    for (at, picture) in pictures.iter().enumerate() {
        documents::add_picture(connection, question, message, &title(at, pictures.len()), picture, now)?;
    }
    Ok(())
}

/// Stores them with an answer or an instruction, which has just been delivered.
pub(crate) fn add_to_delivery(connection: &Connection, source_id: &str, pictures: &[Vec<u8>], now: i64) -> Result<()> {
    for (at, picture) in pictures.iter().enumerate() {
        add_titled(connection, source_id, &title(at, pictures.len()), picture, now)?;
    }
    Ok(())
}

fn add_titled(connection: &Connection, source_id: &str, title: &str, picture: &[u8], now: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO documents (work, question, delivery, title, media, body, created_at)
         SELECT work, question, source_id, ?2, ?3, ?4, ?5 FROM deliveries WHERE source_id = ?1",
        params![source_id, title, word(&Media::of(picture)?)?, picture, now],
    )?;
    Ok(())
}

/// What came with the answer to a question.
pub(crate) fn of_answer(connection: &Connection, question: i64) -> Result<Vec<DocumentRef>> {
    documents::among(connection, "question = ?1 AND delivery IS NOT NULL", [question])
}

/// What came with an instruction. `delivery` is its number.
pub(crate) fn of_instruction(connection: &Connection, delivery: i64) -> Result<Vec<DocumentRef>> {
    documents::among(connection, "delivery = (SELECT source_id FROM deliveries WHERE id = ?1)", [delivery])
}

impl Ledger {
    /// The pictures of the user that belong to what the delivery brings.
    pub fn pictures_of(&self, delivery: i64) -> Result<Vec<DocumentRef>> {
        let sql = "SELECT question, kind = '\"answered\"' FROM deliveries WHERE id = ?1";
        let row = self.connection.query_row(sql, [delivery], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        match row {
            // An answer that starts a build goes to the project and to the build.
            Some((Some(question), true)) => of_answer(&self.connection, question),
            Some((Some(question), false)) => {
                let is_brought = "question = ?1 AND 'comment:' || message =
                                  (SELECT source_id FROM deliveries WHERE id = ?2)";
                documents::among(&self.connection, is_brought, [question, delivery])
            }
            Some((None, _)) => of_instruction(&self.connection, delivery),
            None => Ok(vec![]),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::ledger::tests::ledger;
    use crate::ledger::{Delivery, DeliveryKind};
    use crate::questions::tests::{login, sorting};
    use crate::questions::{
        ACTION_DONE, Answer, BUILD_TO_QA, LOOK_MYSELF, NewQuestion, PromptAnswer, QuestionKind, Refused, about_build,
    };
    use std::path::Path;

    pub(crate) const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    const JPEG: &[u8] = b"\xff\xd8\xff\xe0";

    fn with(choices: &[&str], text: &str) -> Answer {
        let choices = choices.iter().map(|choice| choice.to_string()).collect();
        Answer::Prompts(vec![PromptAnswer { choices, text: text.into() }])
    }

    fn scene() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        (directory, ledger, work, session)
    }

    fn one(ledger: &mut Ledger, session: i64, kind: DeliveryKind) -> Delivery {
        let news = ledger.read_inbox(session, 9).unwrap();
        news.into_iter().find(|one| one.kind == kind).unwrap()
    }

    #[test]
    fn only_a_few_small_pictures_are_taken() {
        let large = [PNG, &vec![0; MAX_BYTES + 1 - PNG.len()]].concat();
        for (pictures, is_fine) in [
            (vec![], true),
            (vec![PNG.to_vec(), JPEG.to_vec(), large[..MAX_BYTES].to_vec()], true),
            (vec![PNG.to_vec(); MAX_COUNT], true),
            (vec![PNG.to_vec(); MAX_COUNT + 1], false),
            (vec![large], false),
            (vec![PNG.to_vec(), b"<!doctype html><p>x".to_vec()], false),
            (vec![b"GIF89a".to_vec()], false),
            (vec![vec![]], false),
        ] {
            assert_eq!(
                problem(&pictures).is_none(),
                is_fine,
                "{:?}",
                pictures.iter().map(Vec::len).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn picture_alone_answers_a_question() {
        let (_directory, mut ledger, work, session) = scene();
        let shown = ledger.add_document(work, "Page", b"<!doctype html><p>x", 1).unwrap();
        let question = ledger.ask_with(work, &sorting(), &[shown], 2).unwrap();
        let answer = with(&[], " ");
        assert!(ledger.answer_all(question, &[question], &answer, &[], 3).unwrap().is_err());
        let bad = [PNG.to_vec(), b"plain".to_vec()];
        assert!(ledger.answer_all(question, &[question], &answer, &bad, 3).unwrap().is_err());
        ledger.answer_all(question, &[question], &answer, &[PNG.to_vec(), JPEG.to_vec()], 3).unwrap().unwrap();

        let stored = ledger.question(question).unwrap().unwrap();
        assert_eq!(stored.documents.iter().map(|one| one.id).collect::<Vec<_>>(), [shown], "it has its own place");
        let titles: Vec<_> = stored.pictures.iter().map(|one| (one.title.as_str(), one.media)).collect();
        assert_eq!(titles, [("貼り付けた画像 1", Media::Png), ("貼り付けた画像 2", Media::Jpeg)]);
        let news = one(&mut ledger, session, DeliveryKind::Answered);
        assert_eq!(ledger.pictures_of(news.id).unwrap(), stored.pictures);
        assert_eq!(ledger.document_for(session, stored.pictures[1].id).unwrap(), (Media::Jpeg, JPEG.to_vec()));
        assert_eq!(ledger.question_of_document(stored.pictures[0].id).unwrap(), Some(question));
    }

    #[test]
    fn answers_that_go_elsewhere_take_no_pictures() {
        let (_directory, mut ledger, _, session) = scene();
        let held = ledger.hold(session, &sorting(), 2).unwrap();
        let refused = ledger.answer_all(held, &[held], &with(&["Updated"], ""), &[PNG.to_vec()], 3).unwrap();
        assert!(matches!(refused, Err(Refused::Invalid(_))), "{refused:?}");
        let permission = NewQuestion { kind: QuestionKind::Permission, prompts: vec![], ..sorting() };
        let permission = ledger.hold(session, &permission, 2).unwrap();
        for answer in [Answer::Allow, Answer::Deny { reason: "No".into() }] {
            assert!(ledger.answer_all(permission, &[permission], &answer, &[PNG.to_vec()], 3).unwrap().is_err());
        }
        assert!(ledger.question(held).unwrap().unwrap().pictures.is_empty());
    }

    #[test]
    fn every_work_that_asked_for_the_same_can_read_the_picture() {
        let (_directory, mut ledger, work, session) = scene();
        let other = ledger.add_work("Other", 1).unwrap();
        let other_session = ledger.add_session(other, Path::new("/tmp"), 1).unwrap();
        let ask = NewQuestion { blocks: None, ..login("me@example.com") };
        let questions = [work, other].map(|work| ledger.ask_with(work, &ask, &[], 2).unwrap());
        ledger.answer_all(questions[0], &questions, &with(&[ACTION_DONE], ""), &[PNG.to_vec()], 3).unwrap().unwrap();
        let mut found = vec![];
        for session in [session, other_session] {
            let news = one(&mut ledger, session, DeliveryKind::Answered);
            let [picture] = ledger.pictures_of(news.id).unwrap().try_into().unwrap();
            assert_eq!(ledger.document_for(session, picture.id).unwrap().1, PNG);
            found.push(picture.id);
        }
        assert!(ledger.document_for(session, found[1]).is_err(), "each work has its own");
    }

    #[test]
    fn build_reads_the_picture_of_the_answer_that_started_it() {
        let (_directory, mut ledger) = ledger();
        let project = ledger.add_project("Exports", "Everyone", &[], crate::questions::Author::User, 1).unwrap();
        let plan = crate::questions::BuildPlan { cwd: "/w/app".into() };
        let ask = about_build(plan, "Decided".into(), String::new());
        let question = ledger.ask_to_build(project, &ask, 1).unwrap();
        ledger.answer_all(question, &[question], &with(&[BUILD_TO_QA], ""), &[PNG.to_vec()], 2).unwrap().unwrap();
        let sql = "SELECT id FROM sessions WHERE work = (SELECT id FROM works WHERE project = ?1)";
        let session = ledger.connection.query_row(sql, [project], |row| row.get(0)).unwrap();
        let news = one(&mut ledger, session, DeliveryKind::Answered);
        let [picture] = ledger.pictures_of(news.id).unwrap().try_into().unwrap();
        assert_eq!(ledger.document_for(session, picture.id).unwrap().1, PNG);
        let other = ledger.add_work("Other", 1).unwrap();
        let stranger = ledger.add_session(other, Path::new("/tmp"), 1).unwrap();
        assert!(ledger.document_for(stranger, picture.id).is_err());
    }

    #[test]
    fn picture_alone_starts_nothing_and_reaches_the_agent() {
        let (_directory, mut ledger) = ledger();
        let project = ledger.add_project("Exports", "Everyone", &[], crate::questions::Author::User, 1).unwrap();
        let session = ledger.add_session(project, Path::new("/tmp"), 1).unwrap();
        let build = about_build(crate::questions::BuildPlan { cwd: "/w/app".into() }, "Decided".into(), String::new());
        let build = ledger.ask_to_build(project, &build, 1).unwrap();
        let others = [QuestionKind::Stuck, QuestionKind::MergeFailed]
            .map(|kind| ledger.ask(project, &NewQuestion { kind, ..sorting() }, None, 1).unwrap().unwrap());
        for question in [build, others[0], others[1]] {
            ledger.answer_all(question, &[question], &with(&[], ""), &[PNG.to_vec()], 2).unwrap().unwrap();
            let news = one(&mut ledger, session, DeliveryKind::Answered);
            assert_eq!((news.question, ledger.pictures_of(news.id).unwrap().len()), (Some(question), 1));
        }
        let sql = "SELECT count(*) FROM works WHERE project = ?1";
        let builds: i64 = ledger.connection.query_row(sql, [project], |row| row.get(0)).unwrap();
        assert_eq!(builds, 0);
    }

    #[test]
    fn picture_is_something_to_read_where_a_choice_alone_is_not() {
        let (_directory, mut ledger, work, session) = scene();
        for kind in [QuestionKind::Stuck, QuestionKind::MergeFailed] {
            let mut ask = NewQuestion { kind, ..sorting() };
            ask.prompts[0].choices[0].label = LOOK_MYSELF.into();
            for (pictures, count) in [(vec![], 0), (vec![PNG.to_vec()], 1)] {
                let question = ledger.ask(work, &ask, None, 2).unwrap().unwrap();
                ledger.answer_all(question, &[question], &with(&[LOOK_MYSELF], ""), &pictures, 3).unwrap().unwrap();
                assert_eq!(ledger.read_inbox(session, 4).unwrap().len(), count, "{kind:?}");
                assert_eq!(ledger.question(question).unwrap().unwrap().pictures.len(), count);
            }
        }
    }

    #[test]
    fn question_to_an_agent_takes_pictures_besides_the_marked_part() {
        let (_directory, mut ledger, work, session) = scene();
        let question = ledger.ask_with(work, &sorting(), &[], 2).unwrap();
        assert!(ledger.comment_with(question, " ", None, None, &[], 3).unwrap().is_err());
        assert!(ledger.comment_with(question, "x", None, None, &[b"plain".to_vec()], 3).unwrap().is_err());
        ledger.comment_with(question, "", None, None, &[PNG.to_vec()], 3).unwrap().unwrap();
        let news = one(&mut ledger, session, DeliveryKind::Asked);
        assert_eq!(news.detail, "");
        let [picture] = ledger.pictures_of(news.id).unwrap().try_into().unwrap();
        assert_eq!(picture.title, "貼り付けた画像");
        let messages = ledger.question(question).unwrap().unwrap().messages;
        assert_eq!((messages.len(), &messages[0].documents), (1, &vec![picture]));
    }

    #[test]
    fn instruction_brings_its_pictures_once() {
        let (_directory, mut ledger, project, builder) = building();
        assert!(ledger.instruct(1, "", &[], "a", 3).unwrap().is_err());
        assert!(ledger.instruct(1, "", &[b"plain".to_vec()], "a", 3).unwrap().is_err());
        for _ in 0..2 {
            ledger.instruct(1, "", &[PNG.to_vec(), JPEG.to_vec()], "a", 3).unwrap().unwrap();
        }
        ledger.instruct(1, "Sort", &[], "b", 4).unwrap().unwrap();
        let told = ledger.told().unwrap();
        assert_eq!(told.iter().map(|one| one.pictures.len()).collect::<Vec<_>>(), [0, 2], "the latest first");
        let picture = told[1].pictures[0].id;
        let news = one(&mut ledger, project, DeliveryKind::Told);
        assert_eq!(ledger.pictures_of(news.id).unwrap(), told[1].pictures);
        assert_eq!(ledger.document_for(project, picture).unwrap().1, PNG);
        assert!(ledger.document_for(builder, picture).is_err());
        // An agent cannot show it as a picture of its own.
        assert!(ledger.ask_with(1, &sorting(), &[picture], 5).is_err());
        ledger.remove_work(1, 6).unwrap();
    }
}
