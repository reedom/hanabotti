//! What the stopped tasks of a project wait for. The records say when that is over, so nobody has to look after a while.
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::build;
use crate::delivery::{self, Step};
use crate::ledger::PullKey;
use crate::projects::{TaskState, Turn, WorkKind};

/// `waits_round` counts how often the agent wrote what a task waits for, so that each time gets news of its own.
/// `is_released` marks a task whose question has ended, until its agent goes on with it. The tasks of a project build
/// go by the line instead.
pub(crate) const CHANGES: &str = "
CREATE TABLE task_waits (
    task INTEGER NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    place INTEGER NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    PRIMARY KEY (task, place)
);
ALTER TABLE tasks ADD COLUMN waits_round INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN is_released INTEGER NOT NULL DEFAULT 0;
DROP TRIGGER stop_waiting_tasks;
CREATE TRIGGER stop_waiting_tasks AFTER UPDATE OF state ON questions WHEN NEW.state <> 'open' BEGIN
    UPDATE tasks SET state = 'stopped', question = NULL, updated_at = ifnull(NEW.ended_at, updated_at),
        is_released = (SELECT project IS NULL FROM works WHERE works.id = tasks.work), waits_round = waits_round + 1
    WHERE question = NEW.id;
END;
";

#[cfg(test)]
pub(crate) const UNDO: &str = "
DROP TRIGGER stop_waiting_tasks;
CREATE TRIGGER stop_waiting_tasks AFTER UPDATE OF state ON questions WHEN NEW.state <> 'open' BEGIN
    UPDATE tasks SET state = 'stopped', question = NULL, updated_at = ifnull(NEW.ended_at, updated_at)
    WHERE question = NEW.id;
END;
ALTER TABLE tasks DROP COLUMN is_released;
ALTER TABLE tasks DROP COLUMN waits_round;
DROP TABLE task_waits;
";

/// Agents that started earlier do not know the rule, so this says all of it.
const RULE: &str = "a stopped task needs \"waits_for\", a list of what it waits for: {\"task\": NUMBER} (another task of this work, or of the build of this project), \
     {\"pull\": \"OWNER/NAME#NUMBER\"}, {\"thread\": NUMBER} (a conversation of \"thread set\", by its number in \"hanabotti status\"), \
     {\"date\": \"2027-01-07\"}, or {\"other\": \"what hanabotti cannot see, in a few words\"}. You hear when all of them are over. \
     A task that waits for the answer of the user is \"waiting\" with \"question\". \
     A task that waits for nothing goes on (\"running\", or \"task start\" outside of a project) or is \"done\". \
     When only the use by the user will show whether it works, set it to \"done\" and say in the note what nobody has checked";

/// As the agent writes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitsFor {
    Task(i64),
    Pull(String),
    Thread(i64),
    Date(String),
    Other(String),
}

