//! What a project knows besides its pull requests: tasks, notes, conversations, and the places it follows.
use anyhow::{Context, Result, bail};
use reqwest::Url;
use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, Type, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::build;
use crate::delivery::Step;
use crate::history;
use crate::ledger::{Ledger, PullKey};
use crate::linear::{self, Ticket};
use crate::look_again;
use crate::questions::{Author, QuestionKind, from_word, word};
use crate::range::{self, Range};
use crate::reach::ReachBy;
use crate::resume::{Hindrance, Stage};
use crate::waits::{self, TaskWait, WaitsFor};
use crate::workspace;

/// Stores the type as the word that it has in JSON.
macro_rules! stored_as_word {
    ($($name:ident),*) => {$(
        impl ToSql for $name {
            fn to_sql(&self, target: Assign) -> rusqlite::Result<()> {
                word(self).map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?.to_sql(target)
            }
        }

        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                read_word(value)
            }
        }
    )*};
}

fn read_word<T: DeserializeOwned>(value: ValueRef<'_>) -> FromSqlResult<T> {
    from_word(value.as_str()?.to_string()).map_err(|error| FromSqlError::Other(error.into()))
}

stored_as_word!(WorkKind, Phase, TaskState, NoteKind, Turn, HeardBy, Author, Step, ReachBy, Stage, Hindrance);

const CONCIERGE: &str = "総合コンシェルジュ";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    /// A few pull requests that somebody else has thought through.
    Single,
    /// Starts with open questions about what to build.
    Project,
    /// Builds what a project has decided. Belongs to the project.
    Build,
    /// Decides which work a message is about, and adds works for the user. There is at most one.
    Concierge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Spec,
    Build,
    Dev,
    Qa,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// For the answer to a question.
    Waiting,
    /// For somebody else, or for another task.
    #[default]
    Stopped,
    Running,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    Decision,
    Rejected,
    /// Worth knowing for whoever works on it next.
    Memory,
}

/// Who has to write next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    Me,
    Them,
    Done,
}

/// Who finds out that the others have answered in a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum HeardBy {
    Hanabotti,
    /// The agent looks on each weekday, at a place that hanabotti does not read.
    Agent,
    /// The agent cannot read it either.
    Nobody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Task {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub title: String,
    pub note: String,
    pub state: TaskState,
    /// The tasks that have to end first.
    #[cfg_attr(test, ts(type = "number[]"))]
    pub after: Vec<i64>,
    /// The tickets that it belongs to.
    pub tickets: Vec<String>,
    /// The pull requests that it went into, as far as its agent said so. Written as "owner/name#123".
    pub pulls: Vec<String>,
    /// The open question that it waits for. Only a waiting task has one.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub question: Option<i64>,
    /// What it waits for besides. Only a stopped task has some.
    pub waits: Vec<TaskWait>,
    /// The question that it waited for has ended, and its agent has not gone on with it yet.
    pub is_released: bool,
    /// The folders and files that it changes, as seen from the folder of the agent.
    pub paths: Vec<String>,
    /// How many come before it in the line for a place. None when it does not wait for one.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub ahead: Option<i64>,
    /// A place is kept for it, and its agent has been told.
    pub is_called: bool,
    /// How far the user lets its pull request go. None when that is as far as the rest.
    pub reach: Option<Step>,
    #[cfg_attr(test, ts(type = "number"))]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewTask {
    pub title: String,
    pub note: String,
    pub state: TaskState,
    pub after: Vec<i64>,
    pub tickets: Vec<String>,
    /// Goes with the state `Waiting`.
    pub question: Option<i64>,
    /// Goes with the state `Stopped`. A project has to say it.
    pub waits_for: Vec<WaitsFor>,
    /// A build has to say it, even when there are none.
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TaskChange<'a> {
    pub state: TaskState,
    /// Goes with the state `Waiting`.
    pub question: Option<i64>,
    /// Without one the last one stays.
    pub note: Option<&'a str>,
    /// Goes with the state `Stopped`, as for a new task.
    pub waits_for: &'a [WaitsFor],
    /// Take the place of those that the task had.
    pub tickets: Option<&'a [String]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Note {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub kind: NoteKind,
    pub text: String,
    pub reason: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at: i64,
}

/// A channel, or one thread in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Spot {
    pub channel: String,
    pub thread_ts: Option<String>,
    /// The name of the channel or person.
    pub place: String,
    pub link: String,
    /// People rarely answer a direct message in its thread, so the whole conversation is followed.
    pub is_direct: bool,
}

impl Spot {
    fn followed_thread(&self) -> &str {
        if self.is_direct { "" } else { self.thread_ts.as_deref().unwrap_or_default() }
    }
}

