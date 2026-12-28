//! Which subagents of an agent run now, as told by the hooks of Claude Code.
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;

use crate::ledger::Ledger;

/// `hears_subagents` says that the tab opened with the hooks for them. In an older one, only the end of a turn tells
/// which ones run, and `has_counted` says that it did. After an interrupt no hook ends the turn, so `is_interrupted`
/// says that the agent does nothing. The triggers see every way in which an agent ends or starts over.
pub(crate) const CHANGES: &str = "
ALTER TABLE sessions ADD COLUMN hears_subagents INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN has_counted INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN is_interrupted INTEGER NOT NULL DEFAULT 0;
CREATE TABLE subagents (
    id INTEGER PRIMARY KEY,
    session INTEGER NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    agent TEXT NOT NULL,
    label TEXT,
    task INTEGER REFERENCES tasks (id) ON DELETE SET NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER
);
CREATE UNIQUE INDEX running_subagents ON subagents (session, agent) WHERE ended_at IS NULL;
CREATE TRIGGER end_subagents AFTER UPDATE OF ended_at ON sessions WHEN NEW.ended_at IS NOT NULL BEGIN
    UPDATE subagents SET ended_at = NEW.ended_at WHERE session = NEW.id AND ended_at IS NULL;
END;
CREATE TRIGGER restart_subagents AFTER UPDATE OF started_at ON sessions WHEN NEW.started_at <> OLD.started_at BEGIN
    UPDATE subagents SET ended_at = NEW.started_at WHERE session = NEW.id AND ended_at IS NULL;
END;
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Subagent {
    /// The task that its agent named when it started it.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub task: Option<i64>,
    /// None until its agent hears back from it, unless it runs in the background.
    pub label: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at: i64,
}

/// The number in a label like "作業 12: compare". A label that only mentions a task names none.
fn task_in(label: &str) -> Option<i64> {
    let (number, _) = label.trim_start().strip_prefix("作業")?.split_once([':', '：'])?;
    number.trim().parse().ok()
}

/// One that continues has the same `agent` as before and brings no label.
fn start(connection: &Connection, session: i64, agent: &str, now: i64) -> Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO subagents (session, agent, label, task, started_at)
         SELECT ?1, ?2, earlier.label, earlier.task, ?3 FROM (SELECT 1) LEFT JOIN
             (SELECT label, task FROM subagents WHERE session = ?1 AND agent = ?2 ORDER BY id DESC LIMIT 1) AS earlier",
        params![session, agent, now],
    )?;
    Ok(())
}

fn end(connection: &Connection, session: i64, agent: &str, now: i64) -> Result<()> {
    let sql = "UPDATE subagents SET ended_at = ?3 WHERE session = ?1 AND agent = ?2 AND ended_at IS NULL";
    connection.execute(sql, params![session, agent, now])?;
    Ok(())
}

fn name(connection: &Connection, session: i64, agent: &str, label: &str) -> Result<()> {
    connection.execute(
        "UPDATE subagents SET label = ?3,
             task = (SELECT id FROM tasks WHERE id = ?4 AND work = (SELECT work FROM sessions WHERE id = ?1))
         WHERE id = (SELECT max(id) FROM subagents WHERE session = ?1 AND agent = ?2)",
        params![session, agent, label, task_in(label)],
    )?;
    Ok(())
}

/// The hook of a tool runs beside the others, so the start and even the end of the subagent may come first.
fn hear_of_launch(connection: &Connection, session: i64, input: &Value, now: i64) -> Result<()> {
    let result = &input["tool_response"];
    let Some(agent) = result["agentId"].as_str() else { return Ok(()) };
    let sql = "SELECT count(*) > 0 FROM subagents WHERE session = ?1 AND agent = ?2";
    let is_known: bool = connection.query_row(sql, params![session, agent], |row| row.get(0))?;
    if !is_known && result["isAsync"] == true {
        start(connection, session, agent, now)?;
    }
    name(connection, session, agent, input["tool_input"]["description"].as_str().unwrap_or_default())
}

