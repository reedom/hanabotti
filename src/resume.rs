//! Restarts an agent in its own tab. It keeps its conversation, and gets the installed Claude Code and the new rules.
//!
//! The new tab half first runs `launch`, which starts Claude Code only when the old one has ended and the ledger names
//! the new half as the place of the agent. So there are never two, wherever the service stops in between.
use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::agent::{self, current_session};
use crate::config;
use crate::ledger::Ledger;
use crate::projects::WorkKind;
use crate::subagents;
use crate::terminal::{Presence, Screen, Terminal, own_block};

/// `attempt` tells a launcher that its turn has passed. `conversation` and `pid` are those of the old Claude Code.
/// `is_fresh` says that the agent has had no turn since its waiter ended, so nothing in it waits for news.
pub(crate) const CHANGES: &str = "
CREATE TABLE resumptions (
    session INTEGER PRIMARY KEY REFERENCES sessions (id) ON DELETE CASCADE,
    state TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    old_block TEXT,
    new_block TEXT,
    conversation TEXT,
    pid INTEGER,
    is_fresh INTEGER NOT NULL DEFAULT 0
);
";

#[cfg(test)]
pub(crate) const UNDO: &str = "DROP TABLE resumptions;";

/// `is_automatic` says that the service asked for the restart, so it may take that back. `tried` is the edition of the
/// last try, because a second one with the same edition would end like the first. `failed` is the
/// edition that failed, and stays until this agent has restarted well. `waits_for` is only for the page.
pub(crate) const AUTOMATIC_CHANGES: &str = "
ALTER TABLE resumptions ADD COLUMN is_automatic INTEGER NOT NULL DEFAULT 0;
ALTER TABLE resumptions ADD COLUMN tried TEXT;
ALTER TABLE resumptions ADD COLUMN failed TEXT;
ALTER TABLE resumptions ADD COLUMN waits_for TEXT;
ALTER TABLE resumptions ADD COLUMN is_notified INTEGER NOT NULL DEFAULT 0;
";

/// In `claudes`, `settings` is the digest from just before Claude Code started, and `settings_seen` the one of the last
/// look, which has been the same since `settings_seen_at`. In `resumptions`, `settings` is the one with which the new
/// Claude Code starts. `reasons` is a list in JSON.
pub(crate) const SETTINGS_CHANGES: &str = "
ALTER TABLE claudes ADD COLUMN settings TEXT;
ALTER TABLE claudes ADD COLUMN settings_seen TEXT;
ALTER TABLE claudes ADD COLUMN settings_seen_at INTEGER;
ALTER TABLE resumptions ADD COLUMN settings TEXT;
ALTER TABLE resumptions ADD COLUMN reasons TEXT NOT NULL DEFAULT '[]';
";

/// Somebody who writes settings often writes several times. One restart is for all of that.
const SETTLED_AFTER: i64 = 5 * 60 * 1000;

/// How often one look checks for the next step. What takes longer goes on with the next look.
const CHECKS: u32 = 100;
const CHECK_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// It restarts as soon as nothing keeps it.
    Asked,
    /// The launcher opens beside the agent, which still works as before.
    Opening,
    /// The ledger names the new half. The old one has to close.
    Moving,
    /// Claude Code has loaded the conversation.
    Started,
    Done,
    /// It goes on as before.
    Failed,
    /// Its conversation did not load, so a new agent took over from the records.
    StartedOver,
}

/// Why an agent cannot restart now without a loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Hindrance {
    /// Its hooks have not told enough yet, or its tab closes.
    Unknown,
    /// Its turn runs, or something that it started runs or waits for a time.
    Turn,
    Subagents,
    /// It has not read or not finished what it was told.
    News,
    /// It asks for a permission or an answer in its tab.
    Prompt,
    /// Something is typed in its tab, or the screen shows something that nobody knows.
    Screen,
}

/// What is newer than the agent, so that it restarts by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Claude,
    Rules,
    /// The output style, the common CLAUDE.md or the plugins.
    Settings,
}

/// What the page shows about a restart that has not ended well yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Restart {
    pub stage: Stage,
    pub waits_for: Option<Hindrance>,
    /// Empty when the user asked for it.
    pub reasons: Vec<Reason>,
}

/// What a new agent would get now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edition {
    /// The version of Claude Code. None while no agent has told where it is.
    pub claude: Option<String>,
    /// The digest of the rules for each work with an agent.
    pub rules: HashMap<i64, String>,
    /// Changes with the rules of any kind of work.
    pub all_rules: String,
    /// The digest of what the user has set, for each agent. It is missing while that cannot be read.
    pub settings: HashMap<i64, String>,
}

impl Edition {
    /// `settings` are those with which the agent starts, or None if nobody knows them.
    fn name(&self, settings: Option<&str>) -> String {
        let settings = settings.unwrap_or("?");
        format!("{}{settings}", self.name_without_settings())
    }

    fn name_without_settings(&self) -> String {
        format!("{} {} ", self.claude.as_deref().unwrap_or("?"), self.all_rules)
    }

    /// How the names begin of what counts as the same try. Settings that are not certain make no new one.
    fn same_try(&self, settings: &Settings) -> String {
        if settings.are_certain { self.name(settings.wanted.as_deref()) } else { self.name_without_settings() }
    }
}

/// `wanted` is what the agent should have. It stays what it has while the new ones are unknown or still change.
struct Settings {
    loaded: Option<String>,
    wanted: Option<String>,
    are_certain: bool,
}

impl Settings {
    fn are_old(&self) -> bool {
        self.wanted != self.loaded
    }
}

fn settings_of(connection: &Connection, session: i64, edition: &Edition, now: i64) -> Result<Settings> {
    let sql = "SELECT settings, settings_seen, settings_seen_at FROM claudes WHERE session = ?1";
    let (loaded, seen, seen_at): (Option<String>, Option<String>, Option<i64>) =
        connection.query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    let current = edition.settings.get(&session);
    let is_settled =
        current.is_some() && current == seen.as_ref() && seen_at.is_some_and(|at| now - at >= SETTLED_AFTER);
    let are_certain = is_settled || (current.is_some() && current == loaded.as_ref());
    Ok(Settings { wanted: if is_settled { seen } else { loaded.clone() }, loaded, are_certain })
}

