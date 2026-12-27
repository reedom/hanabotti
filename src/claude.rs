//! The Claude Code in which an agent runs, as told by its hooks. It keeps the version with which it started.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use tokio::process::Command;

use crate::ledger::Ledger;

/// `conversation` is what `claude --resume` takes. `rules` is a digest of the rules in the brief that the agent got
/// last. `is_free` says that its turn is over and that nothing in it runs or waits for a time.
pub(crate) const CHANGES: &str = "
CREATE TABLE claudes (
    session INTEGER PRIMARY KEY REFERENCES sessions (id) ON DELETE CASCADE,
    conversation TEXT,
    version TEXT,
    pid INTEGER,
    path TEXT,
    effort TEXT,
    permission_mode TEXT,
    is_free INTEGER NOT NULL DEFAULT 0,
    rules TEXT,
    heard_at INTEGER
);
";

#[cfg(test)]
pub(crate) const UNDO: &str = "DROP TABLE claudes;";

const VERSION_LIMIT: Duration = Duration::from_secs(10);
const PROCESS_LIMIT: Duration = Duration::from_secs(10);

/// What the environment of a hook says about the Claude Code that runs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Surroundings {
    pub version: Option<String>,
    pub pid: Option<i64>,
    /// The program that `claude` starts now, which may be newer than the one that runs.
    pub path: Option<PathBuf>,
}

impl Surroundings {
    pub fn read() -> Surroundings {
        let paths = std::env::var_os("PATH").unwrap_or_default();
        Surroundings {
            version: std::env::var("AI_AGENT").ok().as_deref().and_then(version_in_name),
            pid: std::env::var("CLAUDE_PID").ok().and_then(|pid| pid.parse().ok()),
            path: std::env::split_paths(&paths).map(|folder| folder.join("claude")).find(|path| path.is_file()),
        }
    }
}

/// From a name like "claude-code_2-1-358_agent".
fn version_in_name(name: &str) -> Option<String> {
    let version = name.strip_prefix("claude-code_")?.split('_').next()?;
    is_version(&version.replace('-', ".")).then(|| version.replace('-', "."))
}

