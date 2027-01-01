//! The day on which an agent looks again at a conversation that waits for others, so that nobody forgets it.
use anyhow::Result;
use rusqlite::{Connection, params};

use crate::build;
use crate::ledger::Ledger;
use crate::pause;
use crate::projects::Turn;
use crate::waits;

/// `is_looked_at` says that the agent was woken for the `due` of the conversation, until somebody writes it anew.
pub(crate) const CHANGES: &str = "ALTER TABLE threads ADD COLUMN is_looked_at INTEGER NOT NULL DEFAULT 0;";

/// Nobody has to read about it at night.
const MORNING: i64 = 9;

const HOW: &str = "返事が来ていないかを確かめ、来ていれば続きを進める。来ていなければ、催促の文面を draft で出す、\
     まだ早ければ thread set で due を延ばして理由を next に書く、答えを待たずに進められるなら進め方を ask で聞く、のどれかをする";

/// The third weekday after today, which leaves the others some time.
pub(crate) fn usual_day(connection: &Connection, now: i64) -> Result<String> {
    let sql = "SELECT date(today, CASE strftime('%w', today) WHEN '3' THEN '+5 days' WHEN '4' THEN '+5 days'
                   WHEN '5' THEN '+5 days' WHEN '6' THEN '+4 days' ELSE '+3 days' END)
               FROM (SELECT date(?1 / 1000, 'unixepoch', 'localtime') AS today)";
    Ok(connection.query_row(sql, [now], |row| row.get(0))?)
}

/// Why this day cannot be the one for a conversation that waits for others.
pub(crate) fn problem(connection: &Connection, due: Option<&str>, now: i64) -> Result<Option<String>> {
    let today = waits::day(connection, Some(now))?;
    if due.is_some_and(|due| due > today.as_str()) {
        return Ok(None);
    }
    let usual = usual_day(connection, now)?;
    Ok(Some(format!(
        "with the turn \"them\", \"due\" is the day after {today} on which you look again: the one that the others named, \
         or else about {usual}, and later when they are on holiday"
    )))
}

fn is_weekday_morning(connection: &Connection, now: i64) -> Result<bool> {
    let sql = "SELECT strftime('%w', at) BETWEEN '1' AND '5' AND CAST(strftime('%H', at) AS INTEGER) >= ?2
               FROM (SELECT datetime(?1 / 1000, 'unixepoch', 'localtime') AS at)";
    Ok(connection.query_row(sql, [now, MORNING], |row| row.get(0))?)
}

