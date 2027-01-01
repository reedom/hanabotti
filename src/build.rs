//! Works that write code: the build of a project, or a work of its own that starts from a ticket. Their tasks that
//! run side by side, and the order of their pull requests.
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Params, TransactionBehavior, params};
use serde::Serialize;

use crate::closing;
use crate::delivery::{self, NewPull, Step};
use crate::documents::DocumentRef;
use crate::history;
use crate::ledger::{DeliveryKind, Ledger, PullKey, insert_pull};
use crate::pause;
use crate::pictures;
use crate::projects::{self, Phase, TaskState, WorkKind};
use crate::questions::{self, Author, BuildPlan, NewQuestion, Refused};
use crate::quotes::{self, Quote};
use crate::range;
use crate::reach;
use crate::topics::{self, TopicRef};
use crate::waits;
use crate::workspace::{self, SITE, Site};

/// A build that started without a question to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedBuild {
    pub build: i64,
    pub project: i64,
    /// Of the project.
    pub name: String,
    pub reach: Step,
    pub folder: PathBuf,
}

const LONG_TASK_MS: i64 = 3 * 60 * 60 * 1000;

/// A project has at most one build at a time.
pub(crate) fn build_of(connection: &Connection, project: i64) -> Result<Option<i64>> {
    let sql = "SELECT id FROM works WHERE project = ?1 AND removed_at IS NULL";
    Ok(connection.query_row(sql, [project], |row| row.get(0)).optional()?)
}

/// NULL when the user chose to start the build. Otherwise it says whether they have heard that it started.
pub(crate) const START_CHANGES: &str = "
ALTER TABLE works ADD COLUMN is_start_notified INTEGER;
";

fn require_unbuilt(connection: &Connection, project: i64) -> Result<()> {
    let kind: WorkKind = connection.query_row("SELECT kind FROM works WHERE id = ?1", [project], |row| row.get(0))?;
    if kind != WorkKind::Project {
        bail!("only a project can be built");
    }
    if build_of(connection, project)?.is_some() {
        bail!("the build of this project has started already");
    }
    Ok(())
}

/// Whether the last thing that the user did about a build was to stop it.
fn is_held_back(connection: &Connection, project: i64) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM works WHERE project = ?1 AND removed_at IS NOT NULL)
                   OR ifnull((SELECT instr(answer, ?2) > 0 FROM questions
                              WHERE work = ?1 AND kind = 'build' AND state = 'answered' ORDER BY id DESC LIMIT 1), 0)";
    let later = serde_json::to_string(questions::BUILD_LATER)?;
    Ok(connection.query_row(sql, params![project, later], |row| row.get(0))?)
}

/// What the build of a project is called.
pub(crate) fn name_for(project: &str) -> String {
    format!("実装: {project}")
}

/// The session has no tab yet. The service opens one as soon as the agent has something to read.
pub(crate) fn start_build(
    connection: &Connection,
    project: i64,
    plan: &BuildPlan,
    reach: Step,
    now: i64,
) -> Result<i64> {
    let name: String = connection.query_row("SELECT name FROM works WHERE id = ?1", [project], |row| row.get(0))?;
    connection.execute(
        "INSERT INTO works (name, created_at, kind, goal, goal_by, phase, project, reach)
         SELECT ?6, ?2, ?3, goal, goal_by, ?4, id, ?5 FROM works WHERE id = ?1",
        params![project, now, WorkKind::Build, Phase::Build, reach, name_for(&name)],
    )?;
    let build = connection.last_insert_rowid();
    connection.execute("INSERT INTO sessions (work, cwd, started_at) VALUES (?1, ?2, 0)", params![build, plan.cwd])?;
    workspace::wish(connection, build, &plan.cwd, now)?;
    connection.execute("UPDATE works SET phase = ?2 WHERE id = ?1", params![project, Phase::Build])?;
    Ok(build)
}

/// None for a work that is no build.
pub(crate) fn project_of(connection: &Connection, work: i64) -> Result<Option<i64>> {
    Ok(connection.query_row("SELECT project FROM works WHERE id = ?1", [work], |row| row.get(0))?)
}

/// The subagents end with the tab of their agent, so nothing runs in a new one.
pub(crate) fn stop_tasks(connection: &Connection, work: i64, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE tasks SET state = ?2, updated_at = ?3 WHERE work = ?1 AND state = ?4
         AND (SELECT kind FROM works WHERE id = ?1) = ?5",
        params![work, TaskState::Stopped, now, TaskState::Running, WorkKind::Build],
    )?;
    Ok(())
}

/// Tells the agent of a build something that belongs to no pull request. Each `source_id` is told once.
pub(crate) fn nudge(connection: &Connection, build: i64, source_id: &str, reason: &str, now: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO deliveries (source_id, work, kind, detail, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (source_id) DO NOTHING",
        params![source_id, build, serde_json::to_string(&DeliveryKind::Resume)?, reason, now],
    )?;
    Ok(())
}

/// A new agent ends its first turn when it finds nothing to read.
pub(crate) fn hand_over(connection: &Connection, work: i64, session: i64, now: i64) -> Result<()> {
    let sql = "SELECT count(*) > 0 FROM deliveries WHERE work = ?1 AND read_at IS NULL";
    let has_news: bool = connection.query_row(sql, [work], |row| row.get(0))?;
    if has_news || !is_unfinished(connection, work)? {
        return Ok(());
    }
    let sql = "SELECT count(*) = 1 AND max(waiter) = 0 FROM sessions WHERE work = ?1";
    let is_first: bool = connection.query_row(sql, [work], |row| row.get(0))?;
    let reason = if is_first {
        "新しい仕事。目標とチケットを読んで始める"
    } else {
        "前のエージェントのタブが閉じた。残っている作業を続ける"
    };
    nudge(connection, work, &format!("restart:{session}:{now}"), reason, now)
}

/// Whether a build still has tasks to do or a pull request to make. The pull requests have their own steps.
/// A work of its own may be research, which ends without a pull request when no task changes a file.
/// Others end without one when their agent says so.
pub(crate) fn is_unfinished(connection: &Connection, work: i64) -> Result<bool> {
    let sql = "SELECT kind = ?2 AND (EXISTS (SELECT 1 FROM tasks WHERE work = works.id AND state <> ?3)
                        OR (finished_at IS NULL
                            AND NOT EXISTS (SELECT 1 FROM pulls WHERE work = works.id)
                            AND (project IS NOT NULL
                                OR NOT EXISTS (SELECT 1 FROM tasks WHERE work = works.id)
                                OR EXISTS (SELECT 1 FROM tasks WHERE work = works.id AND paths <> '[]'))))
               FROM works WHERE id = ?1";
    Ok(connection.query_row(sql, params![work, WorkKind::Build, TaskState::Done], |row| row.get(0))?)
}

/// Something new came up after the agent said that the work ended without a pull request.
pub(crate) fn go_on(connection: &Connection, work: i64) -> rusqlite::Result<()> {
    connection.execute("UPDATE works SET finished_at = NULL WHERE id = ?1", [work])?;
    Ok(())
}

/// The build of an agent that has not ended.
fn own_build(connection: &Connection, session: i64) -> Result<i64> {
    let sql = "SELECT works.id, kind FROM sessions JOIN works ON works.id = work
               WHERE sessions.id = ?1 AND ended_at IS NULL";
    let found: Option<(i64, WorkKind)> =
        connection.query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let (work, kind) = found.context("the agent has ended")?;
    if kind != WorkKind::Build {
        bail!("only a build can do this");
    }
    Ok(work)
}

/// `place` orders the tasks that were refused because of others, `kept_by` is the news that says that one may start now,
/// and `has_passed` marks one whose agent read that and did not start it. Those that wait already come by their age.
pub(crate) const LINE_CHANGES: &str = "
ALTER TABLE tasks ADD COLUMN place INTEGER;
ALTER TABLE tasks ADD COLUMN kept_by INTEGER;
ALTER TABLE tasks ADD COLUMN has_passed INTEGER NOT NULL DEFAULT 0;
UPDATE tasks SET place = (
    SELECT count(*) FROM tasks AS other WHERE other.is_refused AND other.state = 'stopped'
        AND (other.updated_at, other.id) <= (tasks.updated_at, tasks.id)
) WHERE is_refused AND state = 'stopped';
ALTER TABLE tasks DROP COLUMN is_refused;
";

/// A running task has ended, so those that passed get another chance. Without this, one that is alone in the line would
/// wake its agent again after each turn.
pub(crate) fn make_room(connection: &Connection) -> Result<()> {
    connection.execute("UPDATE tasks SET has_passed = 0 WHERE has_passed", [])?;
    Ok(())
}

/// A task in the line.
struct Waiting {
    task: Occupant,
    work: i64,
    is_kept: bool,
    has_passed: bool,
    /// Its agent is there and answers, and no usage limit keeps it.
    is_reachable: bool,
    /// Tasks that it needs have not ended.
    is_early: bool,
}

/// The first one comes next.
fn line(connection: &Connection) -> Result<Vec<Waiting>> {
    let mut statement = connection.prepare(&format!(
        "SELECT tasks.id, tasks.title, paths, tasks.work, kept_by IS NOT NULL, has_passed,
             NOT ifnull(is_unresponsive, 0)
                 AND NOT EXISTS (SELECT 1 FROM limit_waits WHERE session = sessions.id AND stopped_at IS NOT NULL),
             EXISTS (SELECT 1 FROM task_needs JOIN tasks AS needed ON needed.id = needs
                     WHERE task = tasks.id AND needed.state <> ?1), {SITE}
         FROM tasks LEFT JOIN sessions ON sessions.work = tasks.work AND ended_at IS NULL
             LEFT JOIN workspaces ON workspaces.work = tasks.work
         WHERE tasks.place IS NOT NULL ORDER BY tasks.place, tasks.id",
    ))?;
    let mut rows = statement.query([TaskState::Done])?;
    let mut line = vec![];
    while let Some(row) = rows.next()? {
        let (paths, site): (String, _) = (row.get(2)?, workspace::site(row, 8)?);
        let task = Occupant { id: row.get(0)?, title: row.get(1)?, paths: paths_of(site.as_ref(), &paths)? };
        line.push(Waiting {
            task,
            work: row.get(3)?,
            is_kept: row.get(4)?,
            has_passed: row.get(5)?,
            is_reachable: site.is_some() && row.get(6)?,
            is_early: row.get(7)?,
        });
    }
    Ok(line)
}

/// Keeps each free place for the first task in the line that can start, and tells its agent. `asking` wants to start now,
/// so it hears by the result. Returns the tasks that have a place, and how many of them run.
fn hand_out(connection: &Connection, limit: usize, asking: Option<i64>, now: i64) -> Result<(Vec<Occupant>, usize)> {
    let mut occupants = running(connection)?;
    let running = occupants.len();
    // Everybody keeps the place in the line until it goes on.
    if pause::is_stopped(connection) {
        return Ok((occupants, running));
    }
    let mut waiting = vec![];
    for one in line(connection)? {
        let is_asking = asking == Some(one.task.id);
        if one.is_kept && (one.is_reachable || is_asking) {
            occupants.push(one.task);
            continue;
        }
        if one.is_kept {
            // It stays where it is in the line, for the time when the agent is back.
            connection.execute("UPDATE tasks SET kept_by = NULL WHERE id = ?1", [one.task.id])?;
        }
        waiting.push(one);
    }
    for Waiting { task, work, has_passed, is_reachable, is_early, .. } in waiting {
        if occupants.len() >= limit {
            break;
        }
        let is_asking = asking == Some(task.id);
        let is_skipped = is_early || (!is_asking && (has_passed || !is_reachable));
        if is_skipped || occupants.iter().any(|other| other.shares_files_with(&task)) {
            continue;
        }
        if !is_asking {
            let sql = "UPDATE tasks SET kept_by = ?2 WHERE id = ?1";
            connection.execute(sql, params![task.id, call(connection, work, task.id, now)?])?;
        }
        occupants.push(task);
    }
    Ok((occupants, running))
}

/// Tells the agent that a task may start, and returns the news. One that it has not read serves again, because the agent is
/// given up by how often it was woken for the same news.
fn call(connection: &Connection, work: i64, task: i64, now: i64) -> Result<i64> {
    let sql = "SELECT max(id) FROM deliveries WHERE read_at IS NULL AND source_id LIKE 'room:' || ?1 || ':%'";
    let unread: Option<i64> = connection.query_row(sql, [task], |row| row.get(0))?;
    if let Some(unread) = unread {
        return Ok(unread);
    }
    let next: i64 = connection.query_row("SELECT ifnull(max(id), 0) + 1 FROM deliveries", [], |row| row.get(0))?;
    let source_id = format!("room:{task}:{next}");
    let reason = format!(
        "作業 {task} の番が来た。枠を取ってあるので、このターンの中で task start を実行する。始めずにターンを終えると、列の最後に回り、\
         ほかの作業が終わるまで次の知らせは来ない。後で始められるようになったら、知らせを待たずに task start を実行する"
    );
    nudge(connection, work, &source_id, &reason, now)?;
    Ok(connection.query_row("SELECT id FROM deliveries WHERE source_id = ?1", [source_id], |row| row.get(0))?)
}

/// The turn in which the agent read that a task may start has ended without a start.
fn pass(connection: &Connection, session: i64) -> Result<()> {
    let passed: Vec<i64> = connection
        .prepare(
            "SELECT tasks.id FROM tasks JOIN deliveries ON deliveries.id = kept_by JOIN sessions ON sessions.work = tasks.work
             WHERE sessions.id = ?1 AND ended_at IS NULL AND read_at IS NOT NULL ORDER BY tasks.place",
        )?
        .query_map([session], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for task in passed {
        let sql =
            "UPDATE tasks SET place = (SELECT max(place) + 1 FROM tasks), kept_by = NULL, has_passed = 1 WHERE id = ?1";
        connection.execute(sql, [task])?;
    }
    Ok(())
}

/// A subagent may have ended without a word, and its task keeps a place from all builds.
pub(crate) fn ask_about_long_tasks(connection: &Connection, now: i64) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT tasks.id, tasks.work, updated_at FROM tasks JOIN works ON works.id = tasks.work
         WHERE kind = ?1 AND state = ?2 AND updated_at <= ?3",
    )?;
    let long: Vec<(i64, i64, i64)> = statement
        .query_map(params![WorkKind::Build, TaskState::Running, now - LONG_TASK_MS], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (task, build, since) in long {
        let count = (now - since) / LONG_TASK_MS;
        let reason = format!("作業 {task} が {} 時間以上「進んでいる」のまま。本当に進んでいるかを確かめる", count * 3);
        nudge(connection, build, &format!("long-task:{task}:{since}:{count}"), &reason, now)?;
    }
    Ok(())
}

/// The work may have ended before the time that its agent chose.
pub(crate) fn wake_at_chosen_time(connection: &Connection, now: i64) -> Result<()> {
    let sql = "UPDATE works SET wake_at = NULL WHERE wake_at <= ?1 AND removed_at IS NULL RETURNING id";
    let due: Vec<i64> =
        connection.prepare(sql)?.query_map([now], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    for build in due {
        if is_unfinished(connection, build)? {
            let reason = "指定した時刻になった。待っていたことを確かめて続ける";
            nudge(connection, build, &format!("later:{build}:{now}"), reason, now)?;
        }
    }
    Ok(())
}

/// Nothing else wakes an agent that waits for news in a build that has no pull request yet. The user is next while a question is open,
/// a task in the line hears when it is its turn, and the agent may have chosen a time.
pub(crate) fn wake_quiet(connection: &Connection, limit: i64, now: i64) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT works.id FROM works JOIN sessions ON sessions.work = works.id AND ended_at IS NULL
         WHERE works.kind = ?1 AND works.wake_at IS NULL AND is_waiting AND started_at <= ?3
         AND NOT EXISTS (SELECT 1 FROM pulls WHERE work = works.id AND (is_open OR wake_at IS NOT NULL))
         AND NOT EXISTS (SELECT 1 FROM tasks WHERE work = works.id AND (state = ?2 OR (place IS NOT NULL AND NOT has_passed) OR updated_at > ?3))
         AND NOT EXISTS (SELECT 1 FROM questions WHERE state = 'open' AND work IN (works.id, works.project))
         AND NOT EXISTS (SELECT 1 FROM deliveries WHERE work = works.id AND (read_at IS NULL OR created_at > ?3))",
    )?;
    let quiet: Vec<i64> = statement
        .query_map(params![WorkKind::Build, TaskState::Running, now - limit], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for build in quiet {
        if is_unfinished(connection, build)? {
            let reason = "1 時間以上、進んでいる作業も PR も無い。残っている作業があれば続ける。作った PR があれば pr add で足す。\
                          PR を作らずに終わったなら（変更が要らなかった、リポジトリの文書が許していて手元の main にマージし終えたなど）、すべての作業を done にして finish を実行する。\
                          待つだけなら later --minutes で次に見る時刻を決める。\
                          ファイルを変えずに終わった作業は、task set に {\"state\": \"done\", \"is_unchanged\": true} を渡して直す";
            nudge(connection, build, &format!("quiet:{build}:{now}"), reason, now)?;
        }
    }
    Ok(())
}

