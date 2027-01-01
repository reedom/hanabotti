//! Finds words in the records of all works, also of those that have ended. What is purged after a while is never read
//! here, not even before that, and nothing is copied for the search.
use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::ledger::Ledger;
use crate::projects::{NoteKind, WorkKind};
use crate::questions::{Answer, NewQuestion, Panel, QuestionKind};
use crate::topics::IS_SHELVED;

/// How much of a text shows, in letters.
const SHOWN: usize = 140;
/// How much of that comes before the first word that was found.
const BEFORE: usize = 30;

/// In the order in which the page lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum FoundKind {
    Question,
    Lesson,
    Decision,
    Rejected,
    Memory,
    Task,
    Pull,
    Ticket,
    Talk,
    Document,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    pub words: String,
    #[serde(default)]
    pub kind: Option<FoundKind>,
    /// A project, which stands for its build as well.
    #[serde(default)]
    pub work: Option<i64>,
}

/// A part of a text. The service marks what it found, so that the page cannot come to another result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Piece {
    pub text: String,
    pub is_found: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Hit {
    pub kind: FoundKind,
    /// The project for its build.
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    pub name: String,
    /// None when nobody wrote it down.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub at: Option<i64>,
    /// The number by which people know it. Empty without one.
    pub label: String,
    pub title: Vec<Piece>,
    pub text: Vec<Piece>,
    /// The place in the app.
    pub page: String,
    /// It stands in a thread that the user has put away.
    pub is_shelved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct KindCount {
    pub kind: FoundKind,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct WorkCount {
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    pub name: String,
    pub count: usize,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Found {
    /// The latest first.
    pub hits: Vec<Hit>,
    /// Also those that are not in `hits`.
    pub count: usize,
    /// How many there are of each kind in the chosen project, and in each project of the chosen kind.
    pub kinds: Vec<KindCount>,
    pub works: Vec<WorkCount>,
}

struct Home {
    id: i64,
    name: String,
    kind: WorkKind,
    is_closed: bool,
    /// The work is the build of a project.
    is_of_build: bool,
}

impl Home {
    fn has_page(&self) -> bool {
        self.is_closed || matches!(self.kind, WorkKind::Project | WorkKind::Build)
    }

    fn page(&self, rest: &str) -> String {
        if self.has_page() { format!("/projects/{}{rest}", self.id) } else { "/".into() }
    }
}

struct Row {
    kind: FoundKind,
    work: i64,
    at: Option<i64>,
    label: String,
    title: String,
    body: String,
    page: String,
    is_shelved: bool,
}

/// What the search looks at. It is read at once, and compared after the ledger is free for others again.
pub struct Records {
    homes: HashMap<i64, Home>,
    rows: Vec<Row>,
}

/// One letter for one letter, so that places in the plain text are places in the text itself.
fn plain(letter: char) -> char {
    let narrow = match letter {
        '\u{3000}' => ' ',
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(letter as u32 - 0xfee0).unwrap_or(letter),
        other => other,
    };
    let mut lower = narrow.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(one), None) => one,
        _ => narrow,
    }
}

fn plain_letters(text: &str) -> Vec<char> {
    text.chars().map(plain).collect()
}

/// The places of a word. They do not overlap.
fn places(text: &[char], word: &[char]) -> Vec<(usize, usize)> {
    let mut found = vec![];
    let mut start = 0;
    while start + word.len() <= text.len() {
        if text[start..].starts_with(word) {
            found.push((start, start + word.len()));
            start += word.len();
        } else {
            start += 1;
        }
    }
    found
}

/// The part of the text around the first word, in one line.
fn excerpt(text: &str, words: &[Vec<char>]) -> Vec<Piece> {
    let folded = plain_letters(text);
    let letters: Vec<char> = text.chars().map(|letter| if letter.is_whitespace() { ' ' } else { letter }).collect();
    let mut is_found = vec![false; letters.len()];
    for (start, end) in words.iter().flat_map(|word| places(&folded, word)) {
        is_found[start..end].fill(true);
    }
    let first = is_found.iter().position(|found| *found).unwrap_or(0);
    // A text that fits shows from its beginning.
    let start = if letters.len() <= SHOWN { 0 } else { first.saturating_sub(BEFORE).min(letters.len() - SHOWN) };
    let end = (start + SHOWN).min(letters.len());
    let mut pieces: Vec<Piece> = vec![];
    let mut add = |letter: char, is_found: bool| match pieces.last_mut() {
        Some(last) if last.is_found == is_found => last.text.push(letter),
        _ => pieces.push(Piece { text: letter.into(), is_found }),
    };
    if start > 0 {
        add('…', false);
    }
    for index in start..end {
        add(letters[index], is_found[index]);
    }
    if end < letters.len() {
        add('…', false);
    }
    pieces
}

fn panel_texts(panels: &[Panel]) -> impl Iterator<Item = &str> {
    panels.iter().flat_map(|panel| {
        let rows = panel.rows.iter().flat_map(|(left, right)| [left.as_str(), right.as_str()]);
        std::iter::once(panel.title.as_str()).chain(rows)
    })
}

fn answer_text(answer: &Answer) -> String {
    match answer {
        Answer::Prompts(answers) => {
            let texts = answers.iter().flat_map(|answer| answer.choices.iter().chain([&answer.text]));
            texts.filter(|text| !text.is_empty()).cloned().collect::<Vec<_>>().join("、")
        }
        Answer::Deny { reason } => reason.clone(),
        Answer::Send { text, .. } => text.clone(),
        _ => String::new(),
    }
}

/// The answer comes first, because that is what people look for.
fn question_text(content: &NewQuestion, answer: Option<&Answer>, talk: &[String]) -> String {
    let answer = answer.map(answer_text).filter(|text| !text.is_empty()).map(|text| format!("答え: {text}"));
    let mut texts: Vec<&str> = answer.iter().map(String::as_str).collect();
    texts.extend(content.moving.iter().filter_map(|plan| plan.outcome.as_ref()).map(|outcome| outcome.text.as_str()));
    texts.extend([content.background.as_str(), &content.advice, &content.effect]);
    for prompt in &content.prompts {
        if prompt.text != content.title {
            texts.push(&prompt.text);
        }
        texts.extend(prompt.choices.iter().flat_map(|choice| [choice.label.as_str(), &choice.detail]));
    }
    texts.extend(panel_texts(&content.panels));
    texts.extend(content.draft.iter().map(|draft| draft.text.as_str()));
    texts.extend(talk.iter().map(String::as_str));
    texts.retain(|text| !text.is_empty());
    texts.join("\n")
}

fn homes(connection: &Connection) -> Result<HashMap<i64, Home>> {
    let mut statement = connection.prepare_cached(
        "SELECT works.id, home.id, home.name, home.kind, home.closed_at IS NOT NULL
         FROM works JOIN works AS home ON home.id = ifnull(works.project, works.id)
         WHERE works.removed_at IS NULL AND home.removed_at IS NULL",
    )?;
    let found = statement.query_map([], |row| {
        let (work, id): (i64, i64) = (row.get(0)?, row.get(1)?);
        let home = Home { id, name: row.get(2)?, kind: row.get(3)?, is_closed: row.get(4)?, is_of_build: work != id };
        Ok((work, home))
    })?;
    Ok(found.collect::<rusqlite::Result<_>>()?)
}

fn questions(connection: &Connection, rows: &mut Vec<Row>) -> Result<()> {
    let mut talks: HashMap<i64, Vec<String>> = HashMap::new();
    let mut statement = connection.prepare_cached("SELECT question, text, panels FROM messages ORDER BY id")?;
    let mut messages = statement.query([])?;
    while let Some(row) = messages.next()? {
        let panels: Vec<Panel> = serde_json::from_str(&row.get::<_, String>(2)?)?;
        let talk = talks.entry(row.get(0)?).or_default();
        talk.push(row.get(1)?);
        talk.extend(panel_texts(&panels).map(str::to_string));
    }
    // A permission holds a command and no decision. What a rule answered is a comment that nobody was asked about.
    let mut statement = connection.prepare_cached(
        "SELECT id, work, state, content, answer, created_at FROM questions
         WHERE kind <> 'permission' AND answered_by IS NOT 'rule'",
    )?;
    let mut found = statement.query([])?;
    while let Some(row) = found.next()? {
        let id: i64 = row.get(0)?;
        let state: String = row.get(2)?;
        let content: NewQuestion = serde_json::from_str(&row.get::<_, String>(3)?)?;
        let answer: Option<String> = row.get(4)?;
        let answer: Option<Answer> = answer.map(|answer| serde_json::from_str(&answer)).transpose()?;
        let is_lesson = content.kind == QuestionKind::Lesson;
        rows.push(Row {
            is_shelved: false,
            kind: if is_lesson { FoundKind::Lesson } else { FoundKind::Question },
            work: row.get(1)?,
            at: row.get(5)?,
            label: format!("{} {id}", if is_lesson { "学び" } else { "質問" }),
            body: question_text(&content, answer.as_ref(), talks.get(&id).map_or(&[], Vec::as_slice)),
            title: content.title,
            page: match state.as_str() {
                "open" => format!("/#question-{id}"),
                "unread" => format!("/lessons#lesson-{id}"),
                // The lists have only the latest ones that ended.
                _ => format!("/questions/{id}"),
            },
        });
    }
    Ok(())
}

fn notes(connection: &Connection, homes: &HashMap<i64, Home>, rows: &mut Vec<Row>) -> Result<()> {
    let mut statement = connection.prepare_cached("SELECT id, work, kind, text, reason, created_at FROM notes")?;
    let mut found = statement.query([])?;
    while let Some(row) = found.next()? {
        let (id, work): (i64, i64) = (row.get(0)?, row.get(1)?);
        let Some(home) = homes.get(&work) else { continue };
        let (kind, page) = match row.get(2)? {
            NoteKind::Decision => (FoundKind::Decision, "decision"),
            NoteKind::Rejected => (FoundKind::Rejected, "rejected"),
            NoteKind::Memory => (FoundKind::Memory, "memory"),
        };
        rows.push(Row {
            is_shelved: false,
            kind,
            work,
            at: row.get(5)?,
            label: String::new(),
            title: row.get(3)?,
            body: row.get(4)?,
            page: home.page(&format!("?page={page}#note-{id}")),
        });
    }
    Ok(())
}

fn tasks(connection: &Connection, homes: &HashMap<i64, Home>, rows: &mut Vec<Row>) -> Result<()> {
    let mut statement = connection.prepare_cached("SELECT id, work, title, note, updated_at FROM tasks")?;
    let mut found = statement.query([])?;
    while let Some(row) = found.next()? {
        let (id, work): (i64, i64) = (row.get(0)?, row.get(1)?);
        let Some(home) = homes.get(&work) else { continue };
        // Only the page of a build that goes on has a map, in which a task can be chosen.
        let has_map = !home.is_closed && (home.is_of_build || home.kind == WorkKind::Build);
        let choice = if has_map { format!("?pick=task:{id}") } else { String::new() };
        rows.push(Row {
            is_shelved: false,
            kind: FoundKind::Task,
            work,
            at: row.get(4)?,
            label: String::new(),
            title: row.get(2)?,
            body: row.get(3)?,
            page: home.page(&format!("{choice}#task-{id}")),
        });
    }
    Ok(())
}

fn pulls(connection: &Connection, rows: &mut Vec<Row>) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "SELECT repo, number, work, ifnull(status ->> '$.title', ''), unixepoch(status ->> '$.created_at') * 1000,
             ifnull(ticket, '')
         FROM pulls",
    )?;
    let mut found = statement.query([])?;
    while let Some(row) = found.next()? {
        let (repo, number): (String, i64) = (row.get(0)?, row.get(1)?);
        rows.push(Row {
            is_shelved: false,
            kind: FoundKind::Pull,
            work: row.get(2)?,
            at: row.get(4)?,
            label: format!("{repo}#{number}"),
            title: row.get(3)?,
            // A ticket may be known from its pull request alone.
            body: row.get(5)?,
            page: format!("/pulls/{repo}/{number}"),
        });
    }
    Ok(())
}

