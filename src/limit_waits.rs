//! Agents that the usage limit of Claude stopped: until when nobody disturbs them, and when hanabotti makes them go on.
//! Claude Code goes on by itself in most cases, so it always gets the first try. The look after the agents, the page and
//! the notices all ask `Stopped::stand`.
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::failures::GO_ON_LIMIT;
use crate::ledger::{Ledger, Session};
use crate::limits::USED_UP;
use crate::terminal::{Presence, Screen, Terminal};

/// A row stays after the limit is over, so that the user does not hear twice about the same window.
/// `heard` is the latest end of the used-up windows, as the Claude Code of this agent said last. The table `limits` has
/// one value for all agents, and another one may have replaced it.
/// `stopped_at` is NULL while no limit keeps the agent. `seen_at` is later than `resets_at` when nobody looked at the end
/// of the window.
/// `cancelled_for` and `notified_for` are the ends of windows.
pub(crate) const CHANGES: &str = "
CREATE TABLE limit_waits (
    session INTEGER PRIMARY KEY REFERENCES sessions (id),
    heard INTEGER,
    stopped_at INTEGER,
    resets_at INTEGER,
    seen_at INTEGER,
    cancelled_for INTEGER,
    notified_for INTEGER,
    has_closed_menu INTEGER NOT NULL DEFAULT 0,
    go_ons INTEGER NOT NULL DEFAULT 0
);
";

/// The kind of `StopFailure`. It also comes for limits that no window tells of, such as that of one model.
pub(crate) const ERROR: &str = "rate_limit";
/// Claude Code goes on by itself shortly after the window has ended.
const PATIENCE_MS: i64 = 5 * 60_000;
/// The status line may tell of the limit a moment after the hook. What it says later is about another request.
const HEARD_WITHIN_MS: i64 = 60_000;
/// Seen this late, the computer slept or the service did not run, and Claude Code goes on only now.
const SEEN_LATE_MS: i64 = 2 * 60_000;
/// The hook of a tool that ran before the stop has come by then, and the screen no longer shows that turn.
const SETTLED_MS: i64 = 60_000;
/// Claude Code may write the end of one window with small differences.
const SAME_WINDOW_MS: i64 = 60_000;
/// How often to look whether the menu has closed.
const MENU_CHECKS: u32 = 10;
const MENU_INTERVAL: Duration = Duration::from_millis(100);

const MENU_TITLE: &str = "What do you want to do?";
/// Other menus have the same title, and only this one offers to wait.
const MENU_CHOICE: &str = "Wait here, then continue automatically";
const CANCELLED: &str = "Automatic continue cancelled";
/// What follows when the wait ended because Claude Code exited or relaunched. The user did not ask for that.
const BY_ITSELF: &str = "Claude Code ";

/// What the page shows about an agent that a limit stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct LimitWait {
    /// By then, it goes on by itself or hanabotti makes it. None when the user has to.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub goes_on_at: Option<i64>,
    /// The user told Claude Code not to go on.
    pub is_cancelled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stand {
    /// The end of the window may still come to light.
    Unheard,
    /// Nobody sends anything before then.
    Until(i64),
    /// Since then, hanabotti may make it go on.
    Due(i64),
    /// No window that is used up explains the stop, and nobody guesses.
    Unknown,
    /// It was made to go on often enough.
    GaveUp,
    Cancelled,
    /// The user cancelled the wait, and the window has ended. News may reach the agent again.
    Released,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stopped {
    stopped_at: i64,
    resets_at: Option<i64>,
    seen_at: Option<i64>,
    cancelled_for: Option<i64>,
    notified_for: Option<i64>,
    has_closed_menu: bool,
    go_ons: u32,
}

fn is_same_window(one: Option<i64>, other: i64) -> bool {
    one.is_some_and(|one| (one - other).abs() < SAME_WINDOW_MS)
}

impl Stopped {
    pub(crate) fn stand(&self, now: i64) -> Stand {
        let Some(resets_at) = self.resets_at else {
            return if now - self.stopped_at < HEARD_WITHIN_MS { Stand::Unheard } else { Stand::Unknown };
        };
        let goes_on_at = self.seen_at.unwrap_or(resets_at).max(resets_at) + PATIENCE_MS;
        if is_same_window(self.cancelled_for, resets_at) {
            return if now < goes_on_at { Stand::Cancelled } else { Stand::Released };
        }
        if self.go_ons >= GO_ON_LIMIT {
            return Stand::GaveUp;
        }
        if now < goes_on_at { Stand::Until(goes_on_at) } else { Stand::Due(goes_on_at) }
    }
}

/// What the agent gets from the look after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// No limit keeps it, or only what is new may reach it.
    Free,
    /// Nobody does anything for now.
    Kept,
    /// It may go on since then.
    Due(i64),
}