/// What the agent says about a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Talk {
    pub title: String,
    pub turn: Turn,
    /// What happens next, and who does it.
    pub next: String,
    /// Like "2026-12-25". While the others have the turn, the day on which the agent looks again.
    pub due: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Thread {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub title: String,
    pub turn: Turn,
    pub next: String,
    pub due: Option<String>,
    pub place: String,
    pub link: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub updated_at: i64,
    /// Since when it is the turn of the others, who have not answered yet. None for a work that the user has ended.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub waiting_since: Option<i64>,
    pub heard_by: HeardBy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct About {
    pub kind: WorkKind,
    /// The project that a build belongs to.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub project: Option<i64>,
    /// How far new pull requests of a build go without the user.
    pub reach: Option<Step>,
    /// How far all of a project or of a work of its own goes without the user, also before its build starts.
    pub range: Option<Range>,
    /// Whether a build started without a question to the user.
    pub is_unasked: bool,
    /// Whether its agent runs in a worktree that hanabotti prepared for it. Only its first message needs that.
    #[serde(skip)]
    pub has_worktree: bool,
    /// Whether a build has tasks to do or a pull request to make.
    pub is_unfinished: bool,
    pub goal: String,
    /// The concierge writes down what the user told it, which is not the same as their own words.
    pub goal_by: Author,
    pub phase: Phase,
    pub tickets: Vec<String>,
    /// What Linear says about them and about the tickets below them.
    pub ticket_copies: Vec<Ticket>,
    pub tasks: Vec<Task>,
    pub notes: Vec<Note>,
    pub threads: Vec<Thread>,
    pub watches: Vec<Spot>,
}

/// An empty `thread_ts` stands for the whole channel, because NULL would not count as the same twice.
pub(crate) const SCHEMA: &str = "
ALTER TABLE works ADD COLUMN kind TEXT NOT NULL DEFAULT 'single';
ALTER TABLE works ADD COLUMN goal TEXT NOT NULL DEFAULT '';
ALTER TABLE works ADD COLUMN phase TEXT NOT NULL DEFAULT 'spec';
CREATE TABLE work_tickets (work INTEGER NOT NULL REFERENCES works (id), key TEXT NOT NULL, PRIMARY KEY (work, key));
CREATE TABLE tasks (
    id INTEGER PRIMARY KEY,
    work INTEGER NOT NULL REFERENCES works (id),
    title TEXT NOT NULL,
    note TEXT NOT NULL,
    state TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE notes (
    id INTEGER PRIMARY KEY,
    work INTEGER NOT NULL REFERENCES works (id),
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    reason TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE threads (
    id INTEGER PRIMARY KEY,
    work INTEGER NOT NULL REFERENCES works (id),
    channel TEXT NOT NULL,
    thread_ts TEXT NOT NULL,
    title TEXT NOT NULL,
    turn TEXT NOT NULL,
    next TEXT NOT NULL,
    due TEXT,
    place TEXT NOT NULL,
    link TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (work, channel, thread_ts)
);
CREATE TABLE watches (
    id INTEGER PRIMARY KEY,
    work INTEGER NOT NULL REFERENCES works (id),
    channel TEXT NOT NULL,
    thread_ts TEXT NOT NULL DEFAULT '',
    place TEXT NOT NULL,
    link TEXT NOT NULL,
    is_direct INTEGER NOT NULL,
    since INTEGER NOT NULL,
    seen INTEGER NOT NULL DEFAULT 0,
    UNIQUE (work, channel, thread_ts)
);
ALTER TABLE outbox ADD COLUMN ts TEXT;
";

/// Nobody knows when the waits from before began.
pub(crate) const ANSWER_CHANGES: &str = "
ALTER TABLE threads ADD COLUMN waiting_since INTEGER;
UPDATE threads SET waiting_since = updated_at WHERE turn = 'them';
";

pub(crate) const STAGE_4C_CHANGES: &str = "
ALTER TABLE works ADD COLUMN goal_by TEXT NOT NULL DEFAULT 'user';
";

pub(crate) const STAGE_5_CHANGES: &str = "
ALTER TABLE works ADD COLUMN project INTEGER REFERENCES works (id);
ALTER TABLE works ADD COLUMN reach TEXT;
ALTER TABLE tasks ADD COLUMN paths TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN is_refused INTEGER NOT NULL DEFAULT 0;
CREATE TABLE task_needs (
    task INTEGER NOT NULL REFERENCES tasks (id),
    needs INTEGER NOT NULL REFERENCES tasks (id),
    PRIMARY KEY (task, needs)
);
CREATE TABLE pull_needs (
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    needs_repo TEXT NOT NULL,
    needs_number INTEGER NOT NULL,
    PRIMARY KEY (repo, number, needs_repo, needs_number)
);
";

/// `finished_at` is when a build ended without a pull request, and `wake_at` when its agent wants to look again.
pub(crate) const FINISH_CHANGES: &str = "
ALTER TABLE works ADD COLUMN finished_at INTEGER;
ALTER TABLE works ADD COLUMN wake_at INTEGER;
";

/// The trigger sees every way to end a question. Before, nobody checked what a waiting task waited for.
pub(crate) const WAITING_CHANGES: &str = "
ALTER TABLE tasks ADD COLUMN question INTEGER REFERENCES questions (id);
UPDATE tasks SET state = 'stopped' WHERE state = 'waiting';
CREATE TRIGGER stop_waiting_tasks AFTER UPDATE OF state ON questions WHEN NEW.state <> 'open' BEGIN
    UPDATE tasks SET state = 'stopped', question = NULL, updated_at = ifnull(NEW.ended_at, updated_at)
    WHERE question = NEW.id;
END;
";

/// From here on agents of the work may write to the ticket, whoever added it.
pub(crate) fn link_ticket(connection: &Connection, work: i64, ticket: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO work_tickets (work, key) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
        params![work, ticket],
    )?;
    Ok(())
}

pub(crate) fn concierge(connection: &Connection) -> Result<Option<i64>> {
    let sql = "SELECT id FROM works WHERE kind = ?1 AND removed_at IS NULL";
    Ok(connection.query_row(sql, [WorkKind::Concierge], |row| row.get(0)).optional()?)
}

fn read_list<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<Vec<T>> {
    let text: String = row.get(column)?;
    let to_error = |error| rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error));
    serde_json::from_str(&text).map_err(to_error)
}

fn kind_of(connection: &Connection, work: i64) -> Result<WorkKind> {
    Ok(connection.query_row("SELECT kind FROM works WHERE id = ?1", [work], |row| row.get(0))?)
}

fn rows<T>(
    connection: &Connection,
    sql: &str,
    work: i64,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    Ok(connection.prepare(sql)?.query_map([work], read)?.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn about(connection: &Connection, work: i64) -> Result<About> {
    let sql = "SELECT kind, goal, goal_by, phase, project, reach, is_start_notified IS NOT NULL
               FROM works WHERE id = ?1";
    let (kind, goal, goal_by, phase, project, reach, is_unasked) = connection.query_row(sql, [work], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
    })?;
    let mut tasks = rows(
            connection,
            "SELECT id, title, note, state, updated_at, paths,
                 (SELECT json_group_array(needs) FROM task_needs WHERE task = tasks.id),
                 CASE WHEN place IS NOT NULL THEN (SELECT count(*) FROM tasks AS other WHERE other.place < tasks.place) END,
                 question,
                 (SELECT json_group_array(key) FROM (SELECT key FROM task_tickets WHERE task = tasks.id ORDER BY rowid)),
                 (SELECT json_group_array(repo || '#' || number) FROM
                     (SELECT repo, number FROM task_pulls WHERE task = tasks.id ORDER BY repo, number)),
                 kept_by IS NOT NULL, reach, is_released
             FROM tasks WHERE work = ?1 ORDER BY id",
            work,
            |row| {
                Ok(Task {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    note: row.get(2)?,
                    state: row.get(3)?,
                    updated_at: row.get(4)?,
                    paths: read_list(row, 5)?,
                    after: read_list(row, 6)?,
                    ahead: row.get(7)?,
                    question: row.get(8)?,
                    tickets: read_list(row, 9)?,
                    pulls: read_list(row, 10)?,
                    is_called: row.get(11)?,
                    reach: row.get(12)?,
                    is_released: row.get(13)?,
                    waits: vec![],
                })
            },
        )?;
    for task in &mut tasks {
        task.waits = waits::of(connection, task.id)?;
    }
    Ok(About {
        kind,
        project,
        reach,
        range: range::of(connection, work)?,
        is_unasked,
        has_worktree: workspace::has_worktree(connection, work)?,
        is_unfinished: build::is_unfinished(connection, work)?,
        goal,
        goal_by,
        phase,
        tickets: rows(connection, "SELECT key FROM work_tickets WHERE work = ?1 ORDER BY rowid", work, |row| {
            row.get(0)
        })?,
        ticket_copies: linear::tickets_of(connection, work)?,
        tasks,
        notes: rows(
            connection,
            "SELECT id, kind, text, reason, created_at FROM notes WHERE work = ?1 ORDER BY id",
            work,
            |row| {
                Ok(Note {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    text: row.get(2)?,
                    reason: row.get(3)?,
                    created_at: row.get(4)?,
                })
            },
        )?,
        threads: rows(
            connection,
            "SELECT id, title, turn, next, due, place, link, updated_at,
                 iif((SELECT closed_at FROM works WHERE id = work) IS NULL, waiting_since, NULL), heard_by
             FROM threads WHERE work = ?1 ORDER BY id",
            work,
            |row| {
                Ok(Thread {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    turn: row.get(2)?,
                    next: row.get(3)?,
                    due: row.get(4)?,
                    place: row.get(5)?,
                    link: row.get(6)?,
                    updated_at: row.get(7)?,
                    waiting_since: row.get(8)?,
                    heard_by: row.get(9)?,
                })
            },
        )?,
        watches: rows(
            connection,
            "SELECT channel, nullif(thread_ts, ''), place, link, is_direct FROM watches WHERE work = ?1 ORDER BY id",
            work,
            |row| {
                Ok(Spot {
                    channel: row.get(0)?,
                    thread_ts: row.get(1)?,
                    place: row.get(2)?,
                    link: row.get(3)?,
                    is_direct: row.get(4)?,
                })
            },
        )?,
    })
}

pub(crate) fn forget(connection: &Connection, work: i64) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM task_needs WHERE task IN (SELECT id FROM tasks WHERE work = ?1)", [work])?;
    connection.execute(
        "DELETE FROM pull_needs WHERE (repo, number) IN (SELECT repo, number FROM pulls WHERE work = ?1)",
        [work],
    )?;
    for table in ["work_tickets", "tasks", "notes", "threads", "watches"] {
        connection.execute(&format!("DELETE FROM {table} WHERE work = ?1"), [work])?;
    }
    Ok(())
}

