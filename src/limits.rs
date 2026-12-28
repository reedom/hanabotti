//! How much is left until Claude stops. Only the status line of Claude Code gets to know it, so an agent runs the
//! status line of the user through this program, which looks at the input and changes nothing else.
use std::io::{Read, Seek, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::ledger::Ledger;
use crate::limit_waits;
use crate::usage;

/// `notified_for` is the end of the window that the user has heard about.
pub(crate) const CHANGES: &str = "
CREATE TABLE limits (
    name TEXT PRIMARY KEY,
    used REAL NOT NULL,
    resets_at INTEGER NOT NULL,
    at INTEGER NOT NULL,
    notified_for INTEGER
);
";

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "DROP TABLE limits;";

const NAMES: [&str; 3] = ["five_hour", "seven_day", "spend_limit"];
/// The user hears from here on.
const HIGH: f64 = 80.0;
/// From here on, Claude refuses to work until the window ends. Behind a gateway, the value can get higher.
pub(crate) const USED_UP: f64 = 100.0;
/// A value that is younger than this is as good as a new one.
const FRESH: i64 = 60_000;
/// The status line must not wait for this program.
const PATIENCE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Limit {
    pub name: String,
    /// In percent.
    pub used: f64,
    #[cfg_attr(test, ts(type = "number"))]
    pub resets_at: i64,
    /// When Claude Code said so.
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
}

/// The names of the windows that the input has, with how much of each is used and when it ends.
fn windows(input: &Value) -> impl Iterator<Item = (&'static str, f64, i64)> {
    NAMES.into_iter().filter_map(|name| {
        let window = &input["rate_limits"][name];
        let (used, resets_at) = (window["used_percentage"].as_f64()?, window["resets_at"].as_f64()?);
        Some((name, used, (resets_at * 1000.0) as i64))
    })
}

/// When the last of the used-up windows ends.
fn end_of_used_up(input: &Value) -> Option<i64> {
    windows(input).filter(|(_, used, _)| *used >= USED_UP).map(|(.., resets_at)| resets_at).max()
}

/// Keeps what the input says. One window may be missing while another is there. `at` is when the conversation last heard
/// from Claude: the status line of an idle agent runs again with what it heard long ago, and that must not win. The
/// pages load again with every change of the database, so the same value is not written each time.
fn note(connection: &Connection, input: &Value, at: i64) -> Result<()> {
    for (name, used, resets_at) in windows(input) {
        connection.execute(
            "INSERT INTO limits (name, used, resets_at, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (name) DO UPDATE SET used = excluded.used, resets_at = excluded.resets_at, at = excluded.at
             WHERE excluded.at >= at AND (excluded.at >= at + ?5 OR excluded.used <> used OR excluded.resets_at <> resets_at)",
            params![name, used, resets_at, at, FRESH],
        )?;
    }
    Ok(())
}

fn settings_of_user() -> Option<PathBuf> {
    let folder = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    folder.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".claude"))).map(|it| it.join("settings.json"))
}

fn status_line_in(settings: &Path) -> Option<Value> {
    let settings: Value = serde_json::from_slice(&std::fs::read(settings).ok()?).ok()?;
    Some(settings["statusLine"].clone()).filter(|line| line["command"].is_string())
}

/// The status line for an agent: that of the user, run through this program. None leaves everything as it is.
fn wrapped(program: &str, user: &Path, folder: &Path) -> Option<Value> {
    // The folder may have its own, which this program would hide.
    let is_own = |name: &str| status_line_in(&folder.join(".claude").join(name)).is_some();
    if is_own("settings.json") || is_own("settings.local.json") {
        return None;
    }
    let mut line = status_line_in(user)?;
    line["command"] = json!(format!("'{program}' agent status"));
    Some(line)
}

pub(crate) fn status_line(program: &str, folder: &Path) -> Option<Value> {
    wrapped(program, &settings_of_user()?, folder)
}