/// What the page shows of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Awaited {
    /// `title` is None when the records do not have it any more.
    Task {
        #[cfg_attr(test, ts(type = "number"))]
        id: i64,
        title: Option<String>,
        /// The page shows the tasks of a build on its map, and only one that is picked in full.
        is_in_build: bool,
    },
    Pull {
        repo: String,
        number: u32,
        /// The step that comes next.
        next: Step,
    },
    Thread {
        #[cfg_attr(test, ts(type = "number"))]
        id: i64,
        title: String,
        /// None when somebody has answered, until the agent has looked at it.
        #[cfg_attr(test, ts(type = "number | null"))]
        waiting_since: Option<i64>,
    },
    Date {
        date: String,
    },
    Other {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct TaskWait {
    pub awaited: Awaited,
    pub is_over: bool,
}

impl WaitsFor {
    fn stored(&self) -> (&'static str, String) {
        match self {
            WaitsFor::Task(task) => ("task", task.to_string()),
            WaitsFor::Pull(pull) => ("pull", pull.clone()),
            WaitsFor::Thread(thread) => ("thread", thread.to_string()),
            WaitsFor::Date(date) => ("date", date.clone()),
            WaitsFor::Other(text) => ("other", text.trim().to_string()),
        }
    }

    fn read(kind: &str, target: String) -> Result<WaitsFor> {
        Ok(match kind {
            "task" => WaitsFor::Task(target.parse()?),
            "pull" => WaitsFor::Pull(target),
            "thread" => WaitsFor::Thread(target.parse()?),
            "date" => WaitsFor::Date(target),
            "other" => WaitsFor::Other(target),
            _ => bail!("unknown kind {kind} of what a task waits for"),
        })
    }

    /// Refuses what this work cannot wait for.
    fn require(&self, connection: &Connection, work: i64, task: i64) -> Result<()> {
        let knows =
            |sql: &str, id: i64| -> Result<bool> { Ok(connection.query_row(sql, [id, work], |row| row.get(0))?) };
        match self {
            WaitsFor::Task(needed) => {
                let sql = "SELECT EXISTS (SELECT 1 FROM tasks JOIN works ON works.id = work
                           WHERE tasks.id = ?1 AND (work = ?2 OR project = ?2))";
                if !knows(sql, *needed)? {
                    bail!("neither this work nor its build has a task {needed}");
                }
                let sql = "WITH RECURSIVE ahead (id) AS (
                               VALUES (?1) UNION
                               SELECT CAST(target AS INTEGER) FROM task_waits JOIN ahead ON task = ahead.id
                               WHERE task_waits.kind = 'task')
                           SELECT EXISTS (SELECT 1 FROM ahead WHERE id = ?2)";
                if connection.query_row(sql, [*needed, task], |row| row.get::<_, bool>(0))? {
                    bail!("a task cannot wait for itself, also not through task {needed}");
                }
            }
            WaitsFor::Pull(pull) => {
                if delivery::progress(connection, &pull.parse()?)?.is_none() {
                    bail!("hanabotti does not know {pull}");
                }
            }
            WaitsFor::Thread(thread) => {
                if !knows("SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1 AND work = ?2)", *thread)? {
                    bail!("this work has no conversation {thread}. \"hanabotti status\" has their numbers");
                }
            }
            WaitsFor::Date(date) => {
                let sql = "SELECT date(?1) IS ?1";
                if !connection.query_row(sql, [date], |row| row.get::<_, bool>(0))? {
                    bail!("date is a date like 2027-01-07");
                }
            }
            WaitsFor::Other(text) => {
                if text.trim().is_empty() || text.contains(char::is_control) {
                    bail!("other is one line that says what the task waits for");
                }
            }
        }
        Ok(())
    }

    /// What ended the wait. None while it goes on. What the records have lost will never come, so it is over too.
    fn end(&self, connection: &Connection, today: &str) -> Result<Option<&'static str>> {
        let gone = "記録から外れた";
        let closed = "その仕事が終わった";
        Ok(match self {
            WaitsFor::Task(task) => {
                let sql = "SELECT state, closed_at IS NOT NULL OR removed_at IS NOT NULL
                           FROM tasks JOIN works ON works.id = work WHERE tasks.id = ?1";
                let found: Option<(TaskState, bool)> =
                    connection.query_row(sql, [task], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
                match found {
                    None => Some(gone),
                    Some((TaskState::Done, _)) => Some("終わった"),
                    Some((_, true)) => Some(closed),
                    Some(_) => None,
                }
            }
            WaitsFor::Pull(pull) => {
                let pull: PullKey = pull.parse()?;
                let sql = "SELECT closed_at IS NOT NULL OR removed_at IS NOT NULL
                           FROM pulls JOIN works ON works.id = work WHERE repo = ?1 AND number = ?2";
                let is_closed: Option<bool> =
                    connection.query_row(sql, params![pull.repo, pull.number], |row| row.get(0)).optional()?;
                match is_closed {
                    None => Some(gone),
                    Some(_) if delivery::has_ended(connection, &pull)? => Some("範囲の終わりまで進んだか、閉じられた"),
                    Some(true) => Some(closed),
                    Some(false) => None,
                }
            }
            WaitsFor::Thread(thread) => {
                let sql = "SELECT turn FROM threads WHERE id = ?1";
                let turn: Option<Turn> = connection.query_row(sql, [thread], |row| row.get(0)).optional()?;
                match turn {
                    None => Some(gone),
                    Some(Turn::Them) => None,
                    Some(_) => Some("相手の番ではなくなった"),
                }
            }
            WaitsFor::Date(date) => (date.as_str() <= today).then_some("その日になった"),
            WaitsFor::Other(_) => None,
        })
    }

    fn awaited(self, connection: &Connection) -> Result<Awaited> {
        Ok(match self {
            WaitsFor::Task(id) => {
                let sql = "SELECT title, kind FROM tasks JOIN works ON works.id = work WHERE tasks.id = ?1";
                let found: Option<(String, WorkKind)> =
                    connection.query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
                let is_in_build = found.as_ref().is_some_and(|(_, kind)| *kind == WorkKind::Build);
                Awaited::Task { id, title: found.map(|(title, _)| title), is_in_build }
            }
            WaitsFor::Pull(pull) => {
                let PullKey { repo, number } = pull.parse()?;
                let next = match delivery::progress(connection, &PullKey { repo: repo.clone(), number })? {
                    Some(progress) if progress.reach > progress.done => progress.done.next().unwrap_or(progress.reach),
                    _ => Step::Pull,
                };
                Awaited::Pull { repo, number, next }
            }
            WaitsFor::Thread(id) => {
                let sql = "SELECT title, iif(closed_at IS NULL, waiting_since, NULL)
                           FROM threads JOIN works ON works.id = work WHERE threads.id = ?1";
                let found: Option<(String, Option<i64>)> =
                    connection.query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
                let (title, waiting_since) = found.unwrap_or_else(|| (format!("やり取り {id}"), None));
                Awaited::Thread { id, title, waiting_since }
            }
            WaitsFor::Date(date) => Awaited::Date { date },
            WaitsFor::Other(text) => Awaited::Other { text },
        })
    }
}

