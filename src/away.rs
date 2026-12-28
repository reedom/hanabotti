//! What happened while the user was away, one card for each project. Agents write the words of a card when something
//! changes, and nobody wakes them for it when the user comes back. What went wrong comes from the records alone.
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::build;
use crate::delivery::{self, Step};
use crate::ledger::{Ledger, PullKey};
use crate::outbox::SendState;
use crate::projects::{NoteKind, WorkKind};
use crate::questions::{Depth, QuestionKind, QuestionState};

/// `present` holds the last time at which the user did something in the app. Only the latest time away stays.
pub(crate) const CHANGES: &str = "
CREATE TABLE present (id INTEGER PRIMARY KEY CHECK (id = 1), at INTEGER NOT NULL);
CREATE TABLE away (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    since INTEGER NOT NULL,
    until INTEGER NOT NULL,
    entries TEXT NOT NULL,
    is_read INTEGER NOT NULL DEFAULT 0
);
";

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "DROP TABLE away; DROP TABLE present;";

/// The user remembers what was there an hour ago.
const SHORT: i64 = 60 * 60 * 1000;

/// The latest words of each work. A project speaks for its build. What the user has read is old, so one row is enough.
pub(crate) const NEWS_CHANGES: &str = "
CREATE TABLE news (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work INTEGER NOT NULL UNIQUE REFERENCES works (id),
    changed TEXT NOT NULL,
    next TEXT NOT NULL,
    is_owner_turn INTEGER NOT NULL,
    at INTEGER NOT NULL
);
";

/// Each has to be read at a glance.
const LONGEST_NEWS: usize = 60;

/// What an agent wrote for the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct News {
    pub changed: String,
    /// Empty when nothing is left to do.
    pub next: String,
    pub is_owner_turn: bool,
}

/// Words that the user has not read yet. New ones must not push something important out.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Unread {
    pub id: i64,
    #[serde(flatten)]
    pub news: News,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct AwayCard {
    /// The project for its build.
    #[cfg_attr(test, ts(type = "number"))]
    pub home: i64,
    pub name: String,
    pub troubles: Vec<String>,
    /// None when only the troubles are there to tell.
    pub changed: Option<String>,
    pub next: Option<String>,
    pub is_owner_turn: bool,
    /// The pull requests that `changed` does not count.
    pub done: usize,
}

/// A line of a summary from before there were cards. The latest one can still be in the database.
#[derive(Deserialize)]
struct OldEntry {
    part: OldPart,
    home: i64,
    name: String,
    text: String,
    more: Option<String>,
    page: String,
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OldPart {
    Waiting,
    Done,
    Decided,
    Trouble,
}

/// What the records have about one project.
#[derive(Default)]
struct Found {
    name: String,
    troubles: Vec<String>,
    done: usize,
    decided: usize,
    asked: usize,
    /// How the work ended, when nothing else tells of it.
    end: Option<&'static str>,
    news: Option<News>,
}

impl Found {
    fn card(self, home: i64) -> Option<AwayCard> {
        let Found { name, troubles, done, decided, asked, end, news } = self;
        let counts = [("済んだ PR", done), ("決まったこと", decided), ("新しい質問", asked)];
        let counts: Vec<String> =
            counts.iter().filter(|(_, count)| *count > 0).map(|(what, count)| format!("{what} {count} 件")).collect();
        let counts = if counts.is_empty() { end.map(str::to_string) } else { Some(counts.join("、")) };
        let card = match news {
            Some(News { changed, next, is_owner_turn }) => {
                let next = (!next.is_empty()).then_some(next);
                AwayCard { home, name, troubles, changed: Some(changed), next, is_owner_turn, done }
            }
            None => AwayCard { home, name, troubles, changed: counts, next: None, is_owner_turn: false, done: 0 },
        };
        (card.changed.is_some() || !card.troubles.is_empty()).then_some(card)
    }
}

fn cards(found: BTreeMap<i64, Found>) -> Vec<AwayCard> {
    let mut cards: Vec<AwayCard> = found.into_iter().filter_map(|(home, found)| found.card(home)).collect();
    cards.sort_by_key(|card| (card.troubles.is_empty(), !card.is_owner_turn));
    cards
}

fn with_more(text: String, more: Option<&str>) -> String {
    more.map(|more| format!("{text}（{more}）")).unwrap_or(text)
}

fn stored_cards(text: &str) -> Result<Vec<AwayCard>> {
    if let Ok(cards) = serde_json::from_str(text) {
        return Ok(cards);
    }
    let mut found: BTreeMap<i64, Found> = BTreeMap::new();
    for OldEntry { part, home, name, text, more, page } in serde_json::from_str::<Vec<OldEntry>>(text)? {
        let found = found.entry(home).or_insert_with(|| Found { name, ..Found::default() });
        match part {
            OldPart::Waiting => {}
            OldPart::Done if page.starts_with("/pulls/") => found.done += 1,
            OldPart::Done => found.end = Some(FINISHED),
            OldPart::Decided => found.decided += 1,
            OldPart::Trouble => found.troubles.push(with_more(text, more.as_deref())),
        }
    }
    Ok(cards(found))
}

const FINISHED: &str = "仕事が完了した";
const AT_THE_END: &str = "PR が、決めた範囲の終わりまで進んだ";

/// It does not change any more, so nothing moves while the user reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Away {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub since: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub until: i64,
    pub cards: Vec<AwayCard>,
    pub is_read: bool,
}