/// Notes the limits, also as those of the agent that runs this, and becomes the status line of the user. Returns only when there is none.
pub(crate) fn show_status(database: &Path, session: Option<i64>) -> Result<()> {
    let mut input = vec![];
    std::io::stdin().lock().read_to_end(&mut input)?;
    let noted = || -> Result<()> {
        let input: Value = serde_json::from_slice(&input)?;
        // Another version of this program may have the database, so nothing here changes its form.
        let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        connection.busy_timeout(PATIENCE)?;
        let record = input["transcript_path"].as_str().map(Path::new);
        if let Some(at) = record.and_then(usage::last_reply) {
            note(&connection, &input, at)?;
        }
        session.map_or(Ok(()), |session| limit_waits::hear(&connection, session, end_of_used_up(&input)))
    };
    // Claude Code shows no error of a status line, and the user has to see the usual one in any case.
    if let Err(error) = noted() {
        eprintln!("hanabotti: could not note the limits: {error:#}");
    }
    let Some(line) = settings_of_user().and_then(|path| status_line_in(&path)) else { return Ok(()) };
    // Claude Code stops a slow status line, and that has to reach the one of the user. So it takes the place of this process.
    let mut same = tempfile::tempfile()?;
    same.write_all(&input)?;
    same.rewind()?;
    let command = line["command"].as_str().context("no command")?;
    Err(Command::new("/bin/sh").args(["-c", command]).stdin(same).exec()).context("run the status line of the user")
}

impl Ledger {
    /// For filming.
    pub(crate) fn make_up_limits(&self, now: i64, week: u32) -> Result<()> {
        let window = |used: u32, hours: i64| json!({ "used_percentage": used, "resets_at": now / 1000 + hours * 3600 });
        let limits = json!({ "rate_limits": { "five_hour": window(34, 2), "seven_day": window(week, 76) } });
        note(&self.connection, &limits, now)
    }

    /// Those that still count. A window that has ended says nothing about the next one.
    pub fn limits(&self, now: i64) -> Result<Vec<Limit>> {
        let sql = "SELECT name, used, resets_at, at FROM limits WHERE resets_at > ?1 ORDER BY resets_at, name";
        let mut statement = self.connection.prepare_cached(sql)?;
        let limits = statement.query_map([now], |row| {
            Ok(Limit { name: row.get(0)?, used: row.get(1)?, resets_at: row.get(2)?, at: row.get(3)? })
        })?;
        Ok(limits.collect::<rusqlite::Result<_>>()?)
    }

    /// Those that are nearly used up and that the user has not heard about.
    pub(crate) fn high_limits(&self, now: i64) -> Result<Vec<Limit>> {
        let sql = "SELECT name FROM limits WHERE notified_for = resets_at";
        let mut statement = self.connection.prepare_cached(sql)?;
        let known: Vec<String> = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        let limits = self.limits(now)?.into_iter();
        Ok(limits.filter(|limit| limit.used > HIGH && !known.contains(&limit.name)).collect())
    }