fn tickets(connection: &Connection, homes: &HashMap<i64, Home>, rows: &mut Vec<Row>) -> Result<()> {
    // The page of a project also has the tickets below its own. A build shows those of its project.
    let mut statement = connection.prepare_cached(
        "WITH own (home, key) AS (
             SELECT ifnull(project, works.id), key FROM work_tickets JOIN works ON works.id = work
         ), listed (home, key) AS (
             SELECT home, key FROM own UNION SELECT home, tickets.key FROM tickets JOIN own ON parent = own.key
         )
         SELECT listed.key, home, ifnull(title, ''), unixepoch(updated_at) * 1000 FROM listed LEFT JOIN tickets USING (key)",
    )?;
    let mut found = statement.query([])?;
    while let Some(row) = found.next()? {
        let (key, work): (String, i64) = (row.get(0)?, row.get(1)?);
        let Some(home) = homes.get(&work) else { continue };
        rows.push(Row {
            is_shelved: false,
            kind: FoundKind::Ticket,
            work,
            at: row.get(3)?,
            title: row.get(2)?,
            body: String::new(),
            page: home.page(&format!("?pick=ticket:{key}#ticket-{key}")),
            label: key,
        });
    }
    Ok(())
}

fn talks(connection: &Connection, homes: &HashMap<i64, Home>, rows: &mut Vec<Row>) -> Result<()> {
    // Only the words of the user. What an agent wrote to another one goes away.
    let mut statement = connection.prepare_cached(&format!(
        "WITH shelved AS (SELECT id FROM topics WHERE {IS_SHELVED})
         SELECT id, work, user_request, created_at, is_from_user, '[]', topic, topic IS NOT NULL AND topic IN shelved
             FROM deliveries WHERE user_request <> ''
         UNION ALL SELECT replies.id, replies.work, text, replies.created_at, NULL, panels, topic,
                 topic IS NOT NULL AND topic IN shelved
             FROM replies JOIN deliveries ON source_id = instruction
         ORDER BY 4, 1",
    ))?;
    let mut found = statement.query([])?;
    // Agents pass the words of the user on as they are.
    let mut known: HashSet<String> = HashSet::new();
    while let Some(row) = found.next()? {
        let (id, work): (i64, i64) = (row.get(0)?, row.get(1)?);
        let Some(home) = homes.get(&work) else { continue };
        let text: String = row.get(2)?;
        let at: i64 = row.get(3)?;
        let is_from_user: Option<bool> = row.get(4)?;
        if is_from_user.is_some() && !known.insert(text.clone()) && is_from_user == Some(false) {
            continue;
        }
        let topic: Option<i64> = row.get(6)?;
        let page = match topic {
            None => format!("/projects/{}?page=talks#told-{id}", home.id),
            Some(topic) if home.kind == WorkKind::Concierge => format!("/#talk-{topic}-{at}"),
            Some(topic) => format!("/projects/{}#talk-{topic}-{at}", home.id),
        };
        let panels: Vec<Panel> = serde_json::from_str(&row.get::<_, String>(5)?)?;
        rows.push(Row {
            is_shelved: row.get(7)?,
            kind: FoundKind::Talk,
            work,
            at: Some(at),
            label: if is_from_user.is_some() { "オーナー" } else { "エージェント" }.into(),
            title: text,
            body: panel_texts(&panels).collect::<Vec<_>>().join("\n"),
            page,
        });
    }
    Ok(())
}