/// How far one pull request came while the user was away.
struct Progress {
    pull: PullKey,
    work: i64,
    title: String,
    is_merged: bool,
}

fn environment(step: Step) -> &'static str {
    match step {
        Step::Qa => "QA",
        _ => "dev",
    }
}

fn progress(connection: &Connection, since: i64, until: i64) -> Result<Vec<Progress>> {
    // One that was only checked in this time counts as well.
    let mut statement = connection.prepare_cached(
        "SELECT repo, number, work, ifnull(status ->> '$.title', ''),
                EXISTS (SELECT 1 FROM pull_changes AS change WHERE change.repo = pulls.repo
                    AND change.number = pulls.number AND change.state = 'merged' AND at > ?1 AND at <= ?2) AS is_merged
         FROM pulls WHERE is_merged OR EXISTS (SELECT 1 FROM step_results AS result WHERE result.repo = pulls.repo
             AND result.number = pulls.number AND at > ?1 AND at <= ?2) ORDER BY rowid",
    )?;
    let found = statement.query_map([since, until], |row| {
        let pull = PullKey { repo: row.get(0)?, number: row.get(1)? };
        Ok(Progress { pull, work: row.get(2)?, title: row.get(3)?, is_merged: row.get(4)? })
    })?;
    Ok(found.collect::<rusqlite::Result<_>>()?)
}

impl Ledger {
    /// The user does something in the app now. Puts together what they missed when the last time is long ago. Says
    /// whether there is something new to see.
    pub fn note_present(&mut self, now: i64) -> Result<bool> {
        let last: Option<i64> = self.connection.query_row("SELECT at FROM present", [], |row| row.get(0)).optional()?;
        let is_back = last.is_some_and(|last| now - last >= SHORT);
        if let Some(last) = last.filter(|_| is_back) {
            // What the user has not read yet must not get lost.
            let sql = "SELECT since FROM away WHERE NOT is_read";
            let since = self.connection.query_row(sql, [], |row| row.get(0)).optional()?.unwrap_or(last);
            let cards = self.missed(since, now)?;
            if !cards.is_empty() {
                let transaction = self.connection.transaction()?;
                transaction.execute("DELETE FROM away", [])?;
                transaction.execute(
                    "INSERT INTO away (since, until, entries) VALUES (?1, ?2, ?3)",
                    params![since, now, serde_json::to_string(&cards)?],
                )?;
                transaction.execute("UPDATE present SET at = ?1", [now])?;
                transaction.commit()?;
                return Ok(true);
            }
        }
        self.connection.execute(
            "INSERT INTO present (id, at) VALUES (1, ?1) ON CONFLICT (id) DO UPDATE SET at = max(at, excluded.at)",
            [now],
        )?;
        Ok(false)
    }

