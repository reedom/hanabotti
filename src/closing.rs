//! The end of a project that keeps its records, and how it goes on later. Only the app may ask for either.
use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::build;
use crate::delivery;
use crate::ledger::{self, DeliveryKind, Ledger, WorkCard};
use crate::projects::{TaskState, WorkKind};
use crate::questions::{self, Question, Refused};
use crate::resume::Stage;
use crate::routing;
use crate::talks::Talks;

/// A build has the same `closed_at` as its project. `closing` says that the tab of an ended session still has to close:
/// 'due' until somebody tries, and 'failed' until the user tries again.
pub(crate) const CHANGES: &str = "
ALTER TABLE works ADD COLUMN closed_at INTEGER;
ALTER TABLE sessions ADD COLUMN closing TEXT;
";

const REOPENED: &str = "オーナーが、終えた案件を再開した。残っている記録を読んで続ける。終えたときに取り下げた質問は戻らないので、\
     答えが要るなら改めて聞く。PR は、いまの状態を確かめてから pr ready を出し直す";

/// A project that has ended, without its records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ClosedWork {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub name: String,
    pub kind: WorkKind,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub build: Option<i64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub closed_at: i64,
    /// The tab of an agent could not be closed, so the agent may still run.
    pub is_tab_left: bool,
}

/// All that a project that has ended keeps.
#[derive(Debug, PartialEq, Eq)]
pub struct Records {
    /// The project, then its build.
    pub works: Vec<WorkCard>,
    /// The one that ended last comes first.
    pub questions: Vec<Question>,
    pub talks: Talks,
}

struct Found {
    kind: WorkKind,
    project: Option<i64>,
    is_removed: bool,
    is_closed: bool,
}

fn find(connection: &Connection, work: i64) -> Result<Option<Found>> {
    let sql = "SELECT kind, project, removed_at IS NOT NULL, closed_at IS NOT NULL FROM works WHERE id = ?1";
    let read = |row: &rusqlite::Row<'_>| {
        Ok(Found { kind: row.get(0)?, project: row.get(1)?, is_removed: row.get(2)?, is_closed: row.get(3)? })
    };
    Ok(connection.query_row(sql, [work], read).optional()?)
}

pub(crate) fn is_closed(connection: &Connection, work: i64) -> Result<bool> {
    Ok(find(connection, work)?.is_some_and(|found| found.is_closed))
}

/// The reason why the work neither ends nor goes on by itself.
fn refusal(found: Option<&Found>) -> Option<Refused> {
    match found {
        None | Some(Found { is_removed: true, .. }) => Some(Refused::Invalid("この案件はありません")),
        Some(Found { kind: WorkKind::Concierge, .. }) => Some(Refused::Invalid("総合コンシェルジュは終えられません")),
        Some(Found { project: Some(_), .. }) => Some(Refused::Invalid("実装は、案件と一緒に終わります")),
        Some(_) => None,
    }
}

/// The work and its build.
fn members(connection: &Connection, work: i64) -> Result<Vec<i64>> {
    Ok([Some(work), build::build_of(connection, work)?].into_iter().flatten().collect())
}

/// Ends one work, without looking whether it may end.
pub(crate) fn close(connection: &Connection, work: i64, now: i64) -> Result<()> {
    // The agent hears of a failing check again when the work goes on. Nobody would ask the user about it otherwise.
    let stuck = "SELECT json_extract(content, '$.pull.repo'), json_extract(content, '$.pull.number') FROM questions
                 WHERE work = ?1 AND kind = 'stuck' AND state = 'open'";
    connection.execute(&format!("DELETE FROM failures WHERE (repo, number) IN ({stuck})"), [work])?;
    connection.execute(&format!("UPDATE pulls SET needs_user = 0 WHERE (repo, number) IN ({stuck})"), [work])?;
    questions::close_all_of(connection, work, now)?;
    connection.execute(
        "UPDATE questions SET is_finished = 1 WHERE session IN (SELECT id FROM sessions WHERE work = ?1)",
        [work],
    )?;
    delivery::take_ready_back(connection, work, None)?;
    connection.execute("UPDATE pulls SET wake_at = NULL WHERE work = ?1", [work])?;
    connection.execute(
        "UPDATE tasks SET state = ?2, question = NULL, updated_at = ?3 WHERE work = ?1 AND state IN (?4, ?5)",
        params![work, TaskState::Stopped, now, TaskState::Running, TaskState::Waiting],
    )?;
    connection.execute(
        "UPDATE tasks SET place = NULL, kept_by = NULL, has_passed = 0, is_released = 0 WHERE work = ?1",
        [work],
    )?;
    build::make_room(connection)?;
    routing::hand_back(connection, work, now)?;
    // They speak of a moment that is over when the work goes on.
    connection.execute(
        "DELETE FROM deliveries WHERE work = ?1 AND kind = ?2 AND read_at IS NULL",
        params![work, serde_json::to_string(&DeliveryKind::Resume)?],
    )?;
    connection.execute(
        "UPDATE sessions SET ended_at = ?2, closing = iif(block IS NULL, NULL, 'due') WHERE work = ?1 AND ended_at IS NULL",
        [work, now],
    )?;
    connection.execute("UPDATE works SET closed_at = ?2, wake_at = NULL WHERE id = ?1", [work, now])?;
    Ok(())
}

