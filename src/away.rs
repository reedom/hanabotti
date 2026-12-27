//! What happened while the user was away, put together from the records. No agent writes any of it.
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::build;
use crate::delivery::{self, Step};
use crate::ledger::{Ledger, PullKey};
use crate::outbox::SendState;
use crate::projects::{NoteKind, Turn};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Waiting,
    Done,
    Decided,
    Trouble,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Entry {
    pub part: Part,
    /// The project for its build.
    #[cfg_attr(test, ts(type = "number"))]
    pub home: i64,
    pub name: String,
    pub text: String,
    /// What nobody has checked, or what went wrong.
    pub more: Option<String>,
    /// The place in the app.
    pub page: String,
}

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
    pub entries: Vec<Entry>,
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
            let entries = self.missed(since, now)?;
            if !entries.is_empty() {
                let transaction = self.connection.transaction()?;
                transaction.execute("DELETE FROM away", [])?;
                transaction.execute(
                    "INSERT INTO away (since, until, entries) VALUES (?1, ?2, ?3)",
                    params![since, now, serde_json::to_string(&entries)?],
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
        Ok(Some(Away { id, since, until, entries: serde_json::from_str(&entries)?, is_read }))
    }

    /// `id` names the one that the user saw, which another may have replaced.
    pub fn mark_away_read(&self, id: i64) -> Result<()> {
        self.connection.execute("UPDATE away SET is_read = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    fn missed(&self, since: i64, until: i64) -> Result<Vec<Entry>> {
        let is_new = |at: i64| at > since && at <= until;
        let mut entries = vec![];
        let mut add = |part, work: i64, text: String, more: Option<String>, page: Option<String>| -> Result<()> {
            let home = build::project_of(&self.connection, work)?.unwrap_or(work);
            let sql = "SELECT name FROM works WHERE id = ?1";
            let name = self.connection.query_row(sql, [home], |row| row.get(0))?;
            let own = format!("/projects/{home}");
            // The rest of an address leads to a part of that page.
            let page = match page {
                Some(part) if part.starts_with('?') => own + &part,
                Some(page) => page,
                None => own,
            };
            entries.push(Entry { part, home, name, text, more, page });
            Ok(())
        };
        for question in self.questions()?.into_iter().filter(|one| one.state == QuestionState::Open) {
            // The card of another question stands for it.
            if question.shown_with.is_some() {
                continue;
            }
            let failed =
                question.sending.as_ref().filter(|one| matches!(one.state, SendState::NotSent | SendState::Unknown));
            let is_stuck = matches!(question.content.kind, QuestionKind::Stuck | QuestionKind::MergeFailed);
            let part = if failed.is_some() || is_stuck { Part::Trouble } else { Part::Waiting };
            let more = match failed.map(|one| one.state) {
                Some(SendState::NotSent) => Some("送れなかった".to_string()),
                Some(_) => Some("届いたか分からない".to_string()),
                None => None,
            };
            add(part, question.work, question.content.title, more, Some(format!("/#question-{}", question.id)))?;
        }
        let board = self.board()?;
        for card in &board {
            for thread in card.about.threads.iter().filter(|thread| thread.turn == Turn::Me) {
                let due = thread.due.as_ref().map(|due| format!("期限 {due}"));
                add(Part::Waiting, card.id, format!("返信: {}", thread.title), due, Some("?page=talks".into()))?;
            }
            if let Some(session) = card.session.as_ref().filter(|session| session.is_unresponsive) {
                let what = if session.start_trouble.is_some() {
                    "エージェントを起動できない"
                } else {
                    "エージェントが反応していない"
                };
                add(Part::Trouble, card.id, what.into(), session.start_trouble.clone(), None)?;
            }
            for note in card.about.notes.iter().filter(|note| is_new(note.created_at)) {
                if note.kind == NoteKind::Decision {
                    add(Part::Decided, card.id, note.text.clone(), None, Some("?page=decision".into()))?;
                }
            }
        }
        for Progress { pull, work, title, is_merged } in progress(&self.connection, since, until)? {
            let results = delivery::results(&self.connection, &pull)?;
            let results: Vec<_> = results.into_iter().filter(|result| is_new(result.at)).collect();
            let page = Some(format!("/pulls/{}/{}", pull.repo, pull.number));
            let mut steps = if is_merged { vec!["マージ".to_string()] } else { vec![] };
            for result in &results {
                let name = environment(result.step);
                if !result.is_ok {
                    add(
                        Part::Trouble,
                        work,
                        format!("{name} の確認で不具合: {title}"),
                        Some(result.text.clone()),
                        page.clone(),
                    )?;
                } else if result.is_checked {
                    steps.push(format!("{name} の確認"));
                }
            }
            let unchecked: Vec<String> = results
                .into_iter()
                .filter(|result| result.is_ok)
                .filter_map(|result| {
                    if result.is_checked {
                        result.unchecked
                    } else {
                        Some(format!("{} では確かめていない", environment(result.step)))
                    }
                })
                .collect();
            if steps.is_empty() && unchecked.is_empty() {
                continue;
            }
            let text = if steps.is_empty() { title } else { format!("{title}（{}）", steps.join("、")) };
            let more = (!unchecked.is_empty()).then(|| format!("確かめていない点: {}", unchecked.join("、")));
            add(Part::Done, work, text, more, page)?;
        }
        let finished = delivery::finished_between(&self.connection, since, until)?;
        for (work, count) in &finished {
            add(Part::Done, *work, format!("いまある PR {count} 件が、決めた範囲の終わりまで進んだ"), None, None)?;
        }
        // The agent says so itself when it has no pull request.
        let mut statement = self.connection.prepare_cached(
            "SELECT id FROM works WHERE removed_at IS NULL AND finished_at > ?1 AND finished_at <= ?2 ORDER BY id",
        )?;
        let told = statement.query_map([since, until], |row| row.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        for work in told.into_iter().filter(|work| finished.iter().all(|(one, _)| one != work)) {
            add(Part::Done, work, "仕事が完了した".into(), None, None)?;
        }
        for lesson in self.lessons()?.into_iter().filter(|one| is_new(one.created_at)) {
            if lesson.content.depth == Some(Depth::Must) {
                add(
                    Part::Decided,
                    lesson.work,
                    lesson.content.title,
                    None,
                    Some(format!("/lessons#lesson-{}", lesson.id)),
                )?;
            }
        }
        // Both sorts keep the order within a project.
        entries.sort_by_key(|entry| (entry.part, entry.home));
        Ok(entries)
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
    use crate::projects::NoteKind;
    use crate::questions::tests::sorting;
    use crate::questions::{Answer, NewQuestion, about_lesson};

    const HOUR: i64 = SHORT;

    fn texts(ledger: &Ledger) -> Vec<(Part, String)> {
        let entries = ledger.away().unwrap().map(|away| away.entries).unwrap_or_default();
        entries.into_iter().map(|entry| (entry.part, entry.text)).collect()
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
        let pull: PullKey = "acme/app#1".parse().unwrap();
        let done = PullStatus { state: PullState::Merged, title: "Export".into(), ..status("a", &[]) };
        ledger.save_status(&pull, &done, &[], left + 3).unwrap();
        ledger.ask(home, &NewQuestion { title: "Which?".into(), ..sorting() }, None, left + 4).unwrap();

        let back = left + 9 * HOUR;
        assert!(ledger.note_present(back).unwrap());
        let expected = [
            (Part::Waiting, "Which?".to_string()),
            (Part::Done, "Export（マージ）".to_string()),
            (Part::Decided, "At night".to_string()),
            (Part::Decided, "To know".to_string()),
        ];
        assert_eq!(texts(&ledger), expected);
        let away = ledger.away().unwrap().unwrap();
        assert_eq!((away.since, away.until, away.is_read), (left, back, false));
        assert!(away.entries.iter().all(|entry| entry.home == home && entry.name == "Exports"));

        // What happens now moves nothing.
        ledger.add_note(home, NoteKind::Decision, "Later", "x", back + 1).unwrap();
        assert!(!ledger.note_present(back + 2).unwrap());
        assert_eq!(texts(&ledger), expected);

        // Unread, so the next one goes on from the same beginning.
        assert!(ledger.note_present(back + 3 * HOUR).unwrap());
        assert_eq!((texts(&ledger).len(), ledger.away().unwrap().unwrap().since), (5, left));
        let read = ledger.away().unwrap().unwrap().id;
        ledger.mark_away_read(away.id).unwrap();
        assert!(!ledger.away().unwrap().unwrap().is_read, "the page still showed the one before");
        ledger.mark_away_read(read).unwrap();

        ledger.add_note(home, NoteKind::Decision, "Next day", "x", back + 4 * HOUR).unwrap();
        assert!(ledger.note_present(back + 9 * HOUR).unwrap());
        assert_eq!(texts(&ledger), [(Part::Waiting, "Which?".into()), (Part::Decided, "Next day".into())]);
    }

    #[test]
    fn results_name_what_nobody_checked() {
        let (_directory, mut ledger, _, session) = building();
        add(&mut ledger, session, 1, &[]).unwrap();
        ledger.note_present(10).unwrap();
        let write = |ledger: &Ledger, step: &str, is_ok: bool, unchecked: Option<&str>| {
            let sql = "INSERT INTO step_results (repo, number, step, is_ok, text, at, unchecked)
                       VALUES ('acme/app', 1, ?1, ?2, 'It broke', 20, ?3)";
            ledger.connection.execute(sql, params![step, is_ok, unchecked]).unwrap();
        };
        write(&ledger, "dev", true, Some("the menu"));
        write(&ledger, "qa", false, None);
        assert!(ledger.note_present(10 + HOUR).unwrap());
        let entries = ledger.away().unwrap().unwrap().entries;
        let seen: Vec<_> = entries.iter().map(|one| (one.part, one.more.as_deref(), one.page.as_str())).collect();
        let page = "/pulls/acme/app/1";
        assert_eq!(
            seen,
            [(Part::Done, Some("確かめていない点: the menu"), page), (Part::Trouble, Some("It broke"), page)]
        );
    }

    #[test]
    fn result_that_nobody_could_check_is_there_without_a_merge() {
        let (_directory, mut ledger, _, session) = building();
        add(&mut ledger, session, 1, &[]).unwrap();
        ledger.note_present(10).unwrap();
        let sql = "INSERT INTO step_results (repo, number, step, is_ok, text, at, is_checked)
                   VALUES ('acme/app', 1, 'dev', 1, 'No access', 20, 0)";
        ledger.connection.execute(sql, []).unwrap();
        assert!(ledger.note_present(10 + HOUR).unwrap());
        let entry = ledger.away().unwrap().unwrap().entries.remove(0);
        assert_eq!((entry.part, entry.more.as_deref()), (Part::Done, Some("確かめていない点: dev では確かめていない")));
    }

    #[test]
    fn work_at_its_end_is_there_once() {
        let (_directory, mut ledger) = ledger();
        let new = NewPull { reach: Step::Merge, ..NewPull::new(pull(1), None) };
        let work = ledger.register("Label", &[new], 1).unwrap();
        ledger.note_present(10).unwrap();
        let done = PullStatus { state: PullState::Merged, title: "Export".into(), ..status("a", &[]) };
        ledger.save_status(&pull(1), &done, &[], 20).unwrap();
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        assert!(ledger.note_present(10 + HOUR).unwrap());
        let end = "いまある PR 1 件が、決めた範囲の終わりまで進んだ".to_string();
        assert_eq!(texts(&ledger), [(Part::Done, "Export（マージ）".into()), (Part::Done, end)]);
        assert_eq!(ledger.away().unwrap().unwrap().entries[1].page, format!("/projects/{work}"));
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
        let entry = ledger.away().unwrap().unwrap().entries.remove(0);
        assert_eq!((entry.part, entry.more.as_deref()), (Part::Trouble, Some("送れなかった")));
    }
}
