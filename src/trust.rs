//! Claude Code asks whether to trust a folder that it does not know, before any hook runs. Only the screen tells of it,
//! and only the user answers.
use anyhow::Result;
use rusqlite::params;

use crate::ledger::{Ledger, Session};
use crate::terminal::{Presence, Screen, Terminal};

/// `trust` is NULL while nobody is asked. The first hook clears it, because nobody looks at the screen while the user has
/// stopped everything.
pub(crate) const CHANGES: &str = "ALTER TABLE sessions ADD COLUMN trust TEXT;";

/// What `sessions.error` says after the user did not trust the folder. It is none of Claude Code.
pub(crate) const REFUSED: &str = "untrusted";

/// What `sessions.trust` says while the prompt is open, before and after the user was notified.
const SHOWN: &str = "shown";
const TOLD: &str = "told";

/// What the screen of an agent says that no hook has told of yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// The prompt waits for the user, so nobody else does anything.
    Asks,
    /// The agent goes on, or something else keeps it.
    Quiet,
}

/// Looks for the prompt, but only before the first word of the agent. Later, the same text is part of a conversation.
pub(crate) async fn look<T: Terminal>(
    terminal: &T,
    ledger: &std::sync::Mutex<Ledger>,
    session: &Session,
    presence: impl AsyncFnOnce(&str) -> Result<Presence>,
) -> Result<Look> {
    let lock = || ledger.lock().expect("no panics while locked");
    let Some(block) = session.block.as_deref().filter(|_| lock().is_unheard(session.id).unwrap_or(false)) else {
        return Ok(Look::Quiet);
    };
    match terminal.screen(block).await {
        Ok(Screen::Trust) => {
            lock().note_trust_asked(session.id)?;
            return Ok(Look::Asks);
        }
        Ok(_) => lock().forget_trust(session.id)?,
        Err(_) if !lock().asks_for_trust(session.id)? => {}
        Err(_) => match presence(block).await? {
            Presence::Gone => lock().note_trust_refused(session.id)?,
            // It may still be there.
            Presence::Open | Presence::Unknown => return Ok(Look::Asks),
        },
    }
    Ok(Look::Quiet)
}

impl Ledger {
    /// Whether no hook of the Claude Code that started last has run yet.
    fn is_unheard(&self, session: i64) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM claudes WHERE session = ?1 AND heard_at IS NULL)";
        Ok(self.connection.query_row(sql, [session], |row| row.get(0))?)
    }

    fn asks_for_trust(&self, session: i64) -> Result<bool> {
        let sql = "SELECT trust IS NOT NULL FROM sessions WHERE id = ?1";
        Ok(self.connection.query_row(sql, [session], |row| row.get(0))?)
    }

    fn note_trust_asked(&mut self, session: i64) -> Result<()> {
        // An agent that waits for the user is not silent, whatever was said before it opened. The first hook may have
        // come since the screen was read, and nothing after it would clear this.
        let sql = "UPDATE sessions SET trust = ?2, is_unresponsive = 0, is_unresponsive_notified = 0
                   WHERE id = ?1 AND trust IS NULL
                       AND EXISTS (SELECT 1 FROM claudes WHERE session = ?1 AND heard_at IS NULL)";
        self.connection.execute(sql, params![session, SHOWN])?;
        Ok(())
    }

    pub(crate) fn forget_trust(&mut self, session: i64) -> Result<()> {
        self.connection.execute("UPDATE sessions SET trust = NULL WHERE id = ?1 AND trust IS NOT NULL", [session])?;
        Ok(())
    }

    /// The tab closed with the prompt in it. What is unread by now opens no new one, or it would ask the same at once.
    fn note_trust_refused(&mut self, session: i64) -> Result<()> {
        while self.count_wake(session)? {}
        let sql = "UPDATE sessions SET trust = NULL, error = ?2 WHERE id = ?1";
        self.connection.execute(sql, params![session, REFUSED])?;
        self.mark_unresponsive(session)
    }

    /// True until something new arrives for the agent.
    pub(crate) fn is_kept_from_folder(&self, session: i64) -> Result<bool> {
        let sql = "SELECT error IS ?2 FROM sessions WHERE id = ?1";
        let is_refused: bool = self.connection.query_row(sql, params![session, REFUSED], |row| row.get(0))?;
        Ok(is_refused && !self.may_wake(session)?)
    }

    /// The works whose agent asks, with their names and folders. Each one is listed until it is marked.
    pub fn works_to_trust(&self) -> Result<Vec<(i64, String, String)>> {
        let mut statement = self.connection.prepare(
            "SELECT works.id, works.name, ifnull(main, cwd) FROM sessions JOIN works ON works.id = sessions.work
                 LEFT JOIN workspaces ON workspaces.work = works.id
             WHERE sessions.ended_at IS NULL AND trust = ?1",
        )?;
        let works = statement.query_map([SHOWN], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(works.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_trust_notified(&mut self, work: i64) -> Result<()> {
        let sql = "UPDATE sessions SET trust = ?2 WHERE work = ?1 AND ended_at IS NULL AND trust IS NOT NULL";
        self.connection.execute(sql, params![work, TOLD])?;
        Ok(())
    }
}