fn is_version(text: &str) -> bool {
    text.contains('.') && text.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether nothing would be lost if Claude Code ended after this turn. Takes the input of the Stop hook.
pub fn is_free(input: &Value, is_turn_over: bool) -> bool {
    // Nobody knows what waits when the list is missing.
    is_turn_over && input["session_crons"].as_array().is_some_and(Vec::is_empty)
}

impl Ledger {
    /// Takes the input of a hook of the main conversation. What it does not say stays as it was.
    pub fn hear_of_claude(
        &mut self,
        session: i64,
        input: &Value,
        around: &Surroundings,
        is_free: bool,
        now: i64,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO claudes (session, conversation, version, pid, path, effort, permission_mode, is_free, heard_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (session) DO UPDATE SET
                 conversation = ifnull(excluded.conversation, conversation), version = ifnull(excluded.version, version),
                 pid = ifnull(excluded.pid, pid), path = ifnull(excluded.path, path),
                 effort = ifnull(excluded.effort, effort),
                 permission_mode = ifnull(excluded.permission_mode, permission_mode),
                 is_free = excluded.is_free, heard_at = excluded.heard_at",
            params![
                session,
                input["session_id"].as_str(),
                around.version,
                around.pid,
                around.path.as_ref().and_then(|path| path.to_str()),
                input["effort"]["level"].as_str(),
                input["permission_mode"].as_str(),
                is_free,
                now
            ],
        )?;
        self.forget_trust(session)
    }

    /// Another Claude Code starts for the session. Nothing is known of it yet but the rules that it gets.
    pub fn note_rules(&mut self, session: i64, rules: &str) -> Result<()> {
        self.connection
            .execute("INSERT OR REPLACE INTO claudes (session, rules) VALUES (?1, ?2)", params![session, rules])?;
        Ok(())
    }

    /// What the user had set for all agents just before Claude Code started. None when that could not be read.
    pub fn note_settings(&mut self, session: i64, settings: Option<&str>) -> Result<()> {
        self.connection.execute("UPDATE claudes SET settings = ?2 WHERE session = ?1", params![session, settings])?;
        Ok(())
    }

    /// A turn begins without a message of the user.
    pub fn note_busy(&mut self, session: i64) -> Result<()> {
        self.connection.execute("UPDATE claudes SET is_free = 0 WHERE session = ?1", [session])?;
        Ok(())
    }

    /// The agent read them to the end.
    pub fn note_rules_read(&self, session: i64, rules: &str) -> Result<()> {
        self.connection.execute("UPDATE claudes SET rules = ?2 WHERE session = ?1", params![session, rules])?;
        Ok(())
    }

    /// True until the agent has read them. That it was told is not enough, because the notice may never reach it.
    pub fn has_unread_rules(&self, session: i64, rules: &str) -> Result<bool> {
        let sql = "SELECT count(*) > 0 FROM claudes WHERE session = ?1 AND rules IS NOT ?2";
        Ok(self.connection.query_row(sql, params![session, rules], |row| row.get(0))?)
    }

    /// The process of the Claude Code that the session started last, and when it was last heard of. None before its
    /// first hook.
    pub fn process_of(&self, session: i64) -> Result<Option<(i64, i64)>> {
        let sql = "SELECT pid, heard_at FROM claudes WHERE session = ?1 AND pid IS NOT NULL AND heard_at IS NOT NULL";
        Ok(self.connection.query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
    }

    /// Where the agents that run found `claude` last.
    fn claude_path(&self) -> Result<Option<PathBuf>> {
        let sql = "SELECT path FROM claudes JOIN sessions ON sessions.id = session
                   WHERE path IS NOT NULL AND ended_at IS NULL ORDER BY heard_at DESC LIMIT 1";
        let mut statement = self.connection.prepare(sql)?;
        let path = statement.query_map([], |row| row.get::<_, String>(0))?.next().transpose()?;
        Ok(path.map(PathBuf::from))
    }
}

/// Whether the process runs that was heard of at `heard_at`. A later one may have got its number.
pub async fn is_running(pid: i64, heard_at: i64, now: i64) -> Result<bool> {
    let mut command = Command::new("/bin/ps");
    command.args(["-o", "etime=", "-p", &pid.to_string()]).stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(PROCESS_LIMIT, command.output()).await.context("ps took too long")?;
    let output = output.context("run ps")?;
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    if text.is_empty() {
        // `ps` fails like this for a number that nobody has. It explains every other failure.
        if !output.stderr.is_empty() {
            bail!("ps failed: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        return Ok(false);
    }
    let age = seconds(text).with_context(|| format!("ps named the age {text}"))?;
    // `ps` leaves out the fraction of a second.
    Ok(now - (age + 1) * 1000 <= heard_at)
}

/// From "[[days-]hours:]minutes:seconds".
fn seconds(age: &str) -> Option<i64> {
    let (days, clock) = age.split_once('-').unwrap_or(("0", age));
    let clock = clock.split(':').try_fold(0, |sum, part| Some(sum * 60 + part.parse::<i64>().ok()?))?;
    Some(days.parse::<i64>().ok()? * 86_400 + clock)
}

/// The version that a new Claude Code would have. An update replaces the target of the link, so only then it asks again.
#[derive(Debug, Default)]
pub struct Installed {
    target: Option<PathBuf>,
    version: Option<String>,
}

impl Installed {
    pub async fn look(&mut self, ledger: &std::sync::Mutex<Ledger>) -> Result<Option<String>> {
        let Some(path) = ledger.lock().expect("no panics while locked").claude_path()? else { return Ok(None) };
        let target = path.canonicalize().with_context(|| format!("find {}", path.display()))?;
        if self.target.as_ref() != Some(&target) {
            self.version = Some(version_of(&target).await?);
            self.target = Some(target);
        }
        Ok(self.version.clone())
    }
}

async fn version_of(program: &Path) -> Result<String> {
    let output = Command::new(program).arg("--version").stdin(Stdio::null()).kill_on_drop(true).output();
    let output =
        tokio::time::timeout(VERSION_LIMIT, output).await.context("claude took too long")?.context("run claude")?;
    let text = String::from_utf8_lossy(&output.stdout);
    match text.split_whitespace().next() {
        Some(version) if output.status.success() && is_version(version) => Ok(version.to_string()),
        _ => bail!("claude did not name its version"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;
    use crate::ledger::tests::ledger;
    use crate::rex::tests::write_program;

    fn around(version: &str, path: &Path) -> Surroundings {
        Surroundings { version: Some(version.into()), pid: Some(7), path: Some(path.into()) }
    }

    fn version_shown(ledger: &Ledger) -> Option<String> {
        ledger.board().unwrap()[0].session.as_ref().unwrap().version.clone()
    }

    #[test]
    fn version_comes_from_the_name_of_the_agent() {
        assert_eq!(version_in_name("claude-code_2-1-358_agent").as_deref(), Some("2.1.358"));
        for name in ["claude-code_agent", "claude-code__agent", "codex_2-1-358", "claude-code_2-x_agent", ""] {
            assert_eq!(version_in_name(name), None, "{name}");
        }
    }

    #[test]
    fn only_a_turn_that_leaves_nothing_behind_is_free() {
        assert!(is_free(&json!({ "session_crons": [] }), true));
        assert!(!is_free(&json!({ "session_crons": [] }), false));
        assert!(!is_free(&json!({ "session_crons": [{ "id": "1" }] }), true));
        assert!(!is_free(&json!({}), true), "nobody knows");
    }

    #[test]
    fn ages_of_processes_are_read() {
        for (text, expected) in [("00:05", 5), ("12:34", 754), ("01:00:01", 3601), ("2-03:00:00", 183_600)] {
            assert_eq!(seconds(text), Some(expected), "{text}");
        }
        assert_eq!((seconds(""), seconds("soon")), (None, None));
    }

    #[tokio::test]
    async fn process_counts_only_if_it_is_the_one_that_was_heard() {
        let mut child = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let pid = i64::from(child.id());
        let now = crate::serve::now_ms();
        assert!(is_running(pid, now, now).await.unwrap());
        assert!(!is_running(pid, now - 60_000, now).await.unwrap(), "this one started later");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!is_running(pid, now, now).await.unwrap());
    }

    #[test]
    fn hook_that_says_less_erases_nothing() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        assert_eq!(version_shown(&ledger), None);
        ledger.note_rules(session, "abc").unwrap();
        let end = json!({ "session_id": "s", "permission_mode": "default", "effort": { "level": "high" } });
        ledger.hear_of_claude(session, &end, &around("2.1.357", Path::new("/x")), true, 2).unwrap();
        ledger.hear_of_claude(session, &json!({ "session_id": "t" }), &Surroundings::default(), false, 3).unwrap();
        let row = ledger.connection.query_row(
            "SELECT conversation, version, pid, effort, permission_mode, is_free, rules FROM claudes",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, bool>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        );
        let expected = ("t".into(), "2.1.357".into(), 7, "high".into(), "default".into(), false, "abc".into());
        assert_eq!(row.unwrap(), expected);
        assert_eq!(version_shown(&ledger).as_deref(), Some("2.1.357"));
        ledger.note_rules(session, "def").unwrap();
        assert_eq!(version_shown(&ledger), None, "the next one has not said anything yet");
    }

    #[tokio::test]
    async fn installed_version_is_asked_again_only_after_an_update() {
        let (directory, mut ledger) = ledger();
        let folder = directory.path();
        for version in ["2.1.357", "2.1.358"] {
            let text = format!("#!/bin/sh\necho x >> '{}/asked'\necho '{version} (Claude Code)'\n", folder.display());
            write_program(&folder.join(version), &text);
        }
        let link = folder.join("claude");
        std::os::unix::fs::symlink(folder.join("2.1.357"), &link).unwrap();
        let mut installed = Installed::default();
        let work = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        let ledger = Mutex::new(ledger);
        assert_eq!(installed.look(&ledger).await.unwrap(), None);
        ledger.lock().unwrap().hear_of_claude(session, &json!({}), &around("2.1.357", &link), false, 2).unwrap();
        for _ in 0..2 {
            assert_eq!(installed.look(&ledger).await.unwrap().as_deref(), Some("2.1.357"));
        }
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(folder.join("2.1.358"), &link).unwrap();
        assert_eq!(installed.look(&ledger).await.unwrap().as_deref(), Some("2.1.358"));
        assert_eq!(std::fs::read_to_string(folder.join("asked")).unwrap().lines().count(), 2);
    }
}