/// Nothing else tells the agent of a project that its build has ended, so what it wrote about its own tasks would stay as
/// it was. Tasks that it has added since then have nothing to do with that end. Within a turn, the agent of the build may
/// still add a pull request after its last task.
pub(crate) fn tell_projects_of_ends(connection: &Connection, now: i64) -> Result<()> {
    let mut statement = connection.prepare(
        "WITH builds AS (
             SELECT id, project,
                 (SELECT max(id) FROM tasks WHERE work = works.id) AS last_task,
                 (SELECT ifnull(max(rowid), 0) FROM pulls WHERE work = works.id) AS last_pull,
                 max((SELECT ifnull(max(at), 0) FROM task_changes JOIN tasks ON tasks.id = task WHERE work = works.id),
                     (SELECT ifnull(max(at), 0) FROM pull_changes JOIN pulls USING (repo, number) WHERE work = works.id),
                     (SELECT ifnull(max(at), 0) FROM step_results JOIN pulls USING (repo, number) WHERE work = works.id)
                 ) AS ended_at
             FROM works WHERE kind = ?1 AND project IS NOT NULL AND removed_at IS NULL AND closed_at IS NULL)
         SELECT id, project, last_task, last_pull FROM builds
         WHERE last_task IS NOT NULL
         AND NOT EXISTS (SELECT 1 FROM sessions WHERE work = builds.id AND sessions.ended_at IS NULL
             AND NOT is_waiting AND NOT is_interrupted)
         AND EXISTS (SELECT 1 FROM tasks WHERE work = project AND state NOT IN (?2, ?3)
             AND (SELECT min(at) FROM task_changes WHERE task = tasks.id) <= ended_at)",
    )?;
    let builds: Vec<(i64, i64, i64, i64)> = statement
        .query_map(params![WorkKind::Build, TaskState::Done, TaskState::Waiting], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (build, project, last_task, last_pull) in builds {
        if !is_unfinished(connection, build)? && delivery::have_all_ended(connection, build)? {
            let reason =
                "実装が終わった。まだ done でない自分の作業の記録を確かめて直す。実装に渡した作業は done にする";
            nudge(connection, project, &format!("build-ended:{build}:{last_task}:{last_pull}"), reason, now)?;
        }
    }
    Ok(())
}

pub(crate) fn has_running_task(connection: &Connection, work: i64) -> Result<bool> {
    let sql = "SELECT count(*) > 0 FROM tasks JOIN works ON works.id = work
               WHERE work = ?1 AND kind = ?2 AND state = ?3";
    Ok(connection.query_row(sql, params![work, WorkKind::Build, TaskState::Running], |row| row.get(0))?)
}

/// The full path without "." and "..". Lower case, because the disk does not tell the difference.
fn full_path(cwd: &str, path: &str) -> PathBuf {
    let mut full = PathBuf::new();
    for part in Path::new(&cwd.to_lowercase()).join(path.to_lowercase()).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                full.pop();
            }
            part => full.push(part),
        }
    }
    full
}

/// A task that runs or has a place kept for it.
struct Occupant {
    id: i64,
    title: String,
    paths: Vec<PathBuf>,
}

impl Occupant {
    fn shares_files_with(&self, other: &Self) -> bool {
        self.paths.iter().any(|one| other.paths.iter().any(|path| one.starts_with(path) || path.starts_with(one)))
    }
}

/// Those in a worktree are named as in the main checkout, because the changes of all worktrees meet in the end.
fn paths_of(site: Option<&Site>, paths: &str) -> Result<Vec<PathBuf>> {
    let paths: Vec<String> = serde_json::from_str(paths)?;
    let cwd = site.map_or("/", |site| site.cwd.as_str());
    let worktree = site.and_then(|site| site.worktree.as_ref());
    let worktree = worktree.map(|(root, main)| (full_path("/", root), full_path("/", main)));
    let in_main = |path: PathBuf| {
        let moved = worktree.as_ref().and_then(|(root, main)| Some(main.join(path.strip_prefix(root).ok()?)));
        moved.unwrap_or(path)
    };
    Ok(paths.iter().map(|path| in_main(full_path(cwd, path))).collect())
}

/// The running tasks of all builds that have an agent.
fn running(connection: &Connection) -> Result<Vec<Occupant>> {
    let mut statement = connection.prepare(&format!(
        "SELECT tasks.id, tasks.title, paths, {SITE} FROM tasks JOIN works ON works.id = tasks.work
             JOIN sessions ON sessions.work = works.id AND ended_at IS NULL
             LEFT JOIN workspaces ON workspaces.work = works.id
         WHERE kind = ?1 AND state = ?2 ORDER BY tasks.id",
    ))?;
    let mut rows = statement.query(params![WorkKind::Build, TaskState::Running])?;
    let mut tasks = vec![];
    while let Some(row) = rows.next()? {
        let (paths, site): (String, _) = (row.get(2)?, workspace::site(row, 3)?);
        tasks.push(Occupant { id: row.get(0)?, title: row.get(1)?, paths: paths_of(site.as_ref(), &paths)? });
    }
    Ok(tasks)
}

/// The pull requests that have to merge before this one, and have not.
pub(crate) fn waits_for(connection: &Connection, pull: &PullKey) -> Result<Vec<PullKey>> {
    let sql = "SELECT needs_repo, needs_number FROM pull_needs
                   JOIN pulls ON pulls.repo = needs_repo AND pulls.number = needs_number
               WHERE pull_needs.repo = ?1 AND pull_needs.number = ?2 AND done = 'pull' ORDER BY pulls.rowid";
    let mut statement = connection.prepare(sql)?;
    let rows = statement
        .query_map(params![pull.repo, pull.number], |row| Ok(PullKey { repo: row.get(0)?, number: row.get(1)? }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `handled_at` is when the turn ended in which the agent read the news, with nothing left in the background. `stops` lists the pull requests that a question
/// is about. NULL means all of them.
pub(crate) const HANDLED_CHANGES: &str = "
ALTER TABLE deliveries ADD COLUMN handled_at INTEGER;
UPDATE deliveries SET handled_at = read_at;
ALTER TABLE questions ADD COLUMN stops TEXT;
";

/// `sender` is the work whose agent told something. `is_spec_change` is what it said about that. Both are NULL for what was
/// told before. That took the word of the agent back already, so it stops nothing.
pub(crate) const TOLD_CHANGES: &str = "
ALTER TABLE deliveries ADD COLUMN sender INTEGER REFERENCES works (id);
ALTER TABLE deliveries ADD COLUMN is_spec_change INTEGER;
UPDATE deliveries SET handled_at = read_at WHERE kind = '\"told\"' AND handled_at IS NULL;
";

/// NULL when the agent told something on its own.
pub(crate) const REQUEST_CHANGES: &str = "ALTER TABLE deliveries ADD COLUMN user_request TEXT;";

/// The pull requests that wait until the build has read what its project told it, as in `questions`. NULL means all of
/// them, also for what was told before.
pub(crate) const TOLD_STOPS_CHANGES: &str = "ALTER TABLE deliveries ADD COLUMN stops TEXT;";

/// What the user wrote in the app, in `user_request`. No agent is its sender.
pub(crate) const INSTRUCTION_CHANGES: &str =
    "ALTER TABLE deliveries ADD COLUMN is_from_user INTEGER NOT NULL DEFAULT 0;";

/// What one agent tells another.
#[derive(Debug, Clone, Default)]
pub struct Message {
    /// None is the project of a build, and the build of a project.
    pub to: Option<i64>,
    pub text: String,
    /// The words of the user when they asked for it. Nobody can check that.
    pub user_request: Option<String>,
    pub is_spec_change: Option<bool>,
    /// The pull requests that wait until the agent has read it, or `Some(None)` for all. None if the sender named none.
    pub stops: Option<Option<Vec<PullKey>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Concierge,
    Project,
    /// Builds what a project has decided.
    Build,
    /// Builds without a project.
    Single,
}

fn role(kind: WorkKind, project: Option<i64>) -> Role {
    match (kind, project) {
        (WorkKind::Concierge, _) => Role::Concierge,
        (WorkKind::Project, _) => Role::Project,
        (WorkKind::Build, Some(_)) => Role::Build,
        (WorkKind::Build, None) | (WorkKind::Single, _) => Role::Single,
    }
}

/// The work whose agent told something. It may be gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Sender {
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    pub name: String,
    pub role: Role,
}

/// What an agent was told by another one, or by the user in the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Told {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    /// The one that was told.
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    /// None for the user, and for what was told before this was stored. So is `is_spec_change` for the latter.
    pub sender: Option<Sender>,
    /// The user wrote it in the app. All of it is in `user_request`.
    pub is_from_user: bool,
    pub is_read: bool,
    pub text: String,
    /// The text was deleted after some time. Without this, an empty text was empty from the start.
    pub is_purged: bool,
    pub user_request: Option<String>,
    /// What the user marked in the app and writes about.
    pub quote: Option<Box<Quote>>,
    /// What the page called the instruction, by which it knows its own.
    pub page_id: Option<String>,
    /// What the user pasted into an instruction, after the part that they marked in a picture.
    pub pictures: Vec<DocumentRef>,
    pub is_spec_change: Option<bool>,
    /// The names of the pull requests that wait for the agent, or "all". None if it makes no pull requests.
    #[serde(skip)]
    #[cfg_attr(test, ts(skip))]
    pub stopped_pulls: Option<serde_json::Value>,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at: i64,
}

/// What the user sends to an agent from the app.
#[derive(Debug, Clone, Copy, Default)]
pub struct Instruction<'a> {
    pub text: &'a str,
    pub quote: Option<&'a Quote>,
    /// The part that the user marked in a picture.
    pub part: Option<&'a [u8]>,
    pub pictures: &'a [Vec<u8>],
    /// The thread that it goes on with. None begins one.
    pub topic: Option<&'a TopicRef>,
}

pub(crate) const INSTRUCTION: &str = "instruction:";

/// `ids` is SQL for the ones to read. The latest first.
pub(crate) fn told_among(connection: &Connection, ids: &str, params: impl Params) -> Result<Vec<Told>> {
    let mut statement = connection.prepare(&format!(
        "SELECT deliveries.id, deliveries.work, detail, user_request, is_spec_change, deliveries.created_at,
             works.id, works.name, works.kind, works.project,
             CASE WHEN receiver.kind IN ('build', 'single') THEN ifnull(stops, json_quote('all')) END,
             is_from_user, read_at IS NOT NULL, is_purged, quote, source_id
         FROM deliveries JOIN works AS receiver ON receiver.id = deliveries.work
             LEFT JOIN works ON works.id = deliveries.sender
         WHERE deliveries.id IN ({ids}) ORDER BY deliveries.id DESC"
    ))?;
    let mut rows = statement.query(params)?;
    let mut told = vec![];
    while let Some(row) = rows.next()? {
        let sender = match row.get::<_, Option<i64>>(6)? {
            Some(work) => Some(Sender { work, name: row.get(7)?, role: role(row.get(8)?, row.get(9)?) }),
            None => None,
        };
        let stops: Option<String> = row.get(10)?;
        let quote: Option<String> = row.get(14)?;
        let source_id: String = row.get(15)?;
        told.push(Told {
            id: row.get(0)?,
            work: row.get(1)?,
            sender,
            is_from_user: row.get(11)?,
            is_read: row.get(12)?,
            text: row.get(2)?,
            is_purged: row.get(13)?,
            user_request: row.get(3)?,
            quote: quote.map(|quote| serde_json::from_str(&quote)).transpose()?,
            page_id: source_id.strip_prefix(INSTRUCTION).map(str::to_string),
            pictures: pictures::of_instruction(connection, row.get(0)?)?,
            is_spec_change: row.get(4)?,
            stopped_pulls: stops.map(|stops| serde_json::from_str(&stops)).transpose()?,
            created_at: row.get(5)?,
        });
    }
    Ok(told)
}

/// Says all that an agent needs whose brief is older than the rule.
const NO_SPEC_CHANGE: &str = "say whether this changes what is built. Add \"is_spec_change\" next to \"text\". \
    {\"text\": \"...\", \"is_spec_change\": true} if it does, if it may, or if the build has to wait with its merges: no pull \
    request merges until the build has looked again and called it ready. {\"text\": \"...\", \"is_spec_change\": false} if it is \
    only news or an answer that changes nothing: the merges go on as soon as the build has read it";

/// SQL that is true for news of a project that may change its build. What the build itself told is no such news.
fn is_word() -> String {
    let kinds = [DeliveryKind::Answered, DeliveryKind::Asked, DeliveryKind::Reply, DeliveryKind::Event];
    let kinds = kinds.map(|kind| format!("'{}'", serde_json::to_string(&kind).expect("a word"))).join(", ");
    format!(
        "(deliveries.kind IN ({kinds}) OR (deliveries.kind = '\"told\"' AND (sender IS NOT NULL OR is_from_user)
             AND NOT EXISTS (SELECT 1 FROM works AS own WHERE own.id = sender AND own.project = deliveries.work)))"
    )
}

/// SQL that is true for what somebody told the agent that makes the pull requests.
const IS_TOLD_TO_BUILDER: &str = "deliveries.kind = '\"told\"' AND EXISTS (
    SELECT 1 FROM works AS receiver WHERE receiver.id = deliveries.work AND receiver.kind IN ('build', 'single'))";

/// Whether the project has words that its agent has not finished with, or waits for the user. Either may change what
/// is built. The agent tells the build in the turn in which it reads them, so the end of that turn settles them.
pub(crate) fn is_project_unsettled(connection: &Connection, pull: &PullKey) -> Result<bool> {
    let is_about = questions::IS_ABOUT;
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM deliveries LEFT JOIN questions ON questions.id = deliveries.question
                            WHERE deliveries.work = works.project AND handled_at IS NULL
                            AND {} AND {is_about})
             OR EXISTS (SELECT 1 FROM questions WHERE questions.work = works.project AND state = 'open'
                            AND questions.kind = 'question' AND {is_about})
         FROM pulls JOIN works ON works.id = pulls.work WHERE pulls.repo = ?1 AND pulls.number = ?2",
        is_word()
    );
    Ok(connection.query_row(&sql, params![pull.repo, pull.number], |row| row.get(0))?)
}

/// Whether the agent of the pull request was told something that may concern it, and the turn in which it reads that has
/// not ended.
pub(crate) fn is_told(connection: &Connection, pull: &PullKey) -> Result<bool> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM deliveries JOIN pulls ON pulls.work = deliveries.work
                            WHERE pulls.repo = ?1 AND pulls.number = ?2 AND handled_at IS NULL AND {IS_TOLD_TO_BUILDER}
                            AND (deliveries.stops IS NULL OR EXISTS (
                                SELECT 1 FROM json_each(deliveries.stops)
                                WHERE value = pulls.repo || '#' || pulls.number)))"
    );
    Ok(connection.query_row(&sql, params![pull.repo, pull.number], |row| row.get(0))?)
}

/// What an agent read in a turn that has not ended, while pull requests wait for that.
fn unfinished_words() -> String {
    format!(
        "deliveries.work = ?1 AND read_at IS NOT NULL AND handled_at IS NULL AND (({IS_TOLD_TO_BUILDER})
         OR ({} AND EXISTS (SELECT 1 FROM works WHERE project = ?1 AND removed_at IS NULL)))",
        is_word()
    )
}

pub(crate) fn has_unfinished_words(connection: &Connection, work: i64) -> Result<bool> {
    let sql = format!("SELECT EXISTS (SELECT 1 FROM deliveries WHERE {})", unfinished_words());
    Ok(connection.query_row(&sql, [work], |row| row.get(0))?)
}

pub(crate) fn repeat_unfinished_words(connection: &Connection, work: i64) -> Result<()> {
    let sql = format!("UPDATE deliveries SET read_at = NULL, wake_count = 0 WHERE {}", unfinished_words());
    connection.execute(&sql, [work])?;
    Ok(())
}

/// The agent has to decide what becomes of those that wait for a closed one.
pub(crate) fn tell_dependents(connection: &Connection, closed: &PullKey, now: i64) -> Result<()> {
    let sql = "SELECT pulls.repo, pulls.number FROM pull_needs JOIN pulls USING (repo, number)
               WHERE needs_repo = ?1 AND needs_number = ?2 AND is_open";
    let waiting: Vec<PullKey> = connection
        .prepare(sql)?
        .query_map(params![closed.repo, closed.number], |row| Ok(PullKey { repo: row.get(0)?, number: row.get(1)? }))?
        .collect::<rusqlite::Result<_>>()?;
    waiting.iter().try_for_each(|pull| delivery::resume(connection, pull, now))
}

/// The registered spelling of a pull request of the work.
pub(crate) fn own_pull(connection: &Connection, work: i64, pull: &PullKey) -> Result<PullKey> {
    let sql = "SELECT repo, number FROM pulls WHERE work = ?1 AND repo = ?2 COLLATE NOCASE AND number = ?3";
    connection
        .query_row(sql, params![work, pull.repo, pull.number], |row| {
            Ok(PullKey { repo: row.get(0)?, number: row.get(1)? })
        })
        .optional()?
        .with_context(|| format!("{pull} does not belong to this work"))
}