impl Awaited {
    /// What goes before "を待っている".
    pub(crate) fn name(&self) -> String {
        match self {
            Awaited::Task { id, title: None, .. } => format!("作業 {id}"),
            Awaited::Task { id, title: Some(title), .. } => format!("作業 {id}「{title}」"),
            Awaited::Pull { repo, number, .. } => format!("PR {repo}#{number}"),
            Awaited::Thread { title, .. } => format!("「{title}」の返事"),
            Awaited::Date { date } => date.clone(),
            Awaited::Other { text } => text.clone(),
        }
    }
}

/// `now` is None for the time of the clock.
pub(crate) fn day(connection: &Connection, now: Option<i64>) -> Result<String> {
    let sql = "SELECT date(ifnull(?1 / 1000, unixepoch()), 'unixepoch', 'localtime')";
    Ok(connection.query_row(sql, [now], |row| row.get(0))?)
}

fn stored(connection: &Connection, task: i64) -> Result<Vec<WaitsFor>> {
    let mut statement =
        connection.prepare_cached("SELECT kind, target FROM task_waits WHERE task = ?1 ORDER BY place")?;
    let rows = statement.query_map([task], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let rows: Vec<(String, String)> = rows.collect::<rusqlite::Result<_>>()?;
    rows.into_iter().map(|(kind, target)| WaitsFor::read(&kind, target)).collect()
}

pub(crate) fn of(connection: &Connection, task: i64) -> Result<Vec<TaskWait>> {
    let waits = stored(connection, task)?;
    if waits.is_empty() {
        return Ok(vec![]);
    }
    let today = day(connection, None)?;
    waits
        .into_iter()
        .map(|wait| {
            Ok(TaskWait { is_over: wait.end(connection, &today)?.is_some(), awaited: wait.awaited(connection)? })
        })
        .collect()
}

/// The agent has said something new about the task.
pub(crate) fn clear(connection: &Connection, task: i64) -> Result<()> {
    connection.execute("DELETE FROM task_waits WHERE task = ?1", [task])?;
    connection.execute("UPDATE tasks SET is_released = 0, waits_round = waits_round + 1 WHERE id = ?1", [task])?;
    Ok(())
}

/// Takes the place of what the task waited for. The task is in its new state already.
pub(crate) fn set(
    connection: &Connection,
    work: i64,
    task: i64,
    state: TaskState,
    waits: &[WaitsFor],
    now: i64,
) -> Result<()> {
    let (kind, project): (WorkKind, Option<i64>) =
        connection
            .query_row("SELECT kind, project FROM works WHERE id = ?1", [work], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if state != TaskState::Stopped && !waits.is_empty() {
        bail!("\"waits_for\" goes with the state \"stopped\"");
    }
    if project.is_some() && !waits.is_empty() {
        bail!(
            "a task of a build waits for others with \"after\", and for a place by itself, so leave \"waits_for\" out"
        );
    }
    if state == TaskState::Stopped && project.is_none() && waits.is_empty() {
        // Outside of a project, a task that has not begun is stopped as well, and "task start" begins it.
        let has_begun = kind == WorkKind::Build
            && connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM task_changes WHERE task = ?1 AND state <> ?2)
                     OR EXISTS (SELECT 1 FROM task_waits WHERE task = ?1)",
                params![task, TaskState::Stopped],
                |row| row.get(0),
            )?;
        if kind == WorkKind::Project || has_begun {
            bail!("{RULE}");
        }
    }
    let today = day(connection, Some(now))?;
    let mut over = vec![];
    for wait in waits {
        wait.require(connection, work, task)?;
        if let Some(end) = wait.end(connection, &today)? {
            over.push(format!("{}: {end}", wait.clone().awaited(connection)?.name()));
        }
    }
    if !over.is_empty() {
        bail!(
            "nothing is saved, because this is over already: {}. Go on with the task, or name only what is still to come",
            over.join(", ")
        );
    }
    clear(connection, task)?;
    for (place, wait) in (0_i64..).zip(waits) {
        let (kind, target) = wait.stored();
        connection.execute("INSERT INTO task_waits VALUES (?1, ?2, ?3, ?4)", params![task, place, kind, target])?;
    }
    Ok(())
}