fn documents(connection: &Connection, rows: &mut Vec<Row>) -> Result<()> {
    // SQLite reads through a whole body to get to a column behind it, and there are many pictures. So the rows give
    // only what stands before the body, and the indexes give the rest.
    let mut statement = connection.prepare_cached(
        "WITH pasted AS (SELECT id FROM documents INDEXED BY documents_of_delivery WHERE delivery IS NOT NULL),
              replied AS (SELECT documents.id, replies.created_at AS at
                          FROM documents INDEXED BY documents_of_reply JOIN replies ON replies.id = reply
                          WHERE reply IS NOT NULL)
         SELECT documents.id, documents.work, title, coalesce(replied.at, messages.at, questions.created_at) AS shown_at
         FROM documents LEFT JOIN replied ON replied.id = documents.id
             LEFT JOIN messages ON messages.id = documents.message
             LEFT JOIN questions ON questions.id = documents.question
         WHERE shown_at IS NOT NULL AND documents.id NOT IN pasted",
    )?;
    let mut found = statement.query([])?;
    while let Some(row) = found.next()? {
        let id: i64 = row.get(0)?;
        rows.push(Row {
            is_shelved: false,
            kind: FoundKind::Document,
            work: row.get(1)?,
            at: row.get(3)?,
            label: String::new(),
            title: row.get(2)?,
            body: String::new(),
            // The page of a document needs what it belongs to. A picture that the user pasted has no title of its own.
            page: format!("/documents/{id}"),
        });
    }
    Ok(())
}