/// Looks at an agent that a limit stopped. `presence` tells whether its tab is gone.
pub(crate) async fn look<T: Terminal>(
    terminal: &T,
    ledger: &Mutex<Ledger>,
    session: &Session,
    now: i64,
    presence: impl AsyncFnOnce(&str) -> Result<Presence>,
) -> Result<Look> {
    let lock = || ledger.lock().expect("no panics while locked");
    let Some(stopped) = lock().stopped_by_limit(session.id)? else { return Ok(Look::Free) };
    if let Some(block) = &session.block {
        // Without the screen, for example because the tab is closed, the time decides alone.
        let is_busy = terminal.screen(block).await.is_ok_and(|screen| screen == Screen::Busy);
        if is_busy && now - stopped.stopped_at >= SETTLED_MS {
            lock().leave_limit(session.id)?;
            lock().note_responsive(session.id)?;
            return Ok(Look::Kept);
        }
        // Closing the menu may leave the same words.
        if !stopped.has_closed_menu && terminal.text(block).await.is_ok_and(|text| shows_cancelled(&text)) {
            lock().cancel_limit(session.id)?;
        }
    }
    let Some(stopped) = lock().stopped_by_limit(session.id)? else { return Ok(Look::Kept) };
    match stopped.stand(now) {
        Stand::Unheard | Stand::Cancelled => Ok(Look::Kept),
        Stand::Until(_) => {
            lock().note_responsive(session.id)?;
            Ok(Look::Kept)
        }
        Stand::Due(since) => Ok(Look::Due(since)),
        Stand::Released => {
            lock().leave_limit(session.id)?;
            Ok(Look::Free)
        }
        // Before the end of the window, everything would only fail again.
        Stand::GaveUp if stopped.resets_at.is_some_and(|resets_at| now < resets_at + PATIENCE_MS) => {
            lock().mark_unresponsive(session.id)?;
            Ok(Look::Kept)
        }
        Stand::Unknown | Stand::GaveUp => {
            // The user is asked to write to it, and that has to arrive. What was there before would only fail again.
            let is_gone = match &session.block {
                Some(block) => presence(block).await? == Presence::Gone,
                None => true,
            };
            lock().mark_unresponsive(session.id)?;
            let has_news = lock().has_news_since(session.id, stopped.stopped_at)?;
            Ok(if is_gone || has_news { Look::Free } else { Look::Kept })
        }
    }
}