    pub(crate) fn mark_limit_notified(&self, limit: &Limit) -> Result<()> {
        let sql = "UPDATE limits SET notified_for = ?2 WHERE name = ?1";
        self.connection.execute(sql, params![limit.name, limit.resets_at])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::tests::ledger;

    fn input(name: &str, used: f64, resets_at: i64) -> Value {
        json!({ "rate_limits": { name: { "used_percentage": used, "resets_at": resets_at } } })
    }

    #[test]
    fn only_windows_that_came_and_still_run_show() {
        let (_directory, ledger) = ledger();
        assert_eq!(ledger.limits(1).unwrap(), []);
        note(&ledger.connection, &json!({ "rate_limits": null }), 1).unwrap();
        note(&ledger.connection, &input("seven_day", 12.0, 90), 1).unwrap();
        note(&ledger.connection, &input("five_hour", 40.0, 50), 2).unwrap();
        note(&ledger.connection, &input("another", 40.0, 50), 2).unwrap();
        let names = |now| ledger.limits(now).unwrap().into_iter().map(|limit| limit.name).collect::<Vec<_>>();
        assert_eq!(names(3), ["five_hour", "seven_day"]);
        assert_eq!(names(50_000), ["seven_day"]);
        let limit = Limit { name: "seven_day".into(), used: 12.0, resets_at: 90_000, at: 1 };
        assert_eq!(ledger.limits(50_000).unwrap(), [limit]);
    }

    #[test]
    fn idle_agent_does_not_bring_back_an_old_value() {
        let (_directory, ledger) = ledger();
        let hear = |used, at| {
            note(&ledger.connection, &input("seven_day", used, 900_000), at).unwrap();
            let limit = ledger.limits(1).unwrap().remove(0);
            (limit.used, limit.at)
        };
        assert_eq!(hear(12.0, 1_000), (12.0, 1_000));
        assert_eq!(hear(83.0, 500_000), (83.0, 500_000));
        assert_eq!(hear(12.0, 1_000), (83.0, 500_000));
        // The same value is written again only after a while.
        assert_eq!(hear(83.0, 500_000 + FRESH - 1), (83.0, 500_000));
        assert_eq!(hear(83.0, 500_000 + FRESH), (83.0, 500_000 + FRESH));
        // A limit can grow, so the highest value does not win.
        assert_eq!(hear(70.0, 600_000), (70.0, 600_000));
    }

    #[test]
    fn user_hears_once_about_each_window() {
        let (_directory, ledger) = ledger();
        let hear = |used, resets_at| {
            note(&ledger.connection, &input("seven_day", used, resets_at), 1).unwrap();
            let high = ledger.high_limits(1).unwrap();
            high.iter().for_each(|limit| ledger.mark_limit_notified(limit).unwrap());
            high.len()
        };
        assert_eq!([hear(80.0, 90), hear(80.5, 90), hear(95.0, 90), hear(81.0, 200)], [0, 1, 0, 1]);
    }

    #[test]
    fn last_end_counts_only_windows_that_are_used_up() {
        let end = |windows: Value| end_of_used_up(&json!({ "rate_limits": windows }));
        let window = |used: f64, resets_at: i64| json!({ "used_percentage": used, "resets_at": resets_at });
        assert_eq!(end(json!({ "five_hour": window(100.0, 50), "seven_day": window(99.9, 90) })), Some(50_000));
        assert_eq!(end(json!({ "five_hour": window(100.0, 50), "seven_day": window(100.0, 90) })), Some(90_000));
        // The limit of a gateway keeps everything out until it ends, and may be passed by a little.
        assert_eq!(end(json!({ "five_hour": window(3.0, 50), "spend_limit": window(104.0, 700) })), Some(700_000));
        assert_eq!(end(json!({ "five_hour": window(99.0, 50) })), None);
        assert_eq!(end(json!({ "another": window(100.0, 50) })), None);
        assert_eq!(end(Value::Null), None);
    }

    #[test]
    fn status_line_of_the_user_keeps_its_look() {
        let folder = tempfile::tempdir().unwrap();
        let user = folder.path().join("user.json");
        assert_eq!(wrapped("/x/hanabotti", &user, folder.path()), None);
        std::fs::write(&user, r#"{"statusLine":{"type":"command","command":"line","padding":0}}"#).unwrap();
        let line = json!({ "type": "command", "command": "'/x/hanabotti' agent status", "padding": 0 });
        assert_eq!(wrapped("/x/hanabotti", &user, folder.path()), Some(line));
        std::fs::create_dir(folder.path().join(".claude")).unwrap();
        std::fs::copy(&user, folder.path().join(".claude/settings.local.json")).unwrap();
        assert_eq!(wrapped("/x/hanabotti", &user, folder.path()), None);
    }
}