impl Ledger {
    /// Ends the work and its build, and keeps their records. The tabs close afterwards. For a work that has ended, it has
    /// the tabs that are left closed again.
    pub fn close_work(&mut self, work: i64, now: i64) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found = find(&transaction, work)?;
        if let Some(refused) = refusal(found.as_ref()) {
            return Ok(Err(refused));
        }
        let is_closed = found.is_some_and(|found| found.is_closed);
        for member in members(&transaction, work)? {
            if is_closed {
                let sql = "UPDATE sessions SET closing = 'due' WHERE work = ?1 AND closing = 'failed'";
                transaction.execute(sql, [member])?;
            } else {
                close(&transaction, member, now)?;
            }
        }
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// Lets the work and its build go on with new agents, which read the records.
    pub fn reopen_work(&mut self, work: i64, now: i64) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found = find(&transaction, work)?;
        if let Some(refused) = refusal(found.as_ref()) {
            return Ok(Err(refused));
        }
        if !found.is_some_and(|found| found.is_closed) {
            return Ok(Err(Refused::Invalid("この案件は終わっていません")));
        }
        let members = members(&transaction, work)?;
        for member in &members {
            let sql = "SELECT EXISTS (SELECT 1 FROM sessions WHERE work = ?1 AND closing IS NOT NULL)";
            if transaction.query_row(sql, [member], |row| row.get(0))? {
                // Two agents would work in the same folder.
                return Ok(Err(Refused::Invalid(
                    "前のエージェントの表示がまだ閉じていません。閉じてから再開してください",
                )));
            }
        }
        for member in members {
            transaction.execute("UPDATE works SET closed_at = NULL WHERE id = ?1", [member])?;
            // Somebody else got what people wrote in the meantime.
            transaction.execute("UPDATE watches SET since = ?2, seen = ?2 WHERE work = ?1", [member, now])?;
            let sql = "SELECT cwd FROM sessions WHERE work = ?1 ORDER BY id DESC LIMIT 1";
            let cwd: Option<String> = transaction.query_row(sql, [member], |row| row.get(0)).optional()?;
            let Some(cwd) = cwd else { continue };
            if member == work {
                build::nudge(&transaction, member, &format!("reopened:{member}:{now}"), REOPENED, now)?;
            }
            // The service opens the tab.
            ledger::open_session(&transaction, member, Path::new(&cwd), 0, now)?;
        }
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// The sessions whose tabs have to close, with their blocks.
    pub fn tabs_to_close(&self) -> Result<Vec<(i64, String)>> {
        let mut statement = self
            .connection
            .prepare("SELECT id, block FROM sessions WHERE closing = 'due' AND block IS NOT NULL ORDER BY id")?;
        let tabs = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(tabs.collect::<rusqlite::Result<_>>()?)
    }