fn set_order(connection: &Connection, work: i64, pull: &PullKey, after: &[PullKey]) -> Result<()> {
    let pull = own_pull(connection, work, pull)?;
    connection.execute("DELETE FROM pull_needs WHERE repo = ?1 AND number = ?2", params![pull.repo, pull.number])?;
    for needed in after {
        let needed = own_pull(connection, work, needed)?;
        let is_circle: bool = connection.query_row(
            "WITH RECURSIVE earlier (repo, number) AS (
                 SELECT ?1, ?2
                 UNION SELECT needs_repo, needs_number FROM pull_needs JOIN earlier USING (repo, number)
             ) SELECT count(*) > 0 FROM earlier WHERE repo = ?3 AND number = ?4",
            params![needed.repo, needed.number, pull.repo, pull.number],
            |row| row.get(0),
        )?;
        if is_circle {
            bail!("{needed} waits for {pull} already");
        }
        let will_not_merge: bool = connection.query_row(
            "SELECT done = 'pull' AND (NOT is_open OR is_ended) FROM pulls WHERE repo = ?1 AND number = ?2",
            params![needed.repo, needed.number],
            |row| row.get(0),
        )?;
        if will_not_merge {
            bail!("{needed} was closed or stopped before its merge, so {pull} would wait forever. Use ask first");
        }
        connection.execute(
            "INSERT OR IGNORE INTO pull_needs (repo, number, needs_repo, needs_number) VALUES (?1, ?2, ?3, ?4)",
            params![pull.repo, pull.number, needed.repo, needed.number],
        )?;
    }
    Ok(())
}

