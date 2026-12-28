//! SQLite storage. An item's state is derived from its unresolved events.
use std::fs::{DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::purge;
use crate::standing::{Standing, Unchecked};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub enum Level {
    Info,
    Attention,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub enum Source {
    Github,
    Linear,
    Slack,
    Claude,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    pub source_id: String,
    pub item_key: String,
    pub source: Source,
    pub level: Level,
    pub kind: String,
    pub actor: String,
    pub title: String,
    /// The start of it, for the list.
    pub summary: String,
    /// All of it with the addresses of links, for the agent of a work.
    pub text: String,
    pub target: String,
    pub occurred_at: i64,
    pub unclassified: bool,
    /// None when agents may get it.
    pub standing: Option<Standing>,
    /// The same for the title, which somebody else may have written. Agents get the event without it.
    pub title_standing: Option<Standing>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Ignore,
    Record(NewEvent),
    ResolveEvent { source_id: String },
    ResolveItem { item_key: String, kind_prefix: Option<String>, until: i64 },
    LowerToInfo { item_key: String, actor: String, since: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Item {
    pub key: String,
    pub source: Source,
    pub level: Level,
    pub title: String,
    pub summary: String,
    pub actor: String,
    pub target: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub open_events: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub occurred_at: i64,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub attention_at: Option<i64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub notified_at: Option<i64>,
    pub done: bool,
    pub unclassified: bool,
    /// Why no agent got one of its unresolved events.
    pub withheld: Option<Standing>,
    /// Why no agent got the title.
    pub withheld_title: Option<Standing>,
}

pub struct Store {
    connection: Connection,
}

const SUMMARY_CHARACTERS: usize = 200;
const DAY_MS: i64 = 86_400_000;
const INFO_LIFETIME_MS: i64 = 7 * DAY_MS;
const DONE_LIFETIME_MS: i64 = 30 * DAY_MS;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY,
    source_id TEXT NOT NULL UNIQUE,
    item_key TEXT NOT NULL,
    source TEXT NOT NULL,
    level TEXT NOT NULL,
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    target TEXT NOT NULL,
    occurred_at INTEGER NOT NULL,
    unclassified INTEGER NOT NULL,
    resolved_at INTEGER
);
CREATE INDEX IF NOT EXISTS events_item ON events (item_key, resolved_at);
CREATE TABLE IF NOT EXISTS notifications (item_key TEXT PRIMARY KEY, notified_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS cursors (channel TEXT PRIMARY KEY, ts TEXT NOT NULL);
";

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Attention => "attention",
        }
    }
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Github => "github",
            Source::Linear => "linear",
            Source::Slack => "slack",
            Source::Claude => "claude",
        }
    }

    pub(crate) fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "github" => Source::Github,
            "linear" => Source::Linear,
            "slack" => Source::Slack,
            "claude" => Source::Claude,
            other => bail!("unknown source in the database: {other}"),
        })
    }
}

/// Slack timestamps are "<seconds>.<sequence>" and must not be compared as floats.
fn slack_ts_order(ts: &str) -> (u64, u64) {
    let (seconds, sequence) = ts.split_once('.').unwrap_or((ts, "0"));
    (seconds.parse().unwrap_or(0), sequence.parse().unwrap_or(0))
}

fn apply_in(connection: &Connection, action: &Action, now: i64) -> Result<()> {
    match action {
        Action::Ignore => {}
        Action::Record(event) => {
            let summary: String = event.summary.chars().take(SUMMARY_CHARACTERS).collect();
            // A redelivered or edited message keeps resolved_at, so an item the user closed stays closed. It keeps
            // its standing, too, because GitHub was asked already, unless GitHub now says to hold it back.
            connection.execute(
                "INSERT INTO events (source_id, item_key, source, level, kind, actor, title, summary, target, occurred_at, unclassified, text, standing, title_standing)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT (source_id) DO UPDATE SET level = excluded.level, kind = excluded.kind, actor = excluded.actor,
                     title = excluded.title, summary = excluded.summary, target = excluded.target,
                     unclassified = excluded.unclassified, text = excluded.text,
                     standing = iif(excluded.standing IN ('outsider', 'unknown'), excluded.standing, standing),
                     title_standing = iif(excluded.title_standing IN ('outsider', 'unknown'), excluded.title_standing, title_standing)",
                params![
                    event.source_id,
                    event.item_key,
                    event.source.as_str(),
                    event.level.as_str(),
                    event.kind,
                    event.actor,
                    event.title,
                    summary,
                    event.target,
                    event.occurred_at,
                    event.unclassified,
                    event.text,
                    event.standing.map(Standing::as_str),
                    event.title_standing.map(Standing::as_str)
                ],
            )?;
        }
        Action::ResolveEvent { source_id } => {
            connection.execute(
                "UPDATE events SET resolved_at = ?2 WHERE source_id = ?1 AND resolved_at IS NULL",
                params![source_id, now],
            )?;
        }
        Action::ResolveItem { item_key, kind_prefix, until } => {
            let prefix = kind_prefix.as_deref().unwrap_or("");
            connection.execute(
                "UPDATE events SET resolved_at = ?4
                 WHERE item_key = ?1 AND substr(kind, 1, length(?2)) = ?2 AND occurred_at <= ?3 AND resolved_at IS NULL",
                params![item_key, prefix, until, now],
            )?;
        }
        Action::LowerToInfo { item_key, actor, since } => {
            connection.execute(
                "UPDATE events SET level = 'info' WHERE item_key = ?1 AND actor = ?2 AND occurred_at >= ?3",
                params![item_key, actor, since],
            )?;
        }
    }
    Ok(())
}

