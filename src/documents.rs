//! Pictures that explain a question, a reply or a lesson: pages in HTML and screenshots.
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Params, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::ledger::Ledger;
use crate::projects;
use crate::questions::{self, Author, NewQuestion, Panel, from_word, word};

/// A document belongs to one question, whose agent answers what the user asks about it. `message` is the reply that
/// brought it, if any.
pub(crate) const CHANGES: &str = "
CREATE TABLE documents (
    id INTEGER PRIMARY KEY,
    work INTEGER NOT NULL REFERENCES works (id),
    question INTEGER REFERENCES questions (id),
    message INTEGER REFERENCES messages (id),
    title TEXT NOT NULL,
    media TEXT NOT NULL,
    body BLOB NOT NULL,
    opening_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX documents_of_question ON documents (question);
";

pub(crate) const MAX_BYTES: usize = 5 * 1024 * 1024;
const PURGED: &str = "<!doctype html><p>案件を終えるか削除してから 14 日たったので、図の中身を消した";
/// Otherwise an app that starts later would open many old tabs at once.
const OPENING_LIMIT_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Media {
    Html,
    Png,
    Jpeg,
}

impl Media {
    /// The content decides, because the name of a file can say anything.
    pub(crate) fn of(body: &[u8]) -> Result<Media> {
        if body.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Ok(Media::Png);
        }
        if body.starts_with(b"\xff\xd8\xff") {
            return Ok(Media::Jpeg);
        }
        let text = std::str::from_utf8(body).context("only HTML, PNG and JPEG can be shown")?;
        let start = text.trim_start().get(..5).unwrap_or_default().to_lowercase();
        if start == "<!doc" || start == "<html" {
            return Ok(Media::Html);
        }
        bail!("only HTML that starts with <!doctype html>, PNG and JPEG can be shown")
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Media::Html => "text/html; charset=utf-8",
            Media::Png => "image/png",
            Media::Jpeg => "image/jpeg",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct DocumentRef {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub title: String,
    pub media: Media,
    /// Its content was deleted some time after its project.
    pub is_purged: bool,
}

/// `condition` is SQL about `documents`. The earliest first.
pub(crate) fn among(connection: &Connection, condition: &str, params: impl Params) -> Result<Vec<DocumentRef>> {
    let sql = format!("SELECT id, title, media, is_purged FROM documents WHERE {condition} ORDER BY id");
    let mut statement = connection.prepare_cached(&sql)?;
    let rows =
        statement.query_map(params, |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?)))?;
    rows.map(|row| {
        let (id, title, media, is_purged) = row?;
        Ok(DocumentRef { id, title, media: from_word(media)?, is_purged })
    })
    .collect()
}

/// The documents of the question itself, or of one reply.
pub(crate) fn shown_with(connection: &Connection, question: i64, message: Option<i64>) -> Result<Vec<DocumentRef>> {
    among(connection, "question = ?1 AND message IS ?2 AND delivery IS NULL", params![question, message])
}

/// SQL that is true for a document that explains nothing yet.
pub(crate) const IS_FREE: &str = "question IS NULL AND delivery IS NULL AND reply IS NULL AND explains IS NULL";

/// `count` says whether the document was free.
fn expect_free(document: i64, count: usize) -> Result<()> {
    if count == 0 {
        bail!("this work has no document {document} that is still free. Add the file again to show it twice");
    }
    Ok(())
}

pub(crate) fn attach_to_reply(connection: &Connection, reply: i64, documents: &[i64]) -> Result<()> {
    let sql = format!(
        "UPDATE documents SET reply = ?2 WHERE id = ?1 AND {IS_FREE} AND work = (SELECT work FROM replies WHERE id = ?2)"
    );
    documents.iter().try_for_each(|document| expect_free(*document, connection.execute(&sql, [*document, reply])?))
}

fn attach(connection: &Connection, question: i64, message: Option<i64>, documents: &[i64]) -> Result<()> {
    let sql = format!(
        "UPDATE documents SET question = ?2, message = ?3
         WHERE id = ?1 AND {IS_FREE} AND work = (SELECT work FROM questions WHERE id = ?2)"
    );
    documents.iter().try_for_each(|document| {
        expect_free(*document, connection.execute(&sql, params![document, question, message])?)
    })
}

/// The title of what the user marked in a picture. The agents know it by that.
pub(crate) const PART: &str = "囲んだ部分";

/// A picture that the user sends with a message.
pub(crate) fn add_picture(
    connection: &Connection,
    question: i64,
    message: i64,
    title: &str,
    body: &[u8],
    now: i64,
) -> Result<()> {
    connection.execute(
        "INSERT INTO documents (work, question, message, title, media, body, created_at)
         SELECT work, id, ?2, ?3, ?4, ?5, ?6 FROM questions WHERE id = ?1",
        params![question, message, title, word(&Media::of(body)?)?, body, now],
    )?;
    Ok(())
}