impl Ledger {
    /// Adds a work that starts from a goal and tickets, without a project.
    pub fn add_build(
        &mut self,
        name: &str,
        goal: &str,
        tickets: &[String],
        reach: Step,
        author: Author,
        now: i64,
    ) -> Result<i64> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO works (name, created_at, kind, goal, goal_by, phase, reach) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![name, now, WorkKind::Build, goal, author, Phase::Build, reach],
        )?;
        let work = transaction.last_insert_rowid();
        for ticket in tickets {
            projects::link_ticket(&transaction, work, ticket)?;
        }
        transaction.commit()?;
        Ok(work)
    }

    /// Starts the build of a project without a question. Its pull requests go as far as the user chose for all that
    /// begins like this. `background` is the first thing that its agent reads.
    pub fn start_unasked_build(&mut self, project: i64, plan: &BuildPlan, background: &str, now: i64) -> Result<i64> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_unbuilt(&transaction, project)?;
        // The answer may change what is built. That of a draft or a permission does not, and a lesson is never open.
        let open: Vec<String> = transaction
            .prepare(
                "SELECT id FROM questions WHERE work = ?1 AND state = 'open' AND kind NOT IN ('send', 'permission')
                 ORDER BY id",
            )?
            .query_map([project], |row| Ok(row.get::<_, i64>(0)?.to_string()))?
            .collect::<rusqlite::Result<_>>()?;
        if !open.is_empty() {
            bail!("the user has not answered the questions {} yet. Build after the answers", open.join(", "));
        }
        if is_held_back(&transaction, project)? {
            bail!(
                "the user said not to start yet, or removed the last build. Only their answer starts one now. Use --ask"
            );
        }
        let build = start_build(&transaction, project, plan, range::of_new_build(&transaction, project)?, now)?;
        transaction.execute("UPDATE works SET is_start_notified = 0 WHERE id = ?1", [build])?;
        transaction.execute(
            "INSERT INTO deliveries (source_id, work, kind, detail, created_at, sender, is_spec_change)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
            params![
                format!("started:{build}"),
                build,
                serde_json::to_string(&DeliveryKind::Told)?,
                format!("実装を始めてください。フォルダは {}。{background}", plan.cwd),
                now,
                project
            ],
        )?;
        transaction.commit()?;
        Ok(build)
    }

    /// The builds that started without a question and that the user has not heard about.
    pub fn started_builds(&self) -> Result<Vec<StartedBuild>> {
        let mut statement = self.connection.prepare(
            "SELECT works.id, projects.id, projects.name, works.reach,
                 (SELECT cwd FROM sessions WHERE work = works.id ORDER BY id DESC LIMIT 1)
             FROM works JOIN works AS projects ON projects.id = works.project
             WHERE works.is_start_notified = 0 AND works.removed_at IS NULL AND works.closed_at IS NULL ORDER BY works.id",
        )?;
        let builds = statement.query_map([], |row| {
            Ok(StartedBuild {
                build: row.get(0)?,
                project: row.get(1)?,
                name: row.get(2)?,
                reach: row.get(3)?,
                folder: PathBuf::from(row.get::<_, String>(4)?),
            })
        })?;
        Ok(builds.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_start_notified(&mut self, build: i64) -> Result<()> {
        self.connection.execute("UPDATE works SET is_start_notified = 1 WHERE id = ?1", [build])?;
        Ok(())
    }

    /// Asks the user whether the build of a project may start, and how far its pull requests go.
    pub fn ask_to_build(&mut self, project: i64, question: &NewQuestion, now: i64) -> Result<i64> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_unbuilt(&transaction, project)?;
        let is_asked: bool = transaction.query_row(
            "SELECT count(*) > 0 FROM questions WHERE work = ?1 AND kind = 'build' AND state = 'open'",
            [project],
            |row| row.get(0),
        )?;
        if is_asked {
            bail!("the user has not answered the last question about the build yet");
        }
        let id = questions::insert(&transaction, project, None, question, None, now)?;
        transaction.commit()?;
        Ok(id.expect("a question without a source is always new"))
    }

    /// The work that keeps the goal, the tickets and the notes: the project of a build, or the work itself.
    pub fn records_of(&self, work: i64) -> Result<i64> {
        Ok(project_of(&self.connection, work)?.unwrap_or(work))
    }

    /// Passes a message from the agent to that of any other work. The project has to say to its build whether it changes
    /// what is built, because that takes the word of the build about its pull requests back. Anything else only holds the
    /// merges until the turn ends in which the agent reads it, and the project may name the ones that it holds.
    pub fn tell(&mut self, session: i64, message: &Message, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let work: i64 = transaction
            .query_row("SELECT work FROM sessions WHERE id = ?1 AND ended_at IS NULL", [session], |row| row.get(0))
            .optional()?
            .context("the agent has ended")?;
        let own_build = build_of(&transaction, work)?;
        let receiver = match message.to {
            Some(receiver) => receiver,
            None => project_of(&transaction, work)?
                .or(own_build)
                .context("this work has neither a project nor a build to tell. Say which work with --to")?,
        };
        if receiver == work {
            bail!("work {work} is your own");
        }
        let is_removed: Option<bool> = transaction
            .query_row("SELECT removed_at IS NOT NULL FROM works WHERE id = ?1", [receiver], |row| row.get(0))
            .optional()?;
        match is_removed {
            None => bail!("there is no work {receiver}"),
            Some(true) => bail!("work {receiver} was removed"),
            Some(false) => {}
        }
        if closing::is_closed(&transaction, receiver)? {
            bail!("the user has ended work {receiver} in the app, so nobody reads it. Only they can let it go on");
        }
        let has_agent: bool = transaction.query_row(
            "SELECT count(*) > 0 FROM sessions WHERE work = ?1 AND ended_at IS NULL",
            [receiver],
            |row| row.get(0),
        )?;
        if !has_agent {
            bail!("nobody would read it, because work {receiver} has no agent. Use ask");
        }
        let is_spec_change = if own_build == Some(receiver) {
            message.is_spec_change.context(NO_SPEC_CHANGE)?
        } else if message.is_spec_change == Some(true) {
            bail!(
                "only the agent of a project changes what its own build builds, so \"is_spec_change\" cannot be true. \
                 Tell the agent of that project instead"
            )
        } else {
            false
        };
        if message.stops.is_some() && own_build != Some(receiver) {
            bail!("only the agent of a project says with --stops which pull requests wait, and only to its own build");
        }
        let stops = message.stops.as_ref().and_then(Option::as_deref);
        if is_spec_change && stops.is_some() {
            bail!(
                "a change of what is built stops all pull requests of the build, so --stops can only be all. Leave it \
                 out, or say \"is_spec_change\": false if none of the pull requests under way changes"
            );
        }
        let stops = questions::names_of_stops(&transaction, receiver, stops)?;
        transaction.execute(
            "INSERT INTO deliveries
                 (source_id, work, kind, detail, created_at, sender, is_spec_change, user_request, stops)
             SELECT 'told:' || (ifnull(max(id), 0) + 1), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 FROM deliveries",
            params![
                receiver,
                serde_json::to_string(&DeliveryKind::Told)?,
                message.text,
                now,
                work,
                is_spec_change,
                message.user_request,
                stops
            ],
        )?;
        if is_spec_change {
            delivery::take_ready_back(&transaction, receiver, None)?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn instruct(
        &mut self,
        work: i64,
        text: &str,
        pictures: &[Vec<u8>],
        id: &str,
        now: i64,
    ) -> Result<Result<(), Refused>> {
        self.instruct_with(work, &Instruction { text, pictures, ..Instruction::default() }, id, now)
    }

    /// Hands the words and pictures of the user to the agent of a work, as they are. Only the app may call this. `id` is
    /// the same when the page sends the same words again, because it did not hear whether they arrived.
    pub fn instruct_with(
        &mut self,
        work: i64,
        instruction: &Instruction,
        id: &str,
        now: i64,
    ) -> Result<Result<(), Refused>> {
        let Instruction { text, quote, part, pictures, topic } = *instruction;
        if text.trim().is_empty() && pictures.is_empty() {
            return Ok(Err(Refused::Invalid("文がありません")));
        }
        if id.is_empty() {
            return Ok(Err(Refused::Invalid("指示の番号がありません")));
        }
        if let Some(reason) = pictures::problem(pictures) {
            return Ok(Err(Refused::Invalid(reason)));
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if closing::is_closed(&transaction, work)? {
            return Ok(Err(Refused::Invalid("この案件は終えたので、送れません")));
        }
        let found: Option<(WorkKind, Option<i64>, bool, bool)> = transaction
            .query_row(
                "SELECT kind, project, removed_at IS NOT NULL,
                     EXISTS (SELECT 1 FROM sessions WHERE work = works.id AND ended_at IS NULL)
                 FROM works WHERE id = ?1",
                [work],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let refusal = match found {
            None | Some((_, _, true, _)) => Some("この仕事はありません"),
            Some((WorkKind::Build, Some(_), ..)) => Some("実装への指示は、案件のエージェントに送ってください"),
            Some((_, _, _, false)) => Some("この仕事にはエージェントがいないので、送れません"),
            Some(_) => None,
        };
        if let Some(reason) = refusal {
            return Ok(Err(Refused::Invalid(reason)));
        }
        if let Some(reason) = quotes::mismatch(&transaction, quotes::Home::Work(work), quote, part)? {
            return Ok(Err(Refused::Invalid(reason)));
        }
        let source_id = format!("{INSTRUCTION}{id}");
        // The same instruction has brought all that comes with it already.
        let sql = "SELECT EXISTS (SELECT 1 FROM deliveries WHERE source_id = ?1)";
        if transaction.query_row(sql, [&source_id], |row| row.get(0))? {
            return Ok(Ok(()));
        }
        let topic = match topic {
            None => topics::begin(&transaction, work, text, now)?,
            Some(topic) => match topics::find(&transaction, work, topic)? {
                Some(topic) => topic,
                None => return Ok(Err(Refused::Invalid("このスレッドはありません"))),
            },
        };
        let quote = quote.map(serde_json::to_string).transpose()?;
        transaction.execute(
            "INSERT INTO deliveries
                 (source_id, work, kind, detail, created_at, is_from_user, is_spec_change, user_request, quote, topic)
             VALUES (?1, ?2, ?3, '', ?4, 1, 0, ?5, ?6, ?7)",
            params![source_id, work, serde_json::to_string(&DeliveryKind::Told)?, now, text, quote, topic],
        )?;
        if let Some(part) = part {
            pictures::add_part_to_delivery(&transaction, &source_id, part, now)?;
        }
        pictures::add_to_delivery(&transaction, &source_id, pictures, now)?;
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// What the agents were told, the latest first, whether they have read it or not.
    pub fn told(&self) -> Result<Vec<Told>> {
        told_among(&self.connection, "SELECT id FROM deliveries WHERE kind = '\"told\"'", [])
    }

    /// The turn of the agent has ended. Its subagents may still run for long, and what they do has nothing to do with what
    /// somebody told the agent. The agent of a project finishes with everything at once, in `finish_news`.
    pub fn finish_told(&mut self, session: i64, now: i64) -> Result<()> {
        let sql = format!(
            "UPDATE deliveries SET handled_at = ?2 WHERE read_at IS NOT NULL AND handled_at IS NULL
             AND work = (SELECT work FROM sessions WHERE id = ?1 AND ended_at IS NULL) AND {IS_TOLD_TO_BUILDER}"
        );
        self.connection.execute(&sql, [session, now])?;
        pass(&self.connection, session)
    }

    /// Gives the free places to the tasks that wait for one.
    pub fn hand_out_places(&mut self, limit: usize, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        hand_out(&transaction, limit, None, now)?;
        transaction.commit()?;
        Ok(())
    }

    /// Fails with the reason why the task has to wait.
    pub fn start_task(&mut self, session: i64, task: i64, limit: usize, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found: Option<(TaskState, String, Option<Site>)> = transaction
            .query_row(
                &format!(
                    "SELECT state, paths, {SITE} FROM tasks JOIN sessions ON sessions.work = tasks.work
                         JOIN works ON works.id = tasks.work LEFT JOIN workspaces ON workspaces.work = tasks.work
                     WHERE tasks.id = ?1 AND sessions.id = ?2 AND ended_at IS NULL AND kind = ?3"
                ),
                params![task, session, WorkKind::Build],
                |row| Ok((row.get(0)?, row.get(1)?, workspace::site(row, 2)?)),
            )
            .optional()?;
        let (state, paths, site) = found.context("this build has no such task")?;
        if pause::is_stopped(&transaction) {
            bail!("the user has stopped everything. End the turn. News arrives when it goes on");
        }
        if matches!(state, TaskState::Running | TaskState::Done) {
            bail!("the task is running or done already");
        }
        let earlier: Vec<String> = transaction
            .prepare(
                "SELECT needs || ' (' || title || ')' FROM task_needs JOIN tasks ON tasks.id = needs
                 WHERE task = ?1 AND state <> ?2 ORDER BY needs",
            )?
            .query_map(params![task, TaskState::Done], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if !earlier.is_empty() {
            bail!("these tasks have to end first: {}", earlier.join(", "));
        }
        // Those that have waited longer come first, also before the next task of the build that made the room.
        let sql =
            "UPDATE tasks SET has_passed = 0, place = ifnull(place, (SELECT ifnull(max(place), 0) + 1 FROM tasks))
                   WHERE id = ?1";
        transaction.execute(sql, [task])?;
        let (occupants, running) = hand_out(&transaction, limit, Some(task), now)?;
        if !occupants.iter().any(|other| other.id == task) {
            let own = Occupant { id: task, title: String::new(), paths: paths_of(site.as_ref(), &paths)? };
            let sql = "SELECT count(*) FROM tasks WHERE place < (SELECT place FROM tasks WHERE id = ?1)";
            let ahead: i64 = transaction.query_row(sql, [task], |row| row.get(0))?;
            transaction.commit()?;
            let reason = match occupants.iter().position(|other| other.shares_files_with(&own)) {
                Some(at) if at < running => {
                    let Occupant { id, title, .. } = &occupants[at];
                    format!("the running task {id} ({title}) changes the same files")
                }
                Some(at) => {
                    let Occupant { id, title, .. } = &occupants[at];
                    format!("the task {id} ({title}) changes the same files and is about to start")
                }
                None => {
                    let kept = occupants.len() - running;
                    format!("{running} tasks run already, {kept} are about to start, and no more than {limit} may")
                }
            };
            bail!(
                "{reason}. The task is in the line, with {ahead} ahead of it. News of the kind resume comes when it is its turn, so do not try again before"
            );
        }
        transaction.execute(
            "UPDATE tasks SET state = ?2, updated_at = ?3, place = NULL, kept_by = NULL, question = NULL WHERE id = ?1",
            params![task, TaskState::Running, now],
        )?;
        waits::clear(&transaction, task)?;
        transaction.commit()?;
        Ok(())
    }

    /// Ends a build without a pull request: it changed nothing, or its repository allows merges on the local main.
    pub fn finish(&mut self, session: i64, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let work = own_build(&transaction, session)?;
        let pull: Option<String> = transaction
            .query_row("SELECT repo || '#' || number FROM pulls WHERE work = ?1", [work], |row| row.get(0))
            .optional()?;
        if let Some(pull) = pull {
            bail!("the work has the pull request {pull}, and ends with its last step");
        }
        let tasks: Vec<(String, TaskState)> = transaction
            .prepare("SELECT id || ' (' || title || ')', state FROM tasks WHERE work = ?1 ORDER BY id")?
            .query_map([work], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if tasks.is_empty() {
            bail!("the work has no task. Add what was done with \"task add\" first");
        }
        let open: Vec<&str> =
            tasks.iter().filter(|(_, state)| *state != TaskState::Done).map(|(task, _)| task.as_str()).collect();
        if !open.is_empty() {
            bail!("these tasks are not done: {}", open.join(", "));
        }
        transaction.execute("UPDATE works SET finished_at = ?2, wake_at = NULL WHERE id = ?1", [work, now])?;
        // An unread one would wake the agent, or open its tab again, for a work that has ended.
        transaction.execute(
            "UPDATE deliveries SET read_at = ?2 WHERE work = ?1 AND read_at IS NULL AND kind = ?3",
            params![work, now, serde_json::to_string(&DeliveryKind::Resume)?],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Wakes the agent at that time, to look again at what it waits for. Until then the hourly wake stays away.
    pub fn wake_build_at(&mut self, session: i64, at: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let work = own_build(&transaction, session)?;
        if let Some(pull) = delivery::unsettled_pull(&transaction, work)? {
            bail!("{pull} is open or has steps left. Use \"pr later\" for it");
        }
        if !is_unfinished(&transaction, work)? {
            bail!("the work has ended. Add a task for what is left to do first");
        }
        transaction.execute("UPDATE works SET wake_at = ?2 WHERE id = ?1", [work, at])?;
        transaction.commit()?;
        Ok(())
    }

    /// Adds a pull request of a build. It goes as far as the user chose for its tasks or the build, unless `new` says less.
    pub fn add_build_pull(
        &mut self,
        session: i64,
        new: &NewPull,
        created_at: &str,
        after: &[PullKey],
        tasks: &[i64],
    ) -> Result<()> {
        let work = self.work_of(session)?;
        if let Some(ticket) = &new.ticket {
            self.require_ticket(work, ticket)?;
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let chosen = delivery::chosen_reach(&transaction, work)?;
        let chosen = chosen.context("only a build can add a pull request without --like")?;
        let (chosen, by) = reach::reach_of_new(&transaction, work, &new.pull, tasks, chosen)?;
        delivery::require_newer(&transaction, work, &new.pull, created_at)?;
        let reach = chosen.min(new.reach);
        insert_pull(&transaction, work, &NewPull { reach, by, ..new.clone() })?;
        if by == reach::ReachBy::Work {
            range::note_new(&transaction, work, &new.pull, reach, new.reach)?;
        }
        set_order(&transaction, work, &new.pull, after)?;
        history::set_tasks(&transaction, work, &new.pull, tasks)?;
        transaction.commit()?;
        Ok(())
    }

    /// How far the pull requests go that the build makes from now on.
    pub fn set_build_reach(&mut self, build: i64, reach: Step) -> Result<()> {
        let sql =
            "UPDATE works SET reach = ?2 WHERE id = ?1 AND kind = ?3 AND removed_at IS NULL AND closed_at IS NULL";
        if self.connection.execute(sql, params![build, reach, WorkKind::Build])? == 0 {
            bail!("no build {build}");
        }
        range::forget_narrowing(&self.connection, build)
    }

    /// Replaces what the pull request waits for.
    pub fn set_pull_order(&mut self, session: i64, pull: &PullKey, after: &[PullKey]) -> Result<()> {
        let work = self.work_of(session)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_order(&transaction, work, pull, after)?;
        transaction.commit()?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;

    use super::*;
    use crate::ledger::tests::{ledger, pull, status};
    use crate::ledger::{CheckState, PullState, PullStatus};
    use crate::projects::{NewTask, TaskChange};
    use crate::questions::{Answer, BUILD_TO_QA, PromptAnswer, about_build};

    /// A project with the ticket DEMO-1, its build in "/w/app", and the sessions of both.
    pub(crate) fn building() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger) = ledger();
        let project = ledger.add_project("Exports", "Everyone", &["DEMO-1".into()], Author::User, 1).unwrap();
        let session = ledger.add_session(project, Path::new("/w/app"), 1).unwrap();
        let builder = start(&mut ledger, project);
        (directory, ledger, session, builder)
    }

    fn start(ledger: &mut Ledger, project: i64) -> i64 {
        let question = about_build(BuildPlan { cwd: "/w/app".into() }, "Decided".into(), String::new());
        let question = ledger.ask_to_build(project, &question, 1).unwrap();
        let yes = Answer::Prompts(vec![PromptAnswer { choices: vec![BUILD_TO_QA.into()], text: String::new() }]);
        ledger.answer(question, &yes, 1).unwrap().unwrap();
        let session = ledger.sessions().unwrap().pop().unwrap().id;
        ledger.read_inbox(session, 1).unwrap();
        session
    }

    /// A build that belongs to no project, and its session.
    pub(crate) fn alone(reach: Step) -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.add_build("Filter", "Users can filter", &["DEMO-2".into()], reach, Author::User, 1).unwrap();
        let session = ledger.add_session(work, Path::new("/w/app"), 1).unwrap();
        (directory, ledger, work, session)
    }

    fn message(text: &str, is_spec_change: Option<bool>) -> Message {
        Message { text: text.into(), is_spec_change, ..Message::default() }
    }

    fn reasons(ledger: &mut Ledger, session: i64) -> Vec<String> {
        ledger.read_inbox(session, 3).unwrap().into_iter().map(|one| one.detail).collect()
    }

    #[test]
    fn build_of_a_project_is_named_from_the_start() {
        let (_directory, ledger, _, _) = building();
        let names: Vec<String> = ledger.board().unwrap().into_iter().map(|work| work.name).collect();
        assert_eq!(names, ["Exports", "実装: Exports"]);
    }

    #[test]
    fn work_from_a_ticket_starts_without_a_pull() {
        let (_directory, mut ledger, work, session) = alone(Step::Merge);
        let about = ledger.board().unwrap().remove(0).about;
        assert_eq!((about.kind, about.project, about.reach), (WorkKind::Build, None, Some(Step::Merge)));
        assert_eq!(
            (about.goal.as_str(), about.tickets.as_slice()),
            ("Users can filter", ["DEMO-2".to_string()].as_slice())
        );
        assert!(about.is_unfinished);
        assert_eq!(reasons(&mut ledger, session), ["新しい仕事。目標とチケットを読んで始める"]);
        ledger.restart_session(session, 4).unwrap();
        assert_eq!(reasons(&mut ledger, session), ["前のエージェントのタブが閉じた。残っている作業を続ける"]);
        let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(1), Some("DEMO-2".into())) };
        ledger.add_build_pull(session, &new, "2999-01-01T00:00:00Z", &[], &[]).unwrap();
        assert_eq!(ledger.board().unwrap()[0].pulls[0].reach, Step::Merge);
        assert!(!ledger.is_unfinished(work).unwrap(), "the pull request has steps of its own");
    }

    #[test]
    fn changed_files_need_a_pull_and_research_does_not() {
        for (paths, is_unfinished) in [(&["web"][..], true), (&[][..], false)] {
            let (_directory, mut ledger, work, session) = alone(Step::Qa);
            reasons(&mut ledger, session);
            let task = task(&mut ledger, session, &[], paths);
            assert!(ledger.is_unfinished(work).unwrap());
            ledger.start_task(session, task, 2, 3).unwrap();
            ledger.set_task(work, task, TaskState::Done, None, 4).unwrap();
            assert_eq!(ledger.is_unfinished(work).unwrap(), is_unfinished, "{paths:?}");
            ledger.restart_session(session, 5).unwrap();
            assert_eq!(!reasons(&mut ledger, session).is_empty(), is_unfinished, "{paths:?}");
        }
    }

    #[test]
    fn work_from_a_ticket_has_nobody_to_tell() {
        let (_directory, mut ledger, _, session) = alone(Step::Qa);
        assert!(ledger.tell(session, &message("Hello", None), 2).is_err());
    }

    fn task(ledger: &mut Ledger, session: i64, after: &[i64], paths: &[&str]) -> i64 {
        let work = ledger.work_of(session).unwrap();
        let paths = paths.iter().map(|path| path.to_string()).collect();
        let new = NewTask { title: "Task".into(), after: after.to_vec(), paths: Some(paths), ..NewTask::default() };
        ledger.add_task(work, &new, 2).unwrap()
    }

    fn refusal(ledger: &mut Ledger, session: i64, task: i64) -> String {
        ledger.start_task(session, task, 2, 3).unwrap_err().to_string()
    }

    #[test]
    fn task_starts_after_those_that_it_needs() {
        let (_directory, mut ledger, _, session) = building();
        let first = task(&mut ledger, session, &[], &["src/api"]);
        let second = task(&mut ledger, session, &[first], &["web"]);
        assert!(refusal(&mut ledger, session, second).contains("end first: 1 (Task)"));
        ledger.start_task(session, first, 2, 3).unwrap();
        assert!(refusal(&mut ledger, session, second).contains("end first"));
        let work = ledger.work_of(session).unwrap();
        ledger.set_task(work, first, TaskState::Done, None, 4).unwrap();
        ledger.start_task(session, second, 2, 5).unwrap();
        let foreign = NewTask { title: "Task".into(), after: vec![99], paths: Some(vec![]), ..NewTask::default() };
        assert!(ledger.add_task(work, &foreign, 5).is_err());
    }

    #[test]
    fn tasks_that_change_the_same_files_run_one_after_the_other() {
        for (one, other, is_free) in [
            ("src/api", "src/api/list.rs", false),
            ("src/api/list.rs", "./src/API/", false),
            ("../app/src", "src/api", false),
            (".", "web", false),
            ("src/api", "src/api2", true),
            ("src", "../infra/src", true),
        ] {
            let (_directory, mut ledger, _, session) = building();
            let [first, second] = [one, other].map(|path| task(&mut ledger, session, &[], &[path]));
            ledger.start_task(session, first, 9, 3).unwrap();
            assert_eq!(ledger.start_task(session, second, 9, 3).is_ok(), is_free, "{one} {other}");
        }
    }

    #[test]
    fn builds_share_the_limit_and_give_it_back() {
        let (_directory, mut ledger, _, session) = building();
        let project = ledger.add_project("Other", "Everyone", &[], Author::User, 1).unwrap();
        // The agent of a project notes what it does, which takes no place.
        let noted = NewTask { title: "Ask".into(), state: TaskState::Running, ..NewTask::default() };
        ledger.add_task(project, &noted, 1).unwrap();
        let other = start(&mut ledger, project);
        let tasks = ["a", "b", "c"].map(|path| task(&mut ledger, session, &[], &[path]));
        let last = task(&mut ledger, other, &[], &["d"]);
        ledger.start_task(session, tasks[0], 2, 3).unwrap();
        ledger.start_task(session, tasks[1], 2, 3).unwrap();
        assert!(refusal(&mut ledger, other, last).contains("no more than 2"));
        let build = ledger.work_of(session).unwrap();
        assert!(ledger.has_task(build).unwrap());
        ledger.restart_session(session, 4).unwrap();
        assert!(!ledger.has_task(build).unwrap());
        ledger.start_task(other, last, 2, 5).unwrap();
        assert!(ledger.start_task(session, last, 9, 5).is_err(), "the task of another build");
    }

    #[test]
    fn only_a_start_makes_a_task_of_a_build_run() {
        let (_directory, mut ledger, _, session) = building();
        let build = ledger.work_of(session).unwrap();
        let running =
            NewTask { title: "Task".into(), state: TaskState::Running, paths: Some(vec![]), ..NewTask::default() };
        assert!(ledger.add_task(build, &running, 2).is_err());
        assert!(ledger.add_task(build, &NewTask { paths: None, state: TaskState::Stopped, ..running }, 2).is_err());
        let task = task(&mut ledger, session, &[], &[]);
        assert!(ledger.set_task(build, task, TaskState::Running, None, 3).is_err());
        ledger.set_task(build, task, TaskState::Stopped, Some("Later"), 3).unwrap();
    }

    #[test]
    fn note_of_a_running_task_changes_without_giving_up_its_place() {
        let (_directory, mut ledger, _, session) = building();
        let build = ledger.work_of(session).unwrap();
        let running = task(&mut ledger, session, &[], &["src"]);
        ledger.start_task(session, running, 1, 2).unwrap();
        let single = ledger.add_build("Filter", "Filter", &[], Step::Qa, Author::User, 1).unwrap();
        let other = ledger.add_session(single, Path::new("/w/app"), 1).unwrap();
        let refused = task(&mut ledger, other, &[], &["src"]);
        assert!(ledger.start_task(other, refused, 1, 2).is_err());
        ledger.read_inbox(other, 2).unwrap();

        ledger.set_task(build, running, TaskState::Running, Some("CI runs"), LONG_TASK_MS).unwrap();
        let (state, note): (TaskState, String) = ledger
            .connection
            .query_row("SELECT state, note FROM tasks WHERE id = ?1", [running], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        assert_eq!((state, note.as_str()), (TaskState::Running, "CI runs"));
        ledger.hand_out_places(1, 3).unwrap();
        assert!(resumed(&mut ledger, other).is_empty(), "no place is free");
        assert!(ledger.start_task(other, refused, 1, 3).is_err());
        ask_about_long_tasks(&ledger.connection, LONG_TASK_MS + 3).unwrap();
        assert!(resumed(&mut ledger, session).is_empty(), "it counts from the change");

        ledger.set_task(build, running, TaskState::Stopped, None, LONG_TASK_MS + 4).unwrap();
        ledger.hand_out_places(1, LONG_TASK_MS + 4).unwrap();
        assert_eq!(resumed(&mut ledger, other).len(), 1);
        assert!(ledger.set_task(build, running, TaskState::Running, None, LONG_TASK_MS + 5).is_err());
    }

    #[test]
    fn agents_of_a_project_and_its_build_tell_each_other() {
        let (_directory, mut ledger, session, builder) = building();
        ledger.read_inbox(session, 2).unwrap();
        ledger.tell(session, &message("72 hours", Some(true)), 3).unwrap();
        ledger.tell(session, &message("from now", Some(false)), 3).unwrap();
        ledger.tell(builder, &message("Which order?", None), 3).unwrap();
        assert!(ledger.unread(builder).unwrap().unwrap().needs_agent);
        let texts = |ledger: &mut Ledger, session| -> Vec<String> {
            ledger.read_inbox(session, 4).unwrap().into_iter().map(|one| one.detail).collect()
        };
        assert_eq!(texts(&mut ledger, builder), ["72 hours", "from now"]);
        assert_eq!(texts(&mut ledger, session), ["Which order?"]);
        let single = ledger.add_work("Label", 1).unwrap();
        let single = ledger.add_session(single, Path::new("/tmp"), 1).unwrap();
        assert!(ledger.tell(single, &message("Hello", None), 5).is_err());
        ledger.end_session(builder, 6).unwrap();
        assert!(ledger.tell(session, &message("Anybody?", Some(false)), 7).is_err());
    }

    fn green() -> PullStatus {
        status("a", &[("unit", CheckState::Passed)])
    }

    pub(crate) fn add(ledger: &mut Ledger, session: i64, number: u32, after: &[PullKey]) -> Result<()> {
        let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(number), None) };
        ledger.add_build_pull(session, &new, "2999-01-01T00:00:00Z", after, &[])
    }

    /// Long after everybody has read what they got.
    const LATER: i64 = 60 * 60_000;

    fn can_merge(ledger: &mut Ledger, number: u32) -> bool {
        can_merge_at(ledger, number, LATER)
    }

    fn can_merge_at(ledger: &mut Ledger, number: u32, now: i64) -> bool {
        ledger.move_on(&pull(number), Some(&green()), &green(), &[], now).unwrap()
    }

    #[test]
    fn later_pull_merges_after_the_earlier_one() {
        let (_directory, mut ledger, project, session) = building();
        handle(&mut ledger, project);
        add(&mut ledger, session, 1, &[]).unwrap();
        add(&mut ledger, session, 2, &[pull(1)]).unwrap();
        for number in [1, 2] {
            ledger.save_status(&pull(number), &green(), &[], 3).unwrap();
            ledger.set_ready(session, &pull(number), "a").unwrap();
        }
        assert!(!can_merge(&mut ledger, 2));
        let card = |ledger: &Ledger| ledger.board().unwrap().remove(1).pulls.remove(1);
        assert_eq!(card(&ledger).after, [pull(1).to_string()]);
        assert_eq!(card(&ledger).merge_block, Some(delivery::Block::After));
        assert!(can_merge(&mut ledger, 1));
        let merged = PullStatus { state: PullState::Merged, ..green() };
        ledger.move_on(&pull(1), Some(&green()), &merged, &[], 6).unwrap();
        assert!(can_merge(&mut ledger, 2));
        assert!(card(&ledger).after.is_empty());
        // What somebody wrote to the project may change what is built.
        let sql =
            "INSERT INTO deliveries (source_id, work, kind, detail, created_at) VALUES ('x', 1, '\"event\"', '', 7)";
        ledger.connection.execute(sql, []).unwrap();
        assert!(!can_merge(&mut ledger, 2));
    }

    #[test]
    fn closed_pull_wakes_the_agent_for_those_that_wait() {
        let (_directory, mut ledger, _, session) = building();
        add(&mut ledger, session, 1, &[]).unwrap();
        add(&mut ledger, session, 2, &[pull(1)]).unwrap();
        assert!(add(&mut ledger, session, 3, &[pull(9)]).is_err(), "unknown");
        assert!(ledger.set_pull_order(session, &pull(1), &[pull(2)]).is_err(), "a circle");
        ledger.save_status(&pull(2), &green(), &[], 3).unwrap();
        let closed = PullStatus { state: PullState::Closed, ..green() };
        ledger.move_on(&pull(1), None, &closed, &[], 4).unwrap();
        let news = ledger.read_inbox(session, 5).unwrap();
        assert_eq!((news[0].kind, news[0].pull.clone()), (DeliveryKind::Resume, Some(pull(2))));
        assert!(!can_merge(&mut ledger, 2));
        ledger.set_pull_order(session, &pull(2), &[]).unwrap();
        ledger.set_ready(session, &pull(2), "a").unwrap();
        let project = ledger.sessions().unwrap()[0].id;
        handle(&mut ledger, project);
        assert!(can_merge(&mut ledger, 2));
    }

    #[test]
    fn pull_of_a_build_stays_within_what_the_user_chose() {
        let (_directory, mut ledger, _, session) = building();
        let dates = "2999-01-01T00:00:00Z";
        let new = |number, reach, ticket: &str| NewPull { reach, ..NewPull::new(pull(number), Some(ticket.into())) };
        assert!(ledger.add_build_pull(session, &new(1, Step::Qa, "DEMO-9"), dates, &[], &[]).is_err());
        // The agent of the project added it.
        ledger.link_ticket(1, "DEMO-8").unwrap();
        ledger.require_ticket(ledger.work_of(session).unwrap(), "DEMO-8").unwrap();
        ledger.add_build_pull(session, &new(1, Step::Merge, "DEMO-1"), dates, &[], &[]).unwrap();
        assert_eq!(ledger.board().unwrap()[1].pulls[0].reach, Step::Merge);
        let named = ledger.unlink_ticket(1, "DEMO-1").unwrap_err().to_string();
        assert!(named.contains(&pull(1).to_string()), "{named}");
        ledger.connection.execute("UPDATE works SET reach = 'pull' WHERE id = 2", []).unwrap();
        ledger.add_build_pull(session, &new(2, Step::Qa, "DEMO-1"), dates, &[], &[]).unwrap();
        assert_eq!(ledger.board().unwrap()[1].pulls[1].reach, Step::Pull);
        let single = ledger.add_work("Label", 1).unwrap();
        let single = ledger.add_session(single, Path::new("/tmp"), 1).unwrap();
        assert!(ledger.add_build_pull(single, &NewPull::new(pull(3), None), dates, &[], &[]).is_err());
    }

    fn question() -> NewQuestion {
        let about = about_build(BuildPlan { cwd: "/w/app".into() }, "Decided".into(), String::new());
        NewQuestion { kind: questions::QuestionKind::Question, build: None, ..about }
    }

    fn answer_the_project(ledger: &mut Ledger, now: i64) {
        let asked = ledger.ask(1, &question(), None, now).unwrap().unwrap();
        let yes = Answer::Prompts(vec![PromptAnswer { choices: vec![BUILD_TO_QA.into()], text: String::new() }]);
        ledger.answer(asked, &yes, now).unwrap().unwrap();
    }

    fn make_ready(ledger: &mut Ledger, session: i64, number: u32) {
        ledger.save_status(&pull(number), &green(), &[], 3).unwrap();
        ledger.set_ready(session, &pull(number), "a").unwrap();
    }

    fn resumed(ledger: &mut Ledger, session: i64) -> Vec<Option<PullKey>> {
        let news = ledger.read_inbox(session, 9).unwrap();
        news.into_iter().filter(|one| one.kind == DeliveryKind::Resume).map(|one| one.pull).collect()
    }

    /// The agent reads its news and ends the turn.
    pub(crate) fn handle(ledger: &mut Ledger, session: i64) {
        ledger.read_inbox(session, 2).unwrap();
        ledger.finish_news(session, 2).unwrap();
    }

    /// A project that has nothing to read, and its build with the ready pull requests 1 and 2.
    fn ready_to_merge() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger, project, session) = building();
        handle(&mut ledger, project);
        for number in [1, 2] {
            add(&mut ledger, session, number, &[]).unwrap();
            make_ready(&mut ledger, session, number);
        }
        assert_eq!(merging(&mut ledger), [true, true]);
        (directory, ledger, project, session)
    }

    fn merging(ledger: &mut Ledger) -> [bool; 2] {
        [1, 2].map(|number| can_merge(ledger, number))
    }

    #[test]
    fn words_for_the_project_stop_the_merge_until_the_turn_of_its_agent_ends() {
        let (_directory, mut ledger, project, _) = ready_to_merge();
        answer_the_project(&mut ledger, 7);
        assert!(!can_merge(&mut ledger, 1), "unread");
        assert_eq!(ledger.board().unwrap()[1].pulls[0].merge_block, Some(delivery::Block::Project));
        ledger.read_inbox(project, 8).unwrap();
        assert!(!can_merge_at(&mut ledger, 1, 100 * LATER), "no time is long enough");
        assert_eq!(ledger.begin_merge(&pull(1), Some(&green()), &green(), 0, LATER).unwrap(), None);
        ledger.finish_news(project, 9).unwrap();
        assert_eq!(merging(&mut ledger), [true, true], "at once, and the build says nothing again");
    }

    #[test]
    fn build_looks_again_after_the_project_told_it_something() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        answer_the_project(&mut ledger, 7);
        ledger.read_inbox(project, 8).unwrap();
        ledger.tell(project, &message("72 hours", Some(true)), 8).unwrap();
        ledger.finish_news(project, 9).unwrap();
        assert_eq!(merging(&mut ledger), [false, false]);
        ledger.read_inbox(session, 10).unwrap();
        ledger.set_ready(session, &pull(1), "a").unwrap();
        assert_eq!(merging(&mut ledger), [false, false], "the turn goes on");
        ledger.finish_told(session, 11).unwrap();
        assert_eq!(merging(&mut ledger), [true, false]);
        assert_eq!(ledger.board().unwrap()[1].pulls[1].merge_block, Some(delivery::Block::NotReady));
    }

    #[test]
    fn news_for_the_build_holds_the_merges_only_until_its_turn_ends() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        ledger.tell(project, &message("Beta is out", Some(false)), 7).unwrap();
        assert_eq!(merging(&mut ledger), [false, false], "unread");
        assert_eq!(ledger.board().unwrap()[1].pulls[0].merge_block, Some(delivery::Block::Told));
        assert!(ledger.set_ready(session, &pull(1), "a").is_err(), "unread");
        ledger.finish_told(session, 8).unwrap();
        assert_eq!(merging(&mut ledger), [false, false], "a turn that ends without reading settles nothing");
        ledger.read_inbox(session, 9).unwrap();
        assert!(!can_merge_at(&mut ledger, 1, 100 * LATER), "no time is long enough");
        assert_eq!(ledger.begin_merge(&pull(1), Some(&green()), &green(), 0, LATER).unwrap(), None);
        ledger.finish_told(session, 10).unwrap();
        assert_eq!(merging(&mut ledger), [true, true], "nobody has to say again that they are ready");
    }

    #[test]
    fn stop_keeps_the_news_of_a_turn_that_it_cut_off() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        handle(&mut ledger, session);
        ledger.tell(project, &message("Beta is out", Some(false)), 7).unwrap();
        let told = ledger.read_inbox(session, 8).unwrap();
        assert!(!ledger.cut_off(session).unwrap());
        ledger.stop_all(9).unwrap();
        ledger.stop_all(10).unwrap();
        assert!(ledger.cut_off(session).unwrap() && ledger.is_cut(session).unwrap());
        assert!(!ledger.is_cut(project).unwrap());
        let stopped = ledger.stopped().unwrap().unwrap();
        assert_eq!((stopped.at, stopped.next.agents.len()), (9, 1));
        assert!(ledger.go_on(stopped.round - 1, 11).unwrap().is_err(), "a page that shows an earlier stop");
        ledger.go_on(stopped.round, 11).unwrap().unwrap();
        assert_eq!((ledger.stopped().unwrap(), ledger.is_cut(session).unwrap()), (None, false));
        assert_eq!(merging(&mut ledger), [false, false], "the agent has not dealt with the message");
        let again = ledger.read_inbox(session, 12).unwrap();
        let kinds: Vec<DeliveryKind> = again.iter().map(|one| one.kind).collect();
        assert_eq!((again[0].id, kinds), (told[0].id, vec![DeliveryKind::Told, DeliveryKind::Resume]));
        assert_eq!(ledger.read_inbox(project, 12).unwrap(), [], "it was not in the middle of anything");
        ledger.finish_told(session, 13).unwrap();
        assert_eq!(merging(&mut ledger), [true, true]);
    }

    #[test]
    fn stop_outlives_the_service_and_the_news_comes_once() {
        let (directory, mut ledger, project, session) = ready_to_merge();
        ledger.stop_all(7).unwrap();
        ledger.tell(project, &message("Beta is out", Some(false)), 8).unwrap();
        drop(ledger);
        let mut ledger = Ledger::open(&directory.path().join("data/test.db")).unwrap();
        let stopped = ledger.stopped().unwrap().unwrap();
        assert_eq!((stopped.at, stopped.next.news), (7, 1));
        ledger.go_on(stopped.round, 9).unwrap().unwrap();
        assert_eq!(ledger.read_inbox(session, 10).unwrap().len(), 1);
        assert_eq!(ledger.read_inbox(session, 11).unwrap(), []);
    }

    #[test]
    fn stop_shows_what_would_merge_and_merges_nothing() {
        let (_directory, mut ledger, ..) = ready_to_merge();
        ledger.stop_all(9).unwrap();
        assert_eq!(merging(&mut ledger), [false, false]);
        assert_eq!(ledger.board().unwrap()[1].pulls[0].merge_block, Some(delivery::Block::Stopped));
        assert_eq!(ledger.stopped().unwrap().unwrap().next.merges, [pull(1), pull(2)]);
        let round = ledger.round().unwrap();
        assert_eq!(ledger.begin_merge(&pull(1), Some(&green()), &green(), round, LATER).unwrap(), None);
        ledger.go_on(round, 10).unwrap().unwrap();
        assert_eq!(ledger.begin_merge(&pull(1), Some(&green()), &green(), round, LATER).unwrap(), None, "too old");
        let now = ledger.round().unwrap();
        assert!(ledger.begin_merge(&pull(1), Some(&green()), &green(), now, LATER).unwrap().is_some());
    }

    #[test]
    fn nothing_moves_when_nobody_can_tell_whether_it_may() {
        let (_directory, mut ledger, _, session) = ready_to_merge();
        ledger.connection.execute("DELETE FROM pause", []).unwrap();
        assert!(ledger.is_stopped());
        assert_eq!(merging(&mut ledger), [false, false]);
        assert!(ledger.begin_merge(&pull(1), Some(&green()), &green(), 0, LATER).is_ok_and(|method| method.is_none()));
        assert!(ledger.cut_off(session).is_err(), "the guard refuses");
    }

    #[test]
    fn stop_gives_no_place_and_keeps_the_line() {
        let (_directory, mut ledger, _, session) = building();
        let new = |title: &str| NewTask { title: title.into(), paths: Some(vec!["src".into()]), ..NewTask::default() };
        let tasks = ["Sort", "Filter"]
            .map(|title| ledger.add_task(ledger.sessions().unwrap()[1].work, &new(title), 2).unwrap());
        ledger.start_task(session, tasks[0], 4, 3).unwrap();
        assert!(ledger.start_task(session, tasks[1], 4, 3).is_err(), "both change the same files");
        ledger.stop_all(4).unwrap();
        ledger.connection.execute("UPDATE tasks SET state = 'done' WHERE id = ?1", [tasks[0]]).unwrap();
        ledger.hand_out_places(4, 5).unwrap();
        assert!(ledger.start_task(session, tasks[1], 4, 5).is_err());
        assert_eq!(ledger.read_inbox(session, 6).unwrap(), []);
        assert_eq!(ledger.stopped().unwrap().unwrap().next.tasks, 1);
        ledger.go_on(ledger.round().unwrap(), 7).unwrap().unwrap();
        ledger.hand_out_places(4, 8).unwrap();
        assert_eq!(ledger.read_inbox(session, 9).unwrap().len(), 1);
        ledger.start_task(session, tasks[1], 4, 9).unwrap();
    }

    #[test]
    fn project_names_the_pulls_that_its_message_stops() {
        for (is_spec_change, stops, wanted, shown) in [
            (false, None, [false, false], json!("all")),
            (false, Some(None), [false, false], json!("all")),
            (false, Some(Some(vec![pull(2)])), [true, false], json!([pull(2).to_string()])),
            (
                false,
                Some(Some(vec![pull(1), pull(2)])),
                [false, false],
                json!([pull(1).to_string(), pull(2).to_string()]),
            ),
            (false, Some(Some(vec![])), [true, true], json!([])),
            (true, None, [false, false], json!("all")),
            (true, Some(None), [false, false], json!("all")),
        ] {
            let (_directory, mut ledger, project, session) = ready_to_merge();
            let told = Message { stops: stops.clone(), ..message("Beta is out", Some(is_spec_change)) };
            ledger.tell(project, &told, 7).unwrap();
            assert_eq!(merging(&mut ledger), wanted, "unread: {is_spec_change} {stops:?}");
            assert_eq!(ledger.told().unwrap()[0].stopped_pulls, Some(shown));
            assert_eq!(ledger.read_inbox(session, 8).unwrap().len(), 1);
            assert_eq!(merging(&mut ledger), wanted, "the turn goes on: {is_spec_change} {stops:?}");
            ledger.finish_told(session, 9).unwrap();
            let is_ready = !is_spec_change;
            assert_eq!(merging(&mut ledger), [is_ready, is_ready], "{is_spec_change} {stops:?}");
        }
    }

    #[test]
    fn pull_outside_of_a_message_still_waits_for_other_reasons() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        let none = || Message { stops: Some(Some(vec![])), ..message("Beta is out", Some(false)) };
        ledger.tell(project, &Message { stops: Some(Some(vec![pull(1)])), ..none() }, 7).unwrap();
        ledger.tell(project, &none(), 7).unwrap();
        assert_eq!(merging(&mut ledger), [false, true], "the earlier message");
        ledger.read_inbox(session, 8).unwrap();
        ledger.finish_told(session, 9).unwrap();
        let asked = ledger.ask(1, &question(), None, 10).unwrap().unwrap();
        ledger.set_stops(project, asked, Some(&[pull(2)])).unwrap();
        ledger.tell(project, &none(), 11).unwrap();
        assert_eq!(merging(&mut ledger), [true, false], "the question");
    }

    #[test]
    fn stops_that_mean_nothing_are_refused_and_nothing_is_sent() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        let other = ledger.add_work("Label", 1).unwrap();
        ledger.add_session(other, Path::new("/w"), 1).unwrap();
        for (sender, to, is_spec_change, stops, reason) in [
            (project, None, Some(true), Some(vec![]), "all pull requests"),
            (project, None, Some(true), Some(vec![pull(1)]), "all pull requests"),
            (project, Some(other), None, Some(vec![]), "only to its own build"),
            (project, Some(other), None, None, "only to its own build"),
            (session, None, None, Some(vec![pull(1)]), "only to its own build"),
            (project, None, Some(false), Some(vec![pull(1), pull(9)]), "does not belong"),
        ] {
            let told = Message { to, stops: Some(stops), ..message("Beta is out", is_spec_change) };
            let refused = ledger.tell(sender, &told, 7).unwrap_err().to_string();
            assert!(refused.contains(reason), "{refused}");
        }
        assert!(ledger.told().unwrap().is_empty());
        assert_eq!(merging(&mut ledger), [true, true]);
    }

    #[test]
    fn next_agent_of_the_build_is_told_again() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        let work = ledger.work_of(session).unwrap();
        assert!(!ledger.has_task(work).unwrap());
        ledger.tell(project, &message("Beta is out", Some(false)), 7).unwrap();
        ledger.read_inbox(session, 8).unwrap();
        assert!(ledger.has_task(work).unwrap(), "a closed tab opens again");
        ledger.restart_session(session, 9).unwrap();
        assert_eq!(merging(&mut ledger), [false, false]);
        let news = ledger.read_inbox(session, 10).unwrap();
        assert_eq!(news.iter().map(|one| one.detail.as_str()).collect::<Vec<_>>(), ["Beta is out"]);
        ledger.finish_told(session, 11).unwrap();
        assert_eq!(merging(&mut ledger), [true, true]);
        assert!(!ledger.has_task(work).unwrap());
    }

    #[test]
    fn project_is_told_without_a_stop_only_by_its_own_build() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        ledger.tell(session, &message("It is merged", None), 7).unwrap();
        assert_eq!(merging(&mut ledger), [true, true]);
        ledger.read_inbox(project, 8).unwrap();
        assert!(!ledger.has_task(1).unwrap());
        let other = ledger.add_work("Label", 8).unwrap();
        let other = ledger.add_session(other, Path::new("/w"), 8).unwrap();
        ledger.tell(other, &Message { to: Some(1), ..message("Sort by date", None) }, 9).unwrap();
        assert_eq!(merging(&mut ledger), [false, false], "unread");
        ledger.read_inbox(project, 10).unwrap();
        ledger.finish_told(project, 11).unwrap();
        assert_eq!(merging(&mut ledger), [false, false], "something runs in the background");
        assert!(ledger.has_task(1).unwrap());
        ledger.finish_news(project, 12).unwrap();
        assert_eq!(merging(&mut ledger), [true, true]);
    }

    #[test]
    fn project_says_whether_it_changes_what_is_built() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        let refused = ledger.tell(project, &message("72 hours", None), 7).unwrap_err().to_string();
        assert!(
            refused.contains("\"is_spec_change\": true") && refused.contains("\"is_spec_change\": false"),
            "{refused}"
        );
        assert!(ledger.tell(session, &message("72 hours", Some(true)), 7).is_err(), "a build changes no specification");
        assert_eq!(merging(&mut ledger), [true, true], "what was refused stops nothing");
        ledger.tell(session, &message("Which order?", Some(false)), 7).unwrap();
        ledger.tell(project, &message("72 hours", Some(true)), 7).unwrap();
        ledger.tell(project, &message("Beta is out", Some(false)), 7).unwrap();
        ledger.read_inbox(session, 8).unwrap();
        let told = ledger.told().unwrap();
        let latest_first: Vec<_> = told.iter().map(|one| (one.text.as_str(), one.is_spec_change)).collect();
        let wanted = [("Beta is out", Some(false)), ("72 hours", Some(true)), ("Which order?", Some(false))];
        assert_eq!(latest_first, wanted, "they stay after they were read");
    }

    #[test]
    fn every_agent_tells_every_other_one_and_is_named() {
        let (_directory, mut ledger, project, builder) = building();
        let mut agents = vec![(1, project, Role::Project), (2, builder, Role::Build)];
        let single = ledger.add_work("Label", 1).unwrap();
        let alone = ledger.add_build("Filter", "Filter", &[], Step::Qa, Author::User, 1).unwrap();
        let other = ledger.add_project("Search", "Everyone", &[], Author::User, 1).unwrap();
        for (work, role) in [(single, Role::Single), (alone, Role::Single), (other, Role::Project)] {
            agents.push((work, ledger.add_session(work, Path::new("/w"), 1).unwrap(), role));
        }
        let concierge = ledger.start_concierge(1).unwrap();
        agents.push((concierge, ledger.add_session(concierge, Path::new("/w"), 1).unwrap(), Role::Concierge));
        for &(sender, session, role) in &agents {
            for &(receiver, _, _) in &agents {
                let is_own_build = (sender, receiver) == (1, 2);
                let to = |is_spec_change| Message { to: Some(receiver), ..message("Hello", is_spec_change) };
                let is_allowed = ledger.tell(session, &to(None), 2).is_ok();
                assert_eq!(is_allowed, sender != receiver && !is_own_build, "{sender} to {receiver}");
                let is_allowed = ledger.tell(session, &to(Some(true)), 2).is_ok();
                assert_eq!(is_allowed, is_own_build, "{sender} to {receiver}");
                if sender == receiver {
                    continue;
                }
                ledger.tell(session, &to(Some(false)), 2).unwrap();
                let told = ledger.told().unwrap().remove(0);
                let named = told.sender.unwrap();
                assert_eq!((told.work, named.work, named.role), (receiver, sender, role));
            }
        }
        for (_, session, _) in agents.into_iter().skip(2) {
            let refused = ledger.tell(session, &message("Hello", None), 3).unwrap_err().to_string();
            assert!(refused.contains("--to"), "{refused}");
        }
    }

    #[test]
    fn instruction_of_the_user_arrives_as_it_is_and_holds_the_merges() {
        let (_directory, mut ledger, project, builder) = building();
        add(&mut ledger, builder, 1, &[]).unwrap();
        ledger.read_inbox(project, 2).unwrap();
        ledger.finish_news(project, 2).unwrap();
        assert!(!is_project_unsettled(&ledger.connection, &pull(1)).unwrap());

        let text = "  Show the `skipped` rows.\n\n- \"all\" of them  ";
        for _ in 0..2 {
            ledger.instruct(1, text, &[], "a", 3).unwrap().unwrap();
        }
        let told = ledger.told().unwrap();
        assert_eq!(told.len(), 1, "the same one again");
        assert_eq!((told[0].user_request.as_deref(), told[0].text.as_str()), (Some(text), ""));
        assert!(told[0].is_from_user && told[0].sender.is_none() && !told[0].is_read);
        assert!(is_project_unsettled(&ledger.connection, &pull(1)).unwrap());
        assert_eq!(ledger.read_inbox(project, 4).unwrap()[0].kind, DeliveryKind::Told);
        assert!(ledger.told().unwrap()[0].is_read);
        assert!(is_project_unsettled(&ledger.connection, &pull(1)).unwrap(), "the turn goes on");
        ledger.finish_news(project, 5).unwrap();
        assert!(!is_project_unsettled(&ledger.connection, &pull(1)).unwrap());
        // Agents have no way to look like the user.
        ledger.tell(builder, &message("Hello", None), 5).unwrap();
        let told = ledger.told().unwrap().remove(0);
        assert!(!told.is_from_user && told.sender.is_some());
    }

    #[test]
    fn instruction_reaches_every_agent_but_that_of_a_project_build() {
        let (_directory, mut ledger, _, _) = building();
        let single = ledger.add_work("Label", 1).unwrap();
        ledger.add_pull(single, &pull(7), None).unwrap();
        let alone = ledger.add_build("Filter", "Filter", &[], Step::Qa, Author::User, 1).unwrap();
        let concierge = ledger.start_concierge(1).unwrap();
        let idle = ledger.add_work("Idle", 1).unwrap();
        for work in [single, alone, concierge] {
            ledger.add_session(work, Path::new("/w"), 1).unwrap();
        }
        for (work, is_sent) in
            [(1, true), (single, true), (alone, true), (concierge, true), (2, false), (idle, false), (99, false)]
        {
            assert_eq!(ledger.instruct(work, "Sort", &[], &work.to_string(), 2).unwrap().is_ok(), is_sent, "{work}");
        }
        assert!(is_told(&ledger.connection, &pull(7)).unwrap());
        assert!(ledger.instruct(1, " \n", &[], "b", 2).unwrap().is_err());
        assert_eq!(ledger.told().unwrap().len(), 4);
    }

    #[test]
    fn message_without_a_reader_is_refused_with_the_reason() {
        let (_directory, mut ledger, project, _) = building();
        let idle = ledger.add_work("Idle", 1).unwrap();
        let removed = ledger.add_work("Removed", 1).unwrap();
        ledger.add_session(removed, Path::new("/w"), 1).unwrap();
        ledger.remove_work(removed, 2).unwrap();
        for (to, reason) in [(1, "your own"), (99, "there is no work"), (removed, "was removed"), (idle, "no agent")] {
            let refused = ledger.tell(project, &Message { to: Some(to), ..message("Hello", None) }, 3).unwrap_err();
            assert!(refused.to_string().contains(reason), "{refused}");
        }
        assert!(ledger.told().unwrap().is_empty());
    }

    #[test]
    fn sender_is_named_after_its_work_is_gone() {
        let (_directory, mut ledger, _, _) = building();
        let gone = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(gone, Path::new("/w"), 1).unwrap();
        let request = Some(" Sort by date\n".to_string());
        let asked = Message { to: Some(1), user_request: request.clone(), ..message("Please", None) };
        ledger.tell(session, &asked, 2).unwrap();
        ledger.remove_work(gone, 3).unwrap();
        let told = ledger.told().unwrap().remove(0);
        assert_eq!(told.sender.unwrap().name, "Label");
        assert_eq!(told.user_request, request, "word for word");
    }

    #[test]
    fn agent_takes_its_own_word_back() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        assert!(ledger.take_ready(project, &pull(1)).is_err(), "it belongs to the build");
        ledger.take_ready(session, &pull(1)).unwrap();
        assert_eq!(merging(&mut ledger), [false, true]);
        ledger.take_ready(session, &pull(1)).unwrap();
        ledger.set_ready(session, &pull(1), "a").unwrap();
        assert_eq!(merging(&mut ledger), [true, true]);
        ledger.save_status(&pull(1), &PullStatus { state: PullState::Merged, ..green() }, &[], 9).unwrap();
        assert!(ledger.take_ready(session, &pull(1)).is_err(), "it is too late");
    }

    #[test]
    fn next_agent_of_the_project_reads_again_what_the_last_one_did_not_finish() {
        let (_directory, mut ledger, project, _) = ready_to_merge();
        let work = ledger.work_of(project).unwrap();
        answer_the_project(&mut ledger, 7);
        assert!(!ledger.has_task(work).unwrap(), "unread news wakes the agent already");
        ledger.read_inbox(project, 8).unwrap();
        assert!(ledger.has_task(work).unwrap());
        ledger.restart_session(project, 9).unwrap();
        assert!(!can_merge(&mut ledger, 1));
        let news = ledger.read_inbox(project, 10).unwrap();
        assert_eq!(news.iter().map(|one| one.kind).collect::<Vec<_>>(), [DeliveryKind::Answered]);
        assert!(!can_merge(&mut ledger, 1));
        ledger.finish_news(project, 11).unwrap();
        assert!(can_merge(&mut ledger, 1));
        assert!(!ledger.has_task(work).unwrap());
        ledger.restart_session(project, 12).unwrap();
        assert!(ledger.read_inbox(project, 13).unwrap().is_empty());
    }

    #[test]
    fn question_of_the_project_stops_the_pulls_that_it_names() {
        let (_directory, mut ledger, project, session) = ready_to_merge();
        let asked = ledger.ask(1, &question(), None, 7).unwrap().unwrap();
        assert_eq!(merging(&mut ledger), [false, false], "nobody said what it is about");
        ledger.set_stops(project, asked, Some(&[pull(1)])).unwrap();
        assert_eq!(merging(&mut ledger), [false, true]);
        ledger.comment(asked, "Which one?", None, 8).unwrap().unwrap();
        assert_eq!(merging(&mut ledger), [false, true]);
        handle(&mut ledger, project);
        assert_eq!(merging(&mut ledger), [false, true], "still open");
        ledger.set_stops(project, asked, Some(&[])).unwrap();
        assert_eq!(merging(&mut ledger), [true, true]);
        ledger.set_stops(project, asked, None).unwrap();
        assert_eq!(merging(&mut ledger), [false, false]);

        ledger.set_stops(project, asked, Some(&[pull(2)])).unwrap();
        let yes = Answer::Prompts(vec![PromptAnswer { choices: vec![BUILD_TO_QA.into()], text: String::new() }]);
        ledger.answer(asked, &yes, 9).unwrap().unwrap();
        assert_eq!(merging(&mut ledger), [true, false], "the answer is about the same ones");
        handle(&mut ledger, project);
        assert_eq!(merging(&mut ledger), [true, true]);

        // A wrong name would let the right one merge.
        assert!(ledger.set_stops(project, asked, Some(&[pull(9)])).is_err());
        assert!(ledger.set_stops(session, asked, Some(&[])).is_err(), "the question of another work");
    }

    #[test]
    fn question_of_a_build_stops_the_pulls_that_it_names() {
        let yes = Answer::Prompts(vec![PromptAnswer { choices: vec![BUILD_TO_QA.into()], text: String::new() }]);
        let (_directory, of_project, _, builder) = ready_to_merge();
        let (_other_directory, mut single, _, agent) = alone(Step::Qa);
        for number in [1, 2] {
            add(&mut single, agent, number, &[]).unwrap();
            make_ready(&mut single, agent, number);
        }
        for (mut ledger, session) in [(of_project, builder), (single, agent)] {
            let work = ledger.work_of(session).unwrap();
            assert_eq!(merging(&mut ledger), [true, true]);
            for (stops, is_merging) in [
                (Some(vec![]), [true, true]),
                (Some(vec![pull(2)]), [true, false]),
                (Some(vec![pull(1), pull(2)]), [false, false]),
                (None, [false, false]),
            ] {
                let asked = ledger.ask(work, &question(), None, 7).unwrap().unwrap();
                assert_eq!(merging(&mut ledger), [false, false], "nobody said what it is about");
                ledger.set_stops(session, asked, stops.as_deref()).unwrap();
                assert_eq!(merging(&mut ledger), is_merging, "{stops:?}");
                let shown = ledger.question(asked).unwrap().unwrap().content.pull;
                assert_eq!(shown, stops.as_ref().and_then(|stops| (stops.len() == 1).then(|| stops[0].clone())));
                ledger.answer(asked, &yes, 8).unwrap().unwrap();
                assert_eq!(merging(&mut ledger), is_merging, "the others are still ready: {stops:?}");
                ledger.read_inbox(session, 9).unwrap();
                for number in [1, 2] {
                    make_ready(&mut ledger, session, number);
                }
            }
            let asked = ledger.ask(work, &question(), None, 9).unwrap().unwrap();
            assert!(ledger.set_stops(session, asked, Some(&[pull(9)])).is_err(), "a wrong name");
        }
    }

    #[test]
    fn question_that_was_asked_about_one_pull_goes_on_to_stop_it() {
        let (_directory, mut ledger, _, session) = ready_to_merge();
        let about = NewQuestion { pull: Some(pull(1)), ..question() };
        let asked = ledger.ask(2, &about, None, 7).unwrap().unwrap();
        assert_eq!(merging(&mut ledger), [false, true]);
        ledger.set_stops(session, asked, None).unwrap();
        assert_eq!(merging(&mut ledger), [false, false], "all of them, not only the old one");
    }

    #[test]
    fn build_starts_without_a_question_and_goes_as_far_as_the_user_chose() {
        let (_directory, mut ledger) = ledger();
        let project = ledger.add_project("Exports", "Everyone", &["DEMO-1".into()], Author::User, 1).unwrap();
        ledger.add_session(project, Path::new("/w/app"), 1).unwrap();
        let plan = BuildPlan { cwd: "/w/app".into() };
        let begin = |ledger: &mut Ledger| ledger.start_unasked_build(project, &plan, "CSV is decided.", 2);
        let open = ledger.ask(project, &crate::questions::tests::sorting(), None, 1).unwrap().unwrap();
        assert!(begin(&mut ledger).unwrap_err().to_string().contains(&format!("questions {open} yet")));
        questions::close(&ledger.connection, open, 2).unwrap();
        // Neither of these waits for a decision about what is built.
        let draft = NewQuestion { kind: questions::QuestionKind::Send, ..crate::questions::tests::sorting() };
        ledger.ask(project, &draft, None, 1).unwrap().unwrap();
        let input = serde_json::from_str(include_str!("../tests/fixtures/hooks/permission.json")).unwrap();
        ledger.hold(1, &crate::hold::question(&input).unwrap(), 1).unwrap();
        let lesson = questions::about_lesson(questions::Depth::Must, "Order".into(), "By date".into(), String::new());
        ledger.ask(project, &lesson, None, 1).unwrap().unwrap();
        assert_eq!(ledger.first_reach().unwrap(), Step::Qa, "until the user chooses");
        ledger.set_first_reach(Step::Merge).unwrap();
        let build = begin(&mut ledger).unwrap();
        assert!(begin(&mut ledger).is_err(), "one build at a time");
        ledger.set_first_reach(Step::Dev).unwrap();

        let about = ledger.board().unwrap().remove(1).about;
        assert_eq!((about.project, about.reach, about.is_unasked), (Some(project), Some(Step::Merge), true));
        let session = ledger.sessions().unwrap().remove(1).id;
        let news = ledger.read_inbox(session, 3).unwrap();
        assert_eq!(news.len(), 1);
        assert_eq!((news[0].kind, news[0].detail.contains("CSV is decided.")), (DeliveryKind::Told, true));
        assert_eq!(ledger.told().unwrap()[0].sender.as_ref().unwrap().work, project);
        add(&mut ledger, session, 1, &[]).unwrap();
        assert_eq!(ledger.board().unwrap()[1].pulls[0].reach, Step::Merge, "a later choice leaves it alone");
        assert_eq!(
            ledger.started_builds().unwrap(),
            [StartedBuild { build, project, name: "Exports".into(), reach: Step::Merge, folder: "/w/app".into() }]
        );
        assert!(begin(&mut ledger).is_err());
        assert!(ledger.start_unasked_build(build, &plan, "a", 4).is_err(), "only a project has a build");
    }

    #[test]
    fn user_who_stopped_a_build_is_asked_before_the_next_one() {
        let plan = BuildPlan { cwd: "/w/app".into() };
        let answers =
            [(vec![questions::BUILD_LATER.to_string()], "", true), (vec![], "Yes, but keep the old format", false)];
        for (choices, text, is_refused) in answers {
            let (_directory, mut ledger) = ledger();
            let project = ledger.add_project("Exports", "Everyone", &[], Author::User, 1).unwrap();
            let question = about_build(plan.clone(), "Decided".into(), String::new());
            let question = ledger.ask_to_build(project, &question, 1).unwrap();
            let answer = Answer::Prompts(vec![PromptAnswer { choices, text: text.into() }]);
            ledger.answer(question, &answer, 2).unwrap().unwrap();
            assert_eq!(ledger.start_unasked_build(project, &plan, "a", 3).is_err(), is_refused, "{text:?}");
        }
        let (_directory, mut ledger) = ledger();
        let project = ledger.add_project("Exports", "Everyone", &[], Author::User, 1).unwrap();
        let build = ledger.start_unasked_build(project, &plan, "a", 1).unwrap();
        ledger.remove_work(build, 2).unwrap();
        assert!(ledger.start_unasked_build(project, &plan, "a", 3).is_err());
        let question = about_build(plan, "Decided".into(), String::new());
        assert!(ledger.ask_to_build(project, &question, 3).is_ok());
    }

    #[test]
    fn follow_up_pull_stays_within_what_the_user_chose() {
        let (_directory, mut ledger, _, session) = building();
        add(&mut ledger, session, 1, &[]).unwrap();
        ledger.connection.execute("UPDATE works SET reach = 'pull' WHERE id = 2", []).unwrap();
        ledger
            .add_pull_like(
                session,
                &pull(2),
                crate::last_step::LastStep::of_repository(Step::Qa),
                "2999-01-01T00:00:00Z",
                &pull(1),
                &[],
            )
            .unwrap();
        assert_eq!(ledger.board().unwrap()[1].pulls[1].reach, Step::Pull);
    }

    #[test]
    fn pull_never_waits_silently_for_one_that_will_not_merge() {
        let (_directory, mut ledger, _, session) = building();
        for number in [1, 2] {
            add(&mut ledger, session, number, &[]).unwrap();
        }
        let closed = PullStatus { state: PullState::Closed, ..green() };
        ledger.save_status(&pull(1), &closed, &[], 3).unwrap();
        ledger.move_on(&pull(1), None, &closed, &[], 4).unwrap();
        assert!(add(&mut ledger, session, 3, &[pull(1)]).is_err());
        assert!(ledger.set_pull_order(session, &pull(2), &[pull(1)]).is_err());
    }

    /// The build of a new project.
    fn another(ledger: &mut Ledger, name: &str) -> i64 {
        let project = ledger.add_project(name, "Everyone", &[], Author::User, 1).unwrap();
        start(ledger, project)
    }

    fn end(ledger: &mut Ledger, session: i64, task: i64) {
        let work = ledger.work_of(session).unwrap();
        ledger.set_task(work, task, TaskState::Done, None, 4).unwrap();
    }

    /// Whether the agent hears that one of its tasks may start. It reads that, and its turn goes on.
    fn is_called(ledger: &mut Ledger, session: i64, limit: usize) -> bool {
        ledger.hand_out_places(limit, 5).unwrap();
        !resumed(ledger, session).is_empty()
    }

    fn ahead(ledger: &Ledger, session: i64, task: i64) -> Option<i64> {
        let work = ledger.work_of(session).unwrap();
        let board = ledger.board().unwrap();
        let card = board.into_iter().find(|card| card.id == work).unwrap();
        card.about.tasks.into_iter().find(|one| one.id == task).unwrap().ahead
    }

    #[test]
    fn refused_tasks_start_in_their_order_and_before_the_next_one_of_a_busy_build() {
        let (_directory, mut ledger, _, busy) = building();
        let running = task(&mut ledger, busy, &[], &["a"]);
        let next = task(&mut ledger, busy, &[], &["b"]);
        ledger.start_task(busy, running, 1, 3).unwrap();
        let waiting: Vec<(i64, i64)> = ["c", "d"]
            .map(|path| {
                let session = another(&mut ledger, path);
                (session, task(&mut ledger, session, &[], &[path]))
            })
            .to_vec();
        let [(second, second_task), (third, third_task)] = waiting[..] else { unreachable!() };
        assert!(ledger.start_task(second, second_task, 1, 3).is_err());
        assert!(ledger.start_task(third, third_task, 1, 3).is_err());
        let refused = ledger.start_task(second, second_task, 1, 3).unwrap_err().to_string();
        assert!(refused.contains("0 ahead") && refused.contains("do not try again"), "{refused}");
        assert_eq!((ahead(&ledger, second, second_task), ahead(&ledger, third, third_task)), (Some(0), Some(1)));
        ledger.set_task(ledger.work_of(second).unwrap(), second_task, TaskState::Stopped, Some("Waits"), 3).unwrap();
        assert_eq!(ahead(&ledger, second, second_task), Some(0), "it keeps its place");

        end(&mut ledger, busy, running);
        // In the turn in which it made the room, before the service has looked.
        let refused = ledger.start_task(busy, next, 1, 4).unwrap_err().to_string();
        assert!(refused.contains("1 are about to start") && refused.contains("2 ahead"), "{refused}");
        assert!(!is_called(&mut ledger, third, 1) && !is_called(&mut ledger, busy, 1));
        assert!(ledger.start_task(third, third_task, 1, 5).is_err(), "the place is not for this one");
        assert!(is_called(&mut ledger, second, 1));
        let tasks: Vec<_> = ledger.board().unwrap().into_iter().flat_map(|work| work.about.tasks).collect();
        assert_eq!(tasks.iter().filter(|one| one.is_called).map(|one| one.id).collect::<Vec<_>>(), [second_task]);
        ledger.start_task(second, second_task, 1, 5).unwrap();
        assert_eq!(ahead(&ledger, second, second_task), None);

        end(&mut ledger, second, second_task);
        assert!(is_called(&mut ledger, third, 1) && !is_called(&mut ledger, busy, 1));
        ledger.start_task(third, third_task, 1, 5).unwrap();
        end(&mut ledger, third, third_task);
        assert!(is_called(&mut ledger, busy, 1));
        ledger.start_task(busy, next, 1, 5).unwrap();
    }

    #[test]
    fn task_that_cannot_start_yet_lets_the_next_one_go_and_keeps_its_place() {
        let (_directory, mut ledger, _, busy) = building();
        let [long, short] = ["a", "b"].map(|path| task(&mut ledger, busy, &[], &[path]));
        ledger.start_task(busy, long, 2, 3).unwrap();
        ledger.start_task(busy, short, 2, 3).unwrap();
        let (second, third) = (another(&mut ledger, "Second"), another(&mut ledger, "Third"));
        let blocked = task(&mut ledger, second, &[], &["a/b"]);
        let free = task(&mut ledger, third, &[], &["c"]);
        assert!(ledger.start_task(second, blocked, 2, 3).unwrap_err().to_string().contains("changes the same files"));
        assert!(ledger.start_task(third, free, 2, 3).is_err());
        end(&mut ledger, busy, short);
        assert!(!is_called(&mut ledger, second, 2) && is_called(&mut ledger, third, 2));
        ledger.start_task(third, free, 2, 5).unwrap();
        assert_eq!(ahead(&ledger, second, blocked), Some(0));
        end(&mut ledger, busy, long);
        assert!(is_called(&mut ledger, second, 2));
    }

    #[test]
    fn as_many_tasks_are_called_as_there_are_places() {
        let (_directory, mut ledger, _, busy) = building();
        let running = ["a", "b"].map(|path| task(&mut ledger, busy, &[], &[path]));
        for one in running {
            ledger.start_task(busy, one, 2, 3).unwrap();
        }
        let waiting = ["c", "d", "e"].map(|path| {
            let session = another(&mut ledger, path);
            let one = task(&mut ledger, session, &[], &[path]);
            assert!(ledger.start_task(session, one, 2, 3).is_err());
            session
        });
        for one in running {
            end(&mut ledger, busy, one);
        }
        assert_eq!(waiting.map(|session| is_called(&mut ledger, session, 2)), [true, true, false]);
        assert_eq!(waiting.map(|session| is_called(&mut ledger, session, 2)), [false; 3], "each is called once");
    }

    #[test]
    fn place_goes_on_when_the_agent_does_not_start_or_is_away() {
        let (_directory, mut ledger, _, busy) = building();
        let running = task(&mut ledger, busy, &[], &["a"]);
        ledger.start_task(busy, running, 1, 3).unwrap();
        let [first, second, third] = ["b", "c", "d"].map(|path| {
            let session = another(&mut ledger, path);
            let one = task(&mut ledger, session, &[], &[path]);
            assert!(ledger.start_task(session, one, 1, 3).is_err());
            (session, one)
        });
        end(&mut ledger, busy, running);
        ledger.hand_out_places(1, 5).unwrap();
        ledger.finish_told(first.0, 5).unwrap();
        assert!(!is_called(&mut ledger, second.0, 1), "the first one has not read it");
        assert!(is_called(&mut ledger, first.0, 1));
        ledger.finish_told(first.0, 6).unwrap();
        assert_eq!(ahead(&ledger, first.0, first.1), Some(2), "it is the last one now");

        // The agent of the second one does not answer any more, before it has read anything.
        ledger.hand_out_places(1, 7).unwrap();
        ledger.connection.execute("UPDATE sessions SET is_unresponsive = 1 WHERE id = ?1", [second.0]).unwrap();
        assert!(is_called(&mut ledger, third.0, 1));
        assert_eq!(ahead(&ledger, second.0, second.1), Some(0));
        ledger.end_session(third.0, 8).unwrap();
        ledger.hand_out_places(1, 8).unwrap();
        // Nobody else is there, and waking it after each turn would never end.
        assert!(!is_called(&mut ledger, first.0, 1));
        ledger.connection.execute("UPDATE sessions SET is_unresponsive = 0 WHERE id = ?1", [second.0]).unwrap();
        assert!(is_called(&mut ledger, second.0, 1), "it is back");
        ledger.start_task(second.0, second.1, 1, 9).unwrap();
        end(&mut ledger, second.0, second.1);
        assert!(is_called(&mut ledger, first.0, 1), "a task has ended since");
    }

    #[test]
    fn place_goes_on_when_the_agent_waits_for_the_end_of_a_limit() {
        let (_directory, mut ledger, _, busy) = building();
        let running = task(&mut ledger, busy, &[], &["a"]);
        ledger.start_task(busy, running, 1, 3).unwrap();
        let [first, second] = ["b", "c"].map(|path| {
            let session = another(&mut ledger, path);
            let one = task(&mut ledger, session, &[], &[path]);
            assert!(ledger.start_task(session, one, 1, 3).is_err());
            session
        });
        ledger.stop_at_limit(first, 4).unwrap();
        end(&mut ledger, busy, running);
        assert!(is_called(&mut ledger, second, 1));
        assert!(!is_called(&mut ledger, first, 1));
    }

    #[test]
    fn task_leaves_the_line_when_it_waits_for_the_user_or_ends() {
        let (_directory, mut ledger, _, busy) = building();
        let running = task(&mut ledger, busy, &[], &["a"]);
        ledger.start_task(busy, running, 1, 3).unwrap();
        let session = another(&mut ledger, "Other");
        let work = ledger.work_of(session).unwrap();
        let one = task(&mut ledger, session, &[], &["b"]);
        let question = ledger.ask(work, &question(), None, 3).unwrap().unwrap();
        for is_done in [false, true] {
            assert!(ledger.start_task(session, one, 1, 3).is_err());
            assert_eq!(ahead(&ledger, session, one), Some(0));
            if is_done {
                ledger.set_task(work, one, TaskState::Done, None, 4).unwrap();
            } else {
                ledger.wait_for_answer(work, one, question, None, 4).unwrap();
            }
            assert_eq!(ahead(&ledger, session, one), None);
        }
    }

    #[test]
    fn end_of_an_agent_or_a_work_makes_room() {
        let (_directory, mut ledger, _, session) = building();
        let other = another(&mut ledger, "Other");
        for end in [Ledger::restart_session as fn(&mut Ledger, i64, i64) -> Result<()>, |ledger, session, now| {
            let work = ledger.work_of(session)?;
            ledger.remove_work(work, now)
        }] {
            let next = task(&mut ledger, session, &[], &["a"]);
            ledger.start_task(session, next, 1, 5).unwrap();
            let waiting = task(&mut ledger, other, &[], &["b"]);
            assert!(ledger.start_task(other, waiting, 1, 5).is_err());
            assert!(!is_called(&mut ledger, other, 1));
            end(&mut ledger, session, 6).unwrap();
            assert!(is_called(&mut ledger, other, 1));
            ledger.start_task(other, waiting, 1, 7).unwrap();
            let work = ledger.work_of(other).unwrap();
            ledger.set_task(work, waiting, TaskState::Done, None, 8).unwrap();
        }
    }

    #[test]
    fn new_agent_hears_again_that_its_task_may_start() {
        let (_directory, mut ledger, _, busy) = building();
        let running = task(&mut ledger, busy, &[], &["a"]);
        ledger.start_task(busy, running, 1, 3).unwrap();
        let other = another(&mut ledger, "Other");
        let waiting = task(&mut ledger, other, &[], &["b"]);
        assert!(ledger.start_task(other, waiting, 1, 3).is_err());
        end(&mut ledger, busy, running);
        assert!(is_called(&mut ledger, other, 1));
        ledger.restart_session(other, 6).unwrap();
        ledger.read_inbox(other, 6).unwrap();
        assert!(is_called(&mut ledger, other, 1));
        ledger.start_task(other, waiting, 1, 7).unwrap();
    }

    #[test]
    fn agent_that_ends_before_it_reads_its_turn_is_given_up() {
        let (_directory, mut ledger, _, busy) = building();
        let running = task(&mut ledger, busy, &[], &["a"]);
        ledger.start_task(busy, running, 1, 3).unwrap();
        let [first, second] = ["b", "c"].map(|path| {
            let session = another(&mut ledger, path);
            let one = task(&mut ledger, session, &[], &[path]);
            assert!(ledger.start_task(session, one, 1, 3).is_err());
            session
        });
        end(&mut ledger, busy, running);
        for now in [5, 6] {
            ledger.hand_out_places(1, now).unwrap();
            assert!(ledger.may_wake(first).unwrap());
            ledger.restart_session(first, now).unwrap();
            ledger.count_wake(first).unwrap();
        }
        ledger.hand_out_places(1, 7).unwrap();
        assert!(!ledger.may_wake(first).unwrap(), "it would open its tab forever");
        assert!(!is_called(&mut ledger, second, 1));
        ledger.mark_unresponsive(first).unwrap();
        assert!(is_called(&mut ledger, second, 1));
    }

    #[test]
    fn update_puts_the_refused_tasks_in_a_line_by_their_age() {
        let (directory, mut ledger, _, session) = building();
        let tasks = [1, 2, 3].map(|_| task(&mut ledger, session, &[], &[]));
        ledger
            .connection
            .execute_batch(
                &[
                    crate::last_step::UNDO,
                    crate::waits::UNDO,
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
                    crate::subagents::UNDO,
                    crate::history::UNDO,
                ]
                .concat(),
            )
            .unwrap();
        ledger
            .connection
            .execute_batch(
                "ALTER TABLE tasks ADD COLUMN is_refused INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE tasks DROP COLUMN place;
                 ALTER TABLE tasks DROP COLUMN kept_by;
                 ALTER TABLE tasks DROP COLUMN has_passed;
                 UPDATE tasks SET is_refused = 1, updated_at = 10 - id WHERE id <> 2;
                 ALTER TABLE deliveries DROP COLUMN is_purged;
                 ALTER TABLE documents DROP COLUMN is_purged;
                 ALTER TABLE works DROP COLUMN closed_at;
                 ALTER TABLE sessions DROP COLUMN closing;
                 PRAGMA user_version = 24;",
            )
            .unwrap();
        drop(ledger);
        let ledger = Ledger::open(&directory.path().join("data/test.db")).unwrap();
        assert_eq!(tasks.map(|one| ahead(&ledger, session, one)), [Some(1), None, Some(0)]);
    }

    #[test]
    fn task_that_changed_nothing_needs_no_pull() {
        let (_directory, mut ledger, work, session) = alone(Step::Qa);
        let task = task(&mut ledger, session, &[], &["web"]);
        ledger.start_task(session, task, 2, 3).unwrap();
        assert!(ledger.finish_unchanged(work + 1, task, None, 4).is_err());
        ledger.finish_unchanged(work, task, Some("Fixed on main already"), 4).unwrap();
        assert!(!ledger.is_unfinished(work).unwrap());
    }

    /// Adds a task that changes a file, and ends it.
    fn done_task(ledger: &mut Ledger, session: i64) -> i64 {
        let work = ledger.work_of(session).unwrap();
        let task = task(ledger, session, &[], &["web"]);
        ledger.set_task(work, task, TaskState::Done, None, 3).unwrap();
        task
    }

    #[test]
    fn work_ends_without_a_pull_when_its_agent_says_so() {
        let (_directory, mut ledger, _, builder) = building();
        let (_other_directory, mut other, _, alone) = alone(Step::Qa);
        for (ledger, session) in [(&mut ledger, builder), (&mut other, alone)] {
            let work = ledger.work_of(session).unwrap();
            done_task(ledger, session);
            assert!(ledger.is_unfinished(work).unwrap());
            ledger.finish(session, 4).unwrap();
            assert!(!ledger.is_unfinished(work).unwrap());
        }
    }

    #[test]
    fn finish_says_what_is_missing() {
        let refusal = |ledger: &mut Ledger, session| ledger.finish(session, 4).unwrap_err().to_string();
        let (_directory, mut ledger, project, builder) = building();
        assert!(refusal(&mut ledger, project).contains("only a build"));
        assert!(refusal(&mut ledger, builder).contains("no task"));
        let open = task(&mut ledger, builder, &[], &["web"]);
        assert!(refusal(&mut ledger, builder).contains(&format!("{open} (Task)")));
        let build = ledger.work_of(builder).unwrap();
        ledger.set_task(build, open, TaskState::Done, None, 3).unwrap();
        add(&mut ledger, builder, 1, &[]).unwrap();
        assert!(refusal(&mut ledger, builder).contains("acme/app#1"));
        ledger.end_session(builder, 5).unwrap();
        assert!(refusal(&mut ledger, builder).contains("ended"));
    }

    #[test]
    fn finished_work_goes_on_with_a_new_task_or_pull_or_an_open_task() {
        type Change = fn(&mut Ledger, i64, i64);
        let reopen: Change = |ledger, session, task| {
            let work = ledger.work_of(session).unwrap();
            ledger.set_task(work, task, TaskState::Stopped, None, 5).unwrap();
            assert!(ledger.is_unfinished(work).unwrap());
            ledger.set_task(work, task, TaskState::Done, None, 6).unwrap();
        };
        let add_task: Change = |ledger, session, _| _ = done_task(ledger, session);
        let note: Change = |ledger, session, task| {
            let work = ledger.work_of(session).unwrap();
            ledger.set_task(work, task, TaskState::Done, Some("Merged"), 5).unwrap();
        };
        for (change, goes_on) in [(reopen, true), (add_task, true), (note, false)] {
            let (_directory, mut ledger, _, session) = building();
            let task = done_task(&mut ledger, session);
            ledger.finish(session, 4).unwrap();
            change(&mut ledger, session, task);
            let work = ledger.work_of(session).unwrap();
            assert_eq!(ledger.is_unfinished(work).unwrap(), goes_on);
        }

        let (_directory, mut ledger, work, session) = alone(Step::Qa);
        done_task(&mut ledger, session);
        ledger.finish(session, 4).unwrap();
        add(&mut ledger, session, 1, &[]).unwrap();
        let sql = "SELECT finished_at FROM works WHERE id = ?1";
        let finished_at: Option<i64> = ledger.connection.query_row(sql, [work], |row| row.get(0)).unwrap();
        assert_eq!(finished_at, None);
    }

    #[test]
    fn finished_work_is_not_woken() {
        const HOUR: i64 = 60 * 60_000;
        let (_directory, mut ledger, _, session) = building();
        let (work, blocked) = (ledger.work_of(session).unwrap(), task(&mut ledger, session, &[], &["web"]));
        let project = ledger.add_project("Other", "Everyone", &[], Author::User, 1).unwrap();
        let other = start(&mut ledger, project);
        let running = task(&mut ledger, other, &[], &["web"]);
        ledger.start_task(other, running, 2, 2).unwrap();
        assert!(ledger.start_task(session, blocked, 2, 2).is_err());
        ledger.set_task(work, blocked, TaskState::Done, None, 3).unwrap();
        ledger.finish(session, 4).unwrap();
        // The room that this one makes is of no use to a task that is done.
        ledger.set_task(ledger.work_of(other).unwrap(), running, TaskState::Done, None, 5).unwrap();
        ledger.start_waiting(session, 5).unwrap();
        ledger.wake_due(9 * HOUR).unwrap();
        ledger.restart_session(session, 9 * HOUR).unwrap();
        assert!(ledger.read_inbox(session, 9 * HOUR).unwrap().is_empty());
    }

    #[test]
    fn quiet_build_without_a_pull_wakes_the_agent_every_hour() {
        const HOUR: i64 = 60 * 60_000;
        let quiet = |prepare: &dyn Fn(&mut Ledger, i64, i64)| {
            let (_directory, mut ledger, work, session) = alone(Step::Qa);
            reasons(&mut ledger, session);
            let task = task(&mut ledger, session, &[], &["web"]);
            prepare(&mut ledger, session, task);
            let mut counts = vec![];
            for now in [HOUR / 2, 2 * HOUR, 2 * HOUR + 1, 4 * HOUR] {
                ledger.start_waiting(session, now).unwrap();
                ledger.wake_due(now).unwrap();
                counts.push(ledger.read_inbox(session, now).unwrap().len());
            }
            assert!(ledger.is_unfinished(work).unwrap());
            counts
        };
        assert_eq!(quiet(&|_, _, _| {}), [0, 1, 0, 1]);
        assert_eq!(quiet(&|ledger, _, _| _ = ledger.ask(1, &question(), None, 3).unwrap()), [0; 4], "the user is next");
        assert_eq!(
            quiet(&|ledger, session, task| ledger.start_task(session, task, 2, 3).unwrap()),
            [0, 0, 0, 1],
            "a long task"
        );
    }

    /// What the agent reads at that time, while it waits.
    fn news_at(ledger: &mut Ledger, session: i64, now: i64) -> Vec<String> {
        ledger.start_waiting(session, now).unwrap();
        ledger.wake_due(now).unwrap();
        ledger.read_inbox(session, now).unwrap().into_iter().map(|one| one.detail).collect()
    }

    #[test]
    fn chosen_time_takes_the_place_of_the_hourly_wake() {
        const HOUR: i64 = 60 * 60_000;
        let (_directory, mut ledger, project, session) = building();
        task(&mut ledger, session, &[], &["web"]);
        ledger.wake_build_at(session, 3 * HOUR).unwrap();
        ledger.wake_build_at(session, 5 * HOUR).unwrap();
        assert!(news_at(&mut ledger, session, 2 * HOUR).is_empty());
        ledger.tell(project, &message("72 hours", Some(false)), 3 * HOUR).unwrap();
        assert_eq!(news_at(&mut ledger, session, 3 * HOUR), ["72 hours"], "other news does not wait");
        assert!(news_at(&mut ledger, session, 5 * HOUR - 1).is_empty());
        assert_eq!(news_at(&mut ledger, session, 5 * HOUR), ["指定した時刻になった。待っていたことを確かめて続ける"]);
        assert!(news_at(&mut ledger, session, 6 * HOUR - 1).is_empty());
        assert!(news_at(&mut ledger, session, 6 * HOUR)[0].starts_with("1 時間以上"));
    }

    #[test]
    fn work_that_ended_is_not_woken_at_the_chosen_time() {
        let (_directory, mut ledger, work, session) = alone(Step::Qa);
        reasons(&mut ledger, session);
        let research = task(&mut ledger, session, &[], &[]);
        ledger.wake_build_at(session, 10).unwrap();
        ledger.set_task(work, research, TaskState::Done, None, 4).unwrap();
        assert!(news_at(&mut ledger, session, 10).is_empty(), "the research ended on its own");

        let change = task(&mut ledger, session, &[], &["web"]);
        ledger.wake_build_at(session, 20).unwrap();
        ledger.set_task(work, change, TaskState::Done, None, 11).unwrap();
        ledger.finish(session, 12).unwrap();
        assert!(ledger.wake_build_at(session, 20).is_err(), "nothing is left to wait for");
        let waits_for = &[waits::WaitsFor::Other("the release".into())];
        ledger.change_task(work, change, &TaskChange { waits_for, ..TaskChange::default() }, 13).unwrap();
        assert!(news_at(&mut ledger, session, 20).is_empty(), "the end took the time back");

        ledger.wake_build_at(session, 30).unwrap();
        ledger.remove_work(work, 21).unwrap();
        ledger.wake_due(30).unwrap();
        let left: i64 = ledger.connection.query_row("SELECT count(*) FROM deliveries", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn end_takes_back_what_only_said_to_go_on() {
        let (_directory, mut ledger, project, session) = building();
        let work = ledger.work_of(session).unwrap();
        let change = task(&mut ledger, session, &[], &["web"]);
        ledger.wake_build_at(session, 10).unwrap();
        ledger.wake_due(10).unwrap();
        ledger.set_task(work, change, TaskState::Done, None, 11).unwrap();
        ledger.finish(session, 12).unwrap();
        assert_eq!(ledger.unread(session).unwrap(), None);
        ledger.set_task(work, change, TaskState::Stopped, None, 13).unwrap();
        ledger.set_task(work, change, TaskState::Done, None, 13).unwrap();
        ledger.tell(project, &message("24 hours", Some(false)), 13).unwrap();
        ledger.finish(session, 14).unwrap();
        assert_eq!(reasons(&mut ledger, session), ["24 hours"], "words are still to be read");
    }

    #[test]
    fn only_a_build_without_a_pull_to_look_after_chooses_a_time() {
        let (_directory, mut ledger, project, session) = building();
        assert!(ledger.wake_build_at(project, 10).unwrap_err().to_string().contains("only a build"));
        task(&mut ledger, session, &[], &["web"]);
        add(&mut ledger, session, 1, &[]).unwrap();
        let is_refused = |ledger: &mut Ledger| match ledger.wake_build_at(session, 10) {
            Ok(()) => false,
            Err(error) => {
                assert!(error.to_string().contains("pr later"), "{error}");
                true
            }
        };
        assert!(is_refused(&mut ledger), "open");
        let merged = PullStatus { state: PullState::Merged, ..green() };
        ledger.save_status(&pull(1), &merged, &[], 3).unwrap();
        assert!(is_refused(&mut ledger), "not in QA yet");
        ledger.set_done(&pull(1), Step::Qa).unwrap();
        assert!(!is_refused(&mut ledger));
    }

    #[test]
    fn long_task_wakes_the_agent_now_and_then() {
        const HOUR: i64 = 60 * 60_000;
        let (_directory, mut ledger, _, session) = building();
        let task = task(&mut ledger, session, &[], &[]);
        ledger.start_task(session, task, 1, 0).unwrap();
        for (hours, count) in [(1, 0), (3, 1), (4, 0), (6, 1)] {
            ledger.wake_due(hours * HOUR + 1).unwrap();
            ledger.wake_due(hours * HOUR + 2).unwrap();
            assert_eq!(resumed(&mut ledger, session).len(), count, "{hours} hours");
        }
    }

    /// A project with a stale task of its own, and its build with one task and one pull request that may go to QA.
    fn nearly_ended() -> (tempfile::TempDir, Ledger, i64, i64, i64) {
        let (directory, mut ledger, project, build) = building();
        let waits_for = vec![waits::WaitsFor::Other("the release".into())];
        let own = NewTask { title: "Hand over".into(), waits_for, ..NewTask::default() };
        let own = ledger.add_task(1, &own, 2).unwrap();
        let task = task(&mut ledger, build, &[], &[]);
        let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(1), None) };
        ledger.add_build_pull(build, &new, "2999-01-01T00:00:00Z", &[], &[]).unwrap();
        ledger.save_status(&pull(1), &PullStatus { state: PullState::Merged, ..status("a", &[]) }, &[], 3).unwrap();
        ledger.read_inbox(project, 3).unwrap();
        ledger.set_done(&pull(1), Step::Dev).unwrap();
        ledger.set_task(2, task, TaskState::Done, None, 4).unwrap();
        ledger.start_waiting(build, 4).unwrap();
        (directory, ledger, project, build, own)
    }

    fn told_of_end(ledger: &mut Ledger, project: i64, now: i64) -> usize {
        ledger.wake_due(now).unwrap();
        reasons(ledger, project).iter().filter(|reason| reason.starts_with("実装が終わった")).count()
    }

    #[test]
    fn project_hears_once_that_its_build_has_ended() {
        let (_directory, mut ledger, project, build, _) = nearly_ended();
        assert_eq!(told_of_end(&mut ledger, project, 10), 0, "QA is left");
        ledger.stop_waiting(build).unwrap();
        ledger.set_done(&pull(1), Step::Qa).unwrap();
        assert_eq!(told_of_end(&mut ledger, project, 11), 0, "the agent may still add a pull request");
        ledger.start_waiting(build, 12).unwrap();
        assert_eq!(told_of_end(&mut ledger, project, 13), 1);
        assert_eq!(told_of_end(&mut ledger, project, 14), 0);
        let more = task(&mut ledger, build, &[], &[]);
        assert_eq!(told_of_end(&mut ledger, project, 15), 0);
        ledger.set_task(2, more, TaskState::Done, None, 16).unwrap();
        assert_eq!(told_of_end(&mut ledger, project, 17), 1, "it has ended again");
    }

    #[test]
    fn open_pull_has_ended_when_only_the_user_goes_on_with_it() {
        let (_directory, mut ledger, _, build, _) = nearly_ended();
        ledger.set_done(&pull(1), Step::Qa).unwrap();
        let new = NewPull { reach: Step::Pull, ..NewPull::new(pull(2), None) };
        ledger.add_build_pull(build, &new, "2999-01-01T00:00:00Z", &[], &[]).unwrap();
        ledger.save_status(&pull(2), &status("b", &[]), &[], 5).unwrap();
        let has_ended = |ledger: &Ledger| delivery::have_all_ended(&ledger.connection, 2).unwrap();
        assert!(!has_ended(&ledger));
        ledger.connection.execute("UPDATE pulls SET ready_head = 'b' WHERE number = 2", []).unwrap();
        assert!(has_ended(&ledger));
        ledger.save_status(&pull(2), &status("c", &[]), &[], 6).unwrap();
        assert!(!has_ended(&ledger), "a later commit needs the word of the agent again");
        ledger.connection.execute("UPDATE pulls SET ready_head = NULL, is_open = 0 WHERE number = 2", []).unwrap();
        assert!(has_ended(&ledger), "it was closed");
    }

    #[test]
    fn project_hears_of_an_end_before_the_merge() {
        let (_directory, mut ledger, project, build, own) = nearly_ended();
        ledger.set_done(&pull(1), Step::Qa).unwrap();
        let new = NewPull { reach: Step::Pull, ..NewPull::new(pull(2), None) };
        ledger.add_build_pull(build, &new, "2999-01-01T00:00:00Z", &[], &[]).unwrap();
        ledger.save_status(&pull(2), &status("b", &[]), &[], 5).unwrap();
        let waits_for = &[waits::WaitsFor::Pull(pull(2).to_string())];
        ledger.change_task(1, own, &TaskChange { waits_for, ..TaskChange::default() }, 6).unwrap();
        assert_eq!(told_of_end(&mut ledger, project, 10), 0);
        ledger.connection.execute("UPDATE pulls SET ready_head = 'b' WHERE number = 2", []).unwrap();
        assert_eq!(told_of_end(&mut ledger, project, 10), 1);
    }

    #[test]
    fn end_of_a_build_does_not_stop_a_merge() {
        let (_directory, mut ledger, project, _, _) = nearly_ended();
        ledger.set_done(&pull(1), Step::Qa).unwrap();
        ledger.finish_news(project, 5).unwrap();
        assert_eq!(told_of_end(&mut ledger, project, 10), 1);
        assert!(!is_project_unsettled(&ledger.connection, &pull(1)).unwrap());
    }

    #[test]
    fn project_with_nothing_stale_does_not_hear_of_the_end() {
        for (state, count) in [(TaskState::Done, 0), (TaskState::Waiting, 0), (TaskState::Stopped, 1)] {
            let (_directory, mut ledger, project, _, own) = nearly_ended();
            ledger.set_done(&pull(1), Step::Qa).unwrap();
            ledger.connection.execute("UPDATE tasks SET state = ?2 WHERE id = ?1", params![own, state]).unwrap();
            // A copy may be stale as well when its words are new.
            ledger.connection.execute("UPDATE tasks SET updated_at = 9 WHERE id = ?1", [own]).unwrap();
            assert_eq!(told_of_end(&mut ledger, project, 10), count, "{state:?}");
        }
        let (_directory, mut ledger, project, _, own) = nearly_ended();
        ledger.set_done(&pull(1), Step::Qa).unwrap();
        ledger.set_task(1, own, TaskState::Done, None, 5).unwrap();
        ledger
            .add_task(1, &NewTask { title: "Ask the team".into(), state: TaskState::Running, ..NewTask::default() }, 9)
            .unwrap();
        assert_eq!(told_of_end(&mut ledger, project, 10), 0, "it came after the end");
    }

    #[test]
    fn project_that_was_closed_does_not_hear_of_the_end() {
        let (_directory, mut ledger, _, _, _) = nearly_ended();
        ledger.set_done(&pull(1), Step::Qa).unwrap();
        ledger.close_work(1, 5).unwrap().unwrap();
        ledger.wake_due(10).unwrap();
        let sql = "SELECT count(*) FROM deliveries WHERE source_id LIKE 'build-ended:%'";
        assert_eq!(ledger.connection.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn next_agent_of_a_build_knows_what_the_user_said_at_the_start() {
        let (_directory, mut ledger, _, _) = building();
        for now in 2..20 {
            let asked = ledger.ask(2, &question(), None, now).unwrap().unwrap();
            let yes = Answer::Prompts(vec![PromptAnswer { choices: vec![BUILD_TO_QA.into()], text: String::new() }]);
            ledger.answer(asked, &yes, now).unwrap().unwrap();
        }
        let kinds: Vec<_> = ledger.history(2).unwrap().iter().map(|one| one.content.kind).collect();
        assert!(kinds.contains(&questions::QuestionKind::Build));
    }
}
