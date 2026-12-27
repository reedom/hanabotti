//! Stops everything that hanabotti and its agents do by themselves, until the user lets it go on.
//! Only the app can do either. No command does, because agents run commands.
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::build;
use crate::delivery;
use crate::ledger::{Ledger, PullKey};
use crate::outbox::SendState;
use crate::questions::{Refused, word};
use crate::resume::Stage;
use crate::subagents;

pub(crate) const CHANGES: &str = "
CREATE TABLE pause (
    -- There is only one row.
    id INTEGER PRIMARY KEY CHECK (id = 1),
    -- Counts every stop and every time it goes on, so that nothing is decided by what was seen before one of them.
    round INTEGER NOT NULL,
    stopped_at INTEGER,
    resumed_at INTEGER
);
INSERT INTO pause (id, round) VALUES (1, 0);
-- The stop kept the agent from something in the middle of a turn.
ALTER TABLE sessions ADD COLUMN is_cut INTEGER NOT NULL DEFAULT 0;
-- The round in which GitHub was asked about it last.
ALTER TABLE pulls ADD COLUMN seen_round INTEGER NOT NULL DEFAULT 0;
";

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "
DROP TABLE pause;
ALTER TABLE sessions DROP COLUMN is_cut;
ALTER TABLE pulls DROP COLUMN seen_round;
";

const GOES_ON: &str = "オーナーがすべてを止め、いま再開した。止める前の続きから進める。止まっている間に断られた操作は、まだ要るかを\
     確かめてからやり直す。止める前に読んだ連絡のうち、対応が済んでいないものは、もう一度届いている";

/// What the page shows while everything is stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Stopped {
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
    /// Going on needs it, so that an old page cannot end a stop that it has not seen.
    #[cfg_attr(test, ts(type = "number"))]
    pub round: i64,
    /// The works whose agents have not come to a stop.
    #[cfg_attr(test, ts(type = "Array<number>"))]
    pub agents: Vec<i64>,
    /// GitHub was asked to merge these and has not said what became of it.
    pub merges: Vec<PullKey>,
    /// The titles of the texts that are on their way.
    pub sending: Vec<String>,
    pub next: Next,
}

/// What begins to move when it goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Next {
    /// Nothing else keeps these from merging, as far as the last look tells.
    pub merges: Vec<PullKey>,
    /// The works whose agents were cut off in the middle.
    #[cfg_attr(test, ts(type = "Array<number>"))]
    pub agents: Vec<i64>,
    pub news: u32,
    pub tasks: u32,
    pub comments: u32,
}

/// None while everything may move. A database that does not say so is an error, and nobody may go on then.
fn stopped_at(connection: &Connection) -> Result<Option<i64>> {
    Ok(connection.query_row("SELECT stopped_at FROM pause WHERE id = 1", [], |row| row.get(0))?)
}

/// What cannot be read counts as stopped.
pub(crate) fn is_stopped(connection: &Connection) -> bool {
    stopped_at(connection)
        .inspect_err(|error| eprintln!("pause: could not read whether everything is stopped: {error:#}"))
        .map_or(true, |at| at.is_some())
}

fn round(connection: &Connection) -> Result<i64> {
    Ok(connection.query_row("SELECT round FROM pause WHERE id = 1", [], |row| row.get(0))?)
}

/// Whether a merge may go out that was decided in this round.
pub(crate) fn allows(connection: &Connection, decided_in: i64) -> Result<bool> {
    Ok(!is_stopped(connection) && round(connection)? == decided_in)
}