/// Opens the database that every part of hanabotti shares.
pub(crate) fn connect(path: &Path) -> Result<Connection> {
    if let Some(directory) = path.parent().filter(|directory| !directory.exists()) {
        DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    }
    // Create the file first: SQLite gives its -wal and -shm files the same mode.
    OpenOptions::new().create(true).append(true).mode(0o600).open(path)?;
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_millis(5_000))?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    Ok(connection)
}

/// For databases from before events had it.
fn add_column(connection: &mut Connection, name: &str, kind: &str) -> Result<()> {
    let has_column = |connection: &Connection| {
        let sql = "SELECT count(*) > 0 FROM pragma_table_info('events') WHERE name = ?1";
        connection.query_row(sql, [name], |row| row.get::<_, bool>(0))
    };
    if has_column(connection)? {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Another process may have been faster.
    if !has_column(&transaction)? {
        transaction.execute_batch(&format!("ALTER TABLE events ADD COLUMN {name} {kind}"))?;
    }
    transaction.commit()?;
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let mut connection = connect(path)?;
        connection.execute_batch(SCHEMA)?;
        add_column(&mut connection, "text", "TEXT NOT NULL DEFAULT ''")?;
        add_column(&mut connection, "standing", "TEXT")?;
        add_column(&mut connection, "title_standing", "TEXT")?;
        Ok(Store { connection })
    }

    pub fn apply(&mut self, action: &Action, now: i64) -> Result<()> {
        apply_in(&self.connection, action, now)
    }

    /// Where a source other than Slack was read to. It names its cursors with a prefix of its own.
    pub fn set_cursor(&mut self, name: &str, value: &str) -> Result<()> {
        self.connection.execute("INSERT OR REPLACE INTO cursors (channel, ts) VALUES (?1, ?2)", [name, value])?;
        Ok(())
    }

    pub fn apply_with_cursor(&mut self, action: &Action, channel: &str, ts: &str, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        apply_in(&transaction, action, now)?;
        let current: Option<String> = transaction
            .query_row("SELECT ts FROM cursors WHERE channel = ?1", [channel], |row| row.get(0))
            .optional()?;
        if current.is_none_or(|current| slack_ts_order(&current) < slack_ts_order(ts)) {
            transaction.execute("INSERT OR REPLACE INTO cursors (channel, ts) VALUES (?1, ?2)", [channel, ts])?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn items(&self, include_done: bool) -> Result<Vec<Item>> {
        // Show what needs attention, then the newest unresolved event, then the newest event.
        let mut statement = self.connection.prepare(
            "WITH ranked AS (
                SELECT *, row_number() OVER (
                    PARTITION BY item_key ORDER BY resolved_at IS NULL DESC,
                        resolved_at IS NULL AND level = 'attention' DESC, occurred_at DESC, id DESC) AS position
                FROM events),
             totals AS (
                SELECT item_key, count(*) FILTER (WHERE resolved_at IS NULL) AS open_events,
                    max(occurred_at) FILTER (WHERE resolved_at IS NULL AND level = 'attention') AS attention_at,
                    min(standing) FILTER (WHERE resolved_at IS NULL AND standing <> 'unchecked') AS withheld
                FROM events GROUP BY item_key)
             SELECT r.item_key, r.source, r.title, r.summary, r.actor, r.target, t.open_events, r.occurred_at,
                t.attention_at, n.notified_at, r.unclassified, t.withheld, nullif(r.title_standing, 'unchecked')
             FROM ranked r JOIN totals t USING (item_key) LEFT JOIN notifications n USING (item_key)
             WHERE r.position = 1 AND (?1 OR t.open_events > 0)
             ORDER BY r.occurred_at DESC, r.id DESC",
        )?;
        let mut rows = statement.query([include_done])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let open_events: i64 = row.get(6)?;
            let attention_at: Option<i64> = row.get(8)?;
            items.push(Item {
                key: row.get(0)?,
                source: Source::parse(&row.get::<_, String>(1)?)?,
                level: if attention_at.is_some() { Level::Attention } else { Level::Info },
                title: row.get(2)?,
                summary: row.get(3)?,
                actor: row.get(4)?,
                target: row.get(5)?,
                open_events,
                occurred_at: row.get(7)?,
                attention_at,
                notified_at: row.get(9)?,
                done: open_events == 0,
                unclassified: row.get(10)?,
                withheld: row.get::<_, Option<String>>(11)?.map(|text| Standing::parse(&text)).transpose()?,
                withheld_title: row.get::<_, Option<String>>(12)?.map(|text| Standing::parse(&text)).transpose()?,
            });
        }
        Ok(items)
    }

    pub fn mark_done(&mut self, item_key: &str, now: i64) -> Result<()> {
        self.connection.execute(
            "UPDATE events SET resolved_at = ?2 WHERE item_key = ?1 AND resolved_at IS NULL",
            params![item_key, now],
        )?;
        Ok(())
    }

    pub fn mark_notified(&mut self, item_keys: &[String], now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for key in item_keys {
            transaction.execute(
                "INSERT OR REPLACE INTO notifications (item_key, notified_at) VALUES (?1, ?2)",
                params![key, now],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Source ids of the unresolved events of one kind.
    pub fn open_events(&self, kind: &str) -> Result<Vec<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT source_id FROM events WHERE kind = ?1 AND resolved_at IS NULL ORDER BY id")?;
        let ids = statement.query_map([kind], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// What GitHub has to be asked about, the oldest first.
    pub fn unchecked(&self) -> Result<Vec<Unchecked>> {
        let sql =
            "SELECT source_id, item_key, target, occurred_at, ifnull(standing = ?1, 0), ifnull(title_standing = ?1, 0)
                   FROM events WHERE standing = ?1 OR title_standing = ?1 ORDER BY id";
        let read = |row: &rusqlite::Row| {
            Ok(Unchecked {
                source_id: row.get(0)?,
                item_key: row.get(1)?,
                target: row.get(2)?,
                occurred_at: row.get(3)?,
                is_author_open: row.get(4)?,
                is_title_open: row.get(5)?,
            })
        };
        let mut statement = self.connection.prepare(sql)?;
        let found = statement.query_map([Standing::Unchecked.as_str()], read)?.collect::<rusqlite::Result<_>>()?;
        Ok(found)
    }

    pub fn has_open_events(&self, item_key: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE item_key = ?1 AND resolved_at IS NULL)",
            [item_key],
            |row| row.get(0),
        )?)
    }

    pub fn cursor(&self, channel: &str) -> Result<Option<String>> {
        Ok(self
            .connection
            .query_row("SELECT ts FROM cursors WHERE channel = ?1", [channel], |row| row.get(0))
            .optional()?)
    }

    /// Changes all of it or nothing. The tables of the ledger are in the same database.
    pub fn purge(&mut self, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("DELETE FROM events WHERE resolved_at <= ?1", [now - DONE_LIFETIME_MS])?;
        transaction.execute(
            "UPDATE events SET resolved_at = ?1 WHERE resolved_at IS NULL AND item_key IN (
                SELECT item_key FROM events WHERE resolved_at IS NULL GROUP BY item_key
                HAVING max(level = 'attention') = 0 AND max(occurred_at) <= ?2)",
            params![now, now - INFO_LIFETIME_MS],
        )?;
        transaction.execute("DELETE FROM notifications WHERE item_key NOT IN (SELECT item_key FROM events)", [])?;
        purge::purge(&transaction, now)?;
        transaction.commit()?;
        Ok(())
    }

    /// Changes when another connection, such as a hook process, writes to the database.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self.connection.query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const DAY: i64 = 86_400_000;

    fn store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data/test.db")).unwrap();
        (directory, store)
    }

    fn event(id: &str, key: &str, level: Level, at: i64) -> NewEvent {
        NewEvent {
            source_id: id.into(),
            item_key: key.into(),
            source: Source::Github,
            level,
            kind: "comment".into(),
            actor: "alice".into(),
            title: "title".into(),
            summary: "summary".into(),
            text: String::new(),
            target: "https://example.com/1".into(),
            occurred_at: at,
            unclassified: false,
            standing: None,
            title_standing: None,
        }
    }

    fn record(store: &mut Store, event: NewEvent) {
        store.apply(&Action::Record(event), 1_000).unwrap();
    }

    fn only_item(store: &Store) -> Item {
        let mut items = store.items(true).unwrap();
        assert_eq!(items.len(), 1);
        items.remove(0)
    }

    fn event_count(store: &Store) -> i64 {
        store.connection.query_row("SELECT count(*) FROM events", [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn a_verdict_about_the_author_replaces_none_and_is_not_asked_for_again() {
        let (_directory, mut store) = store();
        let with = |standing| NewEvent { standing, ..event("a", "k", Level::Attention, 1) };
        let shown = |store: &Store| (store.items(false).unwrap()[0].withheld, store.unchecked().unwrap().len());
        record(&mut store, with(None));
        record(&mut store, with(Some(Standing::Unchecked)));
        assert_eq!(shown(&store), (None, 0));
        record(&mut store, with(Some(Standing::Outsider)));
        assert_eq!(shown(&store), (Some(Standing::Outsider), 0));
        record(&mut store, with(Some(Standing::Unchecked)));
        assert_eq!(shown(&store), (Some(Standing::Outsider), 0));
    }

    #[test]
    fn item_level_is_the_highest_open_event() {
        let (_guard, mut store) = store();
        record(&mut store, event("1", "k", Level::Attention, 10));
        record(&mut store, event("2", "k", Level::Info, 20));
        let item = only_item(&store);
        assert_eq!((item.level, item.open_events), (Level::Attention, 2));
        assert_eq!(item.attention_at, Some(10));
    }

    #[test]
    fn item_shows_why_it_needs_attention() {
        let (_guard, mut store) = store();
        let mut question = event("1", "k", Level::Attention, 10);
        question.summary = "question".into();
        record(&mut store, question);
        record(&mut store, event("2", "k", Level::Info, 20));
        let item = only_item(&store);
        assert_eq!((item.summary.as_str(), item.occurred_at), ("question", 10));
    }

    #[test]
    fn info_reopens_a_done_item_as_info() {
        let (_guard, mut store) = store();
        record(&mut store, event("1", "k", Level::Attention, 10));
        store.mark_done("k", 15).unwrap();
        assert!(only_item(&store).done);
        assert!(store.items(false).unwrap().is_empty());
        record(&mut store, event("2", "k", Level::Info, 20));
        let item = only_item(&store);
        assert_eq!((item.done, item.level, item.attention_at), (false, Level::Info, None));
    }

    #[test]
    fn redelivery_does_not_reopen_a_done_item() {
        let (_guard, mut store) = store();
        record(&mut store, event("1", "k", Level::Attention, 10));
        store.mark_done("k", 15).unwrap();
        let mut edited = event("1", "k", Level::Attention, 10);
        edited.summary = "edited".into();
        record(&mut store, edited);
        let item = only_item(&store);
        assert_eq!((item.done, item.summary.as_str(), event_count(&store)), (true, "edited", 1));
    }

    #[test]
    fn resolve_event_leaves_other_events_open() {
        let (_guard, mut store) = store();
        record(&mut store, event("1", "k", Level::Attention, 10));
        record(&mut store, event("2", "k", Level::Info, 20));
        store.apply(&Action::ResolveEvent { source_id: "1".into() }, 30).unwrap();
        let item = only_item(&store);
        assert_eq!((item.open_events, item.level), (1, Level::Info));
    }

    #[test]
    fn resolve_item_respects_kind_prefix_and_until() {
        let (_guard, mut store) = store();
        for (id, kind, at) in [("1", "permission:Bash", 10), ("2", "question", 10), ("3", "permission:Bash", 30)] {
            let mut new = event(id, "k", Level::Attention, at);
            new.kind = kind.into();
            record(&mut store, new);
        }
        let action = Action::ResolveItem { item_key: "k".into(), kind_prefix: Some("permission:".into()), until: 20 };
        store.apply(&action, 40).unwrap();
        assert_eq!(store.open_events("permission:Bash").unwrap(), ["3"]);
        assert_eq!(store.open_events("question").unwrap(), ["2"]);
        assert!(store.has_open_events("k").unwrap());
    }

    #[test]
    fn lower_to_info_only_touches_the_same_actor_since() {
        let (_guard, mut store) = store();
        let lower =
            |item_key: &str| Action::LowerToInfo { item_key: item_key.into(), actor: "alice".into(), since: 10 };
        record(&mut store, event("1", "recent", Level::Attention, 10));
        record(&mut store, event("2", "old", Level::Attention, 9));
        let mut other = event("3", "other", Level::Attention, 10);
        other.actor = "bob".into();
        record(&mut store, other);
        for key in ["recent", "old", "other"] {
            store.apply(&lower(key), 20).unwrap();
        }
        let level = |key: &str| store.items(false).unwrap().into_iter().find(|item| item.key == key).unwrap().level;
        assert_eq!(level("recent"), Level::Info);
        assert_eq!(level("old"), Level::Attention);
        assert_eq!(level("other"), Level::Attention);
    }

    #[test]
    fn summary_is_cut_at_200_characters() {
        let (_guard, mut store) = store();
        let mut new = event("1", "k", Level::Info, 10);
        new.summary = "あ".repeat(300);
        record(&mut store, new);
        assert_eq!(only_item(&store).summary.chars().count(), 200);
    }

    #[test]
    fn two_connections_can_write_concurrently() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let store = Store::open(&path).unwrap();
        std::thread::scope(|scope| {
            for worker in 0..2 {
                let path = &path;
                scope.spawn(move || {
                    let mut store = Store::open(path).unwrap();
                    for index in 0..100 {
                        record(&mut store, event(&format!("{worker}-{index}"), "k", Level::Info, 10));
                    }
                });
            }
        });
        assert_eq!(event_count(&store), 200);
    }

    #[test]
    fn another_connection_changes_the_data_version() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let reader = Store::open(&path).unwrap();
        let mut writer = Store::open(&path).unwrap();
        let before = reader.data_version().unwrap();
        record(&mut writer, event("1", "k", Level::Info, 10));
        assert_ne!(reader.data_version().unwrap(), before);
    }

    #[test]
    fn purge_closes_old_info_and_deletes_old_done() {
        let (directory, mut store) = store();
        crate::ledger::Ledger::open(&directory.path().join("data/test.db")).unwrap();
        record(&mut store, event("1", "old-info", Level::Info, 0));
        record(&mut store, event("2", "attention", Level::Attention, 0));
        record(&mut store, event("3", "new-info", Level::Info, DAY));
        store.purge(7 * DAY).unwrap();
        let mut open: Vec<_> = store.items(false).unwrap().into_iter().map(|item| item.key).collect();
        open.sort();
        assert_eq!(open, ["attention", "new-info"]);
        store.purge(37 * DAY - 1).unwrap();
        assert_eq!(event_count(&store), 3);
        store.purge(37 * DAY).unwrap();
        assert!(!store.items(true).unwrap().iter().any(|item| item.key == "old-info"));
        assert!(store.items(false).unwrap().iter().any(|item| item.key == "attention"));
    }

    #[test]
    fn cursor_moves_only_with_a_stored_action() {
        let (_guard, mut store) = store();
        assert_eq!(store.cursor("D1").unwrap(), None);
        store.apply_with_cursor(&Action::Ignore, "D1", "20.1", 0).unwrap();
        store.apply_with_cursor(&Action::Ignore, "D1", "10.1", 0).unwrap();
        assert_eq!(store.cursor("D1").unwrap().as_deref(), Some("20.1"));
    }

    #[test]
    fn mark_notified_is_kept_on_the_item() {
        let (_guard, mut store) = store();
        record(&mut store, event("1", "k", Level::Attention, 10));
        store.mark_notified(&["k".into()], 50).unwrap();
        assert_eq!(only_item(&store).notified_at, Some(50));
    }

    #[test]
    fn database_files_are_private() {
        let (guard, _store) = store();
        let mode = |path: &str| std::fs::metadata(guard.path().join(path)).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode("data"), mode("data/test.db")), (0o700, 0o600));
    }

    #[test]
    fn events_of_an_older_version_stay_and_take_the_full_text() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("data/test.db");
        drop(Store::open(&path).unwrap());
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "ALTER TABLE events DROP COLUMN text;
             INSERT INTO events (source_id, item_key, source, level, kind, actor, title, summary, target, occurred_at,
                unclassified) VALUES ('old', 'old', 'slack', 'attention', 'dm', '', '', 'before', '', 1, 0);",
        )
        .unwrap();
        for _ in 0..2 {
            assert_eq!(Store::open(&path).unwrap().items(false).unwrap()[0].summary, "before");
        }
        let text: String = old.query_row("SELECT text FROM events", [], |row| row.get(0)).unwrap();
        assert_eq!(text, "");
    }
}