fn grouped(connection: &Connection, condition: &str, today: &str) -> Result<Vec<(i64, String)>> {
    let sql = format!(
        "SELECT work, group_concat(threads.id, '、') FROM threads JOIN works ON works.id = work
         WHERE turn = ?1 AND waiting_since IS NOT NULL AND removed_at IS NULL AND closed_at IS NULL AND {condition}
         GROUP BY work"
    );
    let mut statement = connection.prepare_cached(&sql)?;
    let rows = statement.query_map(params![Turn::Them, today], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A text that waits for the approval of the user reminds the others already.
const IS_DUE: &str = "due <= ?2 AND NOT is_looked_at AND NOT EXISTS (
    SELECT 1 FROM questions WHERE state = 'open' AND json_extract(content, '$.draft.channel') = threads.channel
    AND json_extract(content, '$.draft.thread_ts') = threads.thread_ts)";

/// Wakes each agent once for all that it has to look at today. The titles may come from others, so only numbers go out.
pub(crate) fn tell(connection: &Connection, now: i64) -> Result<()> {
    if pause::is_stopped(connection) || !is_weekday_morning(connection, now)? {
        return Ok(());
    }
    let today = waits::day(connection, Some(now))?;
    for (work, threads) in grouped(connection, IS_DUE, &today)? {
        let reason = format!("相手の返事を待つやり取り {threads} の、見直す日になった。1 つずつ、{HOW}");
        build::nudge(connection, work, &format!("look-again:{work}:{now}"), &reason, now)?;
        let sql = format!("UPDATE threads SET is_looked_at = 1 WHERE turn = ?1 AND {IS_DUE} AND work = ?3");
        connection.execute(&sql, params![Turn::Them, today, work])?;
    }
    Ok(())
}

/// The agents give a day to the conversations from before once.
pub(crate) fn migrate(connection: &Connection) -> Result<()> {
    connection.execute_batch(CHANGES)?;
    let now: i64 = connection.query_row("SELECT CAST(unixepoch('subsec') * 1000 AS INTEGER)", [], |row| row.get(0))?;
    let today = waits::day(connection, Some(now))?;
    for (work, threads) in grouped(connection, "due IS NULL AND ?2 IS NOT NULL", &today)? {
        let reason = format!(
            "相手の返事を待つやり取りには、見直す日を書くようになった。やり取り {threads} の返事が来ていないかを確かめ、\
             まだ待つなら thread set で due に見直す日を書く。相手が期限を書いていればその日、無ければ 3 営業日後を目安にし、\
             相手の休みの時期なら延ばす"
        );
        build::nudge(connection, work, &format!("look-again-begin:{work}"), &reason, now)?;
    }
    Ok(())
}

impl Ledger {
    pub(crate) fn usual_day(&self, now: i64) -> Result<String> {
        usual_day(&self.connection, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::projects::{self, Spot, Talk};

    /// 2027-01-08 12:00 UTC, a Friday. It is that day after 9:00 in every zone from -3 to +11.
    const NOW: i64 = 1_799_409_600_000;
    const DAY: i64 = 24 * 60 * 60_000;
    const WORK: i64 = 1;

    fn set(ledger: &mut Ledger, ts: &str, turn: Turn, due: Option<&str>, now: i64) -> Result<()> {
        let spot = Spot {
            channel: "C1".into(),
            thread_ts: Some(ts.into()),
            place: "sales".into(),
            link: "https://example.com/1".into(),
            is_direct: false,
        };
        let talk = Talk { title: "Price".into(), turn, next: String::new(), due: due.map(Into::into) };
        ledger.set_thread(WORK, &spot, &talk, now, now)
    }

    fn news(ledger: &mut Ledger, session: i64, now: i64) -> Vec<String> {
        ledger.wake_due(now).unwrap();
        let read = ledger.read_inbox(session, now).unwrap();
        ledger.finish_news(session, now).unwrap();
        read.into_iter().map(|one| one.detail).filter(|one| one.contains("見直す日")).collect()
    }

    #[test]
    fn waiting_needs_a_day_after_today() {
        let (_directory, mut ledger, ..) = building();
        for due in [None, Some("2027-01-07"), Some("2027-01-08")] {
            let error = set(&mut ledger, "1.1", Turn::Them, due, NOW).unwrap_err().to_string();
            assert!(error.contains("2027-01-13"), "{error}");
        }
        set(&mut ledger, "1.1", Turn::Them, Some("2027-01-09"), NOW).unwrap();
        set(&mut ledger, "1.1", Turn::Me, None, NOW).unwrap();
    }

    #[test]
    fn usual_day_leaves_out_the_weekend() {
        let (_directory, ledger, ..) = building();
        let days: Vec<_> = (0..7).map(|day| ledger.usual_day(NOW + day * DAY).unwrap()).collect();
        let expected = ["13", "13", "13", "14", "15", "18", "19"].map(|day| format!("2027-01-{day}"));
        assert_eq!(days, expected);
    }

    #[test]
    fn agent_looks_again_once_on_a_weekday_morning() {
        let (_directory, mut ledger, session, _) = building();
        set(&mut ledger, "1.1", Turn::Them, Some("2027-01-09"), NOW).unwrap();
        set(&mut ledger, "2.1", Turn::Them, Some("2027-01-11"), NOW).unwrap();
        set(&mut ledger, "3.1", Turn::Them, Some("2027-01-12"), NOW).unwrap();
        assert!(news(&mut ledger, session, NOW + DAY).is_empty(), "Saturday");
        let heard = news(&mut ledger, session, NOW + 3 * DAY);
        assert!(matches!(&heard[..], [one] if one.contains("やり取り 1、2 の")), "{heard:?}");
        assert!(news(&mut ledger, session, NOW + 3 * DAY + 1).is_empty());
        set(&mut ledger, "1.1", Turn::Them, Some("2027-01-12"), NOW + 3 * DAY).unwrap();
        let heard = news(&mut ledger, session, NOW + 4 * DAY);
        assert!(matches!(&heard[..], [one] if one.contains("やり取り 1、3 の")), "{heard:?}");
    }

    #[test]
    fn night_is_no_time_to_look_again() {
        let (_directory, ledger, ..) = building();
        let hour = |hour: &str| -> i64 {
            let sql = "SELECT unixepoch('2027-01-08 ' || ?1, 'utc') * 1000";
            ledger.connection.query_row(sql, [hour], |row| row.get(0)).unwrap()
        };
        let is_time = |at: &str| is_weekday_morning(&ledger.connection, hour(at)).unwrap();
        assert_eq!(["08:59", "09:00", "23:00"].map(is_time), [false, true, true]);
    }

    #[test]
    fn nobody_looks_again_after_an_answer_or_in_an_ended_work() {
        let (_directory, mut ledger, session, _) = building();
        set(&mut ledger, "1.1", Turn::Them, Some("2027-01-11"), NOW).unwrap();
        projects::end_wait(&ledger.connection, "C1", "1.1", NOW + 1).unwrap();
        assert!(news(&mut ledger, session, NOW + 3 * DAY).is_empty());
        set(&mut ledger, "2.1", Turn::Them, Some("2027-01-12"), NOW + 3 * DAY).unwrap();
        ledger.close_work(WORK, NOW + 3 * DAY).unwrap().unwrap();
        ledger.wake_due(NOW + 4 * DAY).unwrap();
        let sql = "SELECT count(*) FROM deliveries WHERE source_id LIKE 'look-again:%'";
        assert_eq!(ledger.connection.query_row::<i64, _, _>(sql, [], |row| row.get(0)).unwrap(), 0);
    }

    #[test]
    fn stop_holds_it_until_it_goes_on() {
        let (_directory, mut ledger, session, _) = building();
        set(&mut ledger, "1.1", Turn::Them, Some("2027-01-11"), NOW).unwrap();
        ledger.stop_all(NOW).unwrap();
        assert!(news(&mut ledger, session, NOW + 3 * DAY).is_empty());
        let round = ledger.stopped().unwrap().unwrap().round;
        ledger.go_on(round, NOW + 3 * DAY).unwrap().unwrap();
        assert_eq!(news(&mut ledger, session, NOW + 3 * DAY + 1).len(), 1);
    }

    #[test]
    fn text_that_waits_for_the_user_is_enough() {
        let (_directory, mut ledger, session, _) = building();
        set(&mut ledger, "1.1", Turn::Them, Some("2027-01-11"), NOW).unwrap();
        let sql = r#"INSERT INTO questions (id, work, kind, content, created_at)
                     VALUES (90, 2, '"send"', '{"draft": {"channel": "C1", "thread_ts": "1.1"}}', 1)"#;
        ledger.connection.execute(sql, []).unwrap();
        tell(&ledger.connection, NOW + 3 * DAY).unwrap();
        ledger.connection.execute("DELETE FROM questions WHERE id = 90", []).unwrap();
        let read = ledger.read_inbox(session, NOW + 3 * DAY).unwrap();
        assert!(read.iter().all(|one| !one.detail.contains("見直す日")));
        assert_eq!(news(&mut ledger, session, NOW + 4 * DAY).len(), 1, "the user did not send it");
    }

    #[test]
    fn waits_from_before_get_their_day_once() {
        let (_directory, mut ledger, session, _) = building();
        for ts in ["1.1", "2.1"] {
            set(&mut ledger, ts, Turn::Them, Some("2027-01-11"), NOW).unwrap();
        }
        let sql = "UPDATE threads SET due = NULL WHERE id = 1; ALTER TABLE threads DROP COLUMN is_looked_at;";
        ledger.connection.execute_batch(sql).unwrap();
        migrate(&ledger.connection).unwrap();
        let read = ledger.read_inbox(session, NOW).unwrap();
        let asked: Vec<_> = read.iter().filter(|one| one.detail.contains("見直す日を書く")).collect();
        assert!(matches!(&asked[..], [one] if one.detail.contains("やり取り 1 の")), "{asked:?}");
    }
}
