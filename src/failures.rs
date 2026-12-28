//! The errors that end the turn of an agent, and how it goes on after them.
//! `StopFailure` is the only hook that runs then. Claude Code ignores what it prints, so the service has to go on.
use anyhow::Result;
use rusqlite::params;
use serde_json::Value;

use crate::ledger::Ledger;
use crate::limit_waits;
use crate::trust;

/// `error` is the kind that ended the last turn, until the next one begins. `go_ons` counts how often the agent was
/// made to go on without getting anywhere.
pub(crate) const CHANGES: &str = "
ALTER TABLE sessions ADD COLUMN error TEXT;
ALTER TABLE sessions ADD COLUMN go_ons INTEGER NOT NULL DEFAULT 0;
";

/// Brings a new database back to the version before this one, except for its number. The later versions are so small
/// that they go with this one.
#[cfg(test)]
pub(crate) const UNDO: &str = "
ALTER TABLE tasks DROP COLUMN reach;
ALTER TABLE pulls DROP COLUMN reach_by;
DROP TABLE news;
ALTER TABLE claudes DROP COLUMN settings;
ALTER TABLE claudes DROP COLUMN settings_seen;
ALTER TABLE claudes DROP COLUMN settings_seen_at;
ALTER TABLE resumptions DROP COLUMN settings;
ALTER TABLE resumptions DROP COLUMN reasons;
DROP TABLE workspaces;
ALTER TABLE sessions DROP COLUMN trust;
ALTER TABLE sessions DROP COLUMN error;
ALTER TABLE sessions DROP COLUMN go_ons;
";

/// The connection broke, or the server had a problem. All others stay until somebody does something about them.
const TRANSIENT: &str = "server_error";
pub(crate) const GO_ON_LIMIT: u32 = 3;
/// Claude Code went on by itself after a limit. It has other kinds of this hook, which say nothing about the turn.
pub(crate) const WENT_ON: &str = "quota_auto_resume_fired";

/// What the user reads when the agent does not go on. The kind comes from outside, so it never shows itself.
pub(crate) fn explanation(error: Option<&str>) -> &'static str {
    match error {
        None => "エージェントのタブで様子を見てください",
        Some(TRANSIENT) => {
            "通信かサーバーのエラーで止まり、自動では続けられませんでした。エージェントのタブで様子を見てください"
        }
        Some(limit_waits::ERROR) => "Claude の利用の上限に達しました。使えるようになったら、続けるように書いてください",
        Some("authentication_failed" | "oauth_org_not_allowed" | "cloud_credential_error") => {
            "Claude にログインできていません。エージェントのタブでログインし直してから、続けるように書いてください"
        }
        Some("billing_error" | "account_on_hold") => {
            "Claude の支払いかアカウントに問題があります。エージェントのタブでエラーの文を見てください"
        }
        Some(trust::REFUSED) => {
            "フォルダを信頼しなかったか、確認のタブを閉じたので、動いていません。会話に何か書くと、もう一度確認が開きます"
        }
        Some(_) => "続けても直らないエラーで止まりました。エージェントのタブでエラーの文を見てください",
    }
}

impl Ledger {
    /// Takes the input of any hook that tells how the turn goes. Those of subagents say nothing about the main one.
    pub(crate) fn hear_of_turn(&mut self, session: i64, input: &Value, now: i64) -> Result<()> {
        if !input["agent_id"].is_null() {
            return Ok(());
        }
        match input["hook_event_name"].as_str() {
            Some("StopFailure") => self.fail_turn(session, input["error"].as_str().unwrap_or("unknown"), now),
            Some("UserPromptSubmit") => {
                self.forget_error(session)?;
                self.note_responsive(session)
            }
            // The user wants it to stop here.
            Some("Interrupt") if self.stopped_by_limit(session)?.is_some() => self.cancel_limit(session),
            Some("Interrupt") => self.forget_error(session),
            Some("Notification") if input["notification_type"] == WENT_ON => {
                self.forget_error(session)?;
                self.note_responsive(session)
            }
            Some("PostToolUse" | "PostToolUseFailure") => {
                if self.has_settled_at_limit(session, now)? {
                    self.leave_limit(session)?;
                }
                self.note_progress(session)
            }
            Some("Stop") => {
                self.forget_error(session)?;
                self.note_progress(session)
            }
            _ => Ok(()),
        }
    }

    fn fail_turn(&mut self, session: i64, error: &str, now: i64) -> Result<()> {
        self.leave_limit(session)?;
        // No other hook ends this turn. Without a sign of life, `tend` looks at the agent at once.
        let sql = "UPDATE sessions SET error = ?2, is_interrupted = 1, heartbeat_at = NULL WHERE id = ?1";
        self.connection.execute(sql, params![session, error])?;
        match error {
            TRANSIENT => Ok(()),
            // It goes on when the window has ended. The next look tells the user when nobody knows the time.
            limit_waits::ERROR => self.stop_at_limit(session, now),
            _ => self.mark_unresponsive(session),
        }
    }

    fn forget_error(&mut self, session: i64) -> Result<()> {
        self.leave_limit(session)?;
        self.connection.execute("UPDATE sessions SET error = NULL WHERE id = ?1 AND error IS NOT NULL", [session])?;
        Ok(())
    }

    /// The hook of a tool does not keep the agent waiting, so it may come after the error that followed the tool.
    fn note_progress(&mut self, session: i64) -> Result<()> {
        let sql = "UPDATE sessions SET go_ons = 0, is_unresponsive = 0, is_unresponsive_notified = 0
                   WHERE id = ?1 AND error IS NULL AND (go_ons > 0 OR is_unresponsive OR is_unresponsive_notified)";
        self.connection.execute(sql, [session])?;
        self.forget_limit_go_ons(session)
    }

    /// The agent moves, but may run into the same error again. The user hears of that only once, so the mark that they
    /// were told stays until the agent gets somewhere.
    pub(crate) fn note_responsive(&mut self, session: i64) -> Result<()> {
        let sql = "UPDATE sessions SET is_unresponsive = 0 WHERE id = ?1 AND is_unresponsive";
        self.connection.execute(sql, [session])?;
        Ok(())
    }

    /// Whether a passing error or a limit ended the turn in which the agent read something. That of a project has no
    /// tasks that would tell.
    pub(crate) fn is_cut_by_error(&self, session: i64) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM sessions JOIN deliveries ON deliveries.work = sessions.work
                       WHERE sessions.id = ?1 AND error IN (?2, ?3) AND read_at IS NOT NULL AND handled_at IS NULL)";
        Ok(self.connection.query_row(sql, params![session, TRANSIENT, limit_waits::ERROR], |row| row.get(0))?)
    }

    /// False when no passing error ended the turn, or when going on did not help often enough.
    pub(crate) fn count_go_on(&mut self, session: i64) -> Result<bool> {
        let sql = "UPDATE sessions SET go_ons = go_ons + 1 WHERE id = ?1 AND error = ?2 AND go_ons < ?3";
        Ok(self.connection.execute(sql, params![session, TRANSIENT, GO_ON_LIMIT])? > 0)
    }
}
