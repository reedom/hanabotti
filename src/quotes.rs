//! What the user marked in a question, a lesson or a document to ask about it.
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::documents::{self, Media};
use crate::ledger::Ledger;
use crate::questions::from_word;

pub(crate) const CHANGES: &str = "ALTER TABLE messages ADD COLUMN quote TEXT;";
/// For instructions from the app.
pub(crate) const INSTRUCTION_CHANGES: &str = "ALTER TABLE deliveries ADD COLUMN quote TEXT;";

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "ALTER TABLE deliveries DROP COLUMN quote; ALTER TABLE messages DROP COLUMN quote;";
#[cfg(test)]
pub(crate) const INSTRUCTION_UNDO: &str = "ALTER TABLE deliveries DROP COLUMN quote;";

/// The page cuts to the same lengths. `web/src/quotes.ts` has the same numbers.
const MAX_TEXT: usize = 2_000;
const MAX_AROUND: usize = 1_000;
const MAX_HTML: usize = 4_000;
const MAX_SOURCE: usize = 300;

/// Where a part of a picture stands, in the pixels of the picture itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Place {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

/// What stands in the area that the user marked in a page, shapes too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Elements {
    pub html: String,
    pub is_cut: bool,
}

/// Its words come from an agent or from outside, so they never stand among the words of the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Quote {
    pub text: String,
    /// What stands right before it in the same paragraph or row.
    pub before: String,
    pub after: String,
    /// The user marked more than `text` has.
    pub is_cut: bool,
    /// The document that it stands in.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub document: Option<i64>,
    /// Only of an area in a page.
    #[serde(default)]
    pub elements: Option<Elements>,
    /// Only of an area in a picture, which comes as a picture of its own.
    #[serde(default)]
    pub place: Option<Place>,
    /// What the page calls the part of the app that it stands in. It may have the title of a task, so it is no word of
    /// the user either. None for a question, which says that itself.
    #[serde(default)]
    pub source: Option<String>,
}

/// What the user writes about, which has the documents that they can mark something in.
#[derive(Clone, Copy)]
pub(crate) enum Home {
    Question(i64),
    /// The conversation with the agent of a work.
    Work(i64),
}

/// The reason why nobody can ask about it. `picture` is what the user marked in a picture.
pub(crate) fn mismatch(
    connection: &Connection,
    home: Home,
    quote: Option<&Quote>,
    picture: Option<&[u8]>,
) -> Result<Option<&'static str>> {
    if picture.is_some_and(|picture| picture.len() > documents::MAX_BYTES) {
        return Ok(Some("画像が大きすぎます。5 MB までです"));
    }
    if picture.is_some_and(|picture| !matches!(Media::of(picture), Ok(Media::Png | Media::Jpeg))) {
        return Ok(Some("画像は PNG か JPEG だけです"));
    }
    if picture.is_some() != quote.is_some_and(|quote| quote.place.is_some()) {
        return Ok(Some("画像と、画像の中での位置がそろっていません"));
    }
    let Some(quote) = quote else { return Ok(None) };
    if quote.text.trim().is_empty() && quote.elements.is_none() && quote.place.is_none() {
        return Ok(Some("選んだ文がありません"));
    }
    if quote.elements.as_ref().is_some_and(|elements| elements.html.chars().count() > MAX_HTML) {
        return Ok(Some("囲んだ所が大きすぎます"));
    }
    if quote.place.as_ref().is_some_and(|place| place.width == 0 || place.height == 0) {
        return Ok(Some("囲んだ所がありません"));
    }
    if quote.text.chars().count() > MAX_TEXT || quote.before.chars().count() + quote.after.chars().count() > MAX_AROUND
    {
        return Ok(Some("選んだ文が長すぎます"));
    }
    if quote.source.as_ref().is_some_and(|source| source.chars().count() > MAX_SOURCE) {
        return Ok(Some("選んだ場所の名前が長すぎます"));
    }
    let Some(document) = quote.document else {
        let is_of_document = quote.elements.is_some() || quote.place.is_some();
        return Ok(is_of_document.then_some("どの図か分かりません"));
    };
    let (condition, id, foreign) = match home {
        Home::Question(id) => ("question = ?2", id, "この質問の図ではありません"),
        // The user can ask any agent about what stands with a pull request.
        Home::Work(id) => {
            ("(work = ?2 OR explains IS NOT NULL) AND question IS NULL", id, "この会話の図ではありません")
        }
    };
    let sql = format!("SELECT media FROM documents WHERE id = ?1 AND {condition}");
    let media: Option<String> = connection.query_row(&sql, [document, id], |row| row.get(0)).optional()?;
    let Some(media) = media else { return Ok(Some(foreign)) };
    let is_page = from_word::<Media>(media)? == Media::Html;
    let is_fitting = if is_page { quote.place.is_none() } else { quote.elements.is_none() };
    Ok((!is_fitting).then_some("図の種類が合いません"))
}