const LOOK_AGAIN: &str =
    "続きを始めるか、終わっていれば done にする。まだ待つものがあれば、task set で waits_for に書き直す";

/// Tells the agents about the tasks that wait for nothing any more. The news itself says that it was told.
pub(crate) fn tell(connection: &Connection, now: i64) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT tasks.id, title, work, 'waited:' || tasks.id || ':' || waits_round AS source
         FROM tasks JOIN works ON works.id = work
         WHERE state = ?1 AND removed_at IS NULL AND closed_at IS NULL
         AND EXISTS (SELECT 1 FROM task_waits WHERE task = tasks.id)
         AND NOT EXISTS (SELECT 1 FROM deliveries WHERE source_id = 'waited:' || tasks.id || ':' || waits_round)",
    )?;
    let waiting: Vec<(i64, String, i64, String)> = statement
        .query_map([TaskState::Stopped], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let today = day(connection, Some(now))?;
    for (task, title, work, source) in waiting {
        let mut ends = vec![];
        let waits = stored(connection, task)?;
        let count = waits.len();
        for wait in waits {
            if let Some(end) = wait.end(connection, &today)? {
                ends.push(format!("{}（{end}）", wait.awaited(connection)?.name()));
            }
        }
        if ends.len() == count {
            let reason =
                format!("作業 {task}「{title}」が待っていたものが、すべて済んだ: {}。{LOOK_AGAIN}", ends.join("、"));
            build::nudge(connection, work, &source, &reason, now)?;
        }
    }
    tell_of_released(connection, now)
}

/// An agent that has read the answer goes on in the same turn. Only what it left as it was needs another word.
fn tell_of_released(connection: &Connection, now: i64) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT tasks.id, title, tasks.work, waits_round FROM tasks JOIN works ON works.id = tasks.work
             JOIN sessions ON sessions.work = tasks.work AND ended_at IS NULL
         WHERE state = ?1 AND is_released AND tasks.place IS NULL AND is_waiting AND removed_at IS NULL AND closed_at IS NULL
         AND NOT EXISTS (SELECT 1 FROM deliveries WHERE work = tasks.work AND read_at IS NULL)",
    )?;
    let released: Vec<(i64, String, i64, i64)> = statement
        .query_map([TaskState::Stopped], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (task, title, work, round) in released {
        let reason = format!("作業 {task}「{title}」が待っていた質問は片付いた。{LOOK_AGAIN}");
        build::nudge(connection, work, &format!("released:{task}:{round}"), &reason, now)?;
    }
    Ok(())
}