/// What the others wrote before the wait began is no answer. Nobody has to answer a direct message in its thread. The
/// turn stays until the agent has read the answer, and tells whose it is.
const IS_ANSWERED: &str = "channel = ?1 AND waiting_since < ?3 AND (thread_ts = ?2 OR EXISTS (
    SELECT 1 FROM watches WHERE watches.work = threads.work AND watches.channel = threads.channel AND is_direct))";

pub(crate) fn is_awaited(connection: &Connection, channel: &str, thread_ts: &str, sent_at: i64) -> Result<bool> {
    let sql = format!("SELECT EXISTS (SELECT 1 FROM threads WHERE {IS_ANSWERED})");
    Ok(connection.query_row(&sql, params![channel, thread_ts, sent_at], |row| row.get(0))?)
}

pub(crate) fn end_wait(connection: &Connection, channel: &str, thread_ts: &str, sent_at: i64) -> Result<()> {
    let sql = format!("UPDATE threads SET waiting_since = NULL WHERE {IS_ANSWERED}");
    connection.execute(&sql, params![channel, thread_ts, sent_at])?;
    Ok(())
}

/// Whether the link is a ticket or a pull request of the work, of its project or of its build.
fn has_comments(connection: &Connection, work: i64, url: &Url) -> Result<bool> {
    let parts: Vec<&str> = url.path_segments().map(Iterator::collect).unwrap_or_default();
    const GROUP: &str =
        "SELECT id FROM works WHERE coalesce(project, id) = (SELECT coalesce(project, id) FROM works WHERE id = ?1)";
    Ok(match (url.host_str(), &parts[..]) {
        (Some("github.com"), [owner, name, "pull", number, ..]) => {
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM pulls WHERE lower(repo) = lower(?2) AND number = ?3 AND work IN ({GROUP}))"
            );
            let number: Option<i64> = number.parse().ok();
            connection.query_row(&sql, params![work, format!("{owner}/{name}"), number], |row| row.get(0))?
        }
        (Some("linear.app"), [_, "issue", key, ..]) => {
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM work_tickets WHERE key = upper(?2) AND work IN ({GROUP}))
                     OR EXISTS (SELECT 1 FROM tickets JOIN work_tickets ON parent = work_tickets.key
                                WHERE tickets.key = upper(?2) AND work IN ({GROUP}))"
            );
            connection.query_row(&sql, params![work, key], |row| row.get(0))?
        }
        _ => false,
    })
}

fn save_thread(connection: &Connection, work: i64, spot: &Spot, talk: &Talk, now: i64) -> Result<()> {
    let thread_ts = spot.thread_ts.as_deref().context("a conversation is a thread, not a channel")?;
    if talk.turn == Turn::Them
        && let Some(problem) = look_again::problem(connection, talk.due.as_deref(), now)?
    {
        bail!("{problem}");
    }
    connection.execute(
        "INSERT INTO threads (work, channel, thread_ts, title, turn, next, due, place, link, updated_at, waiting_since)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, iif(?5 = ?11, ?10, NULL))
         ON CONFLICT (work, channel, thread_ts) DO UPDATE SET title = excluded.title, turn = excluded.turn,
             next = excluded.next, due = excluded.due, is_looked_at = 0, updated_at = excluded.updated_at,
             waiting_since = iif(excluded.turn = ?11, coalesce(waiting_since, excluded.waiting_since), NULL)",
        params![
            work,
            spot.channel,
            thread_ts,
            talk.title,
            talk.turn,
            talk.next,
            talk.due,
            spot.place,
            spot.link,
            now,
            Turn::Them
        ],
    )?;
    Ok(())
}

/// Only what comes after `since` counts, which is the time of the message that the user or the agent named.
pub(crate) fn watch(connection: &Connection, work: i64, spot: &Spot, since: i64) -> Result<()> {
    connection
        .execute(
            "INSERT INTO watches (work, channel, thread_ts, place, link, is_direct, since)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (work, channel, thread_ts) DO NOTHING",
            params![work, spot.channel, spot.followed_thread(), spot.place, spot.link, spot.is_direct, since],
        )
        .with_context(|| format!("no work {work}"))?;
    Ok(())
}

/// `task start` looks at what else is running.
fn require_start(state: TaskState) -> Result<()> {
    if state == TaskState::Running {
        bail!("a task of a build starts with \"task start\". \"running\" here is only for a task that runs already");
    }
    Ok(())
}