/// The sessions of the works that go on, and whether each may still do something by itself.
fn moving(connection: &Connection) -> Result<Vec<(i64, i64)>> {
    // An agent that waits for the user in the middle of a turn does nothing.
    let sql = "SELECT sessions.id, sessions.work,
                   NOT is_waiting AND NOT EXISTS (
                       SELECT 1 FROM questions WHERE state = 'open' AND questions.session = sessions.id)
                       AND trust IS NULL
                   OR ifnull(NOT is_free, 0) AND is_waiting
                   OR EXISTS (SELECT 1 FROM resumptions WHERE session = sessions.id AND state IN (?1, ?2, ?3)),
                   is_interrupted
               FROM sessions JOIN works ON works.id = sessions.work LEFT JOIN claudes ON claudes.session = sessions.id
               WHERE ended_at IS NULL AND block IS NOT NULL AND closed_at IS NULL AND removed_at IS NULL
               ORDER BY sessions.work";
    let sessions: Vec<(i64, i64, bool, bool)> = connection
        .prepare(sql)?
        .query_map(params![Stage::Opening, Stage::Moving, Stage::Started], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut moving = vec![];
    for (session, work, is_moving, is_interrupted) in sessions {
        let has_subagents =
            || Ok::<_, anyhow::Error>(subagents::running(connection, work)?.is_some_and(|all| !all.is_empty()));
        if !is_interrupted && (is_moving || has_subagents()?) {
            moving.push((session, work));
        }
    }
    Ok(moving)
}

fn count(connection: &Connection, sql: &str) -> Result<u32> {
    Ok(connection.query_row(sql, [], |row| row.get(0))?)
}

fn next(connection: &Connection) -> Result<Next> {
    let agents = connection
        .prepare("SELECT work FROM sessions WHERE is_cut AND ended_at IS NULL ORDER BY work")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let comments = connection.query_row(
        "SELECT count(*) FROM outbox WHERE state = ?1 AND is_unapproved",
        [word(&SendState::Approved)?],
        |row| row.get(0),
    )?;
    Ok(Next {
        merges: delivery::only_stopped(connection)?,
        agents,
        news: count(
            connection,
            "SELECT count(*) FROM deliveries JOIN sessions ON sessions.work = deliveries.work AND ended_at IS NULL
             WHERE read_at IS NULL",
        )?,
        tasks: count(connection, "SELECT count(*) FROM tasks WHERE place IS NOT NULL")?,
        comments,
    })
}

impl Ledger {
    pub fn is_stopped(&self) -> bool {
        is_stopped(&self.connection)
    }

    pub fn resumed_at(&self) -> Result<Option<i64>> {
        Ok(self.connection.query_row("SELECT resumed_at FROM pause WHERE id = 1", [], |row| row.get(0))?)
    }

    pub fn round(&self) -> Result<i64> {
        round(&self.connection)
    }

    /// Stopping again changes nothing, so the time stays that of the first stop.
    pub fn stop_all(&mut self, now: i64) -> Result<()> {
        let sql = "UPDATE pause SET round = round + 1, stopped_at = ?1 WHERE stopped_at IS NULL";
        self.connection.execute(sql, [now])?;
        Ok(())
    }

    /// `round` is the stop that the user has seen.
    pub fn go_on(&mut self, round: i64, now: i64) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "UPDATE pause SET round = round + 1, stopped_at = NULL, resumed_at = ?2
                   WHERE stopped_at IS NOT NULL AND round = ?1";
        if transaction.execute(sql, [round, now])? == 0 {
            return Ok(Err(Refused::Invalid("止めた後に状態が変わりました。画面を確かめて、もう一度押してください")));
        }
        let cut: Vec<(i64, i64)> = transaction
            .prepare("SELECT id, work FROM sessions WHERE is_cut AND ended_at IS NULL")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (session, work) in cut {
            // Its turn ended before it could deal with them.
            transaction.execute(
                "UPDATE deliveries SET read_at = NULL, wake_count = 0
                 WHERE work = ?1 AND read_at IS NOT NULL AND handled_at IS NULL",
                [work],
            )?;
            build::nudge(&transaction, work, &format!("goes-on:{round}:{session}"), GOES_ON, now)?;
        }
        transaction.execute("UPDATE sessions SET is_cut = 0 WHERE is_cut", [])?;
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// Whether the agent has to stop. Notes that it did not get to the end of its turn.
    pub fn cut_off(&mut self, session: i64) -> Result<bool> {
        if stopped_at(&self.connection)?.is_none() {
            return Ok(false);
        }
        // It may have gone on in between, and then nobody would wake an agent that was cut off.
        let sql = "UPDATE sessions SET is_cut = 1
                   WHERE id = ?1 AND (SELECT stopped_at IS NOT NULL FROM pause WHERE id = 1)";
        Ok(self.connection.execute(sql, [session])? > 0)
    }

    pub fn is_cut(&self, session: i64) -> Result<bool> {
        let sql = "SELECT is_cut FROM sessions WHERE id = ?1";
        self.connection.query_row(sql, [session], |row| row.get(0)).optional()?.context("no such agent")
    }

    /// The agents that may still do something, with their tabs.
    pub fn moving_agents(&self) -> Result<Vec<(i64, String)>> {
        let sql = "SELECT block FROM sessions WHERE id = ?1";
        let moving = moving(&self.connection)?.into_iter();
        moving.map(|(session, _)| Ok((session, self.connection.query_row(sql, [session], |row| row.get(0))?))).collect()
    }

    pub fn is_waiting(&self, session: i64) -> Result<bool> {
        Ok(self.connection.query_row("SELECT is_waiting FROM sessions WHERE id = ?1", [session], |row| row.get(0))?)
    }

    /// No hook told that its turn is over.
    pub fn note_still(&mut self, session: i64) -> Result<()> {
        let sql = "UPDATE sessions SET is_interrupted = 1 WHERE id = ?1 AND NOT is_interrupted";
        self.connection.execute(sql, [session])?;
        Ok(())
    }

    /// Whether the last look at the pull request belongs to the same round. The one that is noted now does.
    pub fn note_round(&mut self, pull: &PullKey, round: i64) -> Result<bool> {
        let key = params![pull.repo, pull.number, round];
        let sql = "UPDATE pulls SET seen_round = ?3 WHERE repo = ?1 AND number = ?2 AND seen_round <> ?3";
        Ok(self.connection.execute(sql, key)? == 0)
    }

    /// None while everything may move.
    pub fn stopped(&self) -> Result<Option<Stopped>> {
        let connection = &self.connection;
        let Some(at) = stopped_at(connection)? else { return Ok(None) };
        let sending = connection
            .prepare(
                "SELECT content ->> '$.title' FROM outbox JOIN questions ON questions.id = question
                 WHERE outbox.state = ?1 ORDER BY question",
            )?
            .query_map([word(&SendState::Sending)?], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let merges = connection
            .prepare(
                "SELECT repo, number FROM pulls JOIN works ON works.id = work
                 WHERE is_open AND closed_at IS NULL AND merge_error = '' AND merge_head = status ->> '$.head'",
            )?
            .query_map([], |row| Ok(PullKey { repo: row.get(0)?, number: row.get(1)? }))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(Stopped {
            at,
            round: round(connection)?,
            agents: moving(connection)?.into_iter().map(|(_, work)| work).collect(),
            merges,
            sending,
            next: next(connection)?,
        }))
    }
}
