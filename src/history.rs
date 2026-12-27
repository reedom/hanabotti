//! When the tasks and pull requests changed, and which of them belong together.
use anyhow::{Result, bail};
use rusqlite::{Connection, TransactionBehavior, params};

use crate::build;
use crate::ledger::{Ledger, PullKey};

/// Triggers write the changes, because many places change a state. What happened before is unknown: `updated_at` moves
/// with every note, so it does not tell when a state began. `is_start_known` marks what this version found.
pub(crate) const CHANGES: &str = "
CREATE TABLE task_tickets (
    task INTEGER NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    PRIMARY KEY (task, key)
);
INSERT INTO task_tickets (task, key) SELECT id, ticket FROM tasks WHERE ticket IS NOT NULL ORDER BY id;
ALTER TABLE tasks DROP COLUMN ticket;
CREATE TABLE task_pulls (
    task INTEGER NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    PRIMARY KEY (task, repo, number),
    FOREIGN KEY (repo, number) REFERENCES pulls (repo, number) ON DELETE CASCADE
);
CREATE TABLE task_changes (
    id INTEGER PRIMARY KEY,
    task INTEGER NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    state TEXT NOT NULL,
    at INTEGER NOT NULL,
    is_start_known INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX task_changes_by_task ON task_changes (task);
INSERT INTO task_changes (task, state, at, is_start_known)
    SELECT id, state, CAST(unixepoch('subsec') * 1000 AS INTEGER), 0 FROM tasks WHERE state <> 'done' ORDER BY id;
CREATE TRIGGER record_new_task AFTER INSERT ON tasks BEGIN
    INSERT INTO task_changes (task, state, at) VALUES (NEW.id, NEW.state, NEW.updated_at);
END;
CREATE TRIGGER record_task AFTER UPDATE OF state ON tasks WHEN NEW.state <> OLD.state BEGIN
    INSERT INTO task_changes (task, state, at) VALUES (NEW.id, NEW.state, NEW.updated_at);
END;
CREATE TABLE pull_changes (
    id INTEGER PRIMARY KEY,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    state TEXT NOT NULL,
    at INTEGER NOT NULL,
    FOREIGN KEY (repo, number) REFERENCES pulls (repo, number) ON DELETE CASCADE
);
CREATE INDEX pull_changes_by_pull ON pull_changes (repo, number);
CREATE TRIGGER record_pull AFTER UPDATE OF status ON pulls
WHEN NEW.status ->> '$.state' IS NOT OLD.status ->> '$.state' BEGIN
    INSERT INTO pull_changes (repo, number, state, at)
        VALUES (NEW.repo, NEW.number, NEW.status ->> '$.state', NEW.checked_at);
END;
";

/// Takes the place of the tickets that the task had.
pub(crate) fn set_tickets(connection: &Connection, task: i64, tickets: &[String]) -> Result<()> {
    connection.execute("DELETE FROM task_tickets WHERE task = ?1", [task])?;
    for ticket in tickets {
        connection.execute("INSERT OR IGNORE INTO task_tickets (task, key) VALUES (?1, ?2)", params![task, ticket])?;
    }
    Ok(())
}

/// Says which tasks went into the pull request, in place of the earlier ones. A task can go into several.
pub(crate) fn set_tasks(connection: &Connection, work: i64, pull: &PullKey, tasks: &[i64]) -> Result<()> {
    let pull = build::own_pull(connection, work, pull)?;
    connection.execute("DELETE FROM task_pulls WHERE repo = ?1 AND number = ?2", params![pull.repo, pull.number])?;
    for task in tasks {
        let is_own: bool = connection.query_row(
            "SELECT count(*) > 0 FROM tasks WHERE id = ?1 AND work = ?2",
            [*task, work],
            |row| row.get(0),
        )?;
        if !is_own {
            bail!("this work has no task {task}");
        }
        connection.execute(
            "INSERT OR IGNORE INTO task_pulls (task, repo, number) VALUES (?1, ?2, ?3)",
            params![task, pull.repo, pull.number],
        )?;
    }
    Ok(())
}

impl Ledger {
    /// Works for tasks that are done as well, because the pull request often comes after them.
    pub fn set_pull_tasks(&mut self, session: i64, pull: &PullKey, tasks: &[i64]) -> Result<()> {
        let work = self.work_of(session)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_tasks(&transaction, work, pull, tasks)?;
        transaction.commit()?;
        Ok(())
    }
}

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "
DROP TRIGGER record_new_task;
DROP TRIGGER record_task;
DROP TRIGGER record_pull;
ALTER TABLE tasks ADD COLUMN ticket TEXT;
UPDATE tasks SET ticket = (SELECT key FROM task_tickets WHERE task = id);
DROP TABLE task_tickets;
DROP TABLE task_pulls;
DROP TABLE task_changes;
DROP TABLE pull_changes;
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::delivery::{NewPull, Step};
    use crate::ledger::tests::{pull, status};
    use crate::ledger::{PullState, PullStatus};
    use crate::projects::{NewTask, TaskState};
    use crate::purge::LIFETIME_MS;
    use crate::questions;

    const PROJECT: i64 = 1;
    const BUILD: i64 = 2;

    fn add_task(ledger: &mut Ledger, tickets: &[&str], now: i64) -> i64 {
        let tickets = tickets.iter().map(ToString::to_string).collect();
        let new = NewTask { title: "Compare".into(), paths: Some(vec![]), tickets, ..NewTask::default() };
        ledger.add_task(BUILD, &new, now).unwrap()
    }

    fn add_pull(ledger: &mut Ledger, session: i64, number: u32, tasks: &[i64]) -> Result<()> {
        let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(number), None) };
        ledger.add_build_pull(session, &new, "2999-01-01T00:00:00Z", &[], tasks)
    }

    fn rows(ledger: &Ledger, sql: &str) -> Vec<String> {
        let mut statement = ledger.connection.prepare(sql).unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    fn task_changes(ledger: &Ledger) -> Vec<String> {
        rows(ledger, "SELECT task || ' ' || state || ' ' || at FROM task_changes ORDER BY id")
    }

    fn pull_changes(ledger: &Ledger) -> Vec<String> {
        rows(ledger, "SELECT number || ' ' || state || ' ' || at FROM pull_changes ORDER BY id")
    }

    /// The tickets and pull requests of each task.
    fn links(ledger: &Ledger) -> Vec<(Vec<String>, Vec<String>)> {
        let build = ledger.board().unwrap().into_iter().find(|work| work.id == BUILD).unwrap();
        build.about.tasks.into_iter().map(|task| (task.tickets, task.pulls)).collect()
    }

    #[test]
    fn every_new_state_of_a_task_has_its_time() {
        let (_directory, mut ledger, _, session) = building();
        let task = add_task(&mut ledger, &[], 10);
        ledger.start_task(session, task, 4, 20).unwrap();
        ledger.set_task(BUILD, task, TaskState::Running, Some("Half of it"), 30).unwrap();
        let question = ledger.ask(BUILD, &questions::tests::sorting(), None, 35).unwrap().unwrap();
        ledger.wait_for_answer(BUILD, task, question, None, 40).unwrap();
        ledger.withdraw(session, question, 50).unwrap();
        ledger.set_task(BUILD, task, TaskState::Done, None, 60).unwrap();
        let expected = ["stopped 10", "running 20", "waiting 40", "stopped 50", "done 60"];
        assert_eq!(task_changes(&ledger), expected.map(|change| format!("{task} {change}")));
    }

    #[test]
    fn only_a_new_state_of_a_pull_is_a_change() {
        let (_directory, mut ledger, _, session) = building();
        add_pull(&mut ledger, session, 1, &[]).unwrap();
        for (state, at) in [(PullState::Open, 10), (PullState::Open, 20), (PullState::Merged, 30)] {
            let status = PullStatus { state, ..status("abc", &[]) };
            ledger.save_status(&pull(1), &status, &[], at).unwrap();
        }
        assert_eq!(pull_changes(&ledger), ["1 open 10", "1 merged 30"]);
        assert_eq!(
            ledger.board().unwrap().iter().flat_map(|work| &work.pulls).map(|pull| pull.ended_at).collect::<Vec<_>>(),
            [Some(30)]
        );
    }

    #[test]
    fn task_belongs_to_tickets_and_pulls() {
        let (_directory, mut ledger, _, session) = building();
        ledger.link_ticket(PROJECT, "DEMO-2").unwrap();
        let both = add_task(&mut ledger, &["DEMO-2", "DEMO-1", "DEMO-2"], 10);
        let other = add_task(&mut ledger, &[], 10);
        ledger.start_task(session, both, 4, 20).unwrap();
        ledger.set_task(BUILD, both, TaskState::Done, None, 30).unwrap();
        let before = task_changes(&ledger);

        assert!(add_pull(&mut ledger, session, 1, &[both, 99]).is_err());
        assert!(ledger.open_pulls().unwrap().is_empty(), "nothing of it stays");
        add_pull(&mut ledger, session, 1, &[both, other]).unwrap();
        add_pull(&mut ledger, session, 2, &[both]).unwrap();
        let (first, second) = (pull(1).to_string(), pull(2).to_string());
        let tickets = vec!["DEMO-2".to_string(), "DEMO-1".into()];
        assert_eq!(links(&ledger), [(tickets.clone(), vec![first.clone(), second.clone()]), (vec![], vec![first])]);

        ledger.set_pull_tasks(session, &pull(1), &[other]).unwrap();
        assert_eq!(links(&ledger)[0], (tickets, vec![second]));
        assert_eq!(task_changes(&ledger), before, "a link changes no state");
        assert!(ledger.set_pull_tasks(session, &pull(9), &[other]).is_err());
    }

    #[test]
    fn removed_work_leaves_nothing_for_the_next_owner_of_its_pull() {
        let (_directory, mut ledger, _, session) = building();
        let task = add_task(&mut ledger, &["DEMO-1"], 10);
        add_pull(&mut ledger, session, 1, &[task]).unwrap();
        ledger.save_status(&pull(1), &status("abc", &[]), &[], 10).unwrap();
        ledger.remove_work(BUILD, 20).unwrap();
        let other = ledger.add_work("Other", 30).unwrap();
        ledger.add_pull(other, &pull(1), None).unwrap();
        assert!(task_changes(&ledger).is_empty() && pull_changes(&ledger).is_empty());
        assert!(rows(&ledger, "SELECT repo FROM task_pulls UNION SELECT key FROM task_tickets").is_empty());
    }

    #[test]
    fn times_go_14_days_after_the_end_and_the_links_stay() {
        let (_directory, mut ledger, _, session) = building();
        let task = add_task(&mut ledger, &["DEMO-1"], 10);
        add_pull(&mut ledger, session, 1, &[task]).unwrap();
        ledger.save_status(&pull(1), &status("abc", &[]), &[], 10).unwrap();
        let before = links(&ledger);
        ledger.close_work(PROJECT, 20).unwrap().unwrap();
        crate::purge::purge(&ledger.connection, 20 + LIFETIME_MS - 1).unwrap();
        assert!(!task_changes(&ledger).is_empty() && !pull_changes(&ledger).is_empty());
        crate::purge::purge(&ledger.connection, 20 + LIFETIME_MS).unwrap();
        assert!(task_changes(&ledger).is_empty() && pull_changes(&ledger).is_empty());
        ledger.reopen_work(PROJECT, 30).unwrap().unwrap();
        assert_eq!(links(&ledger), before);
    }

    #[test]
    fn update_keeps_the_tickets_and_invents_no_start() {
        let (directory, mut ledger, _, session) = building();
        let running = add_task(&mut ledger, &["DEMO-1"], 10);
        let done = add_task(&mut ledger, &[], 10);
        ledger.start_task(session, running, 4, 20).unwrap();
        ledger.set_task(BUILD, done, TaskState::Done, None, 30).unwrap();
        ledger
            .connection
            .execute_batch(&format!(
                "{} {} {} {} {} {} {} {} {} {} {} {} {} {} {UNDO} PRAGMA user_version = 27;",
                crate::failures::UNDO,
                crate::topics::UNDO,
                crate::away::UNDO,
                crate::limits::UNDO,
                crate::usage::UNDO,
                crate::changes::UNDO,
                crate::pause::UNDO,
                crate::delivery::UNDO,
                crate::resume::UNDO,
                crate::claude::UNDO,
                crate::replies::UNDO,
                crate::pictures::UNDO,
                crate::quotes::UNDO,
                crate::subagents::UNDO
            ))
            .unwrap();
        drop(ledger);
        let ledger = Ledger::open(&directory.path().join("data/test.db")).unwrap();
        assert_eq!(links(&ledger)[0].0, ["DEMO-1"]);
        let sql =
            "SELECT task || ' ' || state || ' ' || is_start_known || ' ' || (at > 1000000000000) FROM task_changes";
        assert_eq!(rows(&ledger, sql), [format!("{running} running 0 1")]);
    }
}