/// So that the user finds a question behind every task that waits for them.
fn require_question(connection: &Connection, work: i64, state: TaskState, question: Option<i64>) -> Result<()> {
    let question = match (state, question) {
        (TaskState::Waiting, Some(question)) => question,
        (TaskState::Waiting, None) => bail!(
            "\"waiting\" means that the user has to answer, and needs \"question\": NUMBER. To wait for another task or person, use \"stopped\", with \"waits_for\" in a project, or \"after\" when you add the task in a build"
        ),
        (_, Some(_)) => bail!("\"question\" goes with the state \"waiting\""),
        (_, None) => return Ok(()),
    };
    // A build also waits for what the agent of its project asked.
    let sql = "SELECT count(*) > 0 FROM questions WHERE id = ?1 AND state = 'open' AND kind <> ?3
               AND work IN (SELECT ?2 UNION SELECT project FROM works WHERE id = ?2)";
    let is_open: bool =
        connection.query_row(sql, params![question, work, word(&QuestionKind::Lesson)?], |row| row.get(0))?;
    if !is_open {
        bail!(
            "{question} is no question of this project that waits for an answer. To wait for another task or person, use \"stopped\", with \"waits_for\" in a project, or \"after\" when you add the task in a build"
        );
    }
    Ok(())
}

fn change_task(connection: &Connection, work: i64, task: i64, change: &TaskChange<'_>, now: i64) -> Result<()> {
    let TaskChange { state, question, note, waits_for, .. } = *change;
    require_question(connection, work, state, question)?;
    let was_running = kind_of(connection, work)? == WorkKind::Build
        && connection
            .query_row("SELECT state FROM tasks WHERE id = ?2 AND work = ?1", [work, task], |row| {
                row.get::<_, TaskState>(0)
            })
            .optional()?
            == Some(TaskState::Running);
    let keeps_running = was_running && state == TaskState::Running;
    if kind_of(connection, work)? == WorkKind::Build && !keeps_running {
        require_start(state)?;
    }
    // One that waits for the user or is done needs no place.
    let count = connection.execute(
        "UPDATE tasks SET state = ?3, note = ifnull(?4, note), updated_at = ?5, question = ?6,
             place = CASE WHEN ?3 = ?7 THEN place END, kept_by = CASE WHEN ?3 = ?7 THEN kept_by END
         WHERE id = ?2 AND work = ?1",
        params![work, task, state, note, now, question, TaskState::Stopped],
    )?;
    expect_one(count, "this work has no such task")?;
    waits::set(connection, work, task, state, waits_for, now)?;
    if state != TaskState::Done {
        build::go_on(connection, work)?;
    }
    if was_running && !keeps_running {
        build::make_room(connection)?;
    }
    Ok(())
}