/// Closes the menu that Claude Code opens at a limit, and tells whether the agent waits for a message then. Presses
/// Escape at most once for each stop, and never another key, because the other choices cost money or change the model.
pub(crate) async fn close_menu<T: Terminal>(
    terminal: &T,
    ledger: &Mutex<Ledger>,
    session: i64,
    block: &str,
) -> Result<bool> {
    let lock = || ledger.lock().expect("no panics while locked");
    let may_close = lock().stopped_by_limit(session)?.is_some_and(|stopped| !stopped.has_closed_menu);
    if !may_close || !is_menu(&terminal.text(block).await?) {
        return Ok(false);
    }
    // Before the key, because it must not go out twice when something fails in between.
    lock().note_closed_menu(session)?;
    terminal.press_escape(block).await?;
    for _ in 0..MENU_CHECKS {
        tokio::time::sleep(MENU_INTERVAL).await;
        if terminal.screen(block).await? == Screen::Ready {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_rule(line: &str) -> bool {
    line.matches('─').count() >= 20
}

/// Whether the dialog at the bottom of the screen is the menu of the limit. A dialog has one rule, above it. Around an
/// open prompt are two, and the lower one keeps the conversation out.
fn is_menu(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let Some(rule) = lines.iter().rposition(|line| is_rule(line)) else { return false };
    let dialog = &lines[rule + 1..];
    let Some(title) = dialog.iter().position(|line| *line == MENU_TITLE) else { return false };
    let choices = &dialog[title + 1..];
    let is_number = |letter: char| letter.is_ascii_digit() || matches!(letter, '❯' | '.' | ' ');
    choices.iter().any(|line| line.trim_start_matches(is_number).starts_with(MENU_CHOICE))
        && choices.iter().any(|line| line.starts_with('❯'))
}

/// Whether the last thing in the conversation says that the user cancelled the wait. An older one has other messages
/// below it.
fn shows_cancelled(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let is_mark = |letter: char| !letter.is_alphanumeric() && letter != '❯';
    let rest = |line: &str| line.trim_start_matches(is_mark).strip_prefix(CANCELLED).map(str::to_string);
    let Some((place, rest)) = lines.iter().enumerate().rev().find_map(|(place, line)| Some((place, rest(line)?)))
    else {
        return false;
    };
    if rest.trim_start_matches(is_mark).starts_with(BY_ITSELF) {
        return false;
    }
    let below = &lines[place + 1..];
    // The prompt itself begins with the same sign, but has a rule above it.
    let end = below.iter().position(|line| is_rule(line)).unwrap_or(below.len());
    end < below.len() && !below[..end].iter().any(|line| line.starts_with(['❯', '⏺', '●']))
}

/// Notes what the status line of an agent said about its used-up windows.
pub(crate) fn hear(connection: &Connection, session: i64, resets_at: Option<i64>) -> Result<()> {
    // The status line runs often, and every write makes the page load again.
    let sql = "INSERT INTO limit_waits (session, heard) SELECT id, ?2 FROM sessions WHERE id = ?1 AND ?2 IS NOT NULL
               ON CONFLICT (session) DO UPDATE SET heard = excluded.heard WHERE heard IS NOT excluded.heard";
    connection.execute(sql, params![session, resets_at])?;
    if resets_at.is_none() {
        let sql = "UPDATE limit_waits SET heard = NULL WHERE session = ?1 AND heard IS NOT NULL";
        connection.execute(sql, [session])?;
    }
    Ok(())
}

/// The next Claude Code of the agent knows nothing of a wait.
pub(crate) fn start_anew(connection: &Connection, session: i64) -> Result<()> {
    let sql = "UPDATE limit_waits SET heard = NULL, stopped_at = NULL, resets_at = NULL, seen_at = NULL,
                   has_closed_menu = 0, go_ons = 0 WHERE session = ?1";
    connection.execute(sql, [session])?;
    Ok(())
}

/// The time of day in the zone of the user, with the date unless it is today.
fn time_text(connection: &Connection, at: i64, now: i64) -> Result<String> {
    let sql = "SELECT strftime('%H:%M', ?1, 'unixepoch', 'localtime'),
                   date(?1, 'unixepoch', 'localtime') = date(?2, 'unixepoch', 'localtime'),
                   CAST(strftime('%m', ?1, 'unixepoch', 'localtime') AS INTEGER),
                   CAST(strftime('%d', ?1, 'unixepoch', 'localtime') AS INTEGER)";
    let (time, is_today, month, day): (String, bool, u32, u32) =
        connection
            .query_row(sql, [at / 1000, now / 1000], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
    Ok(if is_today { time } else { format!("{month}/{day} {time}") })
}

/// The agents that wait for the end of the same window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Waiting {
    /// The works of the agents, with their names.
    pub works: Vec<(i64, String)>,
    /// Ready to show.
    pub goes_on: String,
}

fn stopped(row: &rusqlite::Row<'_>) -> rusqlite::Result<Stopped> {
    Ok(Stopped {
        stopped_at: row.get("stopped_at")?,
        resets_at: row.get("resets_at")?,
        seen_at: row.get("seen_at")?,
        cancelled_for: row.get("cancelled_for")?,
        notified_for: row.get("notified_for")?,
        has_closed_menu: row.get("has_closed_menu")?,
        go_ons: row.get("go_ons")?,
    })
}

impl Ledger {
    /// None when no limit keeps the agent.
    pub(crate) fn stopped_by_limit(&self, session: i64) -> Result<Option<Stopped>> {
        let sql = "SELECT * FROM limit_waits WHERE session = ?1 AND stopped_at IS NOT NULL";
        Ok(self.connection.query_row(sql, [session], stopped).optional()?)
    }

    pub(crate) fn stop_at_limit(&mut self, session: i64, now: i64) -> Result<()> {
        self.connection.execute(
            "INSERT INTO limit_waits (session, stopped_at) VALUES (?1, ?2)
             ON CONFLICT (session) DO UPDATE SET stopped_at = excluded.stopped_at, resets_at = NULL, seen_at = NULL,
                 has_closed_menu = 0",
            [session, now],
        )?;
        self.note_limits(now)
    }

    /// Notes when the windows end that stopped the agents, and which of them ended while nobody looked. Only what was
    /// said up to the stop counts, because a window that is used up later is not the reason for it.
    pub(crate) fn note_limits(&mut self, now: i64) -> Result<()> {
        self.connection.execute(
            "WITH ends AS (
                 SELECT session, max(ifnull(heard, 0), ifnull((SELECT max(limits.resets_at) FROM limits
                     WHERE used >= ?2 AND limits.at <= stopped_at + ?3), 0)) AS end FROM limit_waits)
             UPDATE limit_waits SET resets_at = end FROM ends
             WHERE ends.session = limit_waits.session AND stopped_at IS NOT NULL
                 AND end > max(stopped_at, ifnull(resets_at, 0)) AND ?1 < ifnull(resets_at, ?1 + 1)",
            params![now, USED_UP, HEARD_WITHIN_MS],
        )?;
        self.connection.execute(
            "UPDATE limit_waits SET seen_at = iif(?1 - resets_at >= ?2, ?1, resets_at)
             WHERE stopped_at IS NOT NULL AND seen_at IS NULL AND resets_at <= ?1",
            [now, SEEN_LATE_MS],
        )?;
        Ok(())
    }

    /// The agent moves, or the wait is over for another reason.
    pub(crate) fn leave_limit(&mut self, session: i64) -> Result<()> {
        let sql = "UPDATE limit_waits SET stopped_at = NULL, resets_at = NULL, seen_at = NULL, has_closed_menu = 0
                   WHERE session = ?1 AND stopped_at IS NOT NULL";
        self.connection.execute(sql, [session])?;
        self.connection
            .execute("UPDATE sessions SET error = NULL WHERE id = ?1 AND error = ?2", params![session, ERROR])?;
        Ok(())
    }

    /// Whether a tool can only have run after the stop.
    pub(crate) fn has_settled_at_limit(&self, session: i64, now: i64) -> Result<bool> {
        Ok(self.stopped_by_limit(session)?.is_some_and(|stopped| now - stopped.stopped_at >= SETTLED_MS))
    }

    /// The user does not want the agent to go on in this window, as Claude Code understands it. Without a window,
    /// nothing would end that, so the agent is then like any other that the user has stopped.
    pub(crate) fn cancel_limit(&mut self, session: i64) -> Result<()> {
        match self.stopped_by_limit(session)? {
            // The key that closed the menu came from here.
            Some(stopped) if stopped.has_closed_menu => return Ok(()),
            Some(stopped) if stopped.resets_at.is_some() => {}
            _ => return self.leave_limit(session),
        }
        let sql =
            "UPDATE limit_waits SET cancelled_for = resets_at WHERE session = ?1 AND cancelled_for IS NOT resets_at";
        self.connection.execute(sql, [session])?;
        Ok(())
    }

    fn note_closed_menu(&mut self, session: i64) -> Result<()> {
        self.connection.execute("UPDATE limit_waits SET has_closed_menu = 1 WHERE session = ?1", [session])?;
        Ok(())
    }

    /// Apart from the count for passing errors, because an agent that failed to get through may still get through when
    /// the window has ended. False when it was made to go on often enough.
    pub(crate) fn count_limit_go_on(&mut self, session: i64) -> Result<bool> {
        let sql = "UPDATE limit_waits SET go_ons = go_ons + 1 WHERE session = ?1 AND go_ons < ?2";
        Ok(self.connection.execute(sql, params![session, GO_ON_LIMIT])? > 0)
    }

    /// The agent got somewhere, unless the hook that says so came after a stop.
    pub(crate) fn forget_limit_go_ons(&mut self, session: i64) -> Result<()> {
        let sql = "UPDATE limit_waits SET go_ons = 0
                   WHERE session = ?1 AND go_ons > 0 AND (SELECT error IS NULL FROM sessions WHERE id = ?1)";
        self.connection.execute(sql, [session])?;
        Ok(())
    }

    fn has_news_since(&self, session: i64, since: i64) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM deliveries JOIN sessions ON sessions.work = deliveries.work
                       WHERE sessions.id = ?1 AND read_at IS NULL AND created_at > ?2)";
        Ok(self.connection.query_row(sql, [session, since], |row| row.get(0))?)
    }

    pub(crate) fn limit_wait_of(&self, session: i64, is_unresponsive: bool) -> Result<Option<LimitWait>> {
        let Some(stopped) = self.stopped_by_limit(session)? else { return Ok(None) };
        // The page has a clock of its own, so it gets the time instead of whether that is over.
        let stand = stopped.stand(stopped.stopped_at);
        Ok(Some(LimitWait {
            goes_on_at: match stand {
                Stand::Until(at) | Stand::Due(at) if !is_unresponsive => Some(at),
                _ => None,
            },
            is_cancelled: matches!(stand, Stand::Cancelled | Stand::Released),
        }))
    }

    /// What the user reads when an agent does not go on after a limit. None when no limit stopped it.
    pub(crate) fn limit_trouble(&self, work: i64, now: i64) -> Result<Option<&'static str>> {
        let sql = "SELECT id FROM sessions WHERE work = ?1 AND ended_at IS NULL";
        let session: Option<i64> = self.connection.query_row(sql, [work], |row| row.get(0)).optional()?;
        let Some(stopped) = session.map(|session| self.stopped_by_limit(session)).transpose()?.flatten() else {
            return Ok(None);
        };
        Ok(match stopped.stand(now) {
            Stand::GaveUp => Some(
                "Claude の利用の上限が戻った後に 3 回続けさせましたが、進みませんでした。エージェントのタブで様子を見てください",
            ),
            Stand::Due(_) => Some(
                "Claude の利用の上限は戻りましたが、自動では続けられませんでした。エージェントのタブで、入力の途中の文か選択肢が残っていれば片付けて、続けるように書いてください",
            ),
            _ => None,
        })
    }

    /// The agents that wait and of which the user has not heard, by window. They stop within moments of each other, so
    /// each one stays back for a while.
    pub(crate) fn limit_waits_to_tell(&self, now: i64) -> Result<Vec<Waiting>> {
        if self.is_stopped() {
            return Ok(vec![]);
        }
        let mut statement = self.connection.prepare_cached(
            "SELECT works.id AS work, works.name, limit_waits.* FROM limit_waits JOIN sessions ON sessions.id = session
             JOIN works ON works.id = work
             WHERE stopped_at <= ?1 AND ended_at IS NULL AND closed_at IS NULL AND NOT is_unresponsive ORDER BY works.id",
        )?;
        let rows = statement
            .query_map([now - HEARD_WITHIN_MS], |row| Ok(((row.get("work")?, row.get("name")?), stopped(row)?)))?;
        let mut waiting: BTreeMap<i64, (Vec<(i64, String)>, i64)> = BTreeMap::new();
        for row in rows {
            let (work, stopped) = row?;
            let (Some(resets_at), Stand::Until(goes_on_at)) = (stopped.resets_at, stopped.stand(now)) else { continue };
            if !is_same_window(stopped.notified_for, resets_at) {
                waiting.entry(resets_at).or_insert((vec![], goes_on_at)).0.push(work);
            }
        }
        waiting
            .into_values()
            .map(|(works, at)| Ok(Waiting { works, goes_on: time_text(&self.connection, at, now)? }))
            .collect()
    }

    pub(crate) fn mark_limit_wait_notified(&mut self, work: i64) -> Result<()> {
        let sql = "UPDATE limit_waits SET notified_for = resets_at
                   WHERE session = (SELECT id FROM sessions WHERE work = ?1 AND ended_at IS NULL)";
        self.connection.execute(sql, [work])?;
        Ok(())
    }

    /// Whether the user hears of this window by the agents that wait for its end.
    pub(crate) fn is_waited_for(&self, resets_at: i64) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM limit_waits JOIN sessions ON sessions.id = session
                       WHERE stopped_at IS NOT NULL AND ended_at IS NULL AND abs(resets_at - ?1) < ?2)";
        Ok(self.connection.query_row(sql, [resets_at, SAME_WINDOW_MS], |row| row.get(0))?)
    }
}

#[cfg(test)]
mod tests;