impl Ledger {
    pub fn add_document(&mut self, work: i64, title: &str, body: &[u8], now: i64) -> Result<i64> {
        if body.len() > MAX_BYTES {
            bail!("a document must not be larger than 5 MB");
        }
        let media = word(&Media::of(body)?)?;
        self.connection.execute(
            "INSERT INTO documents (work, title, media, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![work, title, media, body, now],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// A page that says so takes the place of what was deleted.
    pub fn document(&self, document: i64) -> Result<Option<(Media, Vec<u8>)>> {
        let sql = "SELECT media, body, is_purged FROM documents WHERE id = ?1";
        let row = self
            .connection
            .query_row(sql, [document], |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get::<_, bool>(2)?)));
        row.optional()?
            .map(|(media, body, is_purged)| {
                Ok(if is_purged { (Media::Html, PURGED.into()) } else { (from_word(media)?, body) })
            })
            .transpose()
    }

    /// The document as an agent of its work may have it.
    pub fn document_for(&self, session: i64, document: i64) -> Result<(Media, Vec<u8>)> {
        // An answer that starts a build goes to the build as well, with the pictures of the user.
        let sql = "SELECT media, body FROM documents JOIN sessions ON sessions.id = ?2 AND ended_at IS NULL
                   WHERE documents.id = ?1 AND NOT is_purged AND (
                       documents.work = sessions.work
                       OR (documents.delivery IS NOT NULL AND EXISTS (
                           SELECT 1 FROM deliveries WHERE deliveries.work = sessions.work
                               AND deliveries.question = documents.question AND deliveries.kind = '\"answered\"')))";
        let row =
            self.connection.query_row(sql, [document, session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        let (media, body) = row.with_context(|| format!("this work has no document {document}"))?;
        Ok((from_word(media)?, body))
    }

    pub fn document_title(&self, document: i64) -> Result<Option<String>> {
        let sql = "SELECT title FROM documents WHERE id = ?1";
        Ok(self.connection.query_row(sql, [document], |row| row.get(0)).optional()?)
    }

    /// The question or lesson that the document explains.
    pub fn question_of_document(&self, document: i64) -> Result<Option<i64>> {
        let sql = "SELECT question FROM documents WHERE id = ?1";
        Ok(self.connection.query_row(sql, [document], |row| row.get(0)).optional()?.flatten())
    }

    /// Asks a question or stores a lesson, with its documents. The tasks that it blocks wait from now on.
    pub fn ask_with(&mut self, work: i64, question: &NewQuestion, documents: &[i64], now: i64) -> Result<i64> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = questions::insert(&transaction, work, None, question, None, now)?;
        let id = id.expect("a question without a source is always new");
        attach(&transaction, id, None, documents)?;
        if let Some(blocks) = &question.blocks {
            projects::have_wait(&transaction, work, id, &blocks.tasks, now)?;
        }
        transaction.commit()?;
        Ok(id)
    }

    /// Fails when the question belongs to another work.
    pub fn reply(
        &mut self,
        session: i64,
        question: i64,
        text: &str,
        panels: &[Panel],
        documents: &[i64],
        now: i64,
    ) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let question = questions::check_owner(&transaction, session, question)?.id;
        let message = questions::insert_message(&transaction, question, Author::Agent, text, panels, now)?;
        attach(&transaction, question, Some(message), documents)?;
        // The user has not seen the answer, so a lesson counts as unread again.
        transaction.execute(
            "UPDATE questions SET state = 'unread', ended_at = NULL WHERE id = ?1 AND state = 'read'",
            [question],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Has the app open the document in a tab.
    pub fn open_document(&mut self, session: i64, document: i64, now: i64) -> Result<()> {
        let count = self.connection.execute(
            "UPDATE documents SET opening_at = ?3 WHERE id = ?1 AND (question IS NOT NULL OR reply IS NOT NULL)
             AND work = (SELECT work FROM sessions WHERE id = ?2 AND ended_at IS NULL)",
            [document, session, now],
        )?;
        if count == 0 {
            bail!("this work shows no document {document}. Attach it with ask, reply, say or learn first");
        }
        Ok(())
    }

    /// The documents to open now. Each is returned once, and never when it is too late.
    pub fn take_openings(&mut self, now: i64) -> Result<Vec<i64>> {
        let sql = "SELECT id, opening_at FROM documents WHERE opening_at IS NOT NULL ORDER BY opening_at";
        let asked: Vec<(i64, i64)> = self
            .connection
            .prepare(sql)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if asked.is_empty() {
            return Ok(vec![]);
        }
        self.connection.execute("UPDATE documents SET opening_at = NULL WHERE opening_at IS NOT NULL", [])?;
        Ok(asked.into_iter().filter(|(_, at)| now - at <= OPENING_LIMIT_MS).map(|(id, _)| id).collect())
    }
}

/// What every page starts with, so that the agent writes only its content.
const STYLE: &str = include_str!("document.css");
pub const GUIDE: &str = include_str!("document-guide.txt");

/// Tells the page around it what the user marks, because no page can look into the frame of another origin.
const SCRIPT: &str = include_str!("../web/dist/document.js");

/// The page with the common style and script. The doctype has to stay first.
pub fn dressed(page: &[u8]) -> Vec<u8> {
    let start = page.iter().position(|letter| *letter == b'>').map_or(0, |at| at + 1);
    let head = ["<meta charset=utf-8><style>", STYLE, "</style><script>", SCRIPT, "</script>"].concat();
    [&page[..start], head.as_bytes(), &page[start..]].concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::tests::ledger;
    use crate::questions::{Depth, about_lesson};
    use std::path::Path;

    const PAGE: &[u8] = b"<!doctype html><p>Hello";

    fn lesson() -> NewQuestion {
        about_lesson(Depth::Must, "Expires after 72 hours".into(), "Text".into(), "Users see it".into())
    }

    fn scene() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        (directory, ledger, work, session)
    }

    #[test]
    fn content_decides_what_can_be_shown() {
        for (body, media) in [
            (PAGE, Some(Media::Html)),
            (b"\n<HTML><p>x", Some(Media::Html)),
            (b"\x89PNG\r\n\x1a\nrest", Some(Media::Png)),
            (b"\xff\xd8\xff\xe0rest", Some(Media::Jpeg)),
            (b"<svg onload=alert(1)>", None),
            (b"plain text", None),
            ("<!d\u{3042}".as_bytes(), None),
            (b"GIF89a\xff", None),
            (b"", None),
        ] {
            assert_eq!(Media::of(body).ok(), media, "{}", String::from_utf8_lossy(body));
        }
    }

    #[test]
    fn document_belongs_to_one_question_of_its_work() {
        let (_directory, mut ledger, work, session) = scene();
        let [first, second, third] = [1, 2, 3].map(|at| ledger.add_document(work, "Page", PAGE, at).unwrap());
        let question = ledger.ask_with(work, &lesson(), &[first], 2).unwrap();
        ledger.reply(session, question, "Look", &[], &[second], 3).unwrap();
        let stored = ledger.question(question).unwrap().unwrap();
        assert_eq!(stored.documents.iter().map(|one| one.id).collect::<Vec<_>>(), [first]);
        assert_eq!(stored.messages[0].documents.iter().map(|one| one.id).collect::<Vec<_>>(), [second]);
        assert_eq!(ledger.question_of_document(second).unwrap(), Some(question));

        assert!(ledger.reply(session, question, "Again", &[], &[second], 4).is_err());
        assert_eq!(ledger.question(question).unwrap().unwrap().messages.len(), 1, "nothing of a failed reply stays");
        let other = ledger.add_work("Other", 1).unwrap();
        assert!(ledger.ask_with(other, &lesson(), &[third], 5).is_err());
        assert!(ledger.add_document(work, "Large", &[PAGE, &vec![b' '; MAX_BYTES]].concat(), 5).is_err());
    }

    #[test]
    fn app_opens_a_document_once_and_not_late() {
        let (_directory, mut ledger, work, session) = scene();
        let document = ledger.add_document(work, "Page", PAGE, 1).unwrap();
        assert!(ledger.open_document(session, document, 2).is_err(), "nobody would answer questions about it");
        ledger.ask_with(work, &lesson(), &[document], 2).unwrap();
        ledger.open_document(session, document, 3).unwrap();
        assert_eq!(ledger.take_openings(4).unwrap(), [document]);
        assert!(ledger.take_openings(5).unwrap().is_empty());
        ledger.open_document(session, document, 6).unwrap();
        assert!(ledger.take_openings(7 + OPENING_LIMIT_MS).unwrap().is_empty());
        let other = ledger.add_work("Other", 1).unwrap();
        let stranger = ledger.add_session(other, Path::new("/tmp"), 1).unwrap();
        assert!(ledger.open_document(stranger, document, 8).is_err());
    }

    #[test]
    fn style_and_script_come_after_the_doctype() {
        let page = String::from_utf8(dressed(PAGE)).unwrap();
        assert!(page.starts_with("<!doctype html><meta charset=utf-8><style>"));
        assert!(page.ends_with("</script><p>Hello"));
        assert_eq!(page.matches("</script").count(), 1, "the script does not end itself");
    }
}