impl Ledger {
    /// What the user marked for the message that the delivery brings.
    pub fn quote_of(&self, delivery: i64) -> Result<Option<Quote>> {
        let sql = "SELECT messages.quote FROM messages JOIN deliveries ON source_id = 'comment:' || messages.id
                   WHERE deliveries.id = ?1";
        let quote: Option<Option<String>> =
            self.connection.query_row(sql, params![delivery], |row| row.get(0)).optional()?;
        Ok(quote.flatten().map(|quote| serde_json::from_str(&quote)).transpose()?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::build::Instruction;
    use crate::ledger::tests::ledger;
    use crate::questions::tests::sorting;
    use crate::questions::{Refused, tests::login};
    use std::path::Path;

    pub(crate) fn quote(text: &str) -> Quote {
        Quote {
            text: text.into(),
            before: "Sort ".into(),
            after: " first".into(),
            is_cut: false,
            document: None,
            elements: None,
            place: None,
            source: None,
        }
    }

    #[test]
    fn each_message_keeps_its_own_quote() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        let question = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        for (text, quote) in [("One?", Some(quote("one"))), ("None?", None), ("Two?", Some(quote("two")))] {
            ledger.comment(question, text, quote.as_ref(), 3).unwrap().unwrap();
        }
        let stored = ledger.question(question).unwrap().unwrap().messages;
        let expected = [Some(quote("one")), None, Some(quote("two"))];
        assert_eq!(stored.into_iter().map(|message| message.quote).collect::<Vec<_>>(), expected);
        let news = ledger.read_inbox(session, 4).unwrap();
        assert_eq!(news.iter().map(|one| one.detail.as_str()).collect::<Vec<_>>(), ["One?", "None?", "Two?"]);
        assert_eq!(news.iter().map(|one| ledger.quote_of(one.id).unwrap()).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn quote_must_be_short_and_from_the_same_question() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let [own, foreign] = [1, 2].map(|at| ledger.add_document(work, "Page", b"<!doctype html><p>x", at).unwrap());
        let question = ledger.ask_with(work, &sorting(), &[own], 2).unwrap();
        ledger.ask_with(work, &login("a"), &[foreign], 2).unwrap();
        // Letters count, not bytes.
        let long = |count: usize| "\u{3042}".repeat(count);
        for (quote, is_fine) in [
            (Quote { document: Some(own), ..quote("x") }, true),
            (Quote { document: Some(foreign), ..quote("x") }, false),
            (Quote { document: Some(99), ..quote("x") }, false),
            (quote(" \n"), false),
            (quote(&long(MAX_TEXT)), true),
            (quote(&long(MAX_TEXT + 1)), false),
            (Quote { before: long(400), after: long(600), ..quote("x") }, true),
            (Quote { before: long(400), after: long(601), ..quote("x") }, false),
        ] {
            let result = ledger.comment(question, "What?", Some(&quote), 3).unwrap();
            assert_eq!(result.is_ok(), is_fine, "{result:?}");
            assert!(is_fine || matches!(result, Err(Refused::Invalid(_))));
        }
        assert_eq!(ledger.question(question).unwrap().unwrap().messages.len(), 3);
    }
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    #[test]
    fn marked_part_of_a_picture_comes_with_the_message() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        let page = ledger.add_document(work, "Page", b"<!doctype html><p>x", 1).unwrap();
        let shot = ledger.add_document(work, "Shot", PNG, 1).unwrap();
        let question = ledger.ask_with(work, &sorting(), &[page, shot], 2).unwrap();
        let place = Some(Place { left: 0, top: 4, width: 20, height: 10 });
        let part = Quote { document: Some(shot), place, ..quote("") };
        let elements = |html: &str| Some(Elements { html: html.into(), is_cut: false });
        let shape = Quote { document: Some(page), elements: elements("<rect/>"), ..quote("") };
        let nothing = Some(Place { left: 0, top: 0, width: 0, height: 9 });
        let large = [PNG, &vec![0; documents::MAX_BYTES]].concat();
        for (quote, picture, is_fine) in [
            (Some(part.clone()), Some(PNG), true),
            (Some(shape.clone()), None, true),
            (None, Some(PNG), false),
            (Some(part.clone()), None, false),
            (Some(shape.clone()), Some(PNG), false),
            (Some(part.clone()), Some(b"<!doctype html><p>x".as_slice()), false),
            (Some(part.clone()), Some(&large), false),
            (Some(Quote { place: nothing, ..part.clone() }), Some(PNG), false),
            (Some(Quote { document: None, ..part.clone() }), Some(PNG), false),
            (Some(Quote { document: Some(page), ..part.clone() }), Some(PNG), false),
            (Some(Quote { document: Some(shot), ..shape.clone() }), None, false),
            (Some(Quote { document: None, ..shape.clone() }), None, false),
            (Some(Quote { elements: elements(&"x".repeat(MAX_HTML + 1)), ..shape.clone() }), None, false),
        ] {
            let result = ledger.comment_with(question, "What?", quote.as_ref(), picture, &[], 3).unwrap();
            assert_eq!(result.is_ok(), is_fine, "{result:?} {quote:?}");
        }
        let messages = ledger.question(question).unwrap().unwrap().messages;
        assert_eq!(messages.iter().map(|one| one.quote.clone().unwrap()).collect::<Vec<_>>(), [part, shape]);
        let picture = messages[0].documents[0].clone();
        assert_eq!((picture.media, messages[1].documents.len()), (Media::Png, 0));
        let news = ledger.read_inbox(session, 4).unwrap();
        assert_eq!(ledger.pictures_of(news[0].id).unwrap(), std::slice::from_ref(&picture));
        assert!(ledger.pictures_of(news[1].id).unwrap().is_empty());

        assert_eq!(ledger.document_for(session, picture.id).unwrap(), (Media::Png, PNG.to_vec()));
        let other = ledger.add_work("Other", 1).unwrap();
        let stranger = ledger.add_session(other, Path::new("/tmp"), 1).unwrap();
        assert!(ledger.document_for(stranger, picture.id).is_err());
    }

    #[test]
    fn instruction_brings_what_the_user_marked_in_the_conversation() {
        use crate::replies::NewReply;
        let (_directory, mut ledger) = ledger();
        let [work, other] = ["Label", "Other"].map(|name| ledger.add_work(name, 1).unwrap());
        let [session, foreign] = [work, other].map(|work| ledger.add_session(work, Path::new("/tmp"), 1).unwrap());
        for (work, id) in [(work, "own"), (other, "foreign")] {
            ledger.instruct(work, "Show me", &[], id, 2).unwrap().unwrap();
        }
        let shot = |ledger: &mut Ledger, work: i64, session: i64| {
            let shot = ledger.add_document(work, "Shot", PNG, 2).unwrap();
            let instruction = ledger.told().unwrap().iter().find(|told| told.work == work).unwrap().id;
            let reply = NewReply {
                text: "Look",
                panels: &[],
                documents: &[shot],
                question: None,
                thread_title: None,
                range_card: None,
            };
            ledger.say(session, instruction, &reply, 3).unwrap();
            shot
        };
        let [own, others] = [(work, session), (other, foreign)].map(|(work, session)| shot(&mut ledger, work, session));
        let asked = ledger.add_document(work, "Asked", PNG, 2).unwrap();
        ledger.ask_with(work, &sorting(), &[asked], 2).unwrap();
        let place = Some(Place { left: 0, top: 4, width: 20, height: 10 });
        let part = |document: i64| Quote { document: Some(document), place: place.clone(), ..quote("") };
        let named = |count: usize| Quote { source: Some("x".repeat(count)), ..quote("x") };
        for (at, (quote, picture, is_fine)) in [
            (part(own), Some(PNG), true),
            (part(others), Some(PNG), false),
            // Its question takes what the user asks about it.
            (part(asked), Some(PNG), false),
            (part(own), None, false),
            (named(MAX_SOURCE), None, true),
            (named(MAX_SOURCE + 1), None, false),
        ]
        .into_iter()
        .enumerate()
        {
            let pictures = [PNG.to_vec()];
            let instruction =
                Instruction { text: "What?", quote: Some(&quote), part: picture, pictures: &pictures, topic: None };
            // The page sends it again when it hears nothing.
            for _ in 0..2 {
                let result = ledger.instruct_with(work, &instruction, &format!("part {at}"), 4).unwrap();
                assert_eq!(result.is_ok(), is_fine, "{result:?} {quote:?}");
            }
        }
        let told = ledger.told().unwrap();
        let told: Vec<_> = told.iter().filter(|told| told.quote.is_some()).rev().collect();
        assert_eq!(
            told.iter().map(|told| *told.quote.clone().unwrap()).collect::<Vec<_>>(),
            [part(own), named(MAX_SOURCE)]
        );
        assert_eq!(told[0].page_id.as_deref(), Some("part 0"));
        let titles: Vec<_> = told[0].pictures.iter().map(|picture| picture.title.as_str()).collect();
        assert_eq!(titles, [documents::PART, "貼り付けた画像"]);
    }

    #[test]
    fn quote_from_before_areas_can_be_read() {
        let old = r#"{"text":"x","before":"Sort ","after":" first","is_cut":false,"document":null}"#;
        assert_eq!(serde_json::from_str::<Quote>(old).unwrap(), quote("x"));
    }
}