pub(crate) fn restart_of(connection: &Connection, work: i64) -> Result<Option<Restart>> {
    let sql = "SELECT state, iif(state = ?2, waits_for, NULL), reasons FROM resumptions JOIN sessions ON sessions.id = session
               WHERE work = ?1 AND ended_at IS NULL AND state <> ?3";
    let found = connection.query_row(sql, params![work, Stage::Asked, Stage::Done], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?))
    });
    let Some((stage, waits_for, reasons)) = found.optional()? else { return Ok(None) };
    let reasons = serde_json::from_str(&reasons).context("read why an agent restarts")?;
    Ok(Some(Restart { stage, waits_for, reasons }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Resumption {
    session: i64,
    work: i64,
    stage: Stage,
    attempt: i64,
    old_block: Option<String>,
    new_block: Option<String>,
    has_ended: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Launch {
    Wait,
    /// The agent belongs here once the process with this number has ended.
    After(i64),
    Stop,
}

fn hindrance(connection: &Connection, session: i64) -> Result<Option<Hindrance>> {
    let sql = "SELECT work, block IS NOT NULL AND closing IS NULL AND ended_at IS NULL AND conversation IS NOT NULL
                   AND version IS NOT NULL AND pid IS NOT NULL AND permission_mode IS NOT NULL,
                   is_waiting AND ifnull(is_free, 0),
                   EXISTS (SELECT 1 FROM deliveries WHERE deliveries.work = sessions.work AND handled_at IS NULL),
                   EXISTS (SELECT 1 FROM questions WHERE state = 'open' AND questions.session = sessions.id)
               FROM sessions LEFT JOIN claudes ON claudes.session = sessions.id WHERE sessions.id = ?1";
    let (work, is_known, is_over, has_news, is_prompting): (i64, bool, bool, bool, bool) =
        connection
            .query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?;
    Ok(if !is_known {
        Some(Hindrance::Unknown)
    } else if is_prompting {
        Some(Hindrance::Prompt)
    } else if !is_over {
        Some(Hindrance::Turn)
    } else if subagents::running(connection, work)?.is_none_or(|running| !running.is_empty()) {
        Some(Hindrance::Subagents)
    } else {
        has_news.then_some(Hindrance::News)
    })
}

impl Ledger {
    /// Asks for one restart of the agent of a work. Returns what keeps it from that now.
    pub fn ask_to_resume(&mut self, work: i64) -> Result<Option<Hindrance>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "SELECT id FROM sessions WHERE work = ?1 AND ended_at IS NULL";
        let session: i64 =
            transaction.query_row(sql, [work], |row| row.get(0)).optional()?.context("the work has no agent")?;
        let asked = transaction.execute(
            "INSERT INTO resumptions (session, state, attempt) VALUES (?1, ?2, 0)
             ON CONFLICT (session) DO UPDATE SET state = excluded.state, is_automatic = 0, reasons = '[]'
             WHERE state IN (?2, ?3, ?4, ?5)",
            params![session, Stage::Asked, Stage::Done, Stage::Failed, Stage::StartedOver],
        )?;
        if asked == 0 {
            bail!("the agent restarts already");
        }
        let hindrance = hindrance(&transaction, session)?;
        transaction.commit()?;
        Ok(hindrance)
    }

    /// Asks for a restart of the agents that run an older edition, and takes back what is not needed any more. Once a
    /// restart has failed, no other agent tries the same edition by itself.
    pub fn ask_old_to_resume(&mut self, edition: &Edition, now: i64) -> Result<()> {
        let Some(claude) = &edition.claude else { return Ok(()) };
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (session, settings) in &edition.settings {
            transaction.execute(
                "UPDATE claudes SET settings_seen = ?2, settings_seen_at = ?3
                 WHERE session = ?1 AND settings_seen IS NOT ?2",
                params![session, settings, now],
            )?;
        }
        // Without a version, its hooks have told nothing yet.
        let sessions: Vec<(i64, i64, String, Option<String>)> = transaction
            .prepare(
                "SELECT sessions.id, work, version, rules FROM sessions JOIN claudes ON claudes.session = sessions.id
                 WHERE ended_at IS NULL AND version IS NOT NULL",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (session, work, version, rules) in sessions {
            let settings = settings_of(&transaction, session, edition, now)?;
            let has_old_rules = edition.rules.get(&work).is_some_and(|new| rules.as_ref() != Some(new));
            let news = [
                (version != *claude, Reason::Claude),
                (has_old_rules, Reason::Rules),
                (settings.are_old(), Reason::Settings),
            ];
            let reasons: Vec<Reason> =
                news.into_iter().filter(|(is_old, _)| *is_old).map(|(_, reason)| reason).collect();
            let sql = "SELECT EXISTS (SELECT 1 FROM resumptions WHERE substr(failed, 1, length(?1)) = ?1
                           OR session = ?2 AND substr(tried, 1, length(?1)) = ?1)";
            let was_tried: bool =
                transaction.query_row(sql, params![edition.same_try(&settings), session], |row| row.get(0))?;
            if !reasons.is_empty() && !was_tried {
                transaction.execute(
                    "INSERT INTO resumptions (session, state, attempt, is_automatic) VALUES (?1, ?2, 0, 1)
                     ON CONFLICT (session) DO UPDATE SET state = excluded.state, is_automatic = 1, waits_for = NULL
                     WHERE state IN (?3, ?4, ?5)",
                    params![session, Stage::Asked, Stage::Done, Stage::Failed, Stage::StartedOver],
                )?;
                transaction.execute(
                    "UPDATE resumptions SET reasons = ?2
                     WHERE session = ?1 AND state = ?3 AND is_automatic AND reasons <> ?2",
                    params![session, serde_json::to_string(&reasons)?, Stage::Asked],
                )?;
            } else {
                let sql = "UPDATE resumptions SET state = ?2 WHERE session = ?1 AND state = ?3 AND is_automatic";
                transaction.execute(sql, params![session, Stage::Done, Stage::Asked])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// The restarts that failed, with their works. Each one is listed until it is marked.
    pub fn failed_restarts(&self) -> Result<Vec<(i64, i64, String, Stage)>> {
        let mut statement = self.connection.prepare(
            "SELECT session, works.id, works.name, state FROM resumptions JOIN sessions ON sessions.id = session
             JOIN works ON works.id = work WHERE state IN (?1, ?2) AND NOT is_notified AND ended_at IS NULL
             ORDER BY session",
        )?;
        let rows = statement.query_map([Stage::Failed, Stage::StartedOver], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_restart_notified(&mut self, session: i64) -> Result<()> {
        self.connection.execute("UPDATE resumptions SET is_notified = 1 WHERE session = ?1", [session])?;
        Ok(())
    }

    /// Every write makes the page load again, so only a change is one.
    fn note_hindrance(&mut self, session: i64, hindrance: Option<Hindrance>) -> Result<()> {
        let sql = "UPDATE resumptions SET waits_for = ?2 WHERE session = ?1 AND waits_for IS NOT ?2";
        self.connection.execute(sql, params![session, hindrance])?;
        Ok(())
    }

    fn note_try(&mut self, session: i64, edition: &Edition) -> Result<()> {
        // They may still change, but the new Claude Code reads them as they are now.
        let settings = edition.settings.get(&session);
        let name = edition.name(settings.map(String::as_str));
        let sql = "UPDATE resumptions SET tried = ?2, settings = ?3, is_notified = 0 WHERE session = ?1";
        self.connection.execute(sql, params![session, name, settings])?;
        Ok(())
    }

    fn note_failure(&mut self, session: i64, stage: Stage) -> Result<()> {
        let sql = "UPDATE resumptions SET state = ?2, failed = tried WHERE session = ?1";
        self.connection.execute(sql, params![session, stage])?;
        Ok(())
    }

    /// Those that wait, or the only one that is on its way. Projects come first, and the concierge last.
    fn resumptions(&self) -> Result<Vec<Resumption>> {
        let mut statement = self.connection.prepare(
            "SELECT session, work, state, attempt, old_block, new_block, ended_at IS NOT NULL
             FROM resumptions JOIN sessions ON sessions.id = session JOIN works ON works.id = work
             WHERE state NOT IN (?1, ?2, ?3) ORDER BY works.kind = ?4, works.kind <> ?5, session",
        )?;
        let settled = params![Stage::Done, Stage::Failed, Stage::StartedOver, WorkKind::Concierge, WorkKind::Project];
        let rows = statement.query_map(settled, |row| {
            Ok(Resumption {
                session: row.get(0)?,
                work: row.get(1)?,
                stage: row.get(2)?,
                attempt: row.get(3)?,
                old_block: row.get(4)?,
                new_block: row.get(5)?,
                has_ended: row.get(6)?,
            })
        })?;
        let all: Vec<Resumption> = rows.collect::<rusqlite::Result<_>>()?;
        let under_way = all.iter().find(|one| one.stage != Stage::Asked).cloned();
        Ok(under_way.map_or(all, |one| vec![one]))
    }

    /// Whether the agent moves to another tab half now, where nobody can reach it.
    pub fn is_moving(&self, session: i64) -> Result<bool> {
        let sql = "SELECT count(*) > 0 FROM resumptions WHERE session = ?1 AND state IN (?2, ?3)";
        Ok(self.connection.query_row(sql, params![session, Stage::Moving, Stage::Started], |row| row.get(0))?)
    }

    pub fn is_fresh(&self, session: i64) -> Result<bool> {
        let sql = "SELECT count(*) > 0 FROM resumptions WHERE session = ?1 AND is_fresh";
        Ok(self.connection.query_row(sql, [session], |row| row.get(0))?)
    }

    pub fn note_turn(&mut self, session: i64) -> Result<()> {
        self.connection.execute("UPDATE resumptions SET is_fresh = 0 WHERE session = ?1 AND is_fresh", [session])?;
        Ok(())
    }

    /// False when something keeps the agent.
    fn begin_to_resume(&mut self, session: i64, attempt: i64) -> Result<bool> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if hindrance(&transaction, session)?.is_some() {
            return Ok(false);
        }
        transaction.execute(
            "UPDATE resumptions SET state = ?2, attempt = ?3, new_block = NULL,
                 old_block = (SELECT block FROM sessions WHERE id = ?1),
                 (conversation, pid) = (SELECT conversation, pid FROM claudes WHERE claudes.session = ?1)
             WHERE session = ?1",
            params![session, Stage::Opening, attempt],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// The launcher tells its block itself, so that the service may stop right after it opened the tab half.
    fn note_launcher(&mut self, session: i64, attempt: i64, block: &str) -> Result<()> {
        self.connection.execute(
            "UPDATE resumptions SET new_block = ?3
             WHERE session = ?1 AND attempt = ?2 AND state = ?4 AND new_block IS NULL",
            params![session, attempt, block, Stage::Opening],
        )?;
        Ok(())
    }

    fn launch(&self, session: i64, attempt: i64, block: &str) -> Result<Launch> {
        let sql = "SELECT state, pid, block IS new_block FROM resumptions JOIN sessions ON sessions.id = session
                   WHERE session = ?1 AND attempt = ?2 AND new_block = ?3 AND ended_at IS NULL";
        let found: Option<(Stage, i64, bool)> = self
            .connection
            .query_row(sql, params![session, attempt, block], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?;
        Ok(match found {
            Some((Stage::Opening, ..)) => Launch::Wait,
            Some((Stage::Moving, pid, true)) => Launch::After(pid),
            _ => Launch::Stop,
        })
    }

    /// From here on, the old waiter takes no news, and all that comes stays unread for the new one.
    /// False when something keeps the agent.
    fn take_over(&mut self, one: &Resumption) -> Result<bool> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if hindrance(&transaction, one.session)?.is_some() {
            return Ok(false);
        }
        transaction.execute(
            "UPDATE sessions SET waiter = waiter + 1, block = (SELECT new_block FROM resumptions WHERE session = ?1)
             WHERE id = ?1",
            [one.session],
        )?;
        let sql = "UPDATE resumptions SET state = ?2 WHERE session = ?1";
        transaction.execute(sql, params![one.session, Stage::Moving])?;
        transaction.commit()?;
        Ok(true)
    }

    fn hindrance(&self, session: i64) -> Result<Option<Hindrance>> {
        hindrance(&self.connection, session)
    }

    /// The old tab half stays, and the agent restarts another time. Without a waiter, `tend` types the news into it.
    fn put_off(&mut self, one: &Resumption) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if one.stage == Stage::Moving {
            let sql = "UPDATE sessions SET block = ?2, heartbeat_at = NULL WHERE id = ?1";
            transaction.execute(sql, params![one.session, one.old_block])?;
            transaction.execute("UPDATE resumptions SET is_fresh = 1 WHERE session = ?1", [one.session])?;
        }
        let sql = "UPDATE resumptions SET state = ?2, new_block = NULL, tried = NULL WHERE session = ?1";
        transaction.execute(sql, params![one.session, Stage::Asked])?;
        transaction.commit()?;
        Ok(())
    }

    fn set_stage(&mut self, session: i64, stage: Stage) -> Result<()> {
        self.connection.execute("UPDATE resumptions SET state = ?2 WHERE session = ?1", params![session, stage])?;
        Ok(())
    }

    /// A hook tells that Claude Code has loaded a conversation in a tab half.
    pub fn note_resumed(&mut self, session: i64, conversation: &str, block: &str) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let started = transaction.execute(
            "UPDATE resumptions SET state = ?4
             WHERE session = ?1 AND conversation = ?2 AND new_block = ?3 AND state = ?5",
            params![session, conversation, block, Stage::Started, Stage::Moving],
        )?;
        if started > 0 {
            let sql = "UPDATE claudes SET settings = (SELECT settings FROM resumptions WHERE session = ?1)
                       WHERE session = ?1";
            transaction.execute(sql, [session])?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// The agent waits as it did before, but nothing in it listens. So `tend` must not wait for an old sign of life.
    fn finish_resuming(&mut self, session: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "UPDATE resumptions SET state = ?2, is_fresh = 1, failed = NULL WHERE session = ?1";
        transaction.execute(sql, params![session, Stage::Done])?;
        transaction.execute("UPDATE claudes SET is_free = 1 WHERE session = ?1", [session])?;
        transaction.execute(
            "UPDATE sessions SET heartbeat_at = NULL, is_unresponsive = 0, is_unresponsive_notified = 0 WHERE id = ?1",
            [session],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// The conversation, effort and permission mode with which the agent goes on.
    fn claude_to_resume(&self, session: i64) -> Result<(String, Option<String>, String)> {
        let sql = "SELECT conversation, effort, permission_mode FROM claudes WHERE session = ?1";
        Ok(self.connection.query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?)
    }
}

/// Takes the agents that wait for a restart one at a time, and the next one only when the last one works again. Without
/// an edition, only the one that is on its way goes on.
pub async fn resume_agents<T: Terminal>(
    terminal: &T,
    ledger: &Mutex<Ledger>,
    edition: Option<&Edition>,
    now: i64,
) -> Result<()> {
    let waiting = ledger.lock().expect("no panics while locked").resumptions()?;
    for one in waiting {
        if one.stage == Stage::Asked && !one.has_ended {
            // One that is half way goes on, because nobody can reach the agent there.
            if ledger.lock().expect("no panics while locked").is_stopped() {
                continue;
            }
            let Some(edition) = edition else { continue };
            let hindrance = begin(terminal, ledger, &one, edition, now).await?;
            ledger.lock().expect("no panics while locked").note_hindrance(one.session, hindrance)?;
            if hindrance.is_some() {
                continue;
            }
        }
        return go_on(terminal, ledger, one.session).await;
    }
    Ok(())
}

/// The user may have changed the mode since the last hook. A mode that cannot be read must not get wider.
async fn is_at_rest<T: Terminal>(terminal: &T, ledger: &Mutex<Ledger>, session: i64, block: &str) -> Result<bool> {
    let (_, _, mode) = ledger.lock().expect("no panics while locked").claude_to_resume(session)?;
    Ok(terminal.screen(block).await? == Screen::Ready && terminal.mode(block).await?.as_deref() == Some(mode.as_str()))
}

/// Opens the launcher below the agent, or returns what keeps the agent.
async fn begin<T: Terminal>(
    terminal: &T,
    ledger: &Mutex<Ledger>,
    one: &Resumption,
    edition: &Edition,
    now: i64,
) -> Result<Option<Hindrance>> {
    let lock = || ledger.lock().expect("no panics while locked");
    let hindrance = lock().hindrance(one.session)?;
    if hindrance.is_some() {
        return Ok(hindrance);
    }
    let found = lock().sessions()?.into_iter().find(|session| session.id == one.session);
    let Some((block, cwd)) = found.and_then(|session| Some((session.block?, session.cwd))) else {
        return Ok(Some(Hindrance::Unknown));
    };
    // The new half could not begin in a folder that is gone, and the agent knows best what became of it.
    if terminal.presence(&block).await? != Presence::Open || !cwd.is_dir() {
        return Ok(Some(Hindrance::Unknown));
    }
    if !is_at_rest(terminal, ledger, one.session, &block).await? {
        return Ok(Some(Hindrance::Screen));
    }
    let (conversation, effort, mode) = lock().claude_to_resume(one.session)?;
    let command = agent::command_to_resume(ledger, one.work, now, &conversation, effort.as_deref(), &mode).await?;
    if !lock().begin_to_resume(one.session, now)? {
        // Something came in between, and the next look says what.
        return Ok(Some(Hindrance::Turn));
    }
    lock().note_try(one.session, edition)?;
    let opened = terminal.split(&block, &cwd, &agent::environment(one.session), &command).await;
    if opened.is_err() {
        lock().note_failure(one.session, Stage::Failed)?;
    }
    opened.map(|()| None)
}

fn find(ledger: &Mutex<Ledger>, session: i64) -> Result<Option<Resumption>> {
    let all = ledger.lock().expect("no panics while locked").resumptions()?;
    Ok(all.into_iter().find(|one| one.session == session))
}

/// Looks again and again until the resumption has got somewhere. Returns how it is then.
async fn await_step(
    ledger: &Mutex<Ledger>,
    session: i64,
    is_there: impl Fn(&Resumption) -> bool,
) -> Result<Resumption> {
    let mut checks = 0;
    loop {
        let one = find(ledger, session)?.context("the restart has vanished")?;
        checks += 1;
        if is_there(&one) || checks > CHECKS {
            return Ok(one);
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

async fn go_on<T: Terminal>(terminal: &T, ledger: &Mutex<Ledger>, session: i64) -> Result<()> {
    let lock = || ledger.lock().expect("no panics while locked");
    let mut one = await_step(ledger, session, |one| one.has_ended || one.new_block.is_some()).await?;
    if one.has_ended {
        // The user ended or removed the work. What happens to the tab of the agent is not for this to say.
        let rest = match one.stage {
            Stage::Opening => &one.new_block,
            Stage::Moving | Stage::Started => &one.old_block,
            Stage::Asked | Stage::Done | Stage::Failed | Stage::StartedOver => &None,
        };
        if let Some(rest) = rest
            && let Err(error) = terminal.close(rest).await
        {
            // The launcher ends by itself. Trying again would keep all others from their restarts.
            if terminal.presence(rest).await? != Presence::Unknown {
                return Err(error);
            }
            eprintln!("agent {session}: nobody can tell whether the tab {rest} of its restart is closed: {error:#}");
        }
        // That is no failure of the restart.
        return lock().set_stage(session, Stage::Done);
    }
    let Some(old) = one.old_block.clone() else { bail!("the restart of agent {session} knows no tab") };
    let Some(new) = one.new_block.clone() else {
        lock().note_failure(session, Stage::Failed)?;
        bail!("agent {session}: the tab for its restart did not open, so it goes on as before");
    };
    let is_late = one.stage != Stage::Opening;
    if one.stage == Stage::Opening {
        let can_move = terminal.presence(&old).await? == Presence::Open
            && terminal.presence(&new).await? == Presence::Open
            && is_at_rest(terminal, ledger, session, &old).await?;
        if !can_move || !lock().take_over(&one)? {
            lock().put_off(&one)?;
            return terminal.close(&new).await;
        }
        one.stage = Stage::Moving;
    }
    if one.stage == Stage::Moving && terminal.presence(&old).await? == Presence::Open {
        // The user may have written there since the last look, or have closed the launcher.
        if terminal.presence(&new).await? != Presence::Open
            || lock().hindrance(session)?.is_some()
            || !is_at_rest(terminal, ledger, session, &old).await?
        {
            lock().put_off(&one)?;
            return terminal.close(&new).await;
        }
        terminal.close(&old).await?;
    }
    one = await_step(ledger, session, |one| one.stage == Stage::Started || one.has_ended).await?;
    if one.has_ended {
        return Ok(());
    }
    let presence = terminal.presence(&new).await?;
    if presence == Presence::Unknown {
        // The launcher may still become the agent, so a new one would be the second.
        return lock().mark_unresponsive(session);
    }
    if presence == Presence::Gone {
        // This would start a new agent. The next look after the user lets it go on finds it the same.
        if lock().is_stopped() {
            return Ok(());
        }
        eprintln!("agent {session}: could not go on with its conversation, starting it from the records");
        // A new conversation must not get more rights than the old one had.
        let (_, _, mode) = lock().claude_to_resume(session)?;
        lock().note_failure(session, Stage::StartedOver)?;
        return agent::start_over(terminal, ledger, session, &mode).await;
    }
    if one.stage == Stage::Started {
        for _ in 0..CHECKS {
            if terminal.screen(&new).await? == Screen::Ready {
                return lock().finish_resuming(session);
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    }
    // It may show a question of Claude Code that only the user can answer.
    if is_late { lock().mark_unresponsive(session) } else { Ok(()) }
}

fn is_running(pid: i64) -> Result<bool> {
    let mut command = Command::new("/bin/kill");
    command.args(["-0", &pid.to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    Ok(command.status().context("run kill")?.success())
}

/// Runs in the new tab half, and becomes Claude Code when it is time. Ends when the restart does not happen.
pub fn launch(arguments: &[String]) -> Result<ExitCode> {
    let [attempt, program, rest @ ..] = arguments else { bail!("name the attempt and the command") };
    let attempt: i64 = attempt.parse().context("the attempt is a number")?;
    let session = current_session()?.context("this runs only for an agent")?;
    let block = own_block()?.context("this runs only in a tab of the terminal")?;
    let mut ledger = Ledger::open(&config::database_path()?)?;
    ledger.note_launcher(session, attempt, &block)?;
    loop {
        match ledger.launch(session, attempt, &block)? {
            Launch::Stop => return Ok(ExitCode::SUCCESS),
            Launch::After(pid) if !is_running(pid)? => break,
            Launch::After(_) | Launch::Wait => std::thread::sleep(CHECK_INTERVAL),
        }
    }
    drop(ledger);
    Err(Command::new(program).args(rest).exec()).with_context(|| format!("start {program}"))
}

/// Tells the ledger that the conversation goes on here. Called by the hook of a session that starts.
pub(crate) fn hear_of_start(ledger: &mut Ledger, session: i64, conversation: Option<&str>) -> Result<()> {
    let Some(block) = own_block()? else { return Ok(()) };
    ledger.note_own_block(session, &block)?;
    match conversation {
        Some(conversation) => ledger.note_resumed(session, conversation, &block),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::claude::Surroundings;
    use crate::ledger::tests::{failure, ledger, pull, status};
    use crate::ledger::{CheckState, NewDelivery};
    use crate::questions::Author;
    use crate::terminal::{Opened, Shown, Spot, Tab};

    /// A Rex with the tab "old". It plays the launcher and the hooks of the Claude Code that starts.
    struct Fake<'a> {
        ledger: &'a Mutex<Ledger>,
        state: std::sync::Mutex<State>,
    }

    #[derive(Clone)]
    struct State {
        open: Vec<String>,
        calls: Vec<String>,
        screen: Screen,
        mode: Option<&'static str>,
        launches: bool,
        resumes: bool,
        /// Happens while the launcher opens.
        meanwhile: Option<fn(&mut Ledger)>,
        /// The service stops instead of closing the old half.
        stops: bool,
        /// It has lost track of its tabs.
        is_lost: bool,
    }

    impl<'a> Fake<'a> {
        fn new(ledger: &'a Mutex<Ledger>) -> Fake<'a> {
            let state = State {
                open: vec!["old".into()],
                calls: vec![],
                screen: Screen::Ready,
                mode: Some("default"),
                launches: true,
                resumes: true,
                meanwhile: None,
                stops: false,
                is_lost: false,
            };
            Fake { ledger, state: std::sync::Mutex::new(state) }
        }

        fn change(&self, change: impl FnOnce(&mut State)) {
            change(&mut self.state.lock().unwrap());
        }

        fn state(&self) -> State {
            self.state.lock().unwrap().clone()
        }
    }

    impl Terminal for Fake<'_> {
        async fn open(&self, tab: &Tab<'_>) -> Result<Opened> {
            self.change(|state| {
                state.calls.push(format!("open {}", tab.command[..5].join(" ")));
                state.open.push("fallback".into());
            });
            Ok(Opened { block: "fallback".into(), place: "session:1".into() })
        }
        async fn presence(&self, block: &str) -> Result<Presence> {
            let state = self.state();
            if state.is_lost {
                return Ok(Presence::Unknown);
            }
            Ok(if state.open.iter().any(|open| open == block) { Presence::Open } else { Presence::Gone })
        }
        async fn find(&self, block: &str) -> Result<Option<Spot>> {
            let is_open = self.state().open.iter().any(|open| open == block);
            Ok(is_open.then(|| Spot { place: "session:1".into(), window: "window:1".into() }))
        }
        async fn has_place(&self, _: &str) -> Result<bool> {
            Ok(true)
        }
        async fn screen(&self, _: &str) -> Result<Screen> {
            Ok(self.state().screen)
        }
        async fn text(&self, _: &str) -> Result<String> {
            Ok(String::new())
        }
        async fn press_escape(&self, _: &str) -> Result<()> {
            bail!("nothing here opens the menu of a limit")
        }
        async fn mode(&self, _: &str) -> Result<Option<String>> {
            Ok(self.state().mode.map(str::to_string))
        }
        async fn split(&self, block: &str, _: &Path, _: &[(&str, String)], command: &[String]) -> Result<()> {
            let state = self.state();
            let attempt = command[command.iter().position(|word| word == "launch").unwrap() + 1].parse().unwrap();
            let new = format!("new{attempt}");
            self.change(|state| state.calls.push(format!("split {block}: {}", command.join(" "))));
            if state.launches {
                self.change(|state| state.open.push(new.clone()));
                self.ledger.lock().unwrap().note_launcher(1, attempt, &new).unwrap();
            }
            if let Some(meanwhile) = state.meanwhile {
                meanwhile(&mut self.ledger.lock().unwrap());
            }
            Ok(())
        }
        async fn close(&self, block: &str) -> Result<()> {
            if self.state().is_lost {
                bail!("nobody knows this tab");
            }
            if self.state().stops && block == "old" {
                bail!("the service stops here");
            }
            self.change(|state| {
                state.calls.push(format!("close {block}"));
                state.open.retain(|open| open != block);
            });
            let new = self.state().open.iter().find(|open| open.starts_with("new")).cloned();
            if let (Some(new), "old") = (new, block) {
                if self.state().resumes {
                    self.ledger.lock().unwrap().note_resumed(1, "conversation", &new).unwrap();
                } else {
                    self.change(|state| state.open.retain(|open| *open != new));
                }
            }
            Ok(())
        }
        async fn submit(&self, block: &str, text: &str) -> Result<()> {
            self.change(|state| state.calls.push(format!("submit {block}: {text}")));
            Ok(())
        }

        async fn show(&self, _: &str) -> Result<Shown> {
            unreachable!("no restart shows a tab")
        }

        async fn rename(&self, _: &str, _: &str, _: &str) -> Result<()> {
            unreachable!("no restart renames a tab")
        }
    }

    const NOW: i64 = 10_000_000;

    fn edition() -> Edition {
        Edition {
            claude: Some("2.1.358".into()),
            rules: HashMap::from([(1, "new".into())]),
            all_rules: "new".into(),
            settings: HashMap::new(),
        }
    }

    fn asked(ledger: &Mutex<Ledger>) -> Vec<i64> {
        ledger.lock().unwrap().resumptions().unwrap().iter().map(|one| one.session).collect()
    }

    /// An agent like that of `waiting` for another work.
    fn add_agent(ledger: &Mutex<Ledger>, work: i64, version: &str, rules: &str) -> i64 {
        let mut ledger = ledger.lock().unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        ledger.set_block(session, &format!("tab{session}"), "session:1").unwrap();
        let around = Surroundings { version: Some(version.into()), pid: Some(8), path: None };
        ledger.hear_of_claude(session, &json!({ "session_id": "c" }), &around, true, 2).unwrap();
        ledger.note_rules_read(session, rules).unwrap();
        session
    }

    #[test]
    fn only_an_older_edition_restarts_and_the_concierge_comes_last() {
        let (_directory, ledger) = waiting();
        let add = |name: &str| ledger.lock().unwrap().add_work(name, 1).unwrap();
        let concierge = ledger.lock().unwrap().start_concierge(1).unwrap();
        let concierge = add_agent(&ledger, concierge, "2.1.357", "new");
        let (current, old_rules) = (add("Current"), add("Old rules"));
        let edition =
            Edition { rules: [1, current, old_rules].map(|work| (work, "new".to_string())).into(), ..edition() };
        add_agent(&ledger, current, "2.1.358", "new");
        let old_rules = add_agent(&ledger, old_rules, "2.1.358", "old");
        ledger.lock().unwrap().set_stage(1, Stage::Done).unwrap();
        let nobody_knows = Edition { claude: None, ..edition.clone() };
        ledger.lock().unwrap().ask_old_to_resume(&nobody_knows, NOW).unwrap();
        assert_eq!(asked(&ledger), Vec::<i64>::new());
        ledger.lock().unwrap().ask_old_to_resume(&edition, NOW).unwrap();
        assert_eq!(asked(&ledger), [1, old_rules, concierge]);
        let kinds = [WorkKind::Project, WorkKind::Single].map(|kind| (old_rules, kind));
        for (session, kind) in kinds {
            let sql = "UPDATE works SET kind = ?2 WHERE id = (SELECT work FROM sessions WHERE id = ?1)";
            ledger.lock().unwrap().connection.execute(sql, params![session, kind]).unwrap();
            let first = if kind == WorkKind::Project { session } else { 1 };
            assert_eq!(asked(&ledger)[0], first);
        }
        // The next service has the same rules, and the agent has read them meanwhile.
        ledger.lock().unwrap().note_rules_read(old_rules, "new").unwrap();
        ledger.lock().unwrap().ask_old_to_resume(&edition, NOW).unwrap();
        assert_eq!(asked(&ledger), [1, concierge]);
    }

    const MINUTE: i64 = 60_000;
    const NOBODY: [i64; 0] = [];

    /// Agent 1 runs all that is current, and has loaded the settings `loaded`.
    fn current(loaded: Option<&str>) -> (tempfile::TempDir, Mutex<Ledger>) {
        let (directory, ledger) = waiting();
        {
            let mut ledger = ledger.lock().unwrap();
            ledger.set_stage(1, Stage::Done).unwrap();
            ledger.note_rules_read(1, "new").unwrap();
            ledger.note_settings(1, loaded).unwrap();
            ledger.connection.execute("UPDATE claudes SET version = '2.1.358'", []).unwrap();
        }
        (directory, ledger)
    }

    /// The edition in which all agents should have these settings.
    fn with_settings(settings: &str) -> Edition {
        Edition { settings: (1..=3).map(|session| (session, settings.to_string())).collect(), ..edition() }
    }

    fn look(ledger: &Mutex<Ledger>, edition: &Edition, minute: i64) -> Vec<i64> {
        ledger.lock().unwrap().ask_old_to_resume(edition, NOW + minute * MINUTE).unwrap();
        asked(ledger)
    }

    fn reasons(ledger: &Mutex<Ledger>) -> Vec<Reason> {
        let restart = ledger.lock().unwrap().board().unwrap()[0].session.as_ref().unwrap().restart.clone();
        restart.unwrap().reasons
    }

    #[test]
    fn several_changes_of_the_settings_ask_once_they_rest() {
        let (directory, ledger) = current(Some("a"));
        assert_eq!(look(&ledger, &with_settings("a"), 0), NOBODY);
        assert_eq!(look(&ledger, &with_settings("b"), 10), NOBODY);
        assert_eq!(look(&ledger, &with_settings("c"), 14), NOBODY);
        assert_eq!(look(&ledger, &with_settings("c"), 18), NOBODY);
        drop(ledger);
        let ledger = Mutex::new(Ledger::open(&directory.path().join("data/test.db")).unwrap());
        assert_eq!(
            look(&ledger, &with_settings("c"), 19),
            [1],
            "a restart of the service does not begin the wait anew"
        );
        assert_eq!(reasons(&ledger), [Reason::Settings]);
        let next = Edition { claude: Some("2.1.359".into()), ..with_settings("c") };
        assert_eq!(look(&ledger, &next, 20), [1]);
        assert_eq!(reasons(&ledger), [Reason::Claude, Reason::Settings]);
        assert_eq!(look(&ledger, &with_settings("d"), 21), NOBODY, "they change again");
        assert_eq!(look(&ledger, &with_settings("d"), 26), [1]);
        assert_eq!(look(&ledger, &with_settings("a"), 27), NOBODY, "they are as the agent has them");
        assert_eq!(look(&ledger, &with_settings("a"), 40), NOBODY);
    }

    #[test]
    fn unreadable_settings_ask_for_nothing_but_keep_nothing_else_back() {
        let (_directory, ledger) = current(Some("a"));
        look(&ledger, &with_settings("b"), 0);
        assert_eq!(look(&ledger, &edition(), 6), NOBODY);
        assert_eq!(look(&ledger, &with_settings("b"), 7), [1]);
        assert_eq!(look(&ledger, &edition(), 8), NOBODY);
        let next = Edition { claude: Some("2.1.359".into()), ..edition() };
        assert_eq!(look(&ledger, &next, 9), [1]);
        assert_eq!(reasons(&ledger), [Reason::Claude]);
    }

    #[test]
    fn agent_from_before_restarts_once_its_hooks_have_told() {
        let (_directory, ledger) = current(None);
        let set = |version: Option<&str>| {
            ledger.lock().unwrap().connection.execute("UPDATE claudes SET version = ?1", [version]).unwrap()
        };
        set(None);
        look(&ledger, &with_settings("a"), 0);
        assert_eq!(look(&ledger, &with_settings("a"), 6), NOBODY);
        set(Some("2.1.358"));
        assert_eq!(look(&ledger, &with_settings("a"), 7), [1]);
    }

    #[test]
    fn request_of_the_user_has_no_reason() {
        let (_directory, ledger) = current(Some("a"));
        look(&ledger, &with_settings("b"), 0);
        look(&ledger, &with_settings("b"), 5);
        ledger.lock().unwrap().ask_to_resume(1).unwrap();
        assert_eq!(look(&ledger, &with_settings("b"), 6), [1]);
        assert_eq!(reasons(&ledger), []);
    }

    /// Looks each minute, as the service does. The settings are those that `after` names for the number of restarts.
    async fn restarts(ledger: &Mutex<Ledger>, after: impl Fn(usize) -> &'static str) -> usize {
        let mut count = 0;
        for minute in 0..60 {
            let edition = with_settings(after(count));
            look(ledger, &edition, minute);
            // The fake closes only a tab with this name.
            ledger.lock().unwrap().set_block(1, "old", "session:1").unwrap();
            let rex = Fake::new(ledger);
            resume_agents(&rex, ledger, Some(&edition), NOW + minute * MINUTE).await.unwrap();
            if rex.state().calls.is_empty() {
                continue;
            }
            count += 1;
            assert_eq!(stage(ledger), Stage::Done);
            let mut ledger = ledger.lock().unwrap();
            ledger.start_waiting(1, NOW + minute * MINUTE).unwrap();
            ledger.connection.execute("UPDATE claudes SET pid = 7, version = '2.1.358'", []).unwrap();
        }
        count
    }

    #[tokio::test(start_paused = true)]
    async fn restart_that_updates_a_plugin_starts_no_chain() {
        let (_directory, ledger) = current(Some("a"));
        assert_eq!(restarts(&ledger, |_| "a").await, 0);
        assert_eq!(restarts(&ledger, |_| "b").await, 1);
        let (_directory, ledger) = current(Some("a"));
        // The first one brings an update, which the agent itself has not loaded.
        assert_eq!(restarts(&ledger, |count| if count == 0 { "b" } else { "c" }).await, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn failure_with_new_settings_stops_the_others_until_they_change() {
        let (_directory, ledger) = current(Some("a"));
        let other = ledger.lock().unwrap().add_work("Other", 1).unwrap();
        let other = add_agent(&ledger, other, "2.1.358", "new");
        ledger.lock().unwrap().note_settings(other, Some("a")).unwrap();
        look(&ledger, &with_settings("b"), 0);
        assert_eq!(look(&ledger, &with_settings("b"), 5), [1, other]);
        let rex = Fake::new(&ledger);
        rex.change(|state| state.launches = false);
        let _ = resume_agents(&rex, &ledger, Some(&with_settings("b")), NOW + 5 * MINUTE).await;
        assert_eq!(stage(&ledger), Stage::Failed);
        assert_eq!(look(&ledger, &with_settings("b"), 6), NOBODY);
        look(&ledger, &with_settings("c"), 7);
        assert_eq!(look(&ledger, &with_settings("c"), 12), [1, other], "it still has the old ones");
    }

    #[tokio::test(start_paused = true)]
    async fn settings_that_still_change_are_no_reason_to_try_a_failed_version_again() {
        let (_directory, ledger) = current(Some("a"));
        let next = |settings| Edition { claude: Some("2.1.359".into()), ..with_settings(settings) };
        look(&ledger, &next("b"), 0);
        look(&ledger, &next("b"), 5);
        let rex = Fake::new(&ledger);
        rex.change(|state| state.launches = false);
        let _ = resume_agents(&rex, &ledger, Some(&next("b")), NOW + 5 * MINUTE).await;
        assert_eq!(stage(&ledger), Stage::Failed);
        assert_eq!(look(&ledger, &Edition { settings: HashMap::new(), ..next("b") }, 6), NOBODY);
        assert_eq!(look(&ledger, &next("c"), 7), NOBODY);
        assert_eq!(look(&ledger, &next("c"), 12), [1]);
    }

    #[tokio::test(start_paused = true)]
    async fn settings_go_back_also_after_a_restart_that_loaded_them_early() {
        let (_directory, ledger) = current(Some("a"));
        let next = |settings| Edition { claude: Some("2.1.359".into()), ..with_settings(settings) };
        assert_eq!(look(&ledger, &next("b"), 0), [1], "the version does not wait for the settings");
        resume_agents(&Fake::new(&ledger), &ledger, Some(&next("b")), NOW).await.unwrap();
        assert_eq!(stage(&ledger), Stage::Done);
        ledger.lock().unwrap().connection.execute("UPDATE claudes SET version = '2.1.359'", []).unwrap();
        assert_eq!(look(&ledger, &next("b"), 6), NOBODY);
        assert_eq!(look(&ledger, &next("a"), 7), NOBODY);
        assert_eq!(look(&ledger, &next("a"), 12), [1]);
    }

    #[test]
    fn agent_that_began_anew_since_its_last_restart_can_still_get_the_same_settings() {
        let (_directory, ledger) = current(Some("a"));
        ledger.lock().unwrap().note_try(1, &with_settings("a")).unwrap();
        ledger.lock().unwrap().restart_session(1, NOW).unwrap();
        ledger.lock().unwrap().note_rules(1, "new").unwrap();
        ledger.lock().unwrap().note_settings(1, Some("b")).unwrap();
        ledger.lock().unwrap().connection.execute("UPDATE claudes SET version = '2.1.358'", []).unwrap();
        look(&ledger, &with_settings("a"), 1);
        assert_eq!(look(&ledger, &with_settings("a"), 6), [1]);
    }

    #[test]
    fn request_of_the_user_is_not_taken_back() {
        let (_directory, ledger) = waiting();
        ledger.lock().unwrap().note_rules_read(1, "new").unwrap();
        let same = Edition { claude: Some("2.1.357".into()), ..edition() };
        ledger.lock().unwrap().ask_old_to_resume(&same, NOW).unwrap();
        assert_eq!(asked(&ledger), [1]);
    }

    #[tokio::test(start_paused = true)]
    async fn same_edition_is_tried_once_and_a_failure_stops_the_others() {
        // The new half runs in the old version still, for example because of another `claude` in the PATH of the shell.
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        ledger.lock().unwrap().ask_old_to_resume(&edition(), NOW).unwrap();
        assert_eq!(asked(&ledger), Vec::<i64>::new());

        for (launches, resumes, expected) in [(false, true, Stage::Failed), (true, false, Stage::StartedOver)] {
            let (_directory, ledger) = waiting();
            let rex = Fake::new(&ledger);
            rex.change(|state| (state.launches, state.resumes) = (launches, resumes));
            let _ = resume_agents(&rex, &ledger, Some(&edition()), NOW).await;
            assert_eq!(stage(&ledger), expected);
            let other = ledger.lock().unwrap().add_work("Other", 1).unwrap();
            let other = add_agent(&ledger, other, "2.1.357", "new");
            ledger.lock().unwrap().ask_old_to_resume(&edition(), NOW).unwrap();
            assert_eq!(asked(&ledger), Vec::<i64>::new(), "{expected:?}");
            let failed = ledger.lock().unwrap().failed_restarts().unwrap();
            assert_eq!(failed, [(1, 1, "Label".to_string(), expected)]);
            ledger.lock().unwrap().mark_restart_notified(1).unwrap();
            assert_eq!(ledger.lock().unwrap().failed_restarts().unwrap(), []);
            // A request that waits still has not shown that this edition works.
            ledger.lock().unwrap().ask_to_resume(1).unwrap();
            ledger.lock().unwrap().ask_old_to_resume(&edition(), NOW).unwrap();
            assert_eq!(asked(&ledger), [1], "{expected:?}");
            let next = Edition { claude: Some("2.1.359".into()), ..edition() };
            ledger.lock().unwrap().ask_old_to_resume(&next, NOW).unwrap();
            assert!(asked(&ledger).contains(&other), "{expected:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn success_after_a_failure_lets_the_others_go_on() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        rex.change(|state| state.launches = false);
        let _ = resume_agents(&rex, &ledger, Some(&edition()), NOW).await;
        assert_eq!(stage(&ledger), Stage::Failed);
        let other = ledger.lock().unwrap().add_work("Other", 1).unwrap();
        let other = add_agent(&ledger, other, "2.1.357", "new");
        ledger.lock().unwrap().ask_to_resume(1).unwrap();
        rex.change(|state| state.launches = true);
        resume_agents(&rex, &ledger, Some(&edition()), NOW + 1).await.unwrap();
        ledger.lock().unwrap().ask_old_to_resume(&edition(), NOW).unwrap();
        assert_eq!(asked(&ledger), [other]);
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_edition_starts_nothing() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        resume_agents(&rex, &ledger, None, NOW).await.unwrap();
        assert_eq!((rex.state().calls.len(), stage(&ledger)), (0, Stage::Asked));
    }

    #[tokio::test(start_paused = true)]
    async fn page_tells_what_the_agent_waits_for() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        let shown = || ledger.lock().unwrap().board().unwrap()[0].session.as_ref().unwrap().restart.clone();
        let waits = |waits_for| Some(Restart { stage: Stage::Asked, waits_for: Some(waits_for), reasons: vec![] });
        rex.change(|state| state.screen = Screen::Other);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!(shown(), waits(Hindrance::Screen));
        ledger.lock().unwrap().stop_waiting(1).unwrap();
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!(shown(), waits(Hindrance::Turn));
        ledger.lock().unwrap().start_waiting(1, NOW).unwrap();
        rex.change(|state| state.screen = Screen::Ready);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!(shown(), None);
    }

    /// An agent that has ended its turn and waits for news, and a request to restart it.
    fn waiting() -> (tempfile::TempDir, Mutex<Ledger>) {
        let (directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        ledger.add_pull(work, &pull(1), None).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        ledger.set_block(session, "old", "session:1").unwrap();
        let end = json!({ "hook_event_name": "Stop", "session_id": "conversation", "permission_mode": "default",
            "effort": { "level": "high" }, "background_tasks": [], "session_crons": [] });
        let around = Surroundings { version: Some("2.1.357".into()), pid: Some(7), path: None };
        ledger.hear_of_subagents(session, &end, 2).unwrap();
        ledger.hear_of_claude(session, &end, &around, true, 2).unwrap();
        ledger.start_waiting(session, NOW).unwrap();
        assert_eq!(ledger.ask_to_resume(work).unwrap(), None);
        (directory, Mutex::new(ledger))
    }

    fn block(ledger: &Mutex<Ledger>) -> Option<String> {
        ledger.lock().unwrap().sessions().unwrap()[0].block.clone()
    }

    fn stage(ledger: &Mutex<Ledger>) -> Stage {
        let sql = "SELECT state FROM resumptions";
        ledger.lock().unwrap().connection.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn fail_a_check(ledger: &mut Ledger) {
        ledger.save_status(&pull(1), &status("a", &[]), &[failure(1)], NOW).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn agent_goes_on_in_the_same_tab() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        let new = format!("new{NOW}");
        assert_eq!((stage(&ledger), block(&ledger), rex.state().open), (Stage::Done, Some(new.clone()), vec![new]));
        let calls = rex.state().calls;
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].starts_with("split old: env "), "{}", calls[0]);
        let expected = " claude -n Label --permission-mode default --effort high --settings {";
        assert!(calls[0].contains(expected) && calls[0].ends_with(" --resume conversation"), "{}", calls[0]);
        resume_agents(&rex, &ledger, Some(&edition()), NOW + 1).await.unwrap();
        assert_eq!(rex.state().calls.len(), 2, "one request is one restart");
    }

    #[tokio::test(start_paused = true)]
    async fn each_thing_that_would_get_lost_keeps_the_agent() {
        type Change = fn(&mut Ledger);
        let changes: [(&str, Change, Hindrance); 8] = [
            ("a turn", |ledger| ledger.stop_waiting(1).unwrap(), Hindrance::Turn),
            ("something that waits", |ledger| ledger.note_busy(1).unwrap(), Hindrance::Turn),
            ("unread news", fail_a_check, Hindrance::News),
            (
                "news that it read in a turn that was interrupted",
                |ledger| {
                    fail_a_check(ledger);
                    ledger.read_inbox(1, NOW).unwrap();
                },
                Hindrance::News,
            ),
            (
                "a subagent",
                |ledger| {
                    let input = json!({ "hook_event_name": "SubagentStart", "agent_id": "a" });
                    ledger.hear_of_subagents(1, &input, NOW).unwrap();
                },
                Hindrance::Subagents,
            ),
            (
                "subagents that nobody counted",
                |ledger| {
                    ledger.connection.execute("UPDATE sessions SET hears_subagents = 0, has_counted = 0", []).unwrap();
                },
                Hindrance::Subagents,
            ),
            (
                "an unknown mode",
                |ledger| {
                    ledger.connection.execute("UPDATE claudes SET permission_mode = NULL", []).unwrap();
                },
                Hindrance::Unknown,
            ),
            ("no word from its hooks", |ledger| ledger.note_rules(1, "x").unwrap(), Hindrance::Unknown),
        ];
        for (name, change, expected) in changes {
            // Before the launcher opens.
            let (_directory, ledger) = waiting();
            change(&mut ledger.lock().unwrap());
            let rex = Fake::new(&ledger);
            resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
            assert_eq!(rex.state().calls, Vec::<String>::new(), "{name}");
            let found = hindrance(&ledger.lock().unwrap().connection, 1).unwrap();
            assert_eq!((found, stage(&ledger)), (Some(expected), Stage::Asked), "{name}");
            // While it opens.
            let (_directory, ledger) = waiting();
            let rex = Fake::new(&ledger);
            rex.change(|state| state.meanwhile = Some(change));
            // Without a known mode, the look at the screen fails.
            let _ = resume_agents(&rex, &ledger, Some(&edition()), NOW).await;
            assert!(rex.state().open.contains(&"old".to_string()), "{name}");
            assert_eq!(block(&ledger).as_deref(), Some("old"), "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn screen_keeps_the_agent() {
        type Change = fn(&mut State);
        let changes: [Change; 4] = [
            |state| state.screen = Screen::Other,
            |state| state.screen = Screen::Busy,
            |state| state.mode = Some("auto"),
            |state| state.mode = None,
        ];
        for change in changes {
            let (_directory, ledger) = waiting();
            let rex = Fake::new(&ledger);
            rex.change(change);
            resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
            assert_eq!((rex.state().calls.len(), stage(&ledger)), (0, Stage::Asked));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn news_during_the_restart_arrives_once() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        rex.change(|state| state.meanwhile = Some(fail_a_check));
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!((stage(&ledger), rex.state().open), (Stage::Asked, vec!["old".to_string()]));
        assert_eq!(ledger.lock().unwrap().read_inbox(1, NOW).unwrap().len(), 1);
        ledger.lock().unwrap().finish_news(1, NOW).unwrap();

        rex.change(|state| state.meanwhile = None);
        resume_agents(&rex, &ledger, Some(&edition()), NOW + 1).await.unwrap();
        assert_eq!(stage(&ledger), Stage::Done);
        // The old waiter has ended, so the news goes to the prompt of the new one, and without a delay.
        let later = NewDelivery { source_id: "later".into(), ..failure(1) };
        ledger.lock().unwrap().save_status(&pull(1), &status("b", &[]), &[later], NOW).unwrap();
        agent::tend(&rex, &ledger, NOW + 2).await.unwrap();
        let calls = rex.state().calls;
        assert!(calls.last().unwrap().starts_with(&format!("submit new{}: hanabotti: ", NOW + 1)), "{calls:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn agent_that_came_back_without_news_is_left_alone() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        // A check that failed long ago and that it knows of.
        let status = status("a", &[("unit", CheckState::Failed)]);
        let news = crate::monitor::changes(&pull(1), None, &status);
        ledger.lock().unwrap().save_status(&pull(1), &status, &news, NOW).unwrap();
        ledger.lock().unwrap().read_inbox(1, NOW).unwrap();
        agent::tend(&rex, &ledger, NOW + 1).await.unwrap();
        assert!(!ledger.lock().unwrap().sessions().unwrap()[0].is_unresponsive);
        ledger.lock().unwrap().stop_waiting(1).unwrap();
        ledger.lock().unwrap().note_turn(1).unwrap();
        agent::tend(&rex, &ledger, NOW + 1).await.unwrap();
        assert!(ledger.lock().unwrap().sessions().unwrap()[0].is_unresponsive, "it stopped in the middle");
    }

    /// The agent of `waiting` in the process `pid`, with news that nobody has read.
    fn heard_in(pid: Option<i64>, now: i64) -> (tempfile::TempDir, Mutex<Ledger>) {
        let (directory, ledger) = waiting();
        {
            let mut ledger = ledger.lock().unwrap();
            ledger.set_stage(1, Stage::Done).unwrap();
            ledger.note_rules(1, "old").unwrap();
            let around = Surroundings { version: None, pid, path: None };
            ledger.hear_of_claude(1, &json!({}), &around, true, now).unwrap();
            ledger.save_status(&pull(1), &status("b", &[]), &[failure(1)], now).unwrap();
        }
        (directory, ledger)
    }

    fn is_unresponsive(ledger: &Mutex<Ledger>) -> bool {
        ledger.lock().unwrap().sessions().unwrap()[0].is_unresponsive
    }

    #[tokio::test]
    async fn agent_of_a_lost_tab_starts_again_only_when_its_process_has_ended() {
        let now = crate::serve::now_ms();
        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let pid = i64::from(child.id());
        for pid in [Some(pid), None] {
            let (_directory, ledger) = heard_in(pid, now);
            let rex = Fake::new(&ledger);
            rex.change(|state| state.is_lost = true);
            agent::tend(&rex, &ledger, now).await.unwrap();
            assert!(is_unresponsive(&ledger), "the user hears of it");
            assert!(agent::spawn(&rex, &ledger, 1, Path::new("/tmp")).await.is_err());
            assert_eq!(rex.state().calls, Vec::<String>::new(), "{pid:?}");
            assert_eq!(block(&ledger).as_deref(), Some("old"));
        }
        // The tab opened too late for whoever opened it.
        let (_directory, ledger) = heard_in(Some(pid), now);
        ledger.lock().unwrap().connection.execute("UPDATE sessions SET block = NULL", []).unwrap();
        let rex = Fake::new(&ledger);
        agent::tend(&rex, &ledger, now).await.unwrap();
        assert!(is_unresponsive(&ledger) && rex.state().calls.is_empty());

        child.kill().unwrap();
        child.wait().unwrap();
        let (_directory, ledger) = heard_in(Some(pid), now);
        let rex = Fake::new(&ledger);
        rex.change(|state| state.is_lost = true);
        agent::tend(&rex, &ledger, now).await.unwrap();
        assert_eq!(rex.state().calls.len(), 1);
        assert_eq!(block(&ledger).as_deref(), Some("fallback"));
    }

    #[tokio::test(start_paused = true)]
    async fn lost_tab_neither_restarts_nor_starts_over() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        rex.change(|state| state.is_lost = true);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!((rex.state().calls.len(), stage(&ledger)), (0, Stage::Asked));

        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        rex.change(|state| state.stops = true);
        assert!(resume_agents(&rex, &ledger, Some(&edition()), NOW).await.is_err());
        assert_eq!(stage(&ledger), Stage::Moving);
        let before = rex.state().calls.len();
        rex.change(|state| state.is_lost = true);
        resume_agents(&rex, &ledger, Some(&edition()), NOW + 1).await.unwrap();
        assert_eq!((rex.state().calls.len(), stage(&ledger)), (before, Stage::Moving));
        assert!(is_unresponsive(&ledger));
    }

    #[test]
    fn agent_reports_a_tab_that_nobody_noted() {
        let (_directory, ledger) = waiting();
        let mut ledger = ledger.into_inner().unwrap();
        ledger.note_own_block(1, "other").unwrap();
        assert_eq!(ledger.sessions().unwrap()[0].block.as_deref(), Some("old"));
        ledger.connection.execute("UPDATE sessions SET block = NULL", []).unwrap();
        ledger.note_own_block(1, "late").unwrap();
        assert_eq!(ledger.sessions().unwrap()[0].block.as_deref(), Some("late"));
        assert_eq!(ledger.tabs_to_close().unwrap(), []);
        ledger.connection.execute("UPDATE sessions SET block = NULL", []).unwrap();
        ledger.end_session(1, 9).unwrap();
        ledger.note_own_block(1, "later").unwrap();
        assert_eq!(ledger.tabs_to_close().unwrap(), [(1, "later".to_string())], "a new agent took its place");
    }

    #[tokio::test(start_paused = true)]
    async fn next_service_goes_on_where_the_last_one_stopped() {
        // Right after the launcher opened.
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        ledger.lock().unwrap().begin_to_resume(1, 5).unwrap();
        ledger.lock().unwrap().note_launcher(1, 5, "new5").unwrap();
        rex.change(|state| state.open.push("new5".into()));
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!((stage(&ledger), rex.state().open), (Stage::Done, vec!["new5".to_string()]));

        // Before the old half closed. The user may have written there since.
        for has_written in [false, true] {
            let (_directory, ledger) = waiting();
            let rex = Fake::new(&ledger);
            rex.change(|state| state.stops = true);
            assert!(resume_agents(&rex, &ledger, Some(&edition()), NOW).await.is_err());
            assert_eq!(stage(&ledger), Stage::Moving);
            rex.change(|state| state.stops = false);
            if has_written {
                ledger.lock().unwrap().stop_waiting(1).unwrap();
            }
            resume_agents(&rex, &ledger, Some(&edition()), NOW + 1).await.unwrap();
            let expected = if has_written { "old".to_string() } else { format!("new{NOW}") };
            assert_eq!((block(&ledger), rex.state().open), (Some(expected.clone()), vec![expected]));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn failure_never_leaves_the_work_without_an_agent() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        rex.change(|state| state.launches = false);
        assert!(resume_agents(&rex, &ledger, Some(&edition()), NOW).await.is_err());
        assert_eq!((stage(&ledger), block(&ledger).as_deref()), (Stage::Failed, Some("old")));

        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        rex.change(|state| state.resumes = false);
        rex.change(|state| state.stops = true);
        assert!(resume_agents(&rex, &ledger, Some(&edition()), NOW).await.is_err());
        rex.change(|state| state.stops = false);
        ledger.lock().unwrap().stop_all(NOW).unwrap();
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!(stage(&ledger), Stage::Moving, "no new agent starts while everything is stopped");
        let round = ledger.lock().unwrap().round().unwrap();
        ledger.lock().unwrap().go_on(round, NOW).unwrap().unwrap();
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!((stage(&ledger), block(&ledger).as_deref()), (Stage::StartedOver, Some("fallback")));
        let calls = rex.state().calls;
        assert!(calls.contains(&"open claude -n Label --permission-mode default".to_string()), "{calls:?}");
        assert_eq!(rex.state().open, ["fallback"]);
    }

    #[tokio::test(start_paused = true)]
    async fn question_of_claude_code_shows_as_no_response_until_it_is_answered() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        ledger.lock().unwrap().begin_to_resume(1, 5).unwrap();
        ledger.lock().unwrap().note_launcher(1, 5, "new5").unwrap();
        rex.change(|state| state.open.push("new5".into()));
        let one = find(&ledger, 1).unwrap().unwrap();
        assert!(ledger.lock().unwrap().take_over(&one).unwrap());
        rex.change(|state| {
            state.open.retain(|open| open != "old");
            state.screen = Screen::Other;
        });
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert!(ledger.lock().unwrap().sessions().unwrap()[0].is_unresponsive);
        ledger.lock().unwrap().note_resumed(1, "conversation", "new5").unwrap();
        rex.change(|state| state.screen = Screen::Ready);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert!(!ledger.lock().unwrap().sessions().unwrap()[0].is_unresponsive);
        assert_eq!(stage(&ledger), Stage::Done);
    }

    #[tokio::test(start_paused = true)]
    async fn end_of_the_work_never_closes_an_agent_that_waits_for_another_try() {
        for launches in [true, false] {
            let (_directory, ledger) = waiting();
            let rex = Fake::new(&ledger);
            rex.change(|state| {
                state.launches = launches;
                state.meanwhile = Some(fail_a_check);
            });
            let _ = resume_agents(&rex, &ledger, Some(&edition()), NOW).await;
            let _ = ledger.lock().unwrap().ask_to_resume(1);
            assert_eq!(stage(&ledger), Stage::Asked);
            ledger.lock().unwrap().end_session(1, NOW).unwrap();
            resume_agents(&rex, &ledger, Some(&edition()), NOW + 1).await.unwrap();
            assert_eq!((rex.state().open, asked(&ledger)), (vec!["old".to_string()], vec![]));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn old_half_stays_when_the_launcher_has_died() {
        // Before the ledger names the new half, and after.
        for has_moved in [false, true] {
            let (_directory, ledger) = waiting();
            let rex = Fake::new(&ledger);
            ledger.lock().unwrap().begin_to_resume(1, 5).unwrap();
            ledger.lock().unwrap().note_launcher(1, 5, "new5").unwrap();
            if has_moved {
                let one = find(&ledger, 1).unwrap().unwrap();
                assert!(ledger.lock().unwrap().take_over(&one).unwrap());
            }
            resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
            assert_eq!((rex.state().open, block(&ledger)), (vec!["old".to_string()], Some("old".into())));
            assert_eq!(stage(&ledger), Stage::Asked);
            // Nothing in it waits for news after the move, and that is no fault of the agent.
            assert_eq!(ledger.lock().unwrap().is_fresh(1).unwrap(), has_moved);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn end_of_the_work_closes_only_the_half_that_nobody_else_closes() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        ledger.lock().unwrap().begin_to_resume(1, 5).unwrap();
        ledger.lock().unwrap().note_launcher(1, 5, "new5").unwrap();
        rex.change(|state| state.open.push("new5".into()));
        ledger.lock().unwrap().end_session(1, NOW).unwrap();
        assert_eq!(ledger.lock().unwrap().launch(1, 5, "new5").unwrap(), Launch::Stop);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert_eq!((rex.state().open, asked(&ledger)), (vec!["old".to_string()], vec![]));
    }

    /// Otherwise no other agent would ever get its restart.
    #[tokio::test(start_paused = true)]
    async fn lost_launcher_of_an_ended_work_does_not_hold_up_the_others() {
        let (_directory, ledger) = waiting();
        let rex = Fake::new(&ledger);
        ledger.lock().unwrap().begin_to_resume(1, 5).unwrap();
        ledger.lock().unwrap().note_launcher(1, 5, "new5").unwrap();
        ledger.lock().unwrap().end_session(1, NOW).unwrap();
        rex.change(|state| state.is_lost = true);
        resume_agents(&rex, &ledger, Some(&edition()), NOW).await.unwrap();
        assert!(asked(&ledger).is_empty());
        assert_eq!(ledger.lock().unwrap().launch(1, 5, "new5").unwrap(), Launch::Stop);
    }

    #[test]
    fn launcher_starts_only_in_its_own_attempt_and_after_the_move() {
        let (_directory, ledger) = waiting();
        let mut ledger = ledger.into_inner().unwrap();
        assert!(ledger.begin_to_resume(1, 5).unwrap());
        ledger.note_launcher(1, 4, "late").unwrap();
        ledger.note_launcher(1, 5, "new").unwrap();
        ledger.note_launcher(1, 5, "second").unwrap();
        let launches = |ledger: &Ledger| {
            [(4, "late"), (5, "second"), (5, "new")].map(|(attempt, block)| ledger.launch(1, attempt, block).unwrap())
        };
        assert_eq!(launches(&ledger), [Launch::Stop, Launch::Stop, Launch::Wait]);
        let one = ledger.resumptions().unwrap().remove(0);
        assert!(ledger.take_over(&one).unwrap());
        assert_eq!(launches(&ledger), [Launch::Stop, Launch::Stop, Launch::After(7)]);
        ledger.put_off(&Resumption { stage: Stage::Moving, ..one }).unwrap();
        assert_eq!(launches(&ledger), [Launch::Stop, Launch::Stop, Launch::Stop]);
        assert_eq!(ledger.sessions().unwrap()[0].block.as_deref(), Some("old"));
    }

    #[test]
    fn only_the_same_conversation_in_the_new_half_counts() {
        let (_directory, ledger) = waiting();
        let mut ledger = ledger.into_inner().unwrap();
        ledger.begin_to_resume(1, 5).unwrap();
        ledger.note_launcher(1, 5, "new").unwrap();
        let one = ledger.resumptions().unwrap().remove(0);
        ledger.take_over(&one).unwrap();
        for (conversation, block, expected) in [
            ("other", "new", Stage::Moving),
            ("conversation", "old", Stage::Moving),
            ("conversation", "new", Stage::Started),
        ] {
            ledger.note_resumed(1, conversation, block).unwrap();
            assert_eq!(ledger.resumptions().unwrap()[0].stage, expected);
        }
        assert!(ledger.is_moving(1).unwrap() && ledger.ask_to_resume(1).is_err());
    }

    #[test]
    fn new_rules_stay_unread_until_the_agent_reads_them() {
        let (_directory, ledger) = waiting();
        let mut ledger = ledger.into_inner().unwrap();
        assert!(ledger.has_unread_rules(1, "a").unwrap());
        ledger.finish_resuming(1).unwrap();
        assert!(ledger.has_unread_rules(1, "a").unwrap(), "a restart is no reading");
        ledger.note_rules_read(1, "a").unwrap();
        assert!(!ledger.has_unread_rules(1, "a").unwrap());
        assert!(ledger.has_unread_rules(1, "b").unwrap());
    }

    #[test]
    fn work_without_an_agent_cannot_restart() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_project("Exports", "Everyone", &[], Author::User, 1).unwrap();
        assert!(ledger.ask_to_resume(work).is_err());
    }

    #[test]
    fn dead_process_is_told_from_a_living_one() {
        assert!(is_running(std::process::id().into()).unwrap());
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        child.wait().unwrap();
        assert!(!is_running(child.id().into()).unwrap());
    }
}