/// Has the tasks wait for the answer to a question that says that they stand still.
pub(crate) fn have_wait(connection: &Connection, work: i64, question: i64, tasks: &[i64], now: i64) -> Result<()> {
    if !matches!(kind_of(connection, work)?, WorkKind::Project | WorkKind::Build) {
        if !tasks.is_empty() {
            bail!("this work has no tasks. Leave \"tasks\" out of \"blocks\"");
        }
        return Ok(());
    }
    for task in tasks {
        let sql = "SELECT state, question FROM tasks WHERE id = ?1 AND work = ?2";
        let found: Option<(TaskState, Option<i64>)> =
            connection.query_row(sql, [task, &work], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        match found {
            None => bail!("this work has no task {task}"),
            Some((TaskState::Done, _)) => bail!("task {task} is done, so it does not stand still"),
            Some((_, Some(earlier))) if earlier != question => {
                bail!("task {task} waits for question {earlier} already. Name another task, or none")
            }
            Some(_) => {
                let question = Some(question);
                let change = TaskChange { state: TaskState::Waiting, question, ..TaskChange::default() };
                change_task(connection, work, *task, &change, now)?;
            }
        }
    }
    Ok(())
}

fn expect_one(count: usize, missing: &str) -> Result<()> {
    if count == 0 {
        bail!("{missing}");
    }
    Ok(())
}

impl Ledger {
    /// Returns the concierge, which begins to get the messages that fit no work.
    pub fn start_concierge(&mut self, now: i64) -> Result<i64> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let work = match concierge(&transaction)? {
            Some(work) => work,
            None => {
                transaction.execute(
                    "INSERT INTO works (name, created_at, kind) VALUES (?1, ?2, ?3)",
                    params![CONCIERGE, now, WorkKind::Concierge],
                )?;
                transaction.last_insert_rowid()
            }
        };
        transaction.commit()?;
        Ok(work)
    }

    pub fn has_concierge(&self) -> Result<bool> {
        Ok(concierge(&self.connection)?.is_some())
    }

    pub fn is_concierge(&self, session: i64) -> Result<bool> {
        Ok(concierge(&self.connection)? == Some(self.work_of(session)?))
    }

    pub fn add_project(&mut self, name: &str, goal: &str, tickets: &[String], author: Author, now: i64) -> Result<i64> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO works (name, created_at, kind, goal, goal_by) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![name, now, WorkKind::Project, goal, author],
        )?;
        let work = transaction.last_insert_rowid();
        for ticket in tickets {
            link_ticket(&transaction, work, ticket)?;
        }
        transaction.commit()?;
        Ok(work)
    }

    pub fn set_goal(&mut self, work: i64, goal: &str) -> Result<()> {
        let count = self
            .connection
            .execute("UPDATE works SET goal = ?2, goal_by = ?3 WHERE id = ?1", params![work, goal, Author::User])?;
        expect_one(count, "no such work")
    }

    /// Returns the earlier name. The build of a project follows it, and the concierge keeps its own.
    pub fn rename(&mut self, work: i64, name: &str) -> Result<String> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "SELECT name, kind, project FROM works WHERE id = ?1";
        let (earlier, kind, project): (String, WorkKind, Option<i64>) =
            transaction.query_row(sql, [work], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        if project.is_some() {
            bail!("a build has the name of its project. Ask the agent of the project to change it");
        }
        if kind == WorkKind::Concierge {
            bail!("the concierge has a fixed name");
        }
        transaction.execute("UPDATE works SET name = ?2 WHERE id = ?1", params![work, name])?;
        transaction.execute("UPDATE works SET name = ?2 WHERE project = ?1", params![work, build::name_for(name)])?;
        transaction.commit()?;
        Ok(earlier)
    }

    pub fn set_phase(&mut self, work: i64, phase: Phase) -> Result<()> {
        let count = self.connection.execute("UPDATE works SET phase = ?2 WHERE id = ?1", params![work, phase])?;
        expect_one(count, "no such work")
    }

    pub fn link_ticket(&mut self, work: i64, ticket: &str) -> Result<()> {
        link_ticket(&self.connection, work, ticket)
    }

    /// `work` keeps the records. Refuses a ticket that would still belong to the work, so that nobody takes it for gone.
    pub fn unlink_ticket(&mut self, work: i64, ticket: &str) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count =
            transaction.execute("DELETE FROM work_tickets WHERE work = ?1 AND key = ?2", params![work, ticket])?;
        expect_one(count, "the work does not name this ticket")?;
        let pull: Option<PullKey> = transaction
            .query_row(
                "SELECT repo, number FROM pulls JOIN works ON works.id = work
                 WHERE ticket = ?2 AND ?1 IN (work, project) ORDER BY number LIMIT 1",
                params![work, ticket],
                |row| Ok(PullKey { repo: row.get(0)?, number: row.get(1)? }),
            )
            .optional()?;
        if let Some(pull) = pull {
            bail!("{pull} of this work is for {ticket}, so the ticket stays");
        }
        let parent: Option<String> = transaction
            .query_row(
                "SELECT parent FROM tickets JOIN work_tickets ON parent = work_tickets.key
                 WHERE tickets.key = ?2 AND work = ?1",
                params![work, ticket],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(parent) = parent {
            bail!("{ticket} is below {parent}, which the work names, so it stays");
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn add_task(&mut self, work: i64, new: &NewTask, now: i64) -> Result<i64> {
        for ticket in &new.tickets {
            self.require_ticket(work, ticket)?;
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if kind_of(&transaction, work)? == WorkKind::Build {
            require_start(new.state)?;
            new.paths.as_ref().context("paths says what the task changes. Use [] for a task that changes no file")?;
        }
        require_question(&transaction, work, new.state, new.question)?;
        let paths = serde_json::to_string(new.paths.as_deref().unwrap_or_default())?;
        transaction.execute(
            "INSERT INTO tasks (work, title, note, state, paths, updated_at, question) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![work, new.title, new.note, new.state, paths, now, new.question],
        )?;
        let task = transaction.last_insert_rowid();
        history::set_tickets(&transaction, task, &new.tickets)?;
        waits::set(&transaction, work, task, new.state, &new.waits_for, now)?;
        for needed in &new.after {
            // Only older tasks can be named, so there is no circle.
            let added = transaction.execute(
                "INSERT OR IGNORE INTO task_needs (task, needs) SELECT ?1, id FROM tasks WHERE id = ?2 AND work = ?3 AND id <> ?1",
                params![task, needed, work],
            )?;
            expect_one(added, "\"after\" names other tasks of this work, each once")?;
        }
        build::go_on(&transaction, work)?;
        transaction.commit()?;
        Ok(task)
    }

    pub fn set_task(&mut self, work: i64, task: i64, state: TaskState, note: Option<&str>, now: i64) -> Result<()> {
        self.change_task(work, task, &TaskChange { state, note, ..TaskChange::default() }, now)
    }

    /// Until the question ends.
    pub fn wait_for_answer(&mut self, work: i64, task: i64, question: i64, note: Option<&str>, now: i64) -> Result<()> {
        let state = TaskState::Waiting;
        self.change_task(
            work,
            task,
            &TaskChange { state, question: Some(question), note, ..TaskChange::default() },
            now,
        )
    }

    pub fn change_task(&mut self, work: i64, task: i64, change: &TaskChange<'_>, now: i64) -> Result<()> {
        for ticket in change.tickets.unwrap_or_default() {
            self.require_ticket(work, ticket)?;
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        change_task(&transaction, work, task, change, now)?;
        if let Some(tickets) = change.tickets {
            history::set_tickets(&transaction, task, tickets)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Ends a task that turned out to need no change, so that nobody waits for a pull request.
    pub fn finish_unchanged(&mut self, work: i64, task: i64, note: Option<&str>, now: i64) -> Result<()> {
        self.set_task(work, task, TaskState::Done, note, now)?;
        self.connection.execute("UPDATE tasks SET paths = '[]' WHERE id = ?1", [task])?;
        Ok(())
    }

    pub fn add_note(&mut self, work: i64, kind: NoteKind, text: &str, reason: &str, now: i64) -> Result<i64> {
        self.connection.execute(
            "INSERT INTO notes (work, kind, text, reason, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![work, kind, text, reason, now],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    pub fn remove_note(&mut self, work: i64, note: i64) -> Result<()> {
        let count = self.connection.execute("DELETE FROM notes WHERE id = ?2 AND work = ?1", params![work, note])?;
        expect_one(count, "this work has no such note")
    }

    /// Follows the thread as well, because its answers matter.
    pub fn set_thread(&mut self, work: i64, spot: &Spot, talk: &Talk, since: i64, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        save_thread(&transaction, work, spot, talk, now)?;
        watch(&transaction, work, spot, since)?;
        transaction.commit()?;
        Ok(())
    }

    /// A conversation at a place that hanabotti does not read, like a page with comments. `is_unreadable` says whether the
    /// agent cannot read it either. None keeps what was said before.
    pub fn set_outside_thread(
        &mut self,
        work: i64,
        link: &str,
        talk: &Talk,
        is_unreadable: Option<bool>,
        now: i64,
    ) -> Result<()> {
        let url = Url::parse(link).ok().filter(|url| url.scheme() == "https");
        let Some((url, place)) = url.and_then(|url| url.host_str().map(str::to_string).map(|host| (url, host))) else {
            bail!("a conversation outside of Slack is a link that begins with https://");
        };
        if link.contains(|letter: char| letter.is_control() || letter.is_whitespace()) {
            bail!("a link has no spaces");
        }
        // The link stands for the conversation, where Slack has a channel and a time.
        let spot =
            Spot { channel: String::new(), thread_ts: Some(link.into()), place, link: link.into(), is_direct: false };
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if has_comments(&transaction, work, &url)? {
            bail!(
                "the comments on your tickets and pull requests come to you as an event, so they need no conversation"
            );
        }
        save_thread(&transaction, work, &spot, talk, now)?;
        transaction.execute(
            "UPDATE threads SET heard_by = CASE WHEN ?3 THEN ?4 WHEN ?3 IS NULL AND heard_by = ?4 THEN ?4 ELSE ?5 END,
                 looked_on = date(?6 / 1000, 'unixepoch', 'localtime')
             WHERE work = ?1 AND channel = '' AND thread_ts = ?2",
            params![work, link, is_unreadable, HeardBy::Nobody, HeardBy::Agent, now],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn watch(&mut self, work: i64, spot: &Spot, since: i64) -> Result<()> {
        watch(&self.connection, work, spot, since)
    }

    /// `thread_ts` is None for a channel. `link` may be the one of an answer in the thread. Slack may not know
    /// the place any more.
    pub fn unwatch(&mut self, work: i64, channel: &str, thread_ts: Option<&str>, link: &str) -> Result<()> {
        let count = self.connection.execute(
            "DELETE FROM watches WHERE work = ?1 AND channel = ?2 AND (thread_ts = ?3 OR is_direct OR link = ?4)",
            params![work, channel, thread_ts.unwrap_or_default(), link],
        )?;
        expect_one(count, "this work does not follow that place")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Ledger;
    use crate::ledger::tests::ledger;
    use crate::questions::{self, Answer, Blocks, NewQuestion, PromptAnswer, UserAction, UserActionKind};

    fn spot(channel: &str, thread_ts: Option<&str>) -> Spot {
        Spot {
            channel: channel.into(),
            thread_ts: thread_ts.map(str::to_string),
            place: "#support".into(),
            link: "https://acme.slack.com/x".into(),
            is_direct: false,
        }
    }

    fn talk(turn: Turn) -> Talk {
        Talk { title: "The limit".into(), turn, next: "Wait".into(), due: Some("2026-12-25".into()) }
    }

    fn project() -> (tempfile::TempDir, Ledger, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.add_project("Exports", "Everyone can export", &["DEMO-1".into()], Author::User, 1).unwrap();
        (directory, ledger, work)
    }

    #[test]
    fn project_starts_with_its_goal_and_tickets() {
        let (_directory, mut ledger, work) = project();
        ledger.add_work("Single", 1).unwrap();
        let works = ledger.board().unwrap();
        let about = &works[0].about;
        assert_eq!(
            (about.kind, about.goal.as_str(), about.phase),
            (WorkKind::Project, "Everyone can export", Phase::Spec)
        );
        assert_eq!(about.tickets, ["DEMO-1"]);
        assert_eq!(works[1].about.kind, WorkKind::Single);
        ledger.set_goal(work, "Admins can export").unwrap();
        ledger.set_phase(work, Phase::Build).unwrap();
        assert!(!ledger.may_change_ticket(work, "DEMO-2").unwrap(), "nobody added it");
        ledger.link_ticket(work, "DEMO-2").unwrap();
        assert!(ledger.may_change_ticket(work, "DEMO-2").unwrap());
        let about = ledger.board().unwrap().remove(0).about;
        assert_eq!((about.goal.as_str(), about.phase), ("Admins can export", Phase::Build));
        assert_eq!(about.tickets, ["DEMO-1", "DEMO-2"]);
    }

    #[test]
    fn task_moves_and_keeps_its_note_unless_told() {
        let (_directory, mut ledger, work) = project();
        let task = {
            let state = TaskState::Running;
            let new = NewTask { title: "Compare".into(), note: "Two ways".into(), state, ..NewTask::default() };
            ledger.add_task(work, &new, 2).unwrap()
        };
        ledger.set_task(work, task, TaskState::Done, None, 3).unwrap();
        let tasks = ledger.board().unwrap().remove(0).about.tasks;
        assert_eq!((tasks[0].state, tasks[0].note.as_str(), tasks[0].updated_at), (TaskState::Done, "Two ways", 3));
        let waits_for = &[WaitsFor::Other("legal".into())];
        let change =
            TaskChange { state: TaskState::Stopped, note: Some("Waits for legal"), waits_for, ..TaskChange::default() };
        ledger.change_task(work, task, &change, 4).unwrap();
        assert_eq!(ledger.board().unwrap()[0].about.tasks[0].note, "Waits for legal");
        let other = ledger.add_work("Other", 1).unwrap();
        assert!(ledger.set_task(other, task, TaskState::Done, None, 5).is_err());
    }

    #[test]
    fn removed_ticket_no_longer_belongs_to_its_work() {
        let (_directory, mut ledger) = ledger();
        let keys = ["DEMO-1".to_string(), "DEMO-2".to_string()];
        let work = ledger.add_project("Exports", "Goal", &keys, Author::User, 1).unwrap();
        let other = ledger.add_project("Other", "Goal", &keys, Author::User, 1).unwrap();
        let new = NewTask {
            title: "Compare".into(),
            tickets: vec!["DEMO-2".into()],
            state: TaskState::Running,
            ..NewTask::default()
        };
        ledger.add_task(work, &new, 2).unwrap();
        ledger.unlink_ticket(work, "DEMO-2").unwrap();
        assert!(!ledger.may_change_ticket(work, "DEMO-2").unwrap());
        assert_eq!(about(&ledger.connection, work).unwrap().tickets, ["DEMO-1"]);
        assert_eq!(about(&ledger.connection, work).unwrap().tasks[0].tickets, ["DEMO-2"], "the task keeps its record");
        assert!(ledger.may_change_ticket(other, "DEMO-2").unwrap());
        assert!(ledger.unlink_ticket(work, "DEMO-2").is_err(), "the work no longer names it");
    }

    #[test]
    fn ticket_that_would_still_belong_to_its_work_stays() {
        let (_directory, mut ledger) = ledger();
        let keys = ["DEMO-1".to_string(), "DEMO-2".to_string()];
        let work = ledger.add_project("Exports", "Goal", &keys, Author::User, 1).unwrap();
        ledger.connection.execute("INSERT INTO tickets (key, title, state, state_type, parent, url) VALUES ('DEMO-2', '', '', '', 'DEMO-1', '')", []).unwrap();
        let below = ledger.unlink_ticket(work, "DEMO-2").unwrap_err();
        assert!(below.to_string().contains("below DEMO-1"), "{below}");
        assert_eq!(about(&ledger.connection, work).unwrap().tickets, keys);
    }

    #[test]
    fn task_belongs_to_a_ticket_of_its_work() {
        let (_directory, mut ledger, work) = project();
        let new = |ticket: &str| NewTask {
            title: "Compare".into(),
            tickets: vec![ticket.into()],
            state: TaskState::Running,
            ..NewTask::default()
        };
        assert!(ledger.add_task(work, &new("DEMO-9"), 2).is_err());
        let task = ledger.add_task(work, &new("DEMO-1"), 2).unwrap();
        let tickets = ["DEMO-9".to_string()];
        let change = TaskChange { state: TaskState::Running, tickets: Some(&tickets), ..TaskChange::default() };
        assert!(ledger.change_task(work, task, &change, 2).is_err());
        ledger.link_ticket(work, "DEMO-9").unwrap();
        ledger.change_task(work, task, &change, 2).unwrap();
        ledger.set_task(work, task, TaskState::Done, None, 3).unwrap();
        assert_eq!(ledger.board().unwrap()[0].about.tasks[0].tickets, ["DEMO-9"]);
    }

    /// A project and its build with a question each, and the agent of the project.
    fn asking() -> (tempfile::TempDir, Ledger, i64, i64, [i64; 2]) {
        let (directory, mut ledger, _, builder) = crate::build::tests::building();
        let build = ledger.work_of(builder).unwrap();
        let project = ledger.records_of(build).unwrap();
        let ask = |ledger: &mut Ledger, work| ledger.ask(work, &questions::tests::sorting(), None, 2).unwrap().unwrap();
        let questions = [ask(&mut ledger, project), ask(&mut ledger, build)];
        (directory, ledger, project, build, questions)
    }

    fn waiting(question: Option<i64>) -> NewTask {
        let paths = Some(vec![]);
        NewTask { title: "Compare".into(), state: TaskState::Waiting, question, paths, ..NewTask::default() }
    }

    fn states(ledger: &Ledger, work: i64) -> Vec<(TaskState, Option<i64>)> {
        let board = ledger.board().unwrap();
        let about = &board.iter().find(|card| card.id == work).unwrap().about;
        about.tasks.iter().map(|task| (task.state, task.question)).collect()
    }

    #[test]
    fn waiting_task_names_an_open_question_of_its_project() {
        let (_directory, mut ledger, project, build, [of_project, of_build]) = asking();
        let other = ledger.add_project("Other", "Goal", &[], Author::User, 1).unwrap();
        for question in [None, Some(99)] {
            let error = ledger.add_task(build, &waiting(question), 3).unwrap_err().to_string();
            assert!(error.contains("stopped") && error.contains("after"), "{error}");
        }
        assert!(ledger.add_task(other, &waiting(Some(of_project)), 3).is_err(), "a question of another project");
        let running = NewTask { state: TaskState::Stopped, ..waiting(Some(of_build)) };
        assert!(ledger.add_task(build, &running, 3).is_err(), "only a waiting task has a question");
        let task = ledger.add_task(build, &waiting(Some(of_project)), 3).unwrap();
        ledger.wait_for_answer(build, task, of_build, None, 3).unwrap();
        assert!(ledger.set_task(build, task, TaskState::Waiting, None, 3).is_err());
        assert_eq!(states(&ledger, build), [(TaskState::Waiting, Some(of_build))]);
        ledger.start_task(ledger.sessions().unwrap()[1].id, task, 9, 4).unwrap();
        assert_eq!(states(&ledger, build), [(TaskState::Running, None)]);
        assert!(questions::close(&ledger.connection, of_project, 5).unwrap());
        assert!(ledger.add_task(project, &waiting(Some(of_project)), 6).is_err(), "nobody will answer it");
    }

    #[test]
    fn end_of_a_question_stops_every_task_that_waited_for_it() {
        for is_answered in [true, false] {
            let (_directory, mut ledger, project, build, [of_project, of_build]) = asking();
            ledger.add_task(project, &waiting(Some(of_project)), 3).unwrap();
            ledger.add_task(build, &waiting(Some(of_project)), 3).unwrap();
            ledger.add_task(build, &waiting(Some(of_build)), 3).unwrap();
            if is_answered {
                let answer = PromptAnswer { choices: vec![], text: "The first".into() };
                ledger.answer(of_project, &Answer::Prompts(vec![answer]), 7).unwrap().unwrap();
            } else {
                assert!(questions::close(&ledger.connection, of_project, 7).unwrap());
            }
            assert_eq!(states(&ledger, project), [(TaskState::Stopped, None)]);
            assert_eq!(states(&ledger, build), [(TaskState::Stopped, None), (TaskState::Waiting, Some(of_build))]);
        }
    }

    /// An agent asks for a login. `tasks` is None when nothing stands still.
    fn login(tasks: Option<&[i64]>) -> NewQuestion {
        let action = UserAction {
            kind: UserActionKind::Login,
            service: "gcloud".into(),
            target: "dev".into(),
            steps: "Run `gcloud auth login`".into(),
        };
        let blocks = tasks.map(|tasks| Blocks { text: "The check of dev".into(), tasks: tasks.to_vec() });
        NewQuestion { blocks, action: Some(action), ..questions::tests::sorting() }
    }

    #[test]
    fn every_action_comes_first_and_only_a_task_that_waits_blocks() {
        let (_directory, mut ledger, _, build, _) = asking();
        let stopped = NewTask { state: TaskState::Stopped, ..waiting(None) };
        for (has_action, has_task) in [(true, true), (true, false), (false, true), (false, false)] {
            let task = ledger.add_task(build, &stopped, 3).unwrap();
            let action = login(None).action.filter(|_| has_action);
            let new = NewQuestion { action, ..login(has_task.then_some(&[task])) };
            let id = ledger.ask_with(build, &new, &[], 4).unwrap();
            let question = ledger.question(id).unwrap().unwrap();
            assert_eq!((question.is_blocking, question.comes_first()), (has_task, has_action));
            let expected = if has_task { (TaskState::Waiting, Some(id)) } else { (TaskState::Stopped, None) };
            assert_eq!(states(&ledger, build).pop(), Some(expected));
        }
    }

    #[test]
    fn question_blocks_as_long_as_one_task_waits_for_it() {
        let (_directory, mut ledger, _, build, _) = asking();
        let session = ledger.sessions().unwrap()[1].id;
        let stopped = NewTask { state: TaskState::Stopped, ..waiting(None) };
        let tasks = [3, 3, 3].map(|now| ledger.add_task(build, &stopped, now).unwrap());
        let id = ledger.ask_with(build, &login(Some(&tasks[..2])), &[], 4).unwrap();
        let blocks = |ledger: &Ledger| ledger.question(id).unwrap().unwrap().is_blocking;
        ledger.start_task(session, tasks[0], 9, 5).unwrap();
        assert!(blocks(&ledger));
        ledger.set_task(build, tasks[1], TaskState::Done, None, 6).unwrap();
        assert!(!blocks(&ledger));
        assert!(ledger.question(id).unwrap().unwrap().comes_first(), "the login is still to do");
        ledger.wait_for_answer(build, tasks[2], id, None, 7).unwrap();
        assert!(blocks(&ledger));
        assert!(questions::close(&ledger.connection, id, 8).unwrap());
        assert!(!blocks(&ledger) && !ledger.question(id).unwrap().unwrap().comes_first());
    }

    #[test]
    fn question_that_names_a_wrong_task_is_not_asked() {
        let (_directory, mut ledger, project, build, [_, of_build]) = asking();
        let stopped = NewTask { state: TaskState::Stopped, ..waiting(None) };
        let free = ledger.add_task(build, &stopped, 3).unwrap();
        let done = ledger.add_task(build, &stopped, 3).unwrap();
        ledger.set_task(build, done, TaskState::Done, None, 3).unwrap();
        let taken = ledger.add_task(build, &waiting(Some(of_build)), 3).unwrap();
        let foreign = NewTask { state: TaskState::Running, ..waiting(None) };
        let foreign = ledger.add_task(project, &foreign, 3).unwrap();
        let before = (ledger.questions().unwrap().len(), states(&ledger, build));
        for (tasks, reason) in [
            (vec![free, done], format!("task {done} is done")),
            (vec![free, taken], format!("waits for question {of_build}")),
            (vec![free, foreign], format!("no task {foreign}")),
        ] {
            let error = ledger.ask_with(build, &login(Some(&tasks)), &[], 4).unwrap_err().to_string();
            assert!(error.contains(&reason), "{error}");
        }
        assert_eq!((ledger.questions().unwrap().len(), states(&ledger, build)), before);
    }

    #[test]
    fn work_without_tasks_says_only_what_stands_still() {
        let (_directory, mut ledger, _, build, _) = asking();
        let task = ledger.add_task(build, &NewTask { state: TaskState::Stopped, ..waiting(None) }, 3).unwrap();
        let single = ledger.add_work("Label", 1).unwrap();
        let concierge = ledger.start_concierge(1).unwrap();
        for work in [single, concierge] {
            assert!(ledger.ask_with(work, &login(Some(&[task])), &[], 4).is_err());
            let blocking = ledger.ask_with(work, &login(Some(&[])), &[], 4).unwrap();
            let harmless = ledger.ask_with(work, &login(None), &[], 4).unwrap();
            assert!(ledger.question(blocking).unwrap().unwrap().is_blocking);
            assert!(!ledger.question(harmless).unwrap().unwrap().is_blocking);
        }
    }

    /// The check of a merged pull request is no task, and all tasks may be done by then.
    #[test]
    fn question_can_keep_something_else_than_a_task_waiting() {
        let (_directory, mut ledger, _, build, _) = asking();
        for action in [login(None).action, None] {
            let before = states(&ledger, build);
            let id = ledger.ask_with(build, &NewQuestion { action, ..login(Some(&[])) }, &[], 4).unwrap();
            assert!(ledger.question(id).unwrap().unwrap().is_blocking);
            assert_eq!(states(&ledger, build), before);
        }
    }

    #[test]
    fn notes_keep_their_reason() {
        let (_directory, mut ledger, work) = project();
        ledger.add_note(work, NoteKind::Decision, "72 hours", "Support asked for it", 2).unwrap();
        ledger.add_note(work, NoteKind::Rejected, "24 hours", "Too short", 3).unwrap();
        let notes = ledger.board().unwrap().remove(0).about.notes;
        assert_eq!(notes.iter().map(|note| note.kind).collect::<Vec<_>>(), [NoteKind::Decision, NoteKind::Rejected]);
        assert_eq!(notes[0].reason, "Support asked for it");
        let other = ledger.add_work("Other", 1).unwrap();
        assert!(ledger.remove_note(other, notes[0].id).is_err());
        ledger.remove_note(work, notes[0].id).unwrap();
        assert_eq!(ledger.board().unwrap()[0].about.notes, notes[1..]);
    }

    #[test]
    fn conversation_is_one_per_thread_and_is_followed() {
        let (_directory, mut ledger, work) = project();
        ledger.set_thread(work, &spot("C1", Some("1.1")), &talk(Turn::Them), 2, 2).unwrap();
        ledger.set_thread(work, &spot("C1", Some("1.1")), &talk(Turn::Me), 3, 3).unwrap();
        let about = ledger.board().unwrap().remove(0).about;
        assert_eq!(about.threads.len(), 1);
        assert_eq!((about.threads[0].turn, about.threads[0].due.as_deref()), (Turn::Me, Some("2026-12-25")));
        assert_eq!(about.watches, [spot("C1", Some("1.1"))]);
        assert!(ledger.set_thread(work, &spot("C1", None), &talk(Turn::Me), 3, 3).is_err());
    }

    #[test]
    fn wait_for_an_answer_begins_when_it_is_the_turn_of_the_others() {
        let (_directory, mut ledger, work) = project();
        let mut since = |turn, title: &str, now| {
            let talk = Talk { title: title.into(), ..talk(turn) };
            ledger.set_thread(work, &spot("C1", Some("1.1")), &talk, now, now).unwrap();
            ledger.board().unwrap()[0].about.threads[0].waiting_since
        };
        assert_eq!(since(Turn::Me, "The limit", 2), None);
        assert_eq!(since(Turn::Them, "The limit", 3), Some(3));
        assert_eq!(since(Turn::Them, "The limit of exports", 4), Some(3));
        assert_eq!(since(Turn::Done, "The limit", 5), None);
        assert_eq!(since(Turn::Them, "The limit", 6), Some(6));
        ledger.close_work(work, 7).unwrap().unwrap();
        let thread = about(&ledger.connection, work).unwrap().threads.remove(0);
        assert_eq!(thread.waiting_since, None, "nobody waits for a work that has ended");
    }

    #[test]
    fn version_58_counts_the_waits_from_the_last_change() {
        let (directory, mut ledger, work) = project();
        ledger.set_thread(work, &spot("C1", Some("1.1")), &talk(Turn::Them), 2, 2).unwrap();
        ledger.set_thread(work, &spot("C1", Some("2.1")), &talk(Turn::Me), 3, 3).unwrap();
        let sql = "ALTER TABLE threads DROP COLUMN waiting_since; ALTER TABLE threads DROP COLUMN is_looked_at;
                   ALTER TABLE threads DROP COLUMN heard_by; ALTER TABLE threads DROP COLUMN looked_on; PRAGMA user_version = 58;";
        ledger.connection.execute_batch(&[crate::production::UNDO, sql].concat()).unwrap();
        drop(ledger);
        let ledger = Ledger::open(&directory.path().join("data/test.db")).unwrap();
        let threads = ledger.board().unwrap().remove(0).about.threads;
        assert_eq!(threads.iter().map(|one| one.waiting_since).collect::<Vec<_>>(), [Some(2), None]);
    }

    #[test]
    fn places_are_followed_once_until_removed() {
        let (_directory, mut ledger, work) = project();
        for _ in 0..2 {
            ledger.watch(work, &spot("C1", None), 2).unwrap();
        }
        ledger.watch(work, &spot("C1", Some("1.1")), 2).unwrap();
        assert_eq!(ledger.board().unwrap()[0].about.watches.len(), 2);
        ledger.unwatch(work, "C1", None, "").unwrap();
        assert_eq!(ledger.board().unwrap()[0].about.watches, [spot("C1", Some("1.1"))]);
        assert!(ledger.unwatch(work, "C1", None, "").is_err());
    }

    #[test]
    fn removed_project_follows_nothing() {
        let (_directory, mut ledger, work) = project();
        ledger.watch(work, &spot("C1", None), 2).unwrap();
        ledger.remove_work(work, 3).unwrap();
        let left: i64 = ledger.connection.query_row("SELECT count(*) FROM watches", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn there_is_one_concierge_until_it_is_removed() {
        let (_directory, mut ledger) = ledger();
        let concierge = ledger.start_concierge(1).unwrap();
        assert_eq!(ledger.start_concierge(2).unwrap(), concierge);
        assert_eq!(ledger.board().unwrap()[0].about.kind, WorkKind::Concierge);
        ledger.remove_work(concierge, 3).unwrap();
        assert_ne!(ledger.start_concierge(4).unwrap(), concierge);
    }
}