    pub fn away(&self) -> Result<Option<Away>> {
        let sql = "SELECT id, since, until, entries, is_read FROM away";
        let row = self.connection.query_row(sql, [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, String>(3)?, row.get(4)?))
        });
        let Some((id, since, until, entries, is_read)) = row.optional()? else { return Ok(None) };
        let cards = stored_cards(&entries)?;
        Ok((!cards.is_empty()).then_some(Away { id, since, until, cards, is_read }))
    }

    /// `id` names the one that the user saw, which another may have replaced.
    pub fn mark_away_read(&self, id: i64) -> Result<()> {
        self.connection.execute("UPDATE away SET is_read = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Writes what the user reads about a work after some time away. Returns the earlier words instead when the user has
    /// not read them and `replaces` does not name them, so that the agent puts both together first.
    pub fn tell_news(&mut self, work: i64, news: &News, replaces: Option<i64>, now: i64) -> Result<Option<Unread>> {
        for (name, text) in [("changed", &news.changed), ("next", &news.next)] {
            let length = text.chars().count();
            if length > LONGEST_NEWS {
                bail!("{name} has {length} characters. At most {LONGEST_NEWS} fit. Keep what matters most to the user");
            }
            if text.contains(char::is_control) {
                bail!("{name} is one line");
            }
        }
        if news.changed.trim().is_empty() {
            bail!("changed must not be empty");
        }
        if news.is_owner_turn && news.next.trim().is_empty() {
            bail!("next has to say what the user does, because it is their turn");
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let kind: WorkKind = transaction.query_row("SELECT kind FROM works WHERE id = ?1", [work], |row| row.get(0))?;
        if kind == WorkKind::Build {
            bail!("the agent of the project writes this, not the one of its build. Tell it with \"hanabotti tell\"");
        }
        let sql = "SELECT id, changed, next, is_owner_turn FROM news WHERE work = ?1 AND (
                       at > ifnull((SELECT at FROM present), 0)
                       OR EXISTS (SELECT 1 FROM away WHERE NOT is_read AND news.at > since AND news.at <= until))";
        let unread = transaction.query_row(sql, [work], |row| {
            let news = News { changed: row.get(1)?, next: row.get(2)?, is_owner_turn: row.get(3)? };
            Ok(Unread { id: row.get(0)?, news })
        });
        if let Some(unread) = unread.optional()?.filter(|unread| replaces != Some(unread.id)) {
            return Ok(Some(unread));
        }
        transaction.execute(
            "INSERT OR REPLACE INTO news (work, changed, next, is_owner_turn, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![work, news.changed.trim(), news.next.trim(), news.is_owner_turn, now],
        )?;
        transaction.commit()?;
        Ok(None)
    }

    fn news_between(&self, since: i64, until: i64) -> Result<Vec<(i64, News)>> {
        let sql = "SELECT work, changed, next, is_owner_turn FROM news JOIN works ON works.id = news.work
                   WHERE at > ?1 AND at <= ?2 AND removed_at IS NULL";
        let mut statement = self.connection.prepare_cached(sql)?;
        let found = statement.query_map([since, until], |row| {
            Ok((row.get(0)?, News { changed: row.get(1)?, next: row.get(2)?, is_owner_turn: row.get(3)? }))
        })?;
        Ok(found.collect::<rusqlite::Result<_>>()?)
    }

    fn missed(&self, since: i64, until: i64) -> Result<Vec<AwayCard>> {
        let is_new = |at: i64| at > since && at <= until;
        let mut all: BTreeMap<i64, Found> = BTreeMap::new();
        let mut note = |work: i64, change: &mut dyn FnMut(&mut Found)| -> Result<()> {
            let home = build::project_of(&self.connection, work)?.unwrap_or(work);
            let found = match all.entry(home) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(place) => {
                    let sql = "SELECT name FROM works WHERE id = ?1";
                    let name = self.connection.query_row(sql, [home], |row| row.get(0))?;
                    place.insert(Found { name, ..Found::default() })
                }
            };
            change(found);
            Ok(())
        };
        for (work, news) in self.news_between(since, until)? {
            note(work, &mut |found| found.news = Some(news.clone()))?;
        }
        for question in self.questions()?.into_iter().filter(|one| one.state == QuestionState::Open) {
            // The card of another question stands for it.
            if question.shown_with.is_some() {
                continue;
            }
            let failed = match question.sending.as_ref().map(|one| one.state) {
                Some(SendState::NotSent) => Some("送れなかった"),
                Some(SendState::Unknown) => Some("届いたか分からない"),
                _ => None,
            };
            let is_stuck = matches!(question.content.kind, QuestionKind::Stuck | QuestionKind::MergeFailed);
            if failed.is_some() || is_stuck {
                let trouble = with_more(question.content.title, failed);
                note(question.work, &mut |found| found.troubles.push(trouble.clone()))?;
            } else if is_new(question.created_at) {
                note(question.work, &mut |found| found.asked += 1)?;
            }
        }
        for card in &self.board()? {
            if let Some(session) = card.session.as_ref().filter(|session| session.is_unresponsive) {
                let what = if session.start_trouble.is_some() {
                    "エージェントを起動できない"
                } else if session.limit.is_some() {
                    "エージェントが Claude の利用の上限で止まっている"
                } else {
                    "エージェントが反応していない"
                };
                let trouble = with_more(what.into(), session.start_trouble.as_deref());
                note(card.id, &mut |found| found.troubles.push(trouble.clone()))?;
            }
            let is_decided = |kind: NoteKind, at: i64| kind == NoteKind::Decision && is_new(at);
            let decided = card.about.notes.iter().filter(|note| is_decided(note.kind, note.created_at)).count();
            if decided > 0 {
                note(card.id, &mut |found| found.decided += decided)?;
            }
        }
        for Progress { pull, work, title, is_merged } in progress(&self.connection, since, until)? {
            let results = delivery::results(&self.connection, &pull)?;
            let results: Vec<_> = results.into_iter().filter(|result| is_new(result.at)).collect();
            let failed: Vec<_> = results.iter().filter(|result| !result.is_ok).collect();
            for result in &failed {
                let text = format!("{} の確認で不具合: {title}", environment(result.step));
                let trouble = with_more(text, Some(&result.text));
                note(work, &mut |found| found.troubles.push(trouble.clone()))?;
            }
            if failed.is_empty() && (is_merged || !results.is_empty()) {
                note(work, &mut |found| found.done += 1)?;
            }
        }
        for (work, _) in delivery::finished_between(&self.connection, since, until)? {
            note(work, &mut |found| found.end = Some(AT_THE_END))?;
        }
        // The agent says so itself when it has no pull request.
        let mut statement = self.connection.prepare_cached(
            "SELECT id FROM works WHERE removed_at IS NULL AND finished_at > ?1 AND finished_at <= ?2 ORDER BY id",
        )?;
        let told = statement.query_map([since, until], |row| row.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        for work in told {
            note(work, &mut |found| {
                found.end.get_or_insert(FINISHED);
            })?;
        }
        for lesson in self.lessons()?.into_iter().filter(|one| is_new(one.created_at)) {
            if lesson.content.depth == Some(Depth::Must) {
                note(lesson.work, &mut |found| found.decided += 1)?;
            }
        }
        Ok(cards(all))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::{add, building};
    use crate::delivery::NewPull;
    use crate::ledger::tests::{ledger, pull, status};
    use crate::ledger::{PullState, PullStatus};
    use crate::outbox::{PostError, tests::draft};
    use crate::questions::tests::sorting;
    use crate::questions::{Answer, NewQuestion, about_lesson};

    const HOUR: i64 = SHORT;

    fn news(changed: &str, next: &str, is_owner_turn: bool) -> News {
        News { changed: changed.into(), next: next.into(), is_owner_turn }
    }

    fn cards_of(ledger: &Ledger) -> Vec<AwayCard> {
        ledger.away().unwrap().map(|away| away.cards).unwrap_or_default()
    }

    fn changed(ledger: &Ledger) -> Vec<Option<String>> {
        cards_of(ledger).into_iter().map(|card| card.changed).collect()
    }

    fn merge(ledger: &mut Ledger, pull: &PullKey, at: i64) {
        let done = PullStatus { state: PullState::Merged, title: "Export".into(), ..status("a", &[]) };
        ledger.save_status(pull, &done, &[], at).unwrap();
    }

    #[test]
    fn night_shows_once_and_stays_until_it_is_read() {
        let (_directory, mut ledger, project, session) = building();
        let home = ledger.work_of(project).unwrap();
        add(&mut ledger, session, 1, &[]).unwrap();
        ledger.add_note(home, NoteKind::Decision, "Before", "x", 5).unwrap();
        assert!(!ledger.note_present(10).unwrap(), "nobody was there before");
        assert!(!ledger.note_present(10 + HOUR - 1).unwrap(), "the user remembers it");
        let left = 10 + HOUR - 1;
        ledger.add_note(home, NoteKind::Decision, "At night", "x", left + 1).unwrap();
        ledger.add_note(home, NoteKind::Rejected, "No news", "x", left + 1).unwrap();
        let lesson = about_lesson(Depth::Must, "To know".into(), "t".into(), "r".into());
        let build = ledger.work_of(session).unwrap();
        ledger.ask_with(build, &lesson, &[], left + 2).unwrap();
        merge(&mut ledger, &"acme/app#1".parse().unwrap(), left + 3);
        ledger.ask(home, &NewQuestion { title: "Which?".into(), ..sorting() }, None, left + 4).unwrap();

        let back = left + 9 * HOUR;
        assert!(ledger.note_present(back).unwrap());
        let counts = "済んだ PR 1 件、決まったこと 2 件、新しい質問 1 件";
        let expected = AwayCard {
            home,
            name: "Exports".into(),
            troubles: vec![],
            changed: Some(counts.into()),
            next: None,
            is_owner_turn: false,
            done: 0,
        };
        assert_eq!(cards_of(&ledger), std::slice::from_ref(&expected));
        let away = ledger.away().unwrap().unwrap();
        assert_eq!((away.since, away.until, away.is_read), (left, back, false));

        // What happens now moves nothing.
        ledger.tell_news(home, &news("Later", "", false), None, back + 1).unwrap();
        assert!(!ledger.note_present(back + 2).unwrap());
        assert_eq!(cards_of(&ledger), [expected]);

        // Unread, so the next one goes on from the same beginning.
        assert!(ledger.note_present(back + 3 * HOUR).unwrap());
        assert_eq!(ledger.away().unwrap().unwrap().since, left);
        assert_eq!((changed(&ledger), cards_of(&ledger)[0].done), (vec![Some("Later".into())], 1));
        let read = ledger.away().unwrap().unwrap().id;
        ledger.mark_away_read(away.id).unwrap();
        assert!(!ledger.away().unwrap().unwrap().is_read, "the page still showed the one before");
        ledger.mark_away_read(read).unwrap();

        // The open question from before is no change, and the words are old by now.
        assert!(!ledger.note_present(back + 5 * HOUR).unwrap());
        ledger.add_note(home, NoteKind::Decision, "Next day", "x", back + 6 * HOUR).unwrap();
        assert!(ledger.note_present(back + 9 * HOUR).unwrap());
        assert_eq!(changed(&ledger), [Some("決まったこと 1 件".into())]);
    }

    #[test]
    fn many_records_make_one_card_for_each_project() {
        let (_directory, mut ledger) = ledger();
        ledger.note_present(10).unwrap();
        for name in 1..=6 {
            let pulls: Vec<NewPull> = (1..=9).map(|number| NewPull::new(pull(name * 100 + number), None)).collect();
            let work = ledger.register(&format!("Work {name}"), &pulls, 1).unwrap();
            for number in 1..=9 {
                merge(&mut ledger, &pull(name * 100 + number), 20);
            }
            for text in 0..6 {
                ledger.add_note(work, NoteKind::Decision, &format!("Decision {text}"), "x", 20).unwrap();
            }
        }
        assert!(ledger.note_present(10 + HOUR).unwrap());
        assert_eq!(changed(&ledger), vec![Some("済んだ PR 9 件、決まったこと 6 件".to_string()); 6]);
    }

    #[test]
    fn trouble_comes_first_and_then_what_waits_for_the_user() {
        let (_directory, mut ledger) = ledger();
        let mut add = |name: &str, number| ledger.register(name, &[NewPull::new(pull(number), None)], 1).unwrap();
        let [quiet, plain, turn, broken] =
            [("Quiet", 1), ("Plain", 2), ("Turn", 3), ("Broken", 4)].map(|(a, b)| add(a, b));
        ledger.note_present(10).unwrap();
        ledger.tell_news(plain, &news("Faster", "", false), None, 20).unwrap();
        ledger.tell_news(turn, &news("Ready to look at", "Look at the draft", true), None, 20).unwrap();
        let stuck = NewQuestion { kind: QuestionKind::Stuck, title: "The checks fail".into(), ..sorting() };
        // It also shows when it is older than the time away, because it still goes wrong.
        ledger.ask(broken, &stuck, None, 5).unwrap();
        assert!(ledger.note_present(10 + HOUR).unwrap());
        let seen = cards_of(&ledger);
        assert_eq!(seen.iter().map(|card| card.home).collect::<Vec<_>>(), [broken, turn, plain], "not {quiet}");
        assert_eq!((&seen[0].troubles, &seen[0].changed), (&vec!["The checks fail".to_string()], &None));
        assert_eq!((seen[1].next.as_deref(), seen[1].is_owner_turn), (Some("Look at the draft"), true));
        assert_eq!((seen[2].next.as_deref(), seen[2].is_owner_turn), (None, false));
    }

    #[test]
    fn unread_words_come_back_before_new_ones_replace_them() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.register("Label", &[NewPull::new(pull(1), None)], 1).unwrap();
        let first = news("Filters work", "Phones", false);
        assert_eq!(ledger.tell_news(work, &first, None, 5).unwrap(), None);
        let both = news("Filters work, also on phones", "", false);
        let unread = ledger.tell_news(work, &both, None, 6).unwrap().expect("the user was never there");
        assert_eq!(unread.news, first);
        assert_eq!(ledger.tell_news(work, &both, Some(unread.id + 1), 6).unwrap().unwrap(), unread);
        assert_eq!(ledger.tell_news(work, &both, Some(unread.id), 6).unwrap(), None);

        // The user uses the app, and then goes.
        ledger.note_present(10).unwrap();
        assert_eq!(ledger.tell_news(work, &first, None, 20).unwrap(), None);
        assert!(ledger.note_present(10 + HOUR).unwrap());
        let unread = ledger.tell_news(work, &both, None, 11 + HOUR).unwrap().expect("the summary is not read");
        assert_eq!(unread.news, first);
        ledger.mark_away_read(ledger.away().unwrap().unwrap().id).unwrap();
        assert_eq!(ledger.tell_news(work, &both, None, 11 + HOUR).unwrap(), None);
    }

    #[test]
    fn words_are_short_and_come_from_the_agent_of_the_project() {
        let (_directory, mut ledger, project, builder) = building();
        let [home, build] = [project, builder].map(|session| ledger.work_of(session).unwrap());
        let longest = "あ".repeat(LONGEST_NEWS);
        for (work, news, refusal) in [
            (home, news(&format!("{longest}あ"), "", false), "61 characters"),
            (home, news("Done", &format!("{longest}あ"), false), "61 characters"),
            (home, news("Done\nand more", "", false), "one line"),
            (home, news(" ", "Next", false), "empty"),
            (home, news("Done", "", true), "their turn"),
            (build, news("Done", "", false), "the agent of the project"),
        ] {
            let error = ledger.tell_news(work, &news, None, 5).unwrap_err().to_string();
            assert!(error.contains(refusal), "{error}");
        }
        assert_eq!(ledger.tell_news(home, &news(&longest, &longest, true), None, 5).unwrap(), None);
        let concierge = ledger.start_concierge(6).unwrap();
        assert_eq!(ledger.tell_news(concierge, &news("Sorted", "", false), None, 6).unwrap(), None);
    }

    #[test]
    fn pull_request_that_failed_a_check_is_trouble_and_not_done() {
        let (_directory, mut ledger, _, session) = building();
        add(&mut ledger, session, 1, &[]).unwrap();
        ledger.note_present(10).unwrap();
        let write = |ledger: &Ledger, step: &str, is_ok: bool, is_checked: bool| {
            let sql = "INSERT INTO step_results (repo, number, step, is_ok, text, at, is_checked)
                       VALUES ('acme/app', 1, ?1, ?2, 'It broke', 20, ?3)";
            ledger.connection.execute(sql, params![step, is_ok, is_checked]).unwrap();
        };
        write(&ledger, "dev", true, false);
        assert!(ledger.note_present(10 + HOUR).unwrap());
        assert_eq!(changed(&ledger), [Some("済んだ PR 1 件".into())]);
        write(&ledger, "qa", false, true);
        assert!(ledger.note_present(10 + 2 * HOUR).unwrap());
        let card = cards_of(&ledger).remove(0);
        assert_eq!(card.changed, None);
        assert!(
            card.troubles[0].starts_with("QA の確認で不具合") && card.troubles[0].ends_with("（It broke）"),
            "{card:?}"
        );
    }

    #[test]
    fn work_at_its_end_is_there_once() {
        let (_directory, mut ledger) = ledger();
        let new = NewPull { reach: Step::Merge, ..NewPull::new(pull(1), None) };
        ledger.register("Label", &[new], 1).unwrap();
        ledger.note_present(10).unwrap();
        merge(&mut ledger, &pull(1), 20);
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        assert!(ledger.note_present(10 + HOUR).unwrap());
        assert_eq!(changed(&ledger), [Some("済んだ PR 1 件".into())]);
        ledger.mark_away_read(ledger.away().unwrap().unwrap().id).unwrap();
        assert!(!ledger.note_present(10 + 9 * HOUR).unwrap(), "nothing new");
    }

    #[test]
    fn text_that_did_not_go_out_is_trouble() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.register("Label", &[NewPull::new(pull(1), None)], 1).unwrap();
        ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        let question = ledger.ask(work, &draft(), None, 2).unwrap().unwrap();
        ledger.note_present(10).unwrap();
        ledger.answer(question, &Answer::Send { text: "72 hours".into(), seen: None }, 11).unwrap().unwrap();
        ledger.begin_send().unwrap().unwrap();
        ledger.finish_send(question, &Err(PostError::NotSent("no channel".into())), 12).unwrap();
        assert!(ledger.note_present(10 + HOUR).unwrap());
        let card = cards_of(&ledger).remove(0);
        assert!(card.troubles[0].ends_with("（送れなかった）") && card.changed.is_none(), "{card:?}");
    }

    #[test]
    fn summary_from_before_there_were_cards_still_opens() {
        let (_directory, ledger) = ledger();
        let write = |entries: &str| {
            let sql = "INSERT OR REPLACE INTO away (id, since, until, entries) VALUES (1, 10, 20, ?1)";
            ledger.connection.execute(sql, [entries]).unwrap();
        };
        write(
            r#"[{"part":"waiting","home":3,"name":"Other","text":"Which?","more":null,"page":"/\u0023question-1"},
            {"part":"done","home":2,"name":"Exports","text":"Export（マージ）","more":"x","page":"/pulls/acme/app/1"},
            {"part":"done","home":2,"name":"Exports","text":"いまある PR 1 件が、決めた範囲の終わりまで進んだ","more":null,"page":"/projects/2"},
            {"part":"decided","home":2,"name":"Exports","text":"CSV","more":null,"page":"/projects/2?page=decision"},
            {"part":"trouble","home":4,"name":"Label","text":"Question","more":"送れなかった","page":"/"}]"#,
        );
        let cards = cards_of(&ledger);
        assert_eq!(cards.iter().map(|card| card.home).collect::<Vec<_>>(), [4, 2]);
        assert_eq!(cards[0].troubles, ["Question（送れなかった）"]);
        assert_eq!(cards[1].changed.as_deref(), Some("済んだ PR 1 件、決まったこと 1 件"));
        write(r#"[{"part":"waiting","home":3,"name":"Other","text":"Which?","more":null,"page":"/"}]"#);
        assert_eq!(ledger.away().unwrap(), None, "an empty summary tells nothing");
    }
}