impl Ledger {
    pub fn searchable(&self) -> Result<Records> {
        let homes = homes(&self.connection)?;
        let mut rows = vec![];
        questions(&self.connection, &mut rows)?;
        notes(&self.connection, &homes, &mut rows)?;
        tasks(&self.connection, &homes, &mut rows)?;
        pulls(&self.connection, &mut rows)?;
        tickets(&self.connection, &homes, &mut rows)?;
        talks(&self.connection, &homes, &mut rows)?;
        documents(&self.connection, &mut rows)?;
        rows.retain(|row| homes.contains_key(&row.work));
        Ok(Records { homes, rows })
    }
}

impl Records {
    /// Every word has to be somewhere in the record. Finds nothing without a word.
    pub fn find(&self, search: &Search, limit: usize) -> Found {
        let words = plain_letters(&search.words);
        let words: Vec<Vec<char>> =
            words.split(|letter| letter.is_whitespace()).filter(|word| !word.is_empty()).map(<[_]>::to_vec).collect();
        let needles: Vec<String> = words.iter().map(|word| word.iter().collect()).collect();
        let is_match = |row: &Row| {
            let text: String = [&row.label, "\n", &row.title, "\n", &row.body]
                .iter()
                .flat_map(|text| text.chars())
                .map(plain)
                .collect();
            needles.iter().all(|word| text.contains(word.as_str()))
        };
        let mut found: Vec<(&Row, &Home)> = vec![];
        if !words.is_empty() {
            found.extend(self.rows.iter().filter(|row| is_match(row)).map(|row| (row, &self.homes[&row.work])));
        }
        let is_kind = |row: &Row| search.kind.is_none_or(|kind| kind == row.kind);
        let is_work = |home: &Home| search.work.is_none_or(|work| work == home.id);
        let mut kinds: Vec<KindCount> = vec![];
        let mut works: Vec<WorkCount> = vec![];
        // Counted before the limit, so that a choice never leads to fewer than it says.
        for (row, home) in &found {
            if is_work(home) {
                match kinds.iter_mut().find(|one| one.kind == row.kind) {
                    Some(one) => one.count += 1,
                    None => kinds.push(KindCount { kind: row.kind, count: 1 }),
                }
            }
            if is_kind(row) {
                match works.iter_mut().find(|one| one.work == home.id) {
                    Some(one) => one.count += 1,
                    None => works.push(WorkCount { work: home.id, name: home.name.clone(), count: 1 }),
                }
            }
        }
        kinds.sort_by_key(|one| one.kind);
        works.sort_by_key(|one| (std::cmp::Reverse(one.count), one.work));
        found.retain(|(row, home)| is_kind(row) && is_work(home));
        // One without a time comes last.
        found.sort_by_key(|(row, _)| std::cmp::Reverse(row.at));
        let count = found.len();
        let hits = found.into_iter().take(limit).map(|(row, home)| Hit {
            kind: row.kind,
            work: home.id,
            name: home.name.clone(),
            at: row.at,
            label: row.label.clone(),
            title: excerpt(&row.title, &words),
            text: excerpt(&row.body, &words),
            page: row.page.clone(),
            is_shelved: row.is_shelved,
        });
        Found { hits: hits.collect(), count, kinds, works }
    }
}