    /// All tabs that an agent may still run in, with those of works that were removed and the halves of a restart.
    pub(crate) fn tabs_left(&self) -> Result<Vec<(i64, String)>> {
        let mut statement = self.connection.prepare(
            "SELECT sessions.id, block FROM sessions JOIN works ON works.id = work
              WHERE block IS NOT NULL AND (ended_at IS NULL OR closing IS NOT NULL OR removed_at IS NOT NULL)
             UNION SELECT session, old_block FROM resumptions WHERE old_block IS NOT NULL AND state IN (?1, ?2, ?3)
             UNION SELECT session, new_block FROM resumptions WHERE new_block IS NOT NULL AND state IN (?1, ?2, ?3)
             ORDER BY 1, 2",
        )?;
        // After a restart, the old half stays on record although it is closed.
        let tabs = statement
            .query_map([Stage::Opening, Stage::Moving, Stage::Started], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(tabs.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn forget_tab(&mut self, session: i64, block: &str) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for sql in [
            "UPDATE sessions SET block = NULL, closing = NULL WHERE id = ?1 AND block = ?2",
            "UPDATE resumptions SET old_block = NULL WHERE session = ?1 AND old_block = ?2",
            "UPDATE resumptions SET new_block = NULL WHERE session = ?1 AND new_block = ?2",
        ] {
            transaction.execute(sql, params![session, block])?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Ends the agent. The next one opens with the next news, and learns from the records what the last one knew.
    pub(crate) fn replace_session(&mut self, session: i64, now: i64) -> Result<()> {
        let work = self.work_of(session)?;
        self.end_session(session, now)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("DELETE FROM resumptions WHERE session = ?1", [session])?;
        let sql = "SELECT cwd FROM sessions WHERE id = ?1";
        let cwd: String = transaction.query_row(sql, [session], |row| row.get(0))?;
        ledger::open_session(&transaction, work, Path::new(&cwd), 0, now)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn note_closed_tab(&mut self, session: i64, is_gone: bool) -> Result<()> {
        let sql = "UPDATE sessions SET closing = iif(?2, NULL, 'failed') WHERE id = ?1 AND closing IS NOT NULL";
        self.connection.execute(sql, params![session, is_gone])?;
        Ok(())
    }

    /// The one that ended last comes first.
    pub fn closed_works(&self) -> Result<Vec<ClosedWork>> {
        let mut statement = self.connection.prepare(
            "SELECT id, name, kind, (SELECT build.id FROM works AS build WHERE build.project = works.id AND build.removed_at IS NULL),
                 closed_at,
                 EXISTS (SELECT 1 FROM sessions JOIN works AS member ON member.id = work
                         WHERE closing = 'failed' AND ifnull(member.project, member.id) = works.id)
             FROM works WHERE closed_at IS NOT NULL AND removed_at IS NULL AND project IS NULL
             ORDER BY closed_at DESC, id DESC",
        )?;
        let works = statement.query_map([], |row| {
            Ok(ClosedWork {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                build: row.get(3)?,
                closed_at: row.get(4)?,
                is_tab_left: row.get(5)?,
            })
        })?;
        Ok(works.collect::<rusqlite::Result<_>>()?)
    }

    /// None unless the work has ended.
    pub fn records(&self, work: i64) -> Result<Option<Records>> {
        let found = find(&self.connection, work)?;
        if refusal(found.as_ref()).is_some() || !found.is_some_and(|found| found.is_closed) {
            return Ok(None);
        }
        let members = members(&self.connection, work)?;
        Ok(Some(Records {
            works: self.cards(&members)?,
            questions: questions::all_of(&self.connection, &members)?,
            talks: self.talks_of(work)?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::Message;
    use crate::build::tests::{alone, building};
    use crate::delivery::{NewPull, Step};
    use crate::ledger::tests::{pull, status};
    use crate::ledger::{CheckState, PullStatus};
    use crate::projects::{NewTask, NoteKind};
    use crate::questions::{Answer, Author, PromptAnswer, QuestionState, tests::sorting};

    const PROJECT: i64 = 1;
    const BUILD: i64 = 2;
    const NOW: i64 = 1_000;

    /// A project and its build with one ready pull request, a running task and a question of each.
    fn scene() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger, project, build) = building();
        ledger.set_block(project, "block:1", "session:1").unwrap();
        ledger.set_block(build, "block:2", "session:1").unwrap();
        let new = NewPull { reach: Step::Qa, last: Step::Qa, ..NewPull::new(pull(1), None) };
        ledger.add_build_pull(build, &new, "2999-01-01T00:00:00Z", &[], &[]).unwrap();
        ledger.move_on(&pull(1), None, &green(), &[], 2).unwrap();
        ledger.set_ready(build, &pull(1), "a").unwrap();
        let task = NewTask { title: "Sort".into(), paths: Some(vec!["src".into()]), ..NewTask::default() };
        let task = ledger.add_task(BUILD, &task, 2).unwrap();
        ledger.start_task(build, task, 3, 2).unwrap();
        ledger.add_note(PROJECT, NoteKind::Decision, "Use CSV", "Excel opens it", 2).unwrap();
        ledger.ask(PROJECT, &sorting(), None, 2).unwrap().unwrap();
        (directory, ledger, project, build)
    }

    fn green() -> PullStatus {
        PullStatus {
            merge_state: "CLEAN".into(),
            is_default_base: true,
            is_own: true,
            is_conflicting: Some(false),
            merge_method: Some("merge".into()),
            ..status("a", &[("unit", CheckState::Passed)])
        }
    }

    fn end(ledger: &mut Ledger) {
        ledger.close_work(PROJECT, NOW).unwrap().unwrap();
    }

    fn gone(ledger: &mut Ledger) {
        for (session, _) in ledger.tabs_to_close().unwrap() {
            ledger.note_closed_tab(session, true).unwrap();
        }
    }

    fn refused(result: Result<Result<(), Refused>>) -> String {
        match result.unwrap() {
            Err(Refused::Invalid(reason)) => reason.to_string(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn project_ends_with_its_build_and_leaves_the_board() {
        let (_directory, mut ledger, _, _) = scene();
        end(&mut ledger);
        assert_eq!((ledger.board().unwrap(), ledger.sessions().unwrap()), (vec![], vec![]));
        assert!(ledger.open_pulls().unwrap().is_empty());
        assert!(ledger.questions().unwrap().iter().all(|question| question.state != QuestionState::Open));
        let closed = ClosedWork {
            id: PROJECT,
            name: "Exports".into(),
            kind: WorkKind::Project,
            build: Some(BUILD),
            closed_at: NOW,
            is_tab_left: false,
        };
        assert_eq!(ledger.closed_works().unwrap(), [closed]);
        assert_eq!(ledger.tabs_to_close().unwrap(), [(1, "block:1".into()), (2, "block:2".into())]);
        let left = "SELECT count(*) FROM tasks WHERE state = 'running' OR place IS NOT NULL OR kept_by IS NOT NULL";
        let left: i64 = ledger.connection.query_row(left, [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn records_stay_readable_and_come_back() {
        let (_directory, mut ledger, _, _) = scene();
        ledger.set_goal(PROJECT, "Everyone exports").unwrap();
        let before = ledger.board().unwrap();
        assert!(ledger.records(PROJECT).unwrap().is_none(), "it goes on");
        end(&mut ledger);
        let records = ledger.records(PROJECT).unwrap().unwrap();
        assert!(ledger.records(BUILD).unwrap().is_none());
        assert_eq!(records.questions.iter().filter(|one| one.state == QuestionState::Closed).count(), 1);
        assert!(records.questions.iter().any(|one| one.state == QuestionState::Answered), "the start of the build");
        gone(&mut ledger);
        ledger.reopen_work(PROJECT, NOW + 1).unwrap().unwrap();
        let after = ledger.board().unwrap();
        for cards in [&records.works, &after] {
            for (card, before) in cards.iter().zip(&before) {
                let kept = |card: &WorkCard| {
                    let about = &card.about;
                    let tasks: Vec<_> = about.tasks.iter().map(|task| (task.id, task.title.clone())).collect();
                    let pulls: Vec<_> = card.pulls.iter().map(|pull| (pull.number, pull.reach)).collect();
                    (about.goal.clone(), about.notes.clone(), about.tickets.clone(), tasks, pulls)
                };
                assert_eq!(kept(card), kept(before));
            }
        }
        assert!(ledger.closed_works().unwrap().is_empty());
        assert!(ledger.records(PROJECT).unwrap().is_none());
    }

    #[test]
    fn new_agents_go_on_and_look_at_the_pull_requests_again() {
        let (_directory, mut ledger, project, build) = scene();
        end(&mut ledger);
        gone(&mut ledger);
        ledger.reopen_work(PROJECT, NOW + 1).unwrap().unwrap();
        let sessions = ledger.sessions().unwrap();
        assert_eq!(sessions.iter().map(|one| one.work).collect::<Vec<_>>(), [PROJECT, BUILD]);
        assert!(sessions.iter().all(|one| one.id != project && one.id != build && one.block.is_none()));
        assert!(sessions.iter().all(|one| ledger.unread(one.id).unwrap().is_some_and(|unread| unread.needs_agent)));
        let news = ledger.read_inbox(sessions[0].id, NOW + 2).unwrap();
        assert!(news.iter().any(|one| one.detail == REOPENED), "{news:?}");
        assert!(ledger.questions().unwrap().iter().all(|one| one.state != QuestionState::Open));
        let now = NOW + 3;
        assert!(!ledger.move_on(&pull(1), Some(&green()), &green(), &[], now).unwrap(), "nobody called it ready");
        assert_eq!(ledger.begin_merge(&pull(1), Some(&green()), &green(), 0, now).unwrap(), None);
    }

    #[test]
    fn end_stops_a_merge_that_was_about_to_happen() {
        let (_directory, mut ledger, project, build) = scene();
        questions::close_all_of(&ledger.connection, PROJECT, 3).unwrap();
        for session in [project, build] {
            ledger.read_inbox(session, 3).unwrap();
            ledger.finish_news(session, 3).unwrap();
        }
        let can_merge = ledger.move_on(&pull(1), Some(&green()), &green(), &[], 4).unwrap();
        assert!(can_merge, "{:?}", ledger.board().unwrap()[1].pulls[0].merge_block);
        end(&mut ledger);
        assert_eq!(ledger.begin_merge(&pull(1), Some(&green()), &green(), 0, NOW).unwrap(), None);
    }

    #[test]
    fn nothing_brings_an_agent_back() {
        let (_directory, mut ledger, _, _) = scene();
        let question = ledger.questions().unwrap()[0].id;
        ledger.connection.execute("UPDATE works SET wake_at = 5", []).unwrap();
        ledger.connection.execute("UPDATE pulls SET wake_at = 5", []).unwrap();
        end(&mut ledger);
        let answer = Answer::Prompts(vec![PromptAnswer { choices: vec!["Updated".into()], text: String::new() }]);
        assert_eq!(ledger.answer(question, &answer, NOW).unwrap(), Err(Refused::NotOpen));
        assert!(refused(ledger.comment(question, "Why?", None, NOW)).contains("終えた"));
        assert!(refused(ledger.instruct(PROJECT, "Go on", &[], "one", NOW)).contains("終えた"));
        assert!(refused(ledger.set_reach(&[pull(1)], Step::Pull, NOW)).contains("終えた"));
        assert!(ledger.set_build_reach(BUILD, Step::Pull).is_err());
        ledger.wake_due(NOW + 100 * 86_400_000).unwrap();
        ledger.hand_out_places(4, NOW).unwrap();
        for work in [PROJECT, BUILD] {
            assert!(ledger.add_session(work, Path::new("/tmp"), NOW).is_err());
            assert!(ledger.add_pull(work, &pull(7), None).is_err());
        }
        assert!(ledger.restart_session(1, NOW).is_err());
        assert!(ledger.sessions().unwrap().is_empty());
        assert_eq!(ledger.begin_merge(&pull(1), Some(&green()), &green(), 0, NOW).unwrap(), None);
        assert!(ledger.finished_works().unwrap().is_empty() && ledger.started_builds().unwrap().is_empty());
    }

    #[test]
    fn telling_an_ended_project_says_why_it_fails() {
        let (_directory, mut ledger, _, _) = scene();
        let other = ledger.add_project("Import", "All", &[], Author::User, 1).unwrap();
        let session = ledger.add_session(other, Path::new("/tmp"), 1).unwrap();
        end(&mut ledger);
        let message = Message { to: Some(PROJECT), text: "Hello".into(), ..Message::default() };
        let error = ledger.tell(session, &message, NOW).unwrap_err().to_string();
        assert!(error.contains("ended"), "{error}");
    }

    #[test]
    fn place_of_an_ended_build_goes_to_the_next_task() {
        let (_directory, mut ledger, _, _) = scene();
        let other = ledger.add_build("Filter", "Goal", &["DEMO-2".into()], Step::Pull, Author::User, 1).unwrap();
        let session = ledger.add_session(other, Path::new("/w/other"), 1).unwrap();
        let task = NewTask { title: "Filter".into(), paths: Some(vec!["a".into()]), ..NewTask::default() };
        let task = ledger.add_task(other, &task, 2).unwrap();
        assert!(ledger.start_task(session, task, 1, 3).is_err());
        end(&mut ledger);
        ledger.start_task(session, task, 1, NOW).unwrap();
    }

    #[test]
    fn tab_that_stays_open_is_shown_and_can_be_closed_again() {
        let (_directory, mut ledger, project, build) = scene();
        end(&mut ledger);
        assert!(refused(ledger.reopen_work(PROJECT, NOW)).contains("閉じて"));
        ledger.note_closed_tab(project, true).unwrap();
        ledger.note_closed_tab(build, false).unwrap();
        assert!(ledger.closed_works().unwrap()[0].is_tab_left);
        assert!(ledger.tabs_to_close().unwrap().is_empty(), "nobody tries for ever");
        assert!(refused(ledger.reopen_work(PROJECT, NOW)).contains("閉じて"));
        ledger.close_work(PROJECT, NOW + 5).unwrap().unwrap();
        assert_eq!(ledger.tabs_to_close().unwrap(), [(build, "block:2".into())]);
        gone(&mut ledger);
        let closed = &ledger.closed_works().unwrap()[0];
        assert_eq!((closed.is_tab_left, closed.closed_at), (false, NOW));
        ledger.reopen_work(PROJECT, NOW + 6).unwrap().unwrap();
    }

    #[test]
    fn only_a_project_or_a_work_of_its_own_ends() {
        let (_directory, mut ledger, _, _) = scene();
        let concierge = ledger.start_concierge(1).unwrap();
        for work in [BUILD, concierge, 99] {
            refused(ledger.close_work(work, NOW));
            refused(ledger.reopen_work(work, NOW));
        }
        refused(ledger.reopen_work(PROJECT, NOW));
        assert_eq!(ledger.board().unwrap().len(), 3);

        let (_directory, mut ledger, work, session) = alone(Step::Pull);
        ledger.close_work(work, NOW).unwrap().unwrap();
        assert!(ledger.work_of(session).is_err());
        ledger.reopen_work(work, NOW).unwrap().unwrap();
        assert_eq!(ledger.sessions().unwrap()[0].work, work);
    }

    #[test]
    fn failure_on_the_way_changes_nothing() {
        let (_directory, mut ledger, _, _) = scene();
        let fail = "CREATE TRIGGER fail BEFORE UPDATE OF closed_at ON works WHEN new.id = 2
                    BEGIN SELECT raise(ABORT, 'full'); END";
        ledger.connection.execute_batch(fail).unwrap();
        let before = (ledger.board().unwrap(), ledger.questions().unwrap());
        assert!(ledger.close_work(PROJECT, NOW).is_err());
        assert_eq!((ledger.board().unwrap(), ledger.questions().unwrap()), before);
        ledger.connection.execute_batch("DROP TRIGGER fail").unwrap();
        end(&mut ledger);
        gone(&mut ledger);
        ledger.connection.execute_batch(fail).unwrap();
        assert!(ledger.reopen_work(PROJECT, NOW).is_err());
        assert_eq!((ledger.closed_works().unwrap().len(), ledger.sessions().unwrap().len()), (1, 0));
    }

    #[test]
    fn stuck_pull_request_goes_back_to_the_agent() {
        let (_directory, mut ledger, _, _) = scene();
        for head in ["b", "c", "d"] {
            let failing = status(head, &[("unit", CheckState::Failed)]);
            let stuck = ledger.record_checks(&pull(1), &failing, 3).unwrap();
            ledger.ask_about_stuck(&pull(1), head, &stuck, 3).unwrap();
        }
        assert!(ledger.board().unwrap()[1].pulls[0].needs_user);
        end(&mut ledger);
        assert!(!ledger.records(PROJECT).unwrap().unwrap().works[1].pulls[0].needs_user);
    }
}