/// At the end of a turn, Claude Code lists all that still runs. That corrects what was missed.
fn count(connection: &Connection, session: i64, tasks: &[Value], now: i64) -> Result<()> {
    let listed: Vec<(&str, &str)> = tasks
        .iter()
        .filter(|task| task["type"] == "subagent")
        .filter_map(|task| Some((task["id"].as_str()?, task["description"].as_str().unwrap_or_default())))
        .collect();
    let running: Vec<String> = connection
        .prepare("SELECT agent FROM subagents WHERE session = ?1 AND ended_at IS NULL")?
        .query_map([session], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for gone in running.iter().filter(|agent| !listed.iter().any(|(listed, _)| listed == agent)) {
        end(connection, session, gone, now)?;
    }
    for (agent, label) in listed {
        start(connection, session, agent, now)?;
        name(connection, session, agent, label)?;
    }
    connection.execute("UPDATE sessions SET has_counted = 1 WHERE id = ?1", [session])?;
    Ok(())
}

impl Ledger {
    /// Takes the input of any hook, and leaves out what says nothing about subagents.
    pub fn hear_of_subagents(&mut self, session: i64, input: &Value, now: i64) -> Result<()> {
        let tool = input["tool_name"].as_str();
        if input["hook_event_name"] == "PostToolUse" && !matches!(tool, Some("Agent" | "TaskStop")) {
            // Agents run many tools at once, and these need no lock.
            return Ok(());
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let agent = || input["agent_id"].as_str().context("the input names no subagent");
        match (input["hook_event_name"].as_str(), tool) {
            (Some("SubagentStart"), _) => start(&transaction, session, agent()?, now)?,
            (Some("SubagentStop"), _) => end(&transaction, session, agent()?, now)?,
            (Some("PostToolUse"), Some("Agent")) => hear_of_launch(&transaction, session, input, now)?,
            // Claude Code reports no end of a subagent that was stopped.
            (Some("PostToolUse"), Some("TaskStop")) => {
                if let Some(agent) = input["tool_response"]["task_id"].as_str() {
                    end(&transaction, session, agent, now)?;
                }
            }
            // It stops those that the agent waits for. Only they have no label yet.
            (Some("Interrupt"), _) => {
                let sql =
                    "UPDATE subagents SET ended_at = ?2 WHERE session = ?1 AND ended_at IS NULL AND label IS NULL";
                transaction.execute(sql, [session, now])?;
                transaction.execute("UPDATE sessions SET is_interrupted = 1 WHERE id = ?1", [session])?;
            }
            (Some("SessionEnd"), _) => {
                let sql = "UPDATE subagents SET ended_at = ?2 WHERE session = ?1 AND ended_at IS NULL";
                transaction.execute(sql, [session, now])?;
            }
            (Some("Stop"), _) => {
                if let Some(tasks) = input["background_tasks"].as_array() {
                    count(&transaction, session, tasks, now)?;
                }
            }
            _ => {}
        }
        transaction.commit()?;
        Ok(())
    }
}

/// Those that run now. None while nobody knows.
pub(crate) fn running(connection: &Connection, work: i64) -> Result<Option<Vec<Subagent>>> {
    let sql = "SELECT id, hears_subagents OR (is_waiting AND has_counted) FROM sessions
               WHERE work = ?1 AND ended_at IS NULL";
    let found = connection.query_row(sql, [work], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let Some((session, true)) = found else { return Ok(None) };
    let session: i64 = session;
    let running = connection
        .prepare("SELECT task, label, started_at FROM subagents WHERE session = ?1 AND ended_at IS NULL ORDER BY id")?
        .query_map([session], |row| Ok(Subagent { task: row.get(0)?, label: row.get(1)?, started_at: row.get(2)? }))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(running))
}

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "
DROP TRIGGER end_subagents;
DROP TRIGGER restart_subagents;
DROP TABLE subagents;
ALTER TABLE sessions DROP COLUMN hears_subagents;
ALTER TABLE sessions DROP COLUMN has_counted;
ALTER TABLE sessions DROP COLUMN is_interrupted;
";

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::build::tests::building;
    use crate::projects::{NewTask, TaskState};
    use crate::purge::LIFETIME_MS;

    const PROJECT: i64 = 1;
    const BUILD: i64 = 2;

    /// The agent of a build in a tab with all hooks, and the number of its task.
    struct Scene {
        _directory: tempfile::TempDir,
        ledger: Ledger,
        session: i64,
        task: i64,
        now: i64,
    }

    fn scene() -> Scene {
        let (directory, mut ledger, _, session) = building();
        ledger.set_block(session, "block:2", "session:1").unwrap();
        let new = NewTask { title: "Compare".into(), paths: Some(vec![]), ..NewTask::default() };
        let task = ledger.add_task(BUILD, &new, 1).unwrap();
        Scene { _directory: directory, ledger, session, task, now: 10 }
    }

    impl Scene {
        fn hear(&mut self, input: Value) {
            self.now += 1;
            self.ledger.hear_of_subagents(self.session, &input, self.now).unwrap();
        }

        fn start(&mut self, agent: &str) {
            self.hear(json!({"hook_event_name": "SubagentStart", "agent_id": agent, "agent_type": "general-purpose"}));
        }

        /// The list at the end of a subagent still has the one that ends.
        fn stop(&mut self, agent: &str) {
            let tasks = [listed(agent, "x")];
            self.hear(json!({"hook_event_name": "SubagentStop", "agent_id": agent, "background_tasks": tasks}));
        }

        fn launched(&mut self, agent: &str, label: &str, is_async: bool) {
            let mut response = json!({"status": "completed", "agentId": agent});
            if is_async {
                response = json!({"isAsync": true, "status": "async_launched", "agentId": agent});
            }
            self.tool("Agent", json!({"description": label, "prompt": "Do it"}), response);
        }

        fn tool(&mut self, name: &str, input: Value, response: Value) {
            let event = "PostToolUse";
            self.hear(
                json!({"hook_event_name": event, "tool_name": name, "tool_input": input, "tool_response": response}),
            );
        }

        fn turn_ends(&mut self, tasks: &[Value]) {
            self.hear(json!({"hook_event_name": "Stop", "background_tasks": tasks}));
        }

        fn running(&self) -> Option<Vec<(Option<i64>, Option<String>)>> {
            let running = running(&self.ledger.connection, BUILD).unwrap()?;
            Some(running.into_iter().map(|one| (one.task, one.label)).collect())
        }

        fn count(&self) -> Option<usize> {
            self.running().map(|running| running.len())
        }

        fn label(&self) -> String {
            format!("作業 {}: compare", self.task)
        }
    }

    fn listed(agent: &str, label: &str) -> Value {
        json!({"id": agent, "type": "subagent", "status": "running", "description": label, "agent_type": "x"})
    }

    #[test]
    fn label_names_a_task_only_at_its_start() {
        for (label, task) in [
            ("作業 12: compare", Some(12)),
            ("作業12：比べる", Some(12)),
            (" 作業 12 : x", Some(12)),
            ("作業 12 を調べる", None),
            ("PR 12: 作業 3: x", None),
            ("作業 a: x", None),
            ("", None),
        ] {
            assert_eq!(task_in(label), task, "{label}");
        }
    }

    #[test]
    fn launch_in_the_background_has_its_task_in_any_order() {
        for is_start_first in [true, false] {
            let mut scene = scene();
            assert_eq!(scene.count(), Some(0));
            let label = scene.label();
            if is_start_first {
                scene.start("a");
            }
            scene.launched("a", &label, true);
            if !is_start_first {
                scene.start("a");
            }
            assert_eq!(scene.running(), Some(vec![(Some(scene.task), Some(label))]));
            scene.stop("a");
            assert_eq!(scene.count(), Some(0));
        }
    }

    #[test]
    fn launch_that_is_heard_after_the_end_starts_nothing() {
        let mut scene = scene();
        let label = scene.label();
        for is_async in [true, false] {
            scene.start("a");
            scene.stop("a");
            scene.launched("a", &label, is_async);
            assert_eq!(scene.count(), Some(0));
        }
        scene.launched("b", &label, false);
        assert_eq!(scene.count(), Some(0), "it had ended before its start was heard");
    }

    #[test]
    fn one_that_the_agent_waits_for_counts_without_a_task() {
        let mut scene = scene();
        scene.start("a");
        assert_eq!(scene.running(), Some(vec![(None, None)]));
    }

    #[test]
    fn one_that_continues_keeps_its_task() {
        let mut scene = scene();
        let label = scene.label();
        scene.launched("a", &label, true);
        scene.stop("a");
        scene.start("a");
        assert_eq!(scene.running(), Some(vec![(Some(scene.task), Some(label))]));
        let spans: i64 =
            scene.ledger.connection.query_row("SELECT count(*) FROM subagents", [], |row| row.get(0)).unwrap();
        assert_eq!(spans, 2, "each time has its own row");
    }

    #[test]
    fn task_of_another_work_is_no_task() {
        let mut scene = scene();
        let other = scene
            .ledger
            .add_task(PROJECT, &NewTask { title: "Ask".into(), state: TaskState::Running, ..NewTask::default() }, 1)
            .unwrap();
        for number in [other, 99] {
            scene.launched(&format!("a{number}"), &format!("作業 {number}: x"), true);
        }
        assert!(scene.running().unwrap().iter().all(|(task, label)| task.is_none() && label.is_some()));
    }

    #[test]
    fn stopped_or_interrupted_ones_do_not_count() {
        let mut scene = scene();
        for agent in ["a", "b"] {
            scene.launched(agent, "x", true);
        }
        scene.start("waited for");
        scene.tool("TaskStop", json!({"task_id": "a"}), json!({"task_id": "a", "task_type": "local_agent"}));
        assert_eq!(scene.count(), Some(2));
        scene.hear(json!({"hook_event_name": "Interrupt"}));
        assert_eq!(scene.running(), Some(vec![(None, Some("x".into()))]));
        scene.hear(json!({"hook_event_name": "SessionEnd", "reason": "clear"}));
        assert_eq!(scene.count(), Some(0));
    }

    #[test]
    fn interrupted_agent_is_idle_until_the_next_prompt() {
        let mut scene = scene();
        let is_idle = |scene: &Scene| {
            let board = scene.ledger.board().unwrap();
            board.into_iter().find(|work| work.id == BUILD).unwrap().session.unwrap().is_idle
        };
        assert!(!is_idle(&scene));
        for is_new_tab in [false, true] {
            scene.hear(json!({"hook_event_name": "Interrupt"}));
            assert!(is_idle(&scene));
            if is_new_tab {
                scene.ledger.restart_session(scene.session, 100).unwrap();
            } else {
                scene.ledger.stop_waiting(scene.session).unwrap();
            }
            assert!(!is_idle(&scene));
        }
    }

    #[test]
    fn end_of_a_turn_corrects_the_count() {
        let mut scene = scene();
        let label = scene.label();
        for agent in ["gone", "a"] {
            scene.start(agent);
        }
        let shell = json!({"id": "s", "type": "shell", "status": "running", "command": "sleep 9"});
        scene.turn_ends(&[listed("a", &label), listed("missed", "x"), shell]);
        assert_eq!(scene.running(), Some(vec![(Some(scene.task), Some(label)), (None, Some("x".into()))]));
        scene.hear(json!({"hook_event_name": "Stop"}));
        assert_eq!(scene.count(), Some(2), "without a list, nothing is known to have ended");
    }

    #[test]
    fn older_tab_knows_them_only_between_its_turns() {
        let mut scene = scene();
        scene.ledger.connection.execute("UPDATE sessions SET hears_subagents = 0", []).unwrap();
        scene.ledger.start_waiting(scene.session, 5).unwrap();
        assert_eq!(scene.count(), None, "an older version ended the turn");
        scene.turn_ends(&[listed("a", "x")]);
        assert_eq!(scene.count(), Some(1));
        scene.ledger.stop_waiting(scene.session).unwrap();
        assert_eq!(scene.count(), None);
    }

    #[test]
    fn new_tab_and_end_of_the_work_leave_none() {
        let mut scene = scene();
        scene.start("a");
        scene.ledger.restart_session(scene.session, 100).unwrap();
        assert_eq!(scene.count(), Some(0));
        scene.start("b");
        scene.ledger.close_work(PROJECT, 200).unwrap().unwrap();
        assert_eq!(scene.count(), None, "it has no agent");
        let open = "SELECT count(*) FROM subagents WHERE ended_at IS NULL";
        let count =
            |scene: &Scene, sql| scene.ledger.connection.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(count(&scene, open), 0);
        let all = "SELECT count(*) FROM subagents";
        crate::purge::purge(&scene.ledger.connection, 200 + LIFETIME_MS - 1).unwrap();
        assert_eq!(count(&scene, all), 2);
        crate::purge::purge(&scene.ledger.connection, 200 + LIFETIME_MS).unwrap();
        assert_eq!(count(&scene, all), 0);
    }
}