/// Nobody knows what the tasks from before wait for. Their agents say it once.
pub(crate) fn migrate(connection: &Connection) -> Result<()> {
    connection.execute_batch(CHANGES)?;
    let works: Vec<(i64, String, i64)> = connection
        .prepare(
            "SELECT works.id, group_concat(tasks.id, '、'), CAST(unixepoch('subsec') * 1000 AS INTEGER)
             FROM works JOIN tasks ON tasks.work = works.id
             WHERE state = ?1 AND project IS NULL
             AND (kind = ?2 OR EXISTS (SELECT 1 FROM task_changes WHERE task = tasks.id AND task_changes.state <> ?1))
             AND removed_at IS NULL AND closed_at IS NULL GROUP BY works.id",
        )?
        .query_map(params![TaskState::Stopped, WorkKind::Project], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (work, tasks, now) in works {
        let reason = format!(
            "止まっている作業には、何を待っているかを書くようになった。作業 {tasks} を見直し、終わっていれば done にし、始められれば続きを始め、\
             まだ待つなら task set に {{\"state\": \"stopped\", \"waits_for\": [...]}} を渡す。書ける種類は \
             {{\"task\": 番号}}、{{\"pull\": \"OWNER/NAME#番号\"}}、{{\"thread\": 番号}}、{{\"date\": \"2027-01-07\"}}、{{\"other\": \"文\"}}"
        );
        build::nudge(connection, work, &format!("waits-begin:{work}"), &reason, now)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::ledger::tests::{pull, status};
    use crate::ledger::{DeliveryKind, Ledger, PullState, PullStatus};
    use crate::projects::{NewTask, Spot, Talk, TaskChange};
    use crate::questions::{self, Author};

    const PROJECT: i64 = 1;
    const BUILD: i64 = 2;
    const DAY: i64 = 24 * 60 * 60_000;

    fn scene() -> (tempfile::TempDir, Ledger, i64) {
        let (directory, mut ledger, session, _) = building();
        ledger.add_pull(BUILD, &pull(1), None).unwrap();
        ledger.save_status(&pull(1), &status("a", &[]), &[], 1).unwrap();
        ledger.read_inbox(session, 1).unwrap();
        (directory, ledger, session)
    }

    /// Runs in a project. In a build only `start_task` starts one.
    fn add(ledger: &mut Ledger, work: i64) -> i64 {
        let paths = Some(vec![]);
        let is_project = kind_of(&ledger.connection, work) == WorkKind::Project;
        let state = if is_project { TaskState::Running } else { TaskState::Stopped };
        let new = NewTask { title: "Compare".into(), state, paths, ..NewTask::default() };
        ledger.add_task(work, &new, 2).unwrap()
    }

    fn kind_of(connection: &Connection, work: i64) -> WorkKind {
        connection.query_row("SELECT kind FROM works WHERE id = ?1", [work], |row| row.get(0)).unwrap()
    }

    fn wait(ledger: &mut Ledger, work: i64, task: i64, waits_for: &[WaitsFor]) -> Result<()> {
        ledger.change_task(work, task, &TaskChange { waits_for, ..TaskChange::default() }, 3)
    }

    fn told(ledger: &mut Ledger, session: i64, now: i64) -> Vec<String> {
        ledger.wake_due(now).unwrap();
        let news = ledger.read_inbox(session, now).unwrap();
        let news = news.into_iter().filter(|one| one.kind == DeliveryKind::Resume);
        news.map(|one| one.detail).filter(|reason| reason.starts_with("作業 ")).collect()
    }

    fn talk(ledger: &mut Ledger, turn: Turn) -> i64 {
        let spot = Spot {
            channel: "C1".into(),
            thread_ts: Some("1.1".into()),
            place: "sales".into(),
            link: "https://example.com/1".into(),
            is_direct: false,
        };
        let talk = Talk { title: "Price".into(), turn, next: String::new(), due: Some("2026-12-25".into()) };
        ledger.set_thread(PROJECT, &spot, &talk, 2, 2).unwrap();
        ledger.connection.query_row("SELECT id FROM threads", [], |row| row.get(0)).unwrap()
    }

    fn date(ledger: &Ledger, at: i64) -> String {
        day(&ledger.connection, Some(at)).unwrap()
    }

    #[test]
    fn stopped_task_of_a_project_says_what_it_waits_for() {
        let (_directory, mut ledger, _) = scene();
        let error = ledger.add_task(PROJECT, &NewTask::default(), 2).unwrap_err().to_string();
        for part in ["task", "pull", "thread", "date", "other", "question", "done"] {
            assert!(error.contains(part), "{error}");
        }
        let task = add(&mut ledger, PROJECT);
        assert!(wait(&mut ledger, PROJECT, task, &[]).is_err());
        let other = [WaitsFor::Other("legal".into())];
        for state in [TaskState::Running, TaskState::Done] {
            let change = TaskChange { state, waits_for: &other, ..TaskChange::default() };
            assert!(ledger.change_task(PROJECT, task, &change, 3).is_err());
        }
        wait(&mut ledger, PROJECT, task, &other).unwrap();
        let waits = |ledger: &Ledger| ledger.board().unwrap()[0].about.tasks[0].waits.clone();
        assert_eq!(waits(&ledger), [TaskWait { awaited: Awaited::Other { text: "legal".into() }, is_over: false }]);
        ledger.set_task(PROJECT, task, TaskState::Running, None, 4).unwrap();
        assert_eq!(waits(&ledger), []);
    }

    #[test]
    fn task_of_a_project_build_goes_by_the_line_as_before() {
        let (_directory, mut ledger, _) = scene();
        let task = add(&mut ledger, BUILD);
        assert!(wait(&mut ledger, BUILD, task, &[WaitsFor::Other("legal".into())]).is_err());
        wait(&mut ledger, BUILD, task, &[]).unwrap();
    }

    #[test]
    fn work_without_a_project_says_it_once_the_task_has_begun() {
        let (_directory, mut ledger, _) = scene();
        let work = ledger.add_build("Alone", "Goal", &[], Step::Qa, Author::User, 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/w/alone"), 1).unwrap();
        let [needed, task, plain] = [(); 3].map(|()| add(&mut ledger, work));
        wait(&mut ledger, work, plain, &[]).unwrap();
        ledger.start_task(session, plain, 9, 3).unwrap();
        assert!(wait(&mut ledger, work, plain, &[]).is_err(), "it has begun");
        ledger.set_task(work, plain, TaskState::Done, None, 3).unwrap();
        wait(&mut ledger, work, task, &[WaitsFor::Task(needed)]).unwrap();
        assert!(wait(&mut ledger, work, task, &[]).is_err(), "a new note alone would lose what it waits for");
        assert!(told(&mut ledger, session, 4).is_empty());
        ledger.set_task(work, needed, TaskState::Done, None, 5).unwrap();
        assert_eq!(told(&mut ledger, session, 6).len(), 1);
        wait(&mut ledger, work, task, &[WaitsFor::Other("legal".into())]).unwrap();
        ledger.start_task(session, task, 9, 7).unwrap();
        assert!(stored(&ledger.connection, task).unwrap().is_empty());
    }

    #[test]
    fn each_kind_is_told_once_and_only_when_it_is_over() {
        type Finish = fn(&mut Ledger, i64);
        let kinds: [(&str, Finish); 6] = [
            ("own", |ledger, needed| ledger.set_task(PROJECT, needed, TaskState::Done, None, 5).unwrap()),
            ("build", |ledger, needed| ledger.set_task(BUILD, needed, TaskState::Done, None, 5).unwrap()),
            ("merged", |ledger, _| {
                let merged = PullStatus { state: PullState::Merged, ..status("a", &[]) };
                ledger.save_status(&pull(1), &merged, &[], 5).unwrap();
                let progress = delivery::progress(&ledger.connection, &pull(1)).unwrap().unwrap();
                ledger.set_done(&pull(1), progress.reach).unwrap();
            }),
            ("closed", |ledger, _| {
                let closed = PullStatus { state: PullState::Closed, ..status("a", &[]) };
                ledger.save_status(&pull(1), &closed, &[], 5).unwrap();
            }),
            ("thread", |ledger, _| {
                talk(ledger, Turn::Me);
            }),
            ("date", |_, _| ()),
        ];
        for (kind, finish) in kinds {
            let (_directory, mut ledger, session) = scene();
            let task = add(&mut ledger, PROJECT);
            let needed = add(&mut ledger, if kind == "build" { BUILD } else { PROJECT });
            let wait_for = match kind {
                "own" | "build" => WaitsFor::Task(needed),
                "merged" | "closed" => WaitsFor::Pull(pull(1).to_string()),
                "thread" => WaitsFor::Thread(talk(&mut ledger, Turn::Them)),
                _ => WaitsFor::Date(date(&ledger, 3 * DAY)),
            };
            wait(&mut ledger, PROJECT, task, std::slice::from_ref(&wait_for)).unwrap();
            assert!(told(&mut ledger, session, 4).is_empty(), "{kind}");
            finish(&mut ledger, needed);
            // The records are all that counts, so a service that starts again tells the same.
            let path = ledger.connection.path().unwrap().to_string();
            drop(ledger);
            let mut ledger = Ledger::open(std::path::Path::new(&path)).unwrap();
            let news = told(&mut ledger, session, 3 * DAY);
            assert_eq!(news.len(), 1, "{kind}");
            assert!(news[0].contains(&format!("作業 {task}「Compare」")), "{news:?}");
            assert!(told(&mut ledger, session, 3 * DAY + 1).is_empty(), "{kind}");
            assert!(
                ledger
                    .change_task(
                        PROJECT,
                        task,
                        &TaskChange { waits_for: &[wait_for], ..TaskChange::default() },
                        3 * DAY
                    )
                    .is_err(),
                "{kind} is over already"
            );
        }
    }

    #[test]
    fn all_have_to_be_over_and_what_only_people_see_never_is() {
        let (_directory, mut ledger, session) = scene();
        let [task, first, second] = [(); 3].map(|()| add(&mut ledger, PROJECT));
        let both = [WaitsFor::Task(first), WaitsFor::Task(second)];
        wait(&mut ledger, PROJECT, task, &both).unwrap();
        ledger.set_task(PROJECT, first, TaskState::Done, None, 4).unwrap();
        assert!(told(&mut ledger, session, 5).is_empty());
        let error = wait(&mut ledger, PROJECT, task, &both).unwrap_err().to_string();
        assert!(error.contains("Compare"), "{error}");
        assert_eq!(stored(&ledger.connection, task).unwrap(), both, "nothing is saved");
        ledger.set_task(PROJECT, second, TaskState::Done, None, 6).unwrap();
        assert_eq!(told(&mut ledger, session, 7).len(), 1);
        let third = add(&mut ledger, PROJECT);
        wait(&mut ledger, PROJECT, task, &[WaitsFor::Task(third), WaitsFor::Other("legal".into())]).unwrap();
        ledger.set_task(PROJECT, third, TaskState::Done, None, 8).unwrap();
        assert!(told(&mut ledger, session, 9).is_empty());
    }

    #[test]
    fn waits_that_are_written_again_are_told_again() {
        let (_directory, mut ledger, session) = scene();
        let [task, needed] = [(); 2].map(|()| add(&mut ledger, PROJECT));
        for now in [10, 20] {
            ledger.set_task(PROJECT, needed, TaskState::Running, None, now).unwrap();
            wait(&mut ledger, PROJECT, task, &[WaitsFor::Task(needed)]).unwrap();
            ledger.set_task(PROJECT, needed, TaskState::Done, None, now).unwrap();
            assert_eq!(told(&mut ledger, session, now + 1).len(), 1);
        }
    }

    #[test]
    fn what_nobody_knows_is_refused() {
        let (_directory, mut ledger, _) = scene();
        let other = ledger.add_project("Other", "Goal", &[], Author::User, 1).unwrap();
        let foreign = add(&mut ledger, other);
        let [task, next] = [(); 2].map(|()| add(&mut ledger, PROJECT));
        wait(&mut ledger, PROJECT, next, &[WaitsFor::Task(task)]).unwrap();
        for wrong in [
            WaitsFor::Task(task),
            WaitsFor::Task(next),
            WaitsFor::Task(foreign),
            WaitsFor::Task(99),
            WaitsFor::Pull("acme/app#99".into()),
            WaitsFor::Pull("12".into()),
            WaitsFor::Thread(99),
            WaitsFor::Date("2999-02-30".into()),
            WaitsFor::Date("soon".into()),
            WaitsFor::Other(" ".into()),
        ] {
            assert!(wait(&mut ledger, PROJECT, task, std::slice::from_ref(&wrong)).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn what_has_gone_is_over() {
        for is_removed in [true, false] {
            let (_directory, mut ledger, session) = scene();
            let needed = add(&mut ledger, BUILD);
            let single = ledger.add_work("Label", 1).unwrap();
            ledger.add_pull(single, &pull(2), None).unwrap();
            let [first, second] = [(); 2].map(|()| add(&mut ledger, PROJECT));
            wait(&mut ledger, PROJECT, first, &[WaitsFor::Task(needed)]).unwrap();
            wait(&mut ledger, PROJECT, second, &[WaitsFor::Pull(pull(2).to_string())]).unwrap();
            assert!(told(&mut ledger, session, 4).is_empty());
            for work in [BUILD, single] {
                if is_removed {
                    ledger.remove_work(work, 5).unwrap();
                } else {
                    ledger.connection.execute("UPDATE works SET closed_at = 5 WHERE id = ?1", [work]).unwrap();
                }
            }
            assert_eq!(told(&mut ledger, session, 6).len(), 2, "{is_removed}");
        }
    }

    #[test]
    fn end_of_the_work_takes_the_news_back_until_it_goes_on() {
        let (_directory, mut ledger, _) = scene();
        let [task, needed] = [(); 2].map(|()| add(&mut ledger, PROJECT));
        wait(&mut ledger, PROJECT, task, &[WaitsFor::Task(needed)]).unwrap();
        ledger.set_task(PROJECT, needed, TaskState::Done, None, 4).unwrap();
        ledger.wake_due(5).unwrap();
        let count = |ledger: &Ledger| -> i64 {
            let sql = "SELECT count(*) FROM deliveries WHERE source_id LIKE 'waited:%'";
            ledger.connection.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        assert_eq!(count(&ledger), 1);
        ledger.close_work(PROJECT, 6).unwrap().unwrap();
        ledger.wake_due(7).unwrap();
        assert_eq!(count(&ledger), 0);
        ledger.reopen_work(PROJECT, 8).unwrap().unwrap();
        ledger.wake_due(9).unwrap();
        assert_eq!(count(&ledger), 1);
    }

    #[test]
    fn nobody_hears_before_everything_goes_on() {
        let (_directory, mut ledger, session) = scene();
        let [task, needed] = [(); 2].map(|()| add(&mut ledger, PROJECT));
        wait(&mut ledger, PROJECT, task, &[WaitsFor::Task(needed)]).unwrap();
        ledger.stop_all(4).unwrap();
        ledger.set_task(PROJECT, needed, TaskState::Done, None, 5).unwrap();
        for now in [6, 7] {
            ledger.wake_due(now).unwrap();
        }
        assert_eq!(ledger.stopped().unwrap().unwrap().next.news, 1, "it is kept until then");
        let round = ledger.round().unwrap();
        ledger.go_on(round, 8).unwrap().unwrap();
        assert_eq!(told(&mut ledger, session, 9).len(), 1);
        assert!(told(&mut ledger, session, 10).is_empty());
    }

    #[test]
    fn news_about_a_task_does_not_stop_a_merge() {
        let (_directory, mut ledger, session) = scene();
        ledger.finish_news(session, 2).unwrap();
        let [task, needed] = [(); 2].map(|()| add(&mut ledger, PROJECT));
        wait(&mut ledger, PROJECT, task, &[WaitsFor::Task(needed)]).unwrap();
        ledger.set_task(PROJECT, needed, TaskState::Done, None, 5).unwrap();
        ledger.wake_due(6).unwrap();
        assert!(!build::is_project_unsettled(&ledger.connection, &pull(1)).unwrap(), "unread");
        assert_eq!(told(&mut ledger, session, 7).len(), 1);
        assert!(!build::is_project_unsettled(&ledger.connection, &pull(1)).unwrap(), "just read");
    }

    #[test]
    fn work_that_is_removed_leaves_no_waits() {
        let (_directory, mut ledger, _) = scene();
        let task = add(&mut ledger, PROJECT);
        wait(&mut ledger, PROJECT, task, &[WaitsFor::Other("legal".into())]).unwrap();
        ledger.remove_work(BUILD, 4).unwrap();
        ledger.remove_work(PROJECT, 4).unwrap();
        let sql = "SELECT count(*) FROM task_waits JOIN tasks ON tasks.id = task WHERE work = ?1";
        assert_eq!(ledger.connection.query_row(sql, [PROJECT], |row| row.get::<_, i64>(0)).unwrap(), 0);
        let all: i64 = ledger.connection.query_row("SELECT count(*) FROM task_waits", [], |row| row.get(0)).unwrap();
        assert_eq!(all, 0);
    }

    #[test]
    fn task_whose_question_has_ended_is_told_once_after_the_turn() {
        for goes_on in [true, false] {
            let (_directory, mut ledger, session) = scene();
            let question = ledger.ask(PROJECT, &questions::tests::sorting(), None, 2).unwrap().unwrap();
            let task = add(&mut ledger, PROJECT);
            ledger.wait_for_answer(PROJECT, task, question, None, 3).unwrap();
            // Taken back, so no answer arrives.
            assert!(questions::close(&ledger.connection, question, 4).unwrap());
            assert!(ledger.board().unwrap()[0].about.tasks[0].is_released);
            assert!(told(&mut ledger, session, 5).is_empty(), "the turn goes on");
            if goes_on {
                ledger.set_task(PROJECT, task, TaskState::Running, None, 6).unwrap();
            }
            ledger.start_waiting(session, 7).unwrap();
            assert_eq!(told(&mut ledger, session, 8).len(), usize::from(!goes_on));
            ledger.start_waiting(session, 9).unwrap();
            assert!(told(&mut ledger, session, 10).is_empty());
        }
    }

    #[test]
    fn update_asks_every_open_work_once_about_its_stopped_tasks() {
        let (directory, mut ledger, _) = scene();
        let ended = ledger.add_project("Ended", "Goal", &[], Author::User, 1).unwrap();
        let [begun, waiting] =
            ["Begun", "New"].map(|name| ledger.add_build(name, "Goal", &[], Step::Qa, Author::User, 1).unwrap());
        for work in [PROJECT, ended, BUILD, begun, waiting] {
            add(&mut ledger, work);
        }
        let session = ledger.add_session(begun, std::path::Path::new("/w/begun"), 1).unwrap();
        let task = ledger.board().unwrap().iter().find(|card| card.id == begun).unwrap().about.tasks[0].id;
        ledger.start_task(session, task, 9, 2).unwrap();
        ledger.close_work(ended, 3).unwrap().unwrap();
        let sql =
            format!("UPDATE tasks SET state = 'stopped'; {} {UNDO} PRAGMA user_version = 52;", crate::last_step::UNDO);
        ledger.connection.execute_batch(&sql).unwrap();
        drop(ledger);
        for _ in 0..2 {
            let ledger = Ledger::open(&directory.path().join("data/test.db")).unwrap();
            let works: Vec<i64> = ledger
                .connection
                .prepare("SELECT work FROM deliveries WHERE source_id LIKE 'waits-begin:%' ORDER BY work")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert_eq!(works, [PROJECT, begun]);
            assert_eq!(ledger.board().unwrap()[0].about.tasks[0].waits, []);
        }
    }
}
