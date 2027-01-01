//! Works, their pull requests, the agents on them, and what each agent has to be told.
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::away;
use crate::build;
use crate::changes;
use crate::claude;
use crate::closing;
use crate::delivery::{self, Block, Left, NewPull, Step, StepResult};
use crate::documents;
use crate::failures;
use crate::history;
use crate::last_step::{self, LastReason};
use crate::limit_waits::{self, LimitWait};
use crate::limits;
use crate::linear;
use crate::look_again;
use crate::outbox;
use crate::pause;
use crate::pictures;
use crate::production;
use crate::projects::{self, About};
use crate::purge;
use crate::questions::{self, from_word, word};
use crate::quotes;
use crate::range;
use crate::reach::{self, ReachBy};
use crate::replies;
use crate::resume;
use crate::routing;
use crate::store::connect;
use crate::subagents::{self, Subagent};
use crate::topics;
use crate::trust;
use crate::unapproved;
use crate::usage;
use crate::waits;
use crate::workspace;

/// Written as "owner/name#123".
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct PullKey {
    pub repo: String,
    pub number: u32,
}

impl fmt::Display for PullKey {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "{}#{}", self.repo, self.number)
    }
}

impl FromStr for PullKey {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<PullKey> {
        let is_name = |part: &str| {
            !part.is_empty() && part.chars().all(|letter| letter.is_ascii_alphanumeric() || "-_.".contains(letter))
        };
        if let Some((repo, number)) = text.split_once('#')
            && let Some((owner, name)) = repo.split_once('/')
            && let Ok(number) = number.parse()
            && is_name(owner)
            && is_name(name)
            && number > 0
        {
            return Ok(PullKey { repo: repo.to_string(), number });
        }
        bail!("not a pull request, expected owner/name#123: {text}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Running,
    Passed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    pub url: String,
    /// Changes when the check runs again.
    #[cfg_attr(test, ts(skip))]
    #[serde(default)]
    pub run: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    #[default]
    Open,
    Merged,
    Closed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullStatus {
    pub title: String,
    pub state: PullState,
    pub head: String,
    /// None while GitHub is still working it out.
    pub is_conflicting: Option<bool>,
    pub review: Option<String>,
    pub checks: Vec<Check>,
    // Rows of older versions have none of these. The defaults never allow a merge.
    #[serde(default)]
    pub is_draft: bool,
    /// Whether GitHub would merge it now, like "CLEAN" or "BLOCKED".
    #[serde(default)]
    pub merge_state: String,
    #[serde(default)]
    pub is_default_base: bool,
    #[serde(default)]
    pub is_stacked: bool,
    /// The user opened it.
    #[serde(default)]
    pub is_own: bool,
    /// The repository as GitHub spells it.
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub created_at: String,
    /// "merge", "squash" or "rebase". The repository may allow only some of them.
    #[serde(default)]
    pub merge_method: Option<String>,
    /// The commit on the target branch.
    #[serde(default)]
    pub merge_commit: Option<String>,
    /// The changed files. None when they are not all known.
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    /// Why `paths` is None, unless GitHub said nothing about them.
    #[serde(default)]
    pub unlisted: Option<Unlisted>,
    /// When it last changed, comments included, as GitHub writes it.
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unlisted {
    Renamed,
    TooMany,
}

impl PullStatus {
    /// Keeps what was known about the same commit while GitHub is still working it out.
    pub(crate) fn fill_conflict(&mut self, before: Option<&PullStatus>) {
        if self.is_conflicting.is_none() {
            self.is_conflicting =
                before.filter(|before| before.head == self.head).and_then(|before| before.is_conflicting);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryKind {
    CiFailed,
    CiPassed,
    Conflict,
    Merged,
    Closed,
    /// The user answered a question.
    Answered,
    /// The user wants to know more before answering.
    Asked,
    /// The agent has to go on with the next step.
    Resume,
    /// A draft went out.
    Sent,
    /// Somebody wrote in a thread or a direct message that the work follows.
    Reply,
    /// Somebody wrote in a channel that the work follows.
    Post,
    /// Somebody wrote about a pull request or a ticket of the work.
    Event,
    /// The agent of the project or of its build has something to say.
    Told,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDelivery {
    pub source_id: String,
    pub pull: PullKey,
    pub kind: DeliveryKind,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub id: i64,
    pub pull: Option<PullKey>,
    pub question: Option<i64>,
    pub kind: DeliveryKind,
    pub detail: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: i64,
    pub work: i64,
    pub block: Option<String>,
    /// The Rex session in which the block was seen last.
    pub place: Option<String>,
    pub cwd: PathBuf,
    pub heartbeat_at: Option<i64>,
    pub started_at: i64,
    pub is_unresponsive: bool,
}

/// The agents that share a Rex session: the one of a project and the one of its build. Any other agent is alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The name of the project, or of the work that has none.
    pub name: String,
    /// The Rex session that they used last.
    pub place: Option<String>,
    /// The tabs that may be open.
    pub blocks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct WorkCard {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub name: String,
    pub about: About,
    pub session: Option<SessionCard>,
    pub pulls: Vec<PullCard>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct SessionCard {
    pub block: Option<String>,
    pub is_unresponsive: bool,
    /// None unless the usage limit of Claude stopped it.
    pub limit: Option<LimitWait>,
    /// The workspace that Orca made for the work, by the name that its list shows.
    pub workspace: Option<String>,
    /// Why it could not begin. None once it has a tab, or when nobody knows.
    pub start_trouble: Option<String>,
    /// The folder that the user has to trust before the agent begins. For a worktree, that is its main checkout. None when nobody asks.
    pub trust_folder: Option<String>,
    /// Its turn is over, or the user stopped it. Its subagents may still run.
    pub is_idle: bool,
    /// Those that run now. None while nobody knows, in a tab that opened before hanabotti could hear of them.
    pub subagents: Option<Vec<Subagent>>,
    /// Of the Claude Code that runs it. None until one of its hooks has told.
    pub version: Option<String>,
    /// None while none is due.
    pub restart: Option<resume::Restart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct PullCard {
    pub repo: String,
    pub number: u32,
    pub ticket: Option<String>,
    pub title: String,
    /// The commit at the last look at GitHub.
    pub head: Option<String>,
    pub state: PullState,
    pub checks: Vec<Check>,
    pub is_conflicting: bool,
    pub review: Option<String>,
    pub doing: String,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub doing_at: Option<i64>,
    pub needs_user: bool,
    /// How far it goes without the user.
    pub reach: Step,
    pub reach_by: ReachBy,
    /// The last step that exists for it.
    pub last: Step,
    /// Why there is no step after it. None when there is every step, or until the next look at GitHub.
    pub last_reason: Option<LastReason>,
    /// The files outside of `safe_paths` that the user allowed for this one.
    pub allowed_paths: Vec<String>,
    pub done: Step,
    pub results: Vec<StepResult>,
    /// Why it does not merge, as of the last look at GitHub.
    pub merge_block: Option<Block>,
    /// Its agent called this commit ready without checks, because the repository has no CI and allows it.
    pub is_without_ci: bool,
    /// The pull requests that still have to merge before it.
    pub after: Vec<String>,
    /// When its agent looks at the environment again.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub wake_at: Option<i64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub checked_at: Option<i64>,
    /// What nobody has done yet. None until it is at the end of its reach.
    pub left: Option<Vec<Left>>,
    /// When it was merged or closed. None if that was before the record began.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub ended_at: Option<i64>,
    /// When its agent last said what it changes.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub explained_at: Option<i64>,
    /// Grows with each one that is registered, whatever its work.
    #[cfg_attr(test, ts(type = "number"))]
    pub added: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    Continue,
    Wake(u32),
    Replaced,
}

/// Telling an agent more often does not help. The page then shows that it does not respond.
const WAKE_LIMIT: u32 = 2;
/// Every write makes the page load again, so the waiter reports less often than it checks.
const HEARTBEAT_INTERVAL_MS: i64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unread {
    pub oldest_at: i64,
    /// Something is broken, or the user said something. Without an agent it would be lost.
    pub needs_agent: bool,
}

/// The same event always has the same id, so that it is delivered once.
pub fn failure_id(pull: &PullKey, head: &str, check: &Check) -> String {
    let id = format!("ci:{pull}:{head}:{}", check.name);
    if check.run.is_empty() { id } else { format!("{id}:{}", check.run) }
}

pub fn conflict_id(pull: &PullKey, head: &str) -> String {
    format!("conflict:{pull}:{head}")
}

pub struct Ledger {
    pub(crate) connection: Connection,
}

/// A session row without `ended_at` is the one agent of its work.
const STAGE_1_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS works (id INTEGER PRIMARY KEY, name TEXT NOT NULL, created_at INTEGER NOT NULL, removed_at INTEGER);
CREATE TABLE IF NOT EXISTS pulls (
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    work INTEGER NOT NULL REFERENCES works (id),
    ticket TEXT,
    is_open INTEGER NOT NULL DEFAULT 1,
    status TEXT,
    checked_at INTEGER,
    doing TEXT NOT NULL DEFAULT '',
    doing_at INTEGER,
    needs_user INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (repo, number)
);
CREATE TABLE IF NOT EXISTS failures (
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    name TEXT NOT NULL,
    attempt TEXT NOT NULL,
    PRIMARY KEY (repo, number, name, attempt)
);
CREATE TABLE IF NOT EXISTS sessions (
    id INTEGER PRIMARY KEY,
    work INTEGER NOT NULL REFERENCES works (id),
    block TEXT,
    place TEXT,
    cwd TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    waiter INTEGER NOT NULL DEFAULT 0,
    is_waiting INTEGER NOT NULL DEFAULT 0,
    heartbeat_at INTEGER,
    is_unresponsive INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS sessions_live ON sessions (work) WHERE ended_at IS NULL;
CREATE TABLE IF NOT EXISTS deliveries (
    id INTEGER PRIMARY KEY,
    source_id TEXT NOT NULL UNIQUE,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    kind TEXT NOT NULL,
    detail TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    wake_count INTEGER NOT NULL DEFAULT 0,
    read_at INTEGER
);
";

/// Deliveries belong to a work, because answers may have no pull request.
const STAGE_2_CHANGES: &str = "
ALTER TABLE deliveries RENAME TO old_deliveries;
CREATE TABLE deliveries (
    id INTEGER PRIMARY KEY,
    source_id TEXT NOT NULL UNIQUE,
    work INTEGER NOT NULL REFERENCES works (id),
    repo TEXT,
    number INTEGER,
    question INTEGER REFERENCES questions (id),
    kind TEXT NOT NULL,
    detail TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    wake_count INTEGER NOT NULL DEFAULT 0,
    read_at INTEGER
);
INSERT INTO deliveries (id, source_id, work, repo, number, kind, detail, created_at, wake_count, read_at)
    SELECT id, source_id, work, repo, number, kind, detail, created_at, wake_count, read_at
    FROM old_deliveries JOIN pulls USING (repo, number);
DROP TABLE old_deliveries;
ALTER TABLE sessions ADD COLUMN is_unresponsive_notified INTEGER NOT NULL DEFAULT 0;
";
/// The Rex session belongs to a project and its build together, so the row of the project holds it.
const PLACE_CHANGES: &str = "
ALTER TABLE works ADD COLUMN place TEXT;
UPDATE works SET place = (
    SELECT sessions.place FROM sessions JOIN works AS member ON member.id = sessions.work
    WHERE coalesce(member.project, member.id) = works.id AND sessions.place IS NOT NULL
    ORDER BY sessions.id DESC LIMIT 1
);
";
const SCHEMA_VERSION: i64 = 64;

/// Databases of stage 1 have the version 0, like new ones.
fn migrate(connection: &mut Connection) -> Result<()> {
    let version = |connection: &Connection| connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0));
    if version(connection)? == SCHEMA_VERSION {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Another process may have been faster.
    let found = version(&transaction)?;
    if !matches!(found, 0 | 2..=SCHEMA_VERSION) {
        bail!("the database has the unknown version {found}");
    }
    if found < 2 {
        transaction.execute_batch(STAGE_1_SCHEMA)?;
        transaction.execute_batch(questions::SCHEMA)?;
        transaction.execute_batch(STAGE_2_CHANGES)?;
    }
    if found < 3 {
        transaction.execute_batch(delivery::CHANGES)?;
    }
    if found < 4 {
        transaction.execute_batch(outbox::SCHEMA)?;
    }
    if found < 5 {
        transaction.execute_batch(projects::SCHEMA)?;
        transaction.execute_batch(routing::SCHEMA)?;
    }
    if found < 6 {
        transaction.execute_batch(projects::STAGE_4C_CHANGES)?;
        transaction.execute_batch(routing::STAGE_4C_SCHEMA)?;
    }
    if found < 7 {
        transaction.execute_batch(linear::SCHEMA)?;
    }
    if found < 8 {
        transaction.execute_batch(projects::STAGE_5_CHANGES)?;
    }
    if found < 9 {
        transaction.execute_batch(documents::CHANGES)?;
    }
    if found < 10 {
        transaction.execute_batch(projects::FINISH_CHANGES)?;
    }
    if found < 11 {
        transaction.execute_batch(delivery::WITHOUT_CI_CHANGES)?;
    }
    if found < 12 {
        transaction.execute_batch(build::HANDLED_CHANGES)?;
    }
    if found < 13 {
        transaction.execute_batch(linear::ADDED_CHANGES)?;
    }
    if found < 14 {
        transaction.execute_batch(projects::WAITING_CHANGES)?;
    }
    if found < 15 {
        transaction.execute_batch(linear::LIST_CHANGES)?;
    }
    if found < 16 {
        transaction.execute_batch(PLACE_CHANGES)?;
    }
    if found < 17 {
        transaction.execute_batch(build::TOLD_CHANGES)?;
    }
    if found < 18 {
        transaction.execute_batch(build::REQUEST_CHANGES)?;
    }
    if found < 19 {
        transaction.execute_batch(linear::DOCUMENT_CHANGES)?;
    }
    if found < 20 {
        transaction.execute_batch(build::TOLD_STOPS_CHANGES)?;
    }
    if found < 21 {
        transaction.execute_batch(unapproved::CHANGES)?;
    }
    if found < 22 {
        transaction.execute_batch(delivery::FINISH_CHANGES)?;
        delivery::skip_finished(&transaction)?;
    }
    if found < 23 {
        transaction.execute_batch(build::START_CHANGES)?;
    }
    if found < 24 {
        transaction.execute_batch(build::INSTRUCTION_CHANGES)?;
    }
    if found < 25 {
        transaction.execute_batch(build::LINE_CHANGES)?;
    }
    if found < 26 {
        transaction.execute_batch(purge::CHANGES)?;
    }
    if found < 27 {
        transaction.execute_batch(closing::CHANGES)?;
    }
    if found < 28 {
        transaction.execute_batch(history::CHANGES)?;
    }
    if found < 29 {
        transaction.execute_batch(subagents::CHANGES)?;
    }
    if found < 30 {
        transaction.execute_batch(quotes::CHANGES)?;
    }
    if found < 31 {
        transaction.execute_batch(pictures::CHANGES)?;
    }
    if found < 32 {
        transaction.execute_batch(replies::CHANGES)?;
    }
    if found < 33 {
        transaction.execute_batch(replies::SEEN_CHANGES)?;
    }
    if found < 34 {
        transaction.execute_batch(replies::NOTICE_CHANGES)?;
    }
    if found < 35 {
        transaction.execute_batch(claude::CHANGES)?;
    }
    if found < 36 {
        transaction.execute_batch(resume::CHANGES)?;
    }
    if found < 37 {
        transaction.execute_batch(resume::AUTOMATIC_CHANGES)?;
    }
    if found < 38 {
        transaction.execute_batch(delivery::RESULT_CHANGES)?;
    }
    if found < 39 {
        transaction.execute_batch(quotes::INSTRUCTION_CHANGES)?;
    }
    if found < 40 {
        transaction.execute_batch(pause::CHANGES)?;
    }
    if found < 41 {
        transaction.execute_batch(changes::CHANGES)?;
    }
    if found < 42 {
        transaction.execute_batch(usage::CHANGES)?;
        transaction.execute_batch(limits::CHANGES)?;
    }
    if found < 43 {
        transaction.execute_batch(away::CHANGES)?;
    }
    if found < 44 {
        transaction.execute_batch(topics::CHANGES)?;
    }
    if found < 45 {
        transaction.execute_batch(topics::SHELF_CHANGES)?;
    }
    if found < 46 {
        transaction.execute_batch(failures::CHANGES)?;
    }
    if found < 47 {
        transaction.execute_batch(trust::CHANGES)?;
    }
    if found < 48 {
        transaction.execute_batch(workspace::CHANGES)?;
    }
    if found < 49 {
        transaction.execute_batch(resume::SETTINGS_CHANGES)?;
    }
    if found < 50 {
        transaction.execute_batch(workspace::FIRST_TAB_CHANGES)?;
    }
    if found < 51 {
        transaction.execute_batch(away::NEWS_CHANGES)?;
    }
    if found < 52 {
        reach::migrate(&transaction)?;
    }
    if found < 53 {
        waits::migrate(&transaction)?;
    }
    if found < 54 {
        transaction.execute_batch(last_step::CHANGES)?;
    }
    if found < 55 {
        transaction.execute_batch(last_step::ALLOWED_CHANGES)?;
    }
    if found < 56 {
        transaction.execute_batch(limit_waits::CHANGES)?;
    }
    if found < 57 {
        transaction.execute_batch(reach::FIRST_CHANGES)?;
    }
    if found < 58 {
        transaction.execute_batch(range::CHANGES)?;
    }
    if found < 59 {
        transaction.execute_batch(projects::ANSWER_CHANGES)?;
    }
    if found < 60 {
        transaction.execute_batch(production::CHANGES)?;
    }
    if found < 61 {
        production::migrate(&transaction)?;
    }
    if found < 62 {
        look_again::migrate(&transaction)?;
    }
    if found == 62 {
        look_again::ask_again(&transaction)?;
    }
    if found < 64 {
        transaction.execute_batch(look_again::OUTSIDE_CHANGES)?;
    }
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    transaction.commit()?;
    Ok(())
}

/// Does nothing when the agent has another tab by now.
fn set_place(connection: &Connection, session: i64, block: &str, place: &str) -> Result<()> {
    let sql = "UPDATE sessions SET place = ?3 WHERE id = ?1 AND block = ?2 RETURNING work";
    let work: Option<i64> = connection.query_row(sql, params![session, block, place], |row| row.get(0)).optional()?;
    connection.execute(
        "UPDATE works SET place = ?2 WHERE id = (SELECT coalesce(project, id) FROM works WHERE id = ?1)",
        params![work, place],
    )?;
    Ok(())
}

/// The unread deliveries for the work of session ?1.
pub(crate) const UNREAD: &str =
    "read_at IS NULL AND work = (SELECT work FROM sessions WHERE id = ?1 AND ended_at IS NULL)";

fn count_wake(connection: &Connection, session: i64) -> rusqlite::Result<bool> {
    let told = connection.execute(
        &format!("UPDATE deliveries SET wake_count = wake_count + 1 WHERE wake_count < ?2 AND {UNREAD}"),
        params![session, WAKE_LIMIT],
    )?;
    Ok(told > 0)
}

fn mark_unresponsive(connection: &Connection, session: i64) -> rusqlite::Result<()> {
    connection.execute("UPDATE sessions SET is_unresponsive = 1 WHERE id = ?1 AND NOT is_unresponsive", [session])?;
    Ok(())
}

/// The ids of what is broken now and has to be fixed by the agent of the work, not by the user.
fn open_failures(connection: &Connection, work: i64) -> Result<Vec<String>> {
    let mut statement = connection.prepare(
        "SELECT repo, number, status FROM pulls
         WHERE work = ?1 AND is_open AND NOT needs_user AND status IS NOT NULL",
    )?;
    let mut rows = statement.query([work])?;
    let mut ids = vec![];
    while let Some(row) = rows.next()? {
        let pull = PullKey { repo: row.get(0)?, number: row.get(1)? };
        let status: PullStatus = serde_json::from_str(&row.get::<_, String>(2)?)?;
        let failed = status.checks.iter().filter(|check| check.state == CheckState::Failed);
        ids.extend(failed.map(|check| failure_id(&pull, &status.head, check)));
        if status.is_conflicting == Some(true) {
            ids.push(conflict_id(&pull, &status.head));
        }
    }
    Ok(ids)
}

/// `started_at` is 0 for one that has no tab yet, so that the service opens it at once.
pub(crate) fn open_session(connection: &Connection, work: i64, cwd: &Path, started_at: i64, now: i64) -> Result<i64> {
    let cwd = cwd.to_str().context("the path is not UTF-8")?;
    connection
        .execute("INSERT INTO sessions (work, cwd, started_at) VALUES (?1, ?2, ?3)", params![work, cwd, started_at])
        .with_context(|| format!("work {work} already has an agent, or does not exist"))?;
    let session = connection.last_insert_rowid();
    prepare_next(connection, work, session, now)?;
    Ok(session)
}

/// What changes when a new tab opens for the work.
fn prepare_next(connection: &Connection, work: i64, session: i64, now: i64) -> Result<()> {
    if build::has_running_task(connection, work)? {
        build::stop_tasks(connection, work, now)?;
        build::make_room(connection)?;
    }
    // The new agent hears about its turn again.
    connection.execute("UPDATE tasks SET kept_by = NULL WHERE work = ?1 AND kept_by IS NOT NULL", [work])?;
    tell_again(connection, work, now)?;
    build::hand_over(connection, work, session, now)
}

/// A new agent knows nothing of what the last one read.
fn tell_again(connection: &Connection, work: i64, now: i64) -> Result<()> {
    for id in open_failures(connection, work)? {
        connection.execute("UPDATE deliveries SET read_at = NULL, wake_count = 0 WHERE source_id = ?1", [id])?;
    }
    for pull in delivery::open_steps(connection, work, false)? {
        delivery::resume(connection, &pull, now)?;
    }
    build::repeat_unfinished_words(connection, work)
}

pub(crate) fn save_status(
    connection: &Connection,
    pull: &PullKey,
    status: &PullStatus,
    deliveries: &[NewDelivery],
    now: i64,
) -> Result<()> {
    connection.execute(
        "UPDATE pulls SET status = ?3, is_open = ?4, checked_at = ?5,
                 wake_at = iif(?6 AND done = 'pull', NULL, wake_at), done = iif(?6 AND done = 'pull', 'merge', done)
             WHERE repo = ?1 AND number = ?2",
        params![
            pull.repo,
            pull.number,
            serde_json::to_string(status)?,
            status.state == PullState::Open,
            now,
            status.state == PullState::Merged
        ],
    )?;
    for delivery in deliveries {
        connection.execute(
            "INSERT INTO deliveries (source_id, work, repo, number, kind, detail, created_at)
                 SELECT ?1, work, repo, number, ?4, ?5, ?6 FROM pulls WHERE repo = ?2 AND number = ?3
                 ON CONFLICT (source_id) DO NOTHING",
            params![
                delivery.source_id,
                delivery.pull.repo,
                delivery.pull.number,
                serde_json::to_string(&delivery.kind)?,
                delivery.detail,
                now
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn insert_pull(connection: &Connection, work: i64, new: &NewPull) -> Result<()> {
    let NewPull { pull, ticket, reach, by, last } = new;
    if closing::is_closed(connection, work)? {
        bail!("the user has ended work {work}, so it gets no pull request");
    }
    connection
        .execute(
            "INSERT INTO pulls (repo, number, work, ticket, reach, last, reach_by, last_reason) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![pull.repo, pull.number, work, ticket, word(reach)?, word(&last.last)?, by, last.reason_text()?],
        )
        .with_context(|| {
            format!(
                "{pull} is already registered, or work {work} does not exist. If another work has it, an agent asks the user for it with \"hanabotti pr move {pull}\""
            )
        })?;
    build::go_on(connection, work)?;
    Ok(())
}

fn remove_work(transaction: &Connection, work: i64, now: i64) -> Result<()> {
    questions::close_all_of(transaction, work, now)?;
    if build::has_running_task(transaction, work)? {
        build::make_room(transaction)?;
    }
    projects::forget(transaction, work)?;
    transaction.execute("DELETE FROM replies WHERE work = ?1", [work])?;
    transaction.execute("DELETE FROM deliveries WHERE work = ?1", [work])?;
    topics::forget(transaction, work)?;
    transaction.execute(
        "DELETE FROM failures WHERE (repo, number) IN (SELECT repo, number FROM pulls WHERE work = ?1)",
        [work],
    )?;
    transaction.execute(
        "DELETE FROM step_results WHERE (repo, number) IN (SELECT repo, number FROM pulls WHERE work = ?1)",
        [work],
    )?;
    transaction.execute(
        "DELETE FROM explanations WHERE (repo, number) IN (SELECT repo, number FROM pulls WHERE work = ?1)",
        [work],
    )?;
    transaction.execute("DELETE FROM pulls WHERE work = ?1", [work])?;
    transaction.execute("UPDATE sessions SET ended_at = ?2 WHERE work = ?1 AND ended_at IS NULL", [work, now])?;
    // The row stays, because the sessions point at it and its number must not be used again.
    let removed =
        transaction.execute("UPDATE works SET removed_at = ?2 WHERE id = ?1 AND removed_at IS NULL", [work, now])?;
    if removed == 0 {
        bail!("no work {work}");
    }
    Ok(())
}

impl Ledger {
    pub fn open(path: &Path) -> Result<Ledger> {
        let mut connection = connect(path)?;
        migrate(&mut connection)?;
        Ok(Ledger { connection })
    }

    pub fn add_work(&mut self, name: &str, now: i64) -> Result<i64> {
        self.register(name, &[], now)
    }

    /// Adds the work with all of its pull requests, or nothing.
    pub fn register(&mut self, name: &str, pulls: &[NewPull], now: i64) -> Result<i64> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("INSERT INTO works (name, created_at) VALUES (?1, ?2)", params![name, now])?;
        let work = transaction.last_insert_rowid();
        for pull in pulls {
            insert_pull(&transaction, work, pull)?;
        }
        transaction.commit()?;
        Ok(work)
    }

    pub fn add_pull(&mut self, work: i64, pull: &PullKey, ticket: Option<&str>) -> Result<()> {
        insert_pull(&self.connection, work, &NewPull::new(pull.clone(), ticket.map(str::to_string)))
    }

    pub fn open_pulls(&self) -> Result<Vec<(PullKey, Option<PullStatus>)>> {
        let mut statement = self.connection.prepare(
            "SELECT repo, number, status FROM pulls JOIN works ON works.id = work
                 WHERE is_open AND closed_at IS NULL ORDER BY pulls.rowid",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((PullKey { repo: row.get(0)?, number: row.get(1)? }, row.get::<_, Option<String>>(2)?))
        })?;
        rows.map(|row| {
            let (pull, status) = row?;
            Ok((pull, status.map(|status| serde_json::from_str(&status)).transpose()?))
        })
        .collect()
    }

    pub fn save_status(
        &mut self,
        pull: &PullKey,
        status: &PullStatus,
        deliveries: &[NewDelivery],
        now: i64,
    ) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        save_status(&transaction, pull, status, deliveries, now)?;
        transaction.commit()?;
        Ok(())
    }

    /// Counts how often each check failed since it last passed, on any commit.
    /// Returns the checks that fail now and have failed `limit` times. The pull request needs the user for these.
    pub fn record_checks(&mut self, pull: &PullKey, status: &PullStatus, limit: u32) -> Result<Vec<Check>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut exhausted = vec![];
        for check in &status.checks {
            let key = params![pull.repo, pull.number, check.name];
            match check.state {
                CheckState::Running => {}
                CheckState::Passed => {
                    transaction.execute("DELETE FROM failures WHERE repo = ?1 AND number = ?2 AND name = ?3", key)?;
                }
                CheckState::Failed => {
                    transaction.execute(
                        "INSERT OR IGNORE INTO failures (repo, number, name, attempt) VALUES (?1, ?2, ?3, ?4)",
                        params![pull.repo, pull.number, check.name, format!("{}:{}", status.head, check.run)],
                    )?;
                    let attempts: u32 = transaction.query_row(
                        "SELECT count(*) FROM failures WHERE repo = ?1 AND number = ?2 AND name = ?3",
                        key,
                        |row| row.get(0),
                    )?;
                    if attempts >= limit {
                        exhausted.push(check.clone());
                    }
                }
            }
        }
        transaction.execute(
            "UPDATE pulls SET needs_user = ?3 WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number, !exhausted.is_empty()],
        )?;
        transaction.commit()?;
        Ok(exhausted)
    }

    pub fn set_doing(&mut self, pull: &PullKey, doing: &str, now: i64) -> Result<()> {
        let changed = self.connection.execute(
            "UPDATE pulls SET doing = ?3, doing_at = ?4 WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number, doing, now],
        )?;
        if changed == 0 {
            bail!("{pull} is not registered");
        }
        Ok(())
    }

    /// Fails while the work still has an agent.
    pub fn add_session(&mut self, work: i64, cwd: &Path, now: i64) -> Result<i64> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if closing::is_closed(&transaction, work)? {
            bail!("the user has ended work {work}. Only they can let it go on, in the app");
        }
        let session = open_session(&transaction, work, cwd, now, now)?;
        transaction.commit()?;
        Ok(session)
    }

    /// The work of an agent that has not ended.
    pub fn work_of(&self, session: i64) -> Result<i64> {
        self.connection
            .query_row("SELECT work FROM sessions WHERE id = ?1 AND ended_at IS NULL", [session], |row| row.get(0))
            .optional()?
            .with_context(|| format!("the agent {session} has ended"))
    }

    pub fn end_session(&mut self, session: i64, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "UPDATE sessions SET ended_at = ?2 WHERE id = ?1 RETURNING work";
        let work: Option<i64> = transaction.query_row(sql, [session, now], |row| row.get(0)).optional()?;
        if work.is_some_and(|work| build::has_running_task(&transaction, work).unwrap_or(false)) {
            build::make_room(&transaction)?;
        }
        transaction.commit()?;
        self.close_held(session, questions::Settled::All, now)
    }

    /// The user may have ended the work while its tab opened. Then the tab has to close.
    pub fn set_block(&mut self, session: i64, block: &str, place: &str) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE sessions SET block = ?2, hears_subagents = 1, closing = iif(ended_at IS NULL, closing, 'due') WHERE id = ?1",
            params![session, block],
        )?;
        set_place(&transaction, session, block, place)?;
        transaction.commit()?;
        Ok(())
    }

    /// The agent runs in this tab, although whoever opened it did not hear so. A session that was given up has to close.
    pub fn note_own_block(&mut self, session: i64, block: &str) -> Result<()> {
        self.connection.execute(
            "UPDATE sessions SET block = ?2, hears_subagents = 1, closing = iif(ended_at IS NULL, closing, 'due')
             WHERE id = ?1 AND block IS NULL",
            params![session, block],
        )?;
        Ok(())
    }

    /// The user moved the tab to another Rex session. Its group follows.
    pub fn follow_block(&mut self, session: i64, block: &str, place: &str) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_place(&transaction, session, block, place)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn group_of(&self, work: i64) -> Result<Group> {
        let sql =
            "SELECT id, name, place FROM works WHERE id = (SELECT coalesce(project, id) FROM works WHERE id = ?1)";
        let (id, name, place): (i64, _, _) = self
            .connection
            .query_row(sql, [work], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .with_context(|| format!("no work {work}"))?;
        let mut statement = self.connection.prepare(
            "SELECT block FROM sessions JOIN works ON works.id = sessions.work
             WHERE coalesce(project, works.id) = ?1 AND ended_at IS NULL AND block IS NOT NULL ORDER BY sessions.id",
        )?;
        let blocks = statement.query_map([id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(Group { name, place, blocks })
    }

    /// Agents that have not ended.
    pub fn sessions(&self) -> Result<Vec<Session>> {
        let mut statement = self.connection.prepare(
            "SELECT id, work, block, place, cwd, heartbeat_at, started_at, is_unresponsive
             FROM sessions WHERE ended_at IS NULL ORDER BY id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(Session {
                id: row.get(0)?,
                work: row.get(1)?,
                block: row.get(2)?,
                place: row.get(3)?,
                cwd: PathBuf::from(row.get::<_, String>(4)?),
                heartbeat_at: row.get(5)?,
                started_at: row.get(6)?,
                is_unresponsive: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Returns the unread deliveries and marks them as read.
    pub fn read_inbox(&mut self, session: i64, now: i64) -> Result<Vec<Delivery>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows: Vec<(Delivery, String)> = transaction
            .prepare(&format!(
                "SELECT id, repo, number, question, kind, detail, created_at FROM deliveries
                 WHERE {UNREAD} ORDER BY id"
            ))?
            .query_map([session], |row| {
                let repo: Option<String> = row.get(1)?;
                let delivery = Delivery {
                    id: row.get(0)?,
                    pull: repo
                        .map(|repo| Ok::<_, rusqlite::Error>(PullKey { repo, number: row.get(2)? }))
                        .transpose()?,
                    question: row.get(3)?,
                    // Replaced below, where the text can be read.
                    kind: DeliveryKind::Closed,
                    detail: row.get(5)?,
                    created_at: row.get(6)?,
                };
                Ok((delivery, row.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        routing::mark_read(&transaction, session, now)?;
        transaction.execute(&format!("UPDATE deliveries SET read_at = ?2 WHERE {UNREAD}"), [session, now])?;
        transaction.execute(
            "UPDATE sessions SET is_unresponsive = 0, is_unresponsive_notified = 0 WHERE id = ?1",
            [session],
        )?;
        transaction.commit()?;
        rows.into_iter()
            .map(|(delivery, kind)| Ok(Delivery { kind: serde_json::from_str(&kind)?, ..delivery }))
            .collect()
    }

    /// The agent is done with what it read.
    pub fn finish_news(&mut self, session: i64, now: i64) -> Result<()> {
        self.connection.execute(
            "UPDATE deliveries SET handled_at = ?2 WHERE read_at IS NOT NULL AND handled_at IS NULL
             AND work = (SELECT work FROM sessions WHERE id = ?1 AND ended_at IS NULL)",
            [session, now],
        )?;
        Ok(())
    }

    /// Returns the number of this waiter. Older waiters of the session stop.
    pub fn start_waiting(&mut self, session: i64, now: i64) -> Result<i64> {
        self.connection
            .query_row(
                "UPDATE sessions SET waiter = waiter + 1, is_waiting = 1, heartbeat_at = ?2,
                 is_unresponsive = 0, is_unresponsive_notified = 0 WHERE id = ?1
                 RETURNING waiter",
                [session, now],
                |row| row.get(0),
            )
            .with_context(|| format!("no session {session}"))
    }

    pub fn check_waiting(&mut self, session: i64, waiter: i64, now: i64) -> Result<Waiting> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let is_current: bool = transaction.query_row(
            "SELECT waiter = ?2 AND is_waiting AND ended_at IS NULL FROM sessions WHERE id = ?1",
            [session, waiter],
            |row| row.get(0),
        )?;
        if !is_current {
            return Ok(Waiting::Replaced);
        }
        let unread: u32 =
            transaction
                .query_row(&format!("SELECT count(*) FROM deliveries WHERE {UNREAD}"), [session], |row| row.get(0))?;
        let waiting = if unread == 0 || pause::is_stopped(&transaction) {
            Waiting::Continue
        } else if count_wake(&transaction, session)? {
            transaction.execute("UPDATE sessions SET is_waiting = 0 WHERE id = ?1", [session])?;
            Waiting::Wake(unread)
        } else {
            mark_unresponsive(&transaction, session)?;
            Waiting::Continue
        };
        transaction.execute(
            "UPDATE sessions SET heartbeat_at = ?2 WHERE id = ?1 AND heartbeat_at <= ?2 - ?3",
            [session, now, HEARTBEAT_INTERVAL_MS],
        )?;
        transaction.commit()?;
        Ok(waiting)
    }

    pub fn unread(&self, session: i64) -> Result<Option<Unread>> {
        let (oldest_at, needs_agent): (Option<i64>, Option<bool>) = self.connection.query_row(
            &format!(
                "SELECT min(created_at), max(kind IN (?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)) FROM deliveries WHERE {UNREAD}"
            ),
            params![
                session,
                serde_json::to_string(&DeliveryKind::CiFailed)?,
                serde_json::to_string(&DeliveryKind::Conflict)?,
                serde_json::to_string(&DeliveryKind::Answered)?,
                serde_json::to_string(&DeliveryKind::Asked)?,
                serde_json::to_string(&DeliveryKind::Resume)?,
                serde_json::to_string(&DeliveryKind::Sent)?,
                serde_json::to_string(&DeliveryKind::Reply)?,
                serde_json::to_string(&DeliveryKind::Event)?,
                serde_json::to_string(&DeliveryKind::Told)?
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(oldest_at.map(|oldest_at| Unread { oldest_at, needs_agent: needs_agent.unwrap_or(false) }))
    }

    /// True while a task runs, a check fails, a conflict is open, or a step waits for the agent, whether it has read so
    /// or not. Also while a build waits for what the agent read and did not finish.
    pub fn has_task(&self, work: i64) -> Result<bool> {
        Ok(build::has_running_task(&self.connection, work)?
            || build::has_unfinished_words(&self.connection, work)?
            || !open_failures(&self.connection, work)?.is_empty()
            || !delivery::open_steps(&self.connection, work, false)?.is_empty())
    }

    /// True while a build has tasks to do or a pull request to make, whether they run or not.
    pub fn is_unfinished(&self, work: i64) -> Result<bool> {
        build::is_unfinished(&self.connection, work)
    }

    /// Whether some news of the agent has not been told often enough.
    pub fn may_wake(&self, session: i64) -> Result<bool> {
        let sql = format!("SELECT count(*) > 0 FROM deliveries WHERE wake_count < ?2 AND {UNREAD}");
        Ok(self.connection.query_row(&sql, params![session, WAKE_LIMIT], |row| row.get(0))?)
    }

    /// False when the agent was told often enough.
    pub fn count_wake(&mut self, session: i64) -> Result<bool> {
        Ok(count_wake(&self.connection, session)?)
    }

    pub fn mark_unresponsive(&mut self, session: i64) -> Result<()> {
        Ok(mark_unresponsive(&self.connection, session)?)
    }

    /// The works whose agent does not respond, with their names and the error that stopped it. Each one is listed until it is marked.
    pub fn silent_works(&self) -> Result<Vec<(i64, String, Option<String>)>> {
        let mut statement = self.connection.prepare(
            "SELECT works.id, works.name, error FROM sessions JOIN works ON works.id = sessions.work
             WHERE sessions.ended_at IS NULL AND is_unresponsive AND NOT is_unresponsive_notified",
        )?;
        let works = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(works.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_silence_notified(&mut self, work: i64) -> Result<()> {
        self.connection
            .execute("UPDATE sessions SET is_unresponsive_notified = 1 WHERE work = ?1 AND ended_at IS NULL", [work])?;
        Ok(())
    }

    /// Prepares the session for a new tab.
    pub fn restart_session(&mut self, session: i64, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let work: Option<i64> = transaction
            .query_row(
                "UPDATE sessions SET block = NULL, trust = NULL, error = NULL, go_ons = 0, started_at = ?2, waiter = waiter + 1, is_waiting = 0, is_interrupted = 0,
                 heartbeat_at = NULL WHERE id = ?1 AND ended_at IS NULL RETURNING work",
                [session, now],
                |row| row.get(0),
            )
            .optional()?;
        let work = work.context("the agent has ended")?;
        limit_waits::start_anew(&transaction, session)?;
        prepare_next(&transaction, work, session, now)?;
        // The next Claude Code reads everything anew, so what the last one was restarted for says nothing about it.
        transaction.execute("UPDATE resumptions SET tried = NULL WHERE session = ?1", [session])?;
        transaction.commit()?;
        Ok(())
    }

    /// Forgets the work, its pull requests, and what they had to say. The tab of its agent stays open.
    pub fn remove_work(&mut self, work: i64, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(build) = build::build_of(&transaction, work)? {
            remove_work(&transaction, build, now)?;
        }
        remove_work(&transaction, work, now)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn stop_waiting(&mut self, session: i64) -> Result<()> {
        self.connection.execute(
            "UPDATE sessions SET is_waiting = 0, is_interrupted = 0, heartbeat_at = NULL WHERE id = ?1",
            [session],
        )?;
        Ok(())
    }

    /// Works in the order in which they were added.
    pub fn board(&self) -> Result<Vec<WorkCard>> {
        let works: Vec<i64> = self
            .connection
            .prepare("SELECT id FROM works WHERE removed_at IS NULL AND closed_at IS NULL ORDER BY id")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        self.cards(&works)
    }

    pub(crate) fn cards(&self, works: &[i64]) -> Result<Vec<WorkCard>> {
        works
            .iter()
            .map(|&id| {
                let sql = "SELECT name FROM works WHERE id = ?1";
                let name = self.connection.query_row(sql, [id], |row| row.get(0))?;
                Ok(WorkCard {
                    id,
                    name,
                    about: projects::about(&self.connection, id)?,
                    session: self.session_card(id)?,
                    pulls: self.pull_cards(id)?,
                })
            })
            .collect()
    }

    fn session_card(&self, work: i64) -> Result<Option<SessionCard>> {
        let subagents = subagents::running(&self.connection, work)?;
        let restart = resume::restart_of(&self.connection, work)?;
        let card = self
            .connection
            .query_row(
                "SELECT block, is_unresponsive, is_waiting OR is_interrupted, version,
                     iif(trust IS NOT NULL, ifnull(workspaces.main, cwd), NULL), workspaces.title, workspaces.trouble,
                     sessions.id
                 FROM sessions LEFT JOIN claudes ON session = sessions.id
                     LEFT JOIN workspaces ON workspaces.work = sessions.work
                 WHERE sessions.work = ?1 AND ended_at IS NULL",
                [work],
                |row| {
                    let card = SessionCard {
                        block: row.get(0)?,
                        is_unresponsive: row.get(1)?,
                        limit: None,
                        is_idle: row.get(2)?,
                        subagents: subagents.clone(),
                        version: row.get(3)?,
                        trust_folder: row.get(4)?,
                        workspace: row.get(5)?,
                        start_trouble: row.get(6)?,
                        restart,
                    };
                    Ok((row.get(7)?, card))
                },
            )
            .optional()?;
        card.map(|(session, card)| {
            Ok(SessionCard { limit: self.limit_wait_of(session, card.is_unresponsive)?, ..card })
        })
        .transpose()
    }

    fn pull_cards(&self, work: i64) -> Result<Vec<PullCard>> {
        let mut statement = self.connection.prepare(
            "SELECT repo, number, ticket, status, doing, doing_at, needs_user, checked_at,
                    reach, last, done, merge_block, wake_at,
                    without_ci IS NOT NULL AND ready_head IS status ->> '$.head',
                    (SELECT max(at) FROM pull_changes AS change WHERE change.repo = pulls.repo
                         AND change.number = pulls.number AND change.state IN ('merged', 'closed')),
                    rowid,
                    (SELECT at FROM explanations AS told WHERE told.repo = pulls.repo AND told.number = pulls.number),
                    reach_by, last_reason
             FROM pulls WHERE work = ?1 ORDER BY rowid",
        )?;
        let mut rows = statement.query([work])?;
        let mut cards = vec![];
        while let Some(row) = rows.next()? {
            let status: Option<PullStatus> =
                row.get::<_, Option<String>>(3)?.map(|status| serde_json::from_str(&status)).transpose()?;
            let status = status.unwrap_or_default();
            let pull = PullKey { repo: row.get(0)?, number: row.get(1)? };
            let (reach, last): (Step, Step) = (from_word(row.get(8)?)?, from_word(row.get(9)?)?);
            cards.push(PullCard {
                allowed_paths: last_step::allowed_paths(&self.connection, &pull)?,
                after: build::waits_for(&self.connection, &pull)?.iter().map(PullKey::to_string).collect(),
                results: delivery::results(&self.connection, &pull)?,
                left: delivery::left(&self.connection, &pull)?,
                repo: pull.repo,
                number: pull.number,
                ticket: row.get(2)?,
                title: status.title,
                head: Some(status.head).filter(|head| !head.is_empty()),
                state: status.state,
                checks: status.checks,
                is_conflicting: status.is_conflicting == Some(true),
                review: status.review,
                doing: row.get(4)?,
                doing_at: row.get(5)?,
                needs_user: row.get(6)?,
                reach: reach.min(last),
                last,
                last_reason: row.get::<_, Option<String>>(18)?.map(|text| serde_json::from_str(&text)).transpose()?,
                done: from_word(row.get(10)?)?,
                merge_block: row.get::<_, Option<String>>(11)?.map(from_word).transpose()?,
                wake_at: row.get(12)?,
                is_without_ci: row.get(13)?,
                checked_at: row.get(7)?,
                ended_at: row.get(14)?,
                added: row.get(15)?,
                explained_at: row.get(16)?,
                reach_by: row.get(17)?,
            });
        }
        Ok(cards)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::projects::TaskState;

    pub(crate) fn ledger() -> (tempfile::TempDir, Ledger) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("data/test.db");
        // As the service does, because the events are in the same database.
        crate::store::Store::open(&path).unwrap();
        let ledger = Ledger::open(&path).unwrap();
        (directory, ledger)
    }

    pub(crate) fn pull(number: u32) -> PullKey {
        PullKey { repo: "acme/app".into(), number }
    }

    pub(crate) fn status(head: &str, checks: &[(&str, CheckState)]) -> PullStatus {
        PullStatus {
            title: "Fix the label".into(),
            state: PullState::Open,
            head: head.into(),
            is_conflicting: Some(false),
            review: None,
            checks: checks
                .iter()
                .map(|(name, state)| Check {
                    name: (*name).into(),
                    state: *state,
                    url: String::new(),
                    run: String::new(),
                })
                .collect(),
            is_draft: false,
            merge_state: "CLEAN".into(),
            is_default_base: true,
            is_stacked: false,
            is_own: true,
            repo: "acme/app".into(),
            created_at: String::new(),
            merge_method: Some("squash".into()),
            merge_commit: None,
            paths: Some(vec!["src/label.ts".into()]),
            unlisted: None,
            updated_at: String::new(),
        }
    }

    pub(crate) fn failure(number: u32) -> NewDelivery {
        NewDelivery {
            source_id: format!("ci:{number}"),
            pull: pull(number),
            kind: DeliveryKind::CiFailed,
            detail: "unit".into(),
        }
    }

    fn work_with_pull(ledger: &mut Ledger, number: u32) -> i64 {
        let work = ledger.add_work("Label", 1).unwrap();
        ledger.add_pull(work, &pull(number), Some("DEMO-1")).unwrap();
        work
    }

    #[test]
    fn pull_key_parses_owner_name_and_number() {
        assert_eq!("acme/app#12".parse::<PullKey>().unwrap(), pull(12));
        assert_eq!(pull(12).to_string(), "acme/app#12");
        for bad in ["app#12", "acme/app", "acme/app#x", "acme/app/x#1", "/app#1", "acme/#1", "acme/a b#1", "acme/app#0"]
        {
            assert!(bad.parse::<PullKey>().is_err(), "{bad}");
        }
    }

    #[test]
    fn same_delivery_is_stored_once() {
        let (_directory, mut ledger) = ledger();
        let work = work_with_pull(&mut ledger, 1);
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        for now in [2, 3] {
            ledger.save_status(&pull(1), &status("a", &[]), &[failure(1)], now).unwrap();
        }
        let inbox = ledger.read_inbox(session, 4).unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!((inbox[0].kind, inbox[0].detail.as_str(), inbox[0].created_at), (DeliveryKind::CiFailed, "unit", 2));
    }

    #[test]
    fn inbox_returns_each_delivery_once() {
        let (_directory, mut ledger) = ledger();
        let work = work_with_pull(&mut ledger, 1);
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        ledger.save_status(&pull(1), &status("a", &[]), &[failure(1)], 2).unwrap();
        assert_eq!(ledger.read_inbox(session, 3).unwrap().len(), 1);
        assert_eq!(ledger.read_inbox(session, 4).unwrap(), []);
    }

    #[test]
    fn ended_session_has_no_inbox() {
        let (_directory, mut ledger) = ledger();
        let work = work_with_pull(&mut ledger, 1);
        let old = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        ledger.end_session(old, 2).unwrap();
        let new = ledger.add_session(work, Path::new("/tmp"), 3).unwrap();
        ledger.save_status(&pull(1), &status("a", &[]), &[failure(1)], 4).unwrap();
        assert_eq!(ledger.read_inbox(old, 5).unwrap(), []);
        assert_eq!(ledger.read_inbox(new, 5).unwrap().len(), 1);
    }

    #[test]
    fn delivery_goes_only_to_the_session_of_its_work() {
        let (_directory, mut ledger) = ledger();
        work_with_pull(&mut ledger, 1);
        let other = work_with_pull(&mut ledger, 2);
        let session = ledger.add_session(other, Path::new("/tmp"), 1).unwrap();
        ledger.save_status(&pull(1), &status("a", &[]), &[failure(1)], 2).unwrap();
        assert_eq!(ledger.read_inbox(session, 3).unwrap(), []);
    }

    #[test]
    fn delivery_waits_for_a_session() {
        let (_directory, mut ledger) = ledger();
        let work = work_with_pull(&mut ledger, 1);
        ledger.save_status(&pull(1), &status("a", &[]), &[failure(1)], 2).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 3).unwrap();
        assert_eq!(ledger.read_inbox(session, 4).unwrap().len(), 1);
    }

    #[test]
    fn merged_pulls_are_not_polled() {
        let (_directory, mut ledger) = ledger();
        work_with_pull(&mut ledger, 1);
        assert_eq!(ledger.open_pulls().unwrap(), [(pull(1), None)]);
        let open = status("a", &[("unit", CheckState::Running)]);
        ledger.save_status(&pull(1), &open, &[], 2).unwrap();
        assert_eq!(ledger.open_pulls().unwrap(), [(pull(1), Some(open.clone()))]);
        ledger.save_status(&pull(1), &PullStatus { state: PullState::Merged, ..open }, &[], 3).unwrap();
        assert_eq!(ledger.open_pulls().unwrap(), []);
    }

    #[test]
    fn pull_belongs_to_one_work() {
        let (_directory, mut ledger) = ledger();
        work_with_pull(&mut ledger, 1);
        let other = ledger.add_work("Other", 1).unwrap();
        assert!(ledger.add_pull(other, &pull(1), None).is_err());
    }

    #[test]
    fn board_lists_works_with_their_pulls() {
        let (_directory, mut ledger) = ledger();
        let work = work_with_pull(&mut ledger, 1);
        ledger.add_pull(work, &pull(2), None).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        ledger.set_block(session, "block:1", "session:1").unwrap();
        ledger.save_status(&pull(1), &status("a", &[("unit", CheckState::Failed)]), &[], 5).unwrap();
        ledger.set_doing(&pull(1), "直しています", 6).unwrap();

        let board = ledger.board().unwrap();
        assert_eq!(board.len(), 1);
        assert_eq!(board[0].name, "Label");
        assert_eq!(board[0].session.as_ref().unwrap().block.as_deref(), Some("block:1"));
        let [first, second] = &board[0].pulls[..] else { panic!("{board:?}") };
        assert_eq!((first.number, first.ticket.as_deref(), first.doing.as_str()), (1, Some("DEMO-1"), "直しています"));
        assert_eq!((first.checks[0].state, first.checked_at, first.doing_at), (CheckState::Failed, Some(5), Some(6)));
        assert_eq!((second.number, second.state, second.checked_at), (2, PullState::Open, None));
    }

    #[test]
    fn doing_needs_a_registered_pull() {
        let (_directory, mut ledger) = ledger();
        assert!(ledger.set_doing(&pull(9), "x", 1).is_err());
    }

    #[test]
    fn removed_work_leaves_nothing_and_can_be_added_again() {
        let (_directory, mut ledger) = ledger();
        let work = work_with_pull(&mut ledger, 1);
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        let waiter = ledger.start_waiting(session, 1).unwrap();
        ledger.save_status(&pull(1), &status("a", &[]), &[failure(1)], 2).unwrap();
        ledger.remove_work(work, 3).unwrap();
        assert_eq!((ledger.board().unwrap(), ledger.sessions().unwrap()), (vec![], vec![]));
        assert_eq!(ledger.check_waiting(session, waiter, 4).unwrap(), Waiting::Replaced);
        let again = work_with_pull(&mut ledger, 1);
        let session = ledger.add_session(again, Path::new("/tmp"), 5).unwrap();
        assert_eq!(ledger.read_inbox(session, 6).unwrap(), []);
        assert!(ledger.remove_work(99, 7).is_err());
    }

    #[test]
    fn stage_1_database_is_migrated_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let old = connect(&path).unwrap();
        old.execute_batch(STAGE_1_SCHEMA).unwrap();
        old.execute_batch(
            "INSERT INTO works (id, name, created_at) VALUES (1, 'Label', 1);
             INSERT INTO pulls (repo, number, work) VALUES ('acme/app', 1, 1);
             INSERT INTO sessions (id, work, cwd, started_at) VALUES (1, 1, '/tmp', 1);
             INSERT INTO deliveries (source_id, repo, number, kind, detail, created_at, read_at) VALUES
                ('read', 'acme/app', 1, '\"ci_failed\"', 'old', 2, 3),
                ('unread', 'acme/app', 1, '\"ci_failed\"', 'new', 4, NULL),
                ('orphan', 'acme/app', 9, '\"ci_failed\"', 'gone', 4, NULL);",
        )
        .unwrap();
        drop(old);
        Ledger::open(&path).unwrap();
        let mut ledger = Ledger::open(&path).unwrap();
        let mut inbox = ledger.read_inbox(1, 5).unwrap();
        inbox.retain(|one| one.pull.is_some());
        assert_eq!(inbox.iter().map(|one| one.detail.as_str()).collect::<Vec<_>>(), ["new"]);
        assert_eq!(inbox[0].pull, Some(pull(1)));
    }

    #[test]
    fn version_12_keeps_its_tickets_and_stops_tasks_without_a_question() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let old = connect(&path).unwrap();
        for changes in [
            STAGE_1_SCHEMA,
            questions::SCHEMA,
            STAGE_2_CHANGES,
            delivery::CHANGES,
            outbox::SCHEMA,
            projects::SCHEMA,
            routing::SCHEMA,
            projects::STAGE_4C_CHANGES,
            routing::STAGE_4C_SCHEMA,
            linear::SCHEMA,
            projects::STAGE_5_CHANGES,
            documents::CHANGES,
            projects::FINISH_CHANGES,
            delivery::WITHOUT_CI_CHANGES,
            build::HANDLED_CHANGES,
        ] {
            old.execute_batch(changes).unwrap();
        }
        old.execute_batch(
            "INSERT INTO works (id, name, created_at, kind, goal) VALUES (1, 'Exports', 1, 'project', 'All');
             INSERT INTO work_tickets (work, key, is_agents) VALUES (1, 'DEMO-1', 0), (1, 'DEMO-2', 1);
             INSERT INTO tasks (work, title, note, state, paths, updated_at) VALUES
                 (1, 'Compare', '', 'waiting', '[]', 1), (1, 'Build', '', 'running', '[]', 1);
             PRAGMA user_version = 12;",
        )
        .unwrap();
        drop(old);
        let ledger = Ledger::open(&path).unwrap();
        for ticket in ["DEMO-1", "DEMO-2"] {
            ledger.require_ticket(1, ticket).unwrap();
            assert!(ledger.require_added_ticket(1, ticket).is_err(), "nobody knows who wrote {ticket}");
        }
        let states: Vec<TaskState> = ledger.board().unwrap()[0].about.tasks.iter().map(|task| task.state).collect();
        assert_eq!(states, [TaskState::Stopped, TaskState::Running]);
    }

    #[test]
    fn version_16_reads_what_was_told_without_a_sender() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        drop(Ledger::open(&path).unwrap());
        let old = connect(&path).unwrap();
        old.execute_batch(
            &[
                last_step::UNDO,
                waits::UNDO,
                failures::UNDO,
                topics::UNDO,
                away::UNDO,
                limits::UNDO,
                usage::UNDO,
                changes::UNDO,
                pause::UNDO,
                delivery::UNDO,
                resume::UNDO,
                claude::UNDO,
                replies::UNDO,
                pictures::UNDO,
                quotes::UNDO,
                subagents::UNDO,
                history::UNDO,
            ]
            .concat(),
        )
        .unwrap();
        old.execute_batch(
            "ALTER TABLE deliveries DROP COLUMN sender;
             ALTER TABLE deliveries DROP COLUMN is_spec_change;
             ALTER TABLE deliveries DROP COLUMN user_request;
             ALTER TABLE deliveries DROP COLUMN stops;
             INSERT INTO works (id, name, created_at, kind, project) VALUES
                 (1, 'Exports', 1, 'project', NULL), (2, 'Build', 1, 'build', 1);
             INSERT INTO sessions (id, work, cwd, started_at) VALUES (1, 1, '/tmp', 1), (2, 2, '/tmp', 1);
             INSERT INTO deliveries (source_id, work, kind, detail, created_at, read_at) VALUES
                 ('told:1', 2, '\"told\"', 'read', 1, 2), ('told:2', 2, '\"told\"', 'unread', 1, NULL);
             DROP TABLE added_linear_documents;
             ALTER TABLE outbox DROP COLUMN is_unapproved;
             ALTER TABLE pulls DROP COLUMN notified_reach;
             ALTER TABLE works DROP COLUMN is_start_notified;
             ALTER TABLE deliveries DROP COLUMN is_from_user;
             ALTER TABLE deliveries DROP COLUMN is_purged;
             ALTER TABLE documents DROP COLUMN is_purged;
             ALTER TABLE works DROP COLUMN closed_at;
             ALTER TABLE sessions DROP COLUMN closing;
             ALTER TABLE tasks ADD COLUMN is_refused INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE tasks DROP COLUMN place;
             ALTER TABLE tasks DROP COLUMN kept_by;
             ALTER TABLE tasks DROP COLUMN has_passed;
             PRAGMA user_version = 16;",
        )
        .unwrap();
        drop(old);
        let mut ledger = Ledger::open(&path).unwrap();
        let has_unfinished_words = build::has_unfinished_words(&ledger.connection, 2).unwrap();
        assert!(!has_unfinished_words, "what was read long ago comes back to nobody");
        let news = ledger.read_inbox(2, 5).unwrap();
        assert_eq!(news.iter().map(|one| one.detail.as_str()).collect::<Vec<_>>(), ["unread"]);
        let told = ledger.told().unwrap();
        assert_eq!(told.iter().map(|one| one.text.as_str()).collect::<Vec<_>>(), ["unread", "read"]);
        assert!(told.iter().all(|one| one.sender.is_none() && !one.is_from_user && one.is_spec_change.is_none()));
        assert!(told.iter().all(|one| one.stopped_pulls == Some("all".into())), "they stop everything");
    }

    #[test]
    fn version_15_keeps_the_last_place_of_a_project_and_its_build() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        drop(Ledger::open(&path).unwrap());
        let old = connect(&path).unwrap();
        old.execute_batch(
            &[
                last_step::UNDO,
                waits::UNDO,
                failures::UNDO,
                topics::UNDO,
                away::UNDO,
                limits::UNDO,
                usage::UNDO,
                changes::UNDO,
                pause::UNDO,
                delivery::UNDO,
                resume::UNDO,
                claude::UNDO,
                replies::UNDO,
                pictures::UNDO,
                quotes::UNDO,
                subagents::UNDO,
                history::UNDO,
            ]
            .concat(),
        )
        .unwrap();
        old.execute_batch(
            "ALTER TABLE works DROP COLUMN place;
             ALTER TABLE deliveries DROP COLUMN sender;
             ALTER TABLE deliveries DROP COLUMN is_spec_change;
             ALTER TABLE deliveries DROP COLUMN user_request;
             ALTER TABLE deliveries DROP COLUMN stops;
             INSERT INTO works (id, name, created_at, kind, project) VALUES
                 (1, 'Exports', 1, 'project', NULL), (2, 'Build', 1, 'build', 1), (3, 'Alone', 1, 'single', NULL);
             INSERT INTO sessions (work, cwd, place, started_at, ended_at) VALUES
                 (1, '/tmp', 'session:1', 1, NULL), (2, '/tmp', 'session:2', 1, 2), (2, '/tmp', NULL, 3, NULL);
             DROP TABLE added_linear_documents;
             ALTER TABLE outbox DROP COLUMN is_unapproved;
             ALTER TABLE pulls DROP COLUMN notified_reach;
             ALTER TABLE works DROP COLUMN is_start_notified;
             ALTER TABLE deliveries DROP COLUMN is_from_user;
             ALTER TABLE deliveries DROP COLUMN is_purged;
             ALTER TABLE documents DROP COLUMN is_purged;
             ALTER TABLE works DROP COLUMN closed_at;
             ALTER TABLE sessions DROP COLUMN closing;
             ALTER TABLE tasks ADD COLUMN is_refused INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE tasks DROP COLUMN place;
             ALTER TABLE tasks DROP COLUMN kept_by;
             ALTER TABLE tasks DROP COLUMN has_passed;
             PRAGMA user_version = 15;",
        )
        .unwrap();
        drop(old);
        let ledger = Ledger::open(&path).unwrap();
        for (work, name, place) in
            [(1, "Exports", Some("session:2")), (2, "Exports", Some("session:2")), (3, "Alone", None)]
        {
            let group = ledger.group_of(work).unwrap();
            assert_eq!((group.name.as_str(), group.place.as_deref()), (name, place));
        }
    }

    #[test]
    fn stage_6_database_is_migrated_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let old = connect(&path).unwrap();
        for changes in [
            STAGE_1_SCHEMA,
            questions::SCHEMA,
            STAGE_2_CHANGES,
            delivery::CHANGES,
            outbox::SCHEMA,
            projects::SCHEMA,
            routing::SCHEMA,
            projects::STAGE_4C_CHANGES,
            routing::STAGE_4C_SCHEMA,
            linear::SCHEMA,
            projects::STAGE_5_CHANGES,
            documents::CHANGES,
        ] {
            old.execute_batch(changes).unwrap();
        }
        old.pragma_update(None, "user_version", 9).unwrap();
        old.execute_batch(
            "INSERT INTO works (id, name, created_at, kind) VALUES (1, 'Filter', 1, 'build');
             INSERT INTO tasks (work, title, note, state, paths, updated_at) VALUES (1, 'Task', '', 'done', '[\"web\"]', 1);
             INSERT INTO sessions (id, work, cwd, started_at) VALUES (1, 1, '/tmp', 1);
             INSERT INTO deliveries (source_id, work, kind, detail, created_at, read_at) VALUES
                 ('read', 1, '\"answered\"', '', 1, 2), ('unread', 1, '\"answered\"', '', 1, NULL);",
        )
        .unwrap();
        drop(old);
        Ledger::open(&path).unwrap();
        let mut ledger = Ledger::open(&path).unwrap();
        let sql = "SELECT group_concat(source_id) FROM deliveries WHERE handled_at IS NULL AND kind = '\"answered\"'";
        let unhandled: String = ledger.connection.query_row(sql, [], |row| row.get(0)).unwrap();
        assert_eq!(unhandled, "unread", "nobody finishes the old ones again");
        assert!(ledger.is_unfinished(1).unwrap());
        ledger.finish(1, 2).unwrap();
        assert!(!ledger.is_unfinished(1).unwrap());
    }

    #[test]
    fn stage_4b_database_is_migrated_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let old = connect(&path).unwrap();
        for changes in [
            STAGE_1_SCHEMA,
            questions::SCHEMA,
            STAGE_2_CHANGES,
            delivery::CHANGES,
            outbox::SCHEMA,
            projects::SCHEMA,
            routing::SCHEMA,
        ] {
            old.execute_batch(changes).unwrap();
        }
        old.pragma_update(None, "user_version", 5).unwrap();
        old.execute_batch(
            "INSERT INTO works (id, name, created_at, kind, goal) VALUES (1, 'Exports', 1, 'project', 'All')",
        )
        .unwrap();
        drop(old);
        Ledger::open(&path).unwrap();
        let about = Ledger::open(&path).unwrap().board().unwrap().remove(0).about;
        assert_eq!((about.goal.as_str(), about.goal_by), ("All", questions::Author::User));
    }

    #[test]
    fn stage_4a_database_is_migrated_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let old = connect(&path).unwrap();
        for changes in [STAGE_1_SCHEMA, questions::SCHEMA, STAGE_2_CHANGES, delivery::CHANGES, outbox::SCHEMA] {
            old.execute_batch(changes).unwrap();
        }
        old.pragma_update(None, "user_version", 4).unwrap();
        old.execute_batch("INSERT INTO works (id, name, created_at) VALUES (1, 'Label', 1)").unwrap();
        drop(old);
        Ledger::open(&path).unwrap();
        let card = Ledger::open(&path).unwrap().board().unwrap().remove(0);
        assert_eq!((card.name.as_str(), card.about.kind), ("Label", projects::WorkKind::Single));
    }

    #[test]
    fn stage_3_database_is_migrated_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let old = connect(&path).unwrap();
        for changes in [STAGE_1_SCHEMA, questions::SCHEMA, STAGE_2_CHANGES, delivery::CHANGES] {
            old.execute_batch(changes).unwrap();
        }
        old.pragma_update(None, "user_version", 3).unwrap();
        old.execute_batch(
            r#"INSERT INTO works (id, name, created_at) VALUES (1, 'Label', 1);
             INSERT INTO questions (work, kind, content, created_at) VALUES (1, 'question',
                '{"kind":"question","pull":null,"title":"Order?","effect":"","background":"","advice":"","prompts":[],"panels":[],"tool":null}', 2);"#,
        )
        .unwrap();
        drop(old);
        Ledger::open(&path).unwrap();
        let ledger = Ledger::open(&path).unwrap();
        assert_eq!(ledger.questions().unwrap()[0].content.title, "Order?");
    }

    #[test]
    fn stage_2_database_is_migrated_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let old = connect(&path).unwrap();
        old.execute_batch(STAGE_1_SCHEMA).unwrap();
        old.execute_batch(questions::SCHEMA).unwrap();
        old.execute_batch(STAGE_2_CHANGES).unwrap();
        old.pragma_update(None, "user_version", 2).unwrap();
        old.execute_batch(
            r#"INSERT INTO works (id, name, created_at) VALUES (1, 'Label', 1);
             INSERT INTO pulls (repo, number, work, is_open, status) VALUES
                ('acme/app', 1, 1, 1, '{"title":"Fix","state":"open","head":"a","is_conflicting":false,"review":null,"checks":[]}'),
                ('acme/app', 2, 1, 0, '{"title":"Fix","state":"merged","head":"a","is_conflicting":null,"review":null,"checks":[]}');
             INSERT INTO sessions (id, work, cwd, started_at) VALUES (1, 1, '/tmp', 1);
             INSERT INTO deliveries (source_id, work, kind, detail, created_at) VALUES ('new', 1, '"asked"', 'new', 4);"#,
        )
        .unwrap();
        drop(old);
        Ledger::open(&path).unwrap();
        let mut ledger = Ledger::open(&path).unwrap();
        let card = ledger.board().unwrap().remove(0);
        let steps: Vec<_> = card.pulls.iter().map(|pull| (pull.reach, pull.last, pull.done)).collect();
        assert_eq!(steps, [(Step::Pull, Step::Qa, Step::Pull), (Step::Pull, Step::Qa, Step::Merge)]);
        // What the old version did not read must never look like a reason to merge.
        let status = ledger.open_pulls().unwrap().remove(0).1.unwrap();
        assert!(!status.is_own && !status.is_default_base && status.merge_state.is_empty() && status.paths.is_none());
        assert_eq!(
            ledger.read_inbox(1, 5).unwrap().iter().filter(|one| one.detail != production::WRITE_DOWN).count(),
            1
        );
    }
}