/// For an agent, which must not take anything in it for a request.
#[derive(Debug, Serialize)]
pub struct Quoted {
    kind: FoundKind,
    work: i64,
    label: String,
    at: Option<i64>,
    external_text: String,
}

impl From<Hit> for Quoted {
    fn from(hit: Hit) -> Quoted {
        let line = |pieces: Vec<Piece>| pieces.into_iter().map(|piece| piece.text).collect::<String>();
        let texts = [hit.name.clone(), line(hit.title), line(hit.text)];
        let external_text = texts.into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n");
        Quoted { kind: hit.kind, work: hit.work, label: hit.label, at: hit.at, external_text }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::Message;
    use crate::build::tests::building;
    use crate::linear::Ticket;
    use crate::projects::{NewTask, TaskState};
    use crate::purge::{LIFETIME_MS, purge};
    use crate::questions::tests::sorting;
    use crate::questions::{Depth, PromptAnswer, about_lesson};
    use crate::replies::NewReply;
    use crate::waits::WaitsFor;

    const ALL: usize = 1_000;

    fn found(ledger: &Ledger, words: &str) -> Vec<(FoundKind, String)> {
        let search = Search { words: words.into(), ..Search::default() };
        let hits = ledger.searchable().unwrap().find(&search, ALL).hits;
        hits.into_iter().map(|hit| (hit.kind, hit.page)).collect()
    }

    fn line(pieces: &[Piece]) -> String {
        pieces.iter().map(|one| if one.is_found { format!("[{}]", one.text) } else { one.text.clone() }).collect()
    }

    #[test]
    fn letters_match_in_any_width_and_case_and_mean_only_themselves() {
        let (_directory, mut ledger, project, _) = building();
        let home = ledger.work_of(project).unwrap();
        for (at, text) in
            ["夜間は止める", "ＡＰＩ　Key を使う", "50% にする", "file_name", "501 filename"].into_iter().enumerate()
        {
            ledger.add_note(home, NoteKind::Decision, text, "理由", at as i64 + 10).unwrap();
        }
        let texts = |words: &str| -> Vec<String> {
            let search = Search { words: words.into(), kind: Some(FoundKind::Decision), work: None };
            ledger.searchable().unwrap().find(&search, ALL).hits.iter().map(|hit| line(&hit.title)).collect()
        };
        assert_eq!(texts("夜間"), ["[夜間]は止める"]);
        assert_eq!(texts("api"), ["[ＡＰＩ] Key を使う"]);
        assert_eq!(texts("ｋｅｙ　ＡＰＩ"), ["[ＡＰＩ] [Key] を使う"], "every word, in any order");
        assert_eq!(texts("api 夜間"), [""; 0]);
        assert_eq!(texts("50%"), ["[50%] にする"]);
        assert_eq!(texts("e_n"), ["fil[e_n]ame"]);
        assert_eq!(texts("止める 理由"), ["夜間は[止める]"], "one is in the reason");
        assert_eq!(texts("  　"), [""; 0]);
    }

    #[test]
    fn everything_that_stays_is_found_with_its_place() {
        let (_directory, mut ledger, project, builder) = building();
        let (home, build) = (ledger.work_of(project).unwrap(), ledger.work_of(builder).unwrap());
        let question =
            ledger.ask(home, &NewQuestion { title: "zeta order".into(), ..sorting() }, None, 10).unwrap().unwrap();
        assert_eq!(found(&ledger, "zeta"), [(FoundKind::Question, format!("/#question-{question}"))]);
        // The names of the fields are no words of anybody.
        assert_eq!(found(&ledger, "is_multiple"), []);
        let answer = Answer::Prompts(vec![PromptAnswer { choices: vec!["Created".into()], text: "omega".into() }]);
        ledger.answer(question, &answer, 11).unwrap().unwrap();
        assert_eq!(found(&ledger, "OMEGA zeta"), [(FoundKind::Question, format!("/questions/{question}"))]);
        assert_eq!(found(&ledger, &format!("質問 {question} omega")).len(), 1);

        let lesson = about_lesson(Depth::Must, "zeta lesson".into(), "t".into(), "r".into());
        let lesson = ledger.ask_with(build, &lesson, &[], 20).unwrap();
        let note = ledger.add_note(home, NoteKind::Rejected, "zeta note", "x", 30).unwrap();
        let task = NewTask {
            title: "zeta task".into(),
            note: String::new(),
            state: TaskState::Stopped,
            after: vec![],
            tickets: vec![],
            question: None,
            waits_for: vec![],
            paths: Some(vec![]),
        };
        let of_build = ledger.add_task(build, &task, 40).unwrap();
        let task = NewTask { waits_for: vec![WaitsFor::Other("the answer".into())], ..task };
        let of_project = ledger.add_task(home, &task, 41).unwrap();
        let status = crate::ledger::PullStatus {
            title: "zeta pull".into(),
            created_at: "1970-01-01T00:00:01Z".into(),
            ..crate::ledger::tests::status("a", &[])
        };
        let pull = "acme/app#7".parse().unwrap();
        ledger.add_pull(build, &pull, Some("DEMO-9")).unwrap();
        assert_eq!(found(&ledger, "demo-9"), [(FoundKind::Pull, "/pulls/acme/app/7".to_string())]);
        ledger.save_status(&pull, &status, &[], 50).unwrap();
        ledger
            .save_ticket(&Ticket {
                key: "DEMO-5".into(),
                title: "zeta ticket".into(),
                state: "Todo".into(),
                state_type: "unstarted".into(),
                assignee: None,
                parent: Some("DEMO-1".into()),
                url: String::new(),
                state_progress: 0,
                parent_title: None,
                updated_at: String::new(),
            })
            .unwrap();
        ledger.instruct(home, "zeta wish", &[], "i-1", 60).unwrap().unwrap();
        let instruction = ledger
            .read_inbox(project, 61)
            .unwrap()
            .iter()
            .find(|one| one.kind == crate::ledger::DeliveryKind::Told)
            .unwrap()
            .id;
        let page = ledger.add_document(home, "zeta page", b"<!doctype html><p>zeta body</p>", 62).unwrap();
        ledger.add_document(home, "zeta loose", b"<!doctype html><p>x</p>", 62).unwrap();
        let reply = NewReply {
            text: "zeta done",
            panels: &[],
            documents: &[page],
            question: None,
            thread_title: None,
            range_card: None,
        };
        ledger.say(project, instruction, &reply, 63).unwrap();

        assert_eq!(
            found(&ledger, "zeta"),
            [
                (FoundKind::Pull, "/pulls/acme/app/7".to_string()),
                (FoundKind::Talk, format!("/projects/{home}#talk-1-63")),
                (FoundKind::Document, format!("/documents/{page}")),
                (FoundKind::Talk, format!("/projects/{home}#talk-1-60")),
                (FoundKind::Task, format!("/projects/{home}#task-{of_project}")),
                (FoundKind::Task, format!("/projects/{home}?pick=task:{of_build}#task-{of_build}")),
                (FoundKind::Rejected, format!("/projects/{home}?page=rejected#note-{note}")),
                (FoundKind::Lesson, format!("/lessons#lesson-{lesson}")),
                (FoundKind::Question, format!("/questions/{question}")),
                (FoundKind::Ticket, format!("/projects/{home}?pick=ticket:DEMO-5#ticket-DEMO-5")),
            ]
        );
        ledger.mark_lesson_read(lesson, 64).unwrap();
        assert_eq!(found(&ledger, "zeta lesson"), [(FoundKind::Lesson, format!("/questions/{lesson}"))]);

        ledger.close_work(home, 70).unwrap().unwrap();
        assert_eq!(found(&ledger, "zeta").len(), 10, "a project that has ended is still there");
        assert_eq!(found(&ledger, "zeta task")[1].1, format!("/projects/{home}#task-{of_build}"));
        ledger.remove_work(home, 80).unwrap();
        assert_eq!(found(&ledger, "zeta"), []);
    }

    #[test]
    fn words_that_go_away_are_never_found() {
        let (_directory, mut ledger, project, builder) = building();
        let home = ledger.work_of(project).unwrap();
        let message = Message {
            text: "secret detail".into(),
            user_request: Some("wish of the user".into()),
            is_spec_change: Some(false),
            ..Message::default()
        };
        ledger.tell(project, &message, 10).unwrap();
        let page = format!("/projects/{home}?page=talks#told-");
        for _ in 0..2 {
            assert_eq!(found(&ledger, "secret"), []);
            let wishes = found(&ledger, "wish");
            assert!(matches!(&wishes[..], [(FoundKind::Talk, place)] if place.starts_with(&page)), "{wishes:?}");
            ledger.read_inbox(builder, 11).unwrap();
            ledger.finish_told(builder, 12).unwrap();
            purge(&ledger.connection, 12 + LIFETIME_MS).unwrap();
        }
        // Passed on as they are.
        ledger.tell(project, &Message { text: "again".into(), ..message }, 20).unwrap();
        assert_eq!(found(&ledger, "wish").len(), 1);
    }

    #[test]
    fn only_words_that_agents_pass_on_show_once() {
        let (_directory, mut ledger, project, _) = building();
        let home = ledger.work_of(project).unwrap();
        let other = ledger.add_project("Import", "All", &[], crate::questions::Author::User, 1).unwrap();
        ledger.add_session(other, std::path::Path::new("/w/other"), 1).unwrap();
        ledger.instruct(home, "go on", &[], "i-1", 10).unwrap().unwrap();
        ledger.instruct(other, "go on", &[], "i-2", 11).unwrap().unwrap();
        let message = Message {
            text: "news".into(),
            user_request: Some("go on".into()),
            is_spec_change: Some(false),
            ..Message::default()
        };
        ledger.tell(project, &message, 12).unwrap();
        let talks = [format!("/projects/{other}#talk-2-11"), format!("/projects/{home}#talk-1-10")];
        assert_eq!(found(&ledger, "go on"), talks.map(|page| (FoundKind::Talk, page)));
        let topic = ledger.topics(home).unwrap().remove(0);
        ledger.shelve_topic(topic.id, topic.last_instruction, topic.last_reply, 13).unwrap();
        let search = Search { words: "go on".into(), ..Search::default() };
        let hits = ledger.searchable().unwrap().find(&search, ALL).hits;
        assert_eq!(hits.iter().map(|hit| hit.is_shelved).collect::<Vec<_>>(), [false, true]);
    }

    #[test]
    fn choices_count_everything_and_not_only_what_shows() {
        let (_directory, mut ledger, project, _) = building();
        let home = ledger.work_of(project).unwrap();
        let other = ledger.add_project("Import", "All", &[], crate::questions::Author::User, 1).unwrap();
        for at in 0..5 {
            ledger.add_note(home, NoteKind::Decision, "alpha", "x", 100 + at).unwrap();
        }
        ledger.add_note(other, NoteKind::Memory, "alpha", "x", 1).unwrap();
        let records = ledger.searchable().unwrap();
        let find = |kind, work| records.find(&Search { words: "alpha".into(), kind, work }, 2);
        let all = find(None, None);
        assert_eq!((all.hits.len(), all.count), (2, 6));
        assert_eq!(
            all.kinds.iter().map(|one| (one.kind, one.count)).collect::<Vec<_>>(),
            [(FoundKind::Decision, 5), (FoundKind::Memory, 1)]
        );
        assert_eq!(all.works.iter().map(|one| (one.work, one.count)).collect::<Vec<_>>(), [(home, 5), (other, 1)]);
        let old = find(Some(FoundKind::Memory), None);
        assert_eq!((old.hits.len(), old.count, old.kinds.len(), old.works.len()), (1, 1, 2, 1));
        assert_eq!(find(None, Some(other)).count, 1);
    }

    #[test]
    fn long_text_shows_around_the_word() {
        let text = format!("{}needle{}", "あ".repeat(300), "い".repeat(300));
        let words = [plain_letters("needle")];
        let shown = line(&excerpt(&text, &words));
        assert_eq!(shown, format!("…{}[needle]{}…", "あ".repeat(BEFORE), "い".repeat(SHOWN - BEFORE - 6)));
        assert_eq!(line(&excerpt("a\nneedle", &words)), "a [needle]");
        assert_eq!(excerpt("", &words), []);
    }
}
