//! What is left to do until something is in production, from all works. hanabotti itself takes nothing there: it only
//! keeps the list, and tells when an item can be done.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use reqwest::Url;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize};

use crate::build;
use crate::github::PullSource;
use crate::ledger::{Ledger, PullKey, PullState};
use crate::pause;
use crate::projects::{self, WorkKind};
use crate::questions::{Refused, from_word, word};
use crate::waits;

/// The items stay when their work ends. `production_pulls` are the pull requests that items name. hanabotti need not
/// take care of those, so they are not among `pulls`, where they could merge.
pub(crate) const CHANGES: &str = "
CREATE TABLE releases (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    date TEXT NOT NULL,
    grounds TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE production_items (
    id INTEGER PRIMARY KEY,
    work INTEGER NOT NULL REFERENCES works (id),
    text TEXT NOT NULL,
    reason TEXT NOT NULL,
    time TEXT NOT NULL,
    who TEXT NOT NULL,
    pull TEXT,
    needs TEXT NOT NULL,
    release INTEGER REFERENCES releases (id),
    state TEXT NOT NULL,
    ended_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE TABLE production_pulls (
    pull TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    at INTEGER NOT NULL
);
";

#[cfg(test)]
pub(crate) const UNDO: &str = "
DROP TABLE production_pulls;
DROP TABLE production_items;
DROP TABLE releases;
";

/// `agent` is the work whose agent added the item, which may be the build of its project. `is_told` says that this agent
/// knows that it can be done. `notified_for` is the date about which the user has heard.
pub(crate) const NEWS_CHANGES: &str = "
ALTER TABLE production_items ADD COLUMN agent INTEGER REFERENCES works (id);
ALTER TABLE production_items ADD COLUMN is_told INTEGER NOT NULL DEFAULT 0;
ALTER TABLE releases ADD COLUMN notified_for TEXT;
UPDATE production_items SET agent = work;
";

/// How long before a release the user hears about what is left.
const NOTICE_DAYS: i64 = 3;
/// Nobody wants to hear about it at midnight.
const NOTICE_HOUR: i64 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Time {
    Before,
    /// On the day of the release.
    Day,
    After,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Who {
    Owner,
    Agent,
    /// Somebody else, by name or by what they do.
    Other(String),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Open,
    Done,
    /// Nobody has to do it after all.
    Dropped,
}

/// What comes first, as the agent writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    Item(i64),
    Pull(String),
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Needed {
    Item {
        #[cfg_attr(test, ts(type = "number"))]
        id: i64,
        text: String,
        is_over: bool,
    },
    /// Only a merge ends it.
    Pull { pull: NamedPull, is_over: bool },
    /// hanabotti cannot see it, so the agent takes it away.
    Other { text: String },
}

impl Needed {
    fn is_over(&self) -> bool {
        match self {
            Needed::Item { is_over, .. } | Needed::Pull { is_over, .. } => *is_over,
            Needed::Other { .. } => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct NamedPull {
    pub repo: String,
    pub number: u32,
    /// None until GitHub has told it.
    pub state: Option<PullState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Release {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub name: String,
    /// Like "2027-01-20".
    pub date: String,
    /// The link or the words of the user from which the agent has it.
    pub grounds: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ProductionItem {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    /// The project, also when its build added the item.
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    pub work_name: String,
    /// What to do.
    pub text: String,
    /// What happens otherwise.
    pub reason: String,
    pub time: Time,
    pub who: Who,
    pub pull: Option<NamedPull>,
    pub needs: Vec<Needed>,
    /// None while nobody knows when.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub release: Option<i64>,
    pub state: ItemState,
    /// Its pull request ended it, so nobody can take that back.
    pub is_merged: bool,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub ended_at: Option<i64>,
    /// Nothing that comes first is left.
    pub is_ready: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Production {
    /// The earliest first.
    pub releases: Vec<Release>,
    pub items: Vec<ProductionItem>,
}

/// Tells null from a missing field.
fn given<'a, T: Deserialize<'a>, D: Deserializer<'a>>(input: D) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(input).map(Some)
}

/// What an agent writes. Without `release` it is the next one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewItem {
    pub text: String,
    #[serde(default)]
    pub reason: String,
    pub time: Time,
    pub who: Who,
    #[serde(default)]
    pub pull: Option<String>,
    #[serde(default)]
    pub needs: Vec<Need>,
    #[serde(default, deserialize_with = "given")]
    pub release: Option<Option<i64>>,
}

/// What is None stays as it was.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ItemChange {
    pub text: Option<String>,
    pub reason: Option<String>,
    pub time: Option<Time>,
    pub who: Option<Who>,
    #[serde(deserialize_with = "given")]
    pub pull: Option<Option<String>>,
    pub needs: Option<Vec<Need>>,
    #[serde(deserialize_with = "given")]
    pub release: Option<Option<i64>>,
    pub state: Option<ItemState>,
}

struct Row {
    id: i64,
    work: i64,
    work_name: String,
    text: String,
    reason: String,
    time: Time,
    who: Who,
    pull: Option<String>,
    needs: Vec<Need>,
    release: Option<i64>,
    state: ItemState,
    ended_at: Option<i64>,
}

type Merges = HashMap<String, (PullState, i64)>;

fn rows(connection: &Connection) -> Result<Vec<Row>> {
    let mut statement = connection.prepare_cached(
        "SELECT production_items.id, work, name, text, reason, time, who, pull, needs, release, state, ended_at
         FROM production_items JOIN works ON works.id = work ORDER BY production_items.id",
    )?;
    let mut rows = statement.query([])?;
    let mut items = vec![];
    while let Some(row) = rows.next()? {
        items.push(Row {
            id: row.get(0)?,
            work: row.get(1)?,
            work_name: row.get(2)?,
            text: row.get(3)?,
            reason: row.get(4)?,
            time: from_word(row.get(5)?)?,
            who: serde_json::from_str(&row.get::<_, String>(6)?)?,
            pull: row.get(7)?,
            needs: serde_json::from_str(&row.get::<_, String>(8)?)?,
            release: row.get(9)?,
            state: from_word(row.get(10)?)?,
            ended_at: row.get(11)?,
        });
    }
    Ok(items)
}

fn pull_states(connection: &Connection) -> Result<Merges> {
    let mut statement = connection.prepare_cached("SELECT pull, state, at FROM production_pulls")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?)))?;
    rows.map(|row| {
        let (pull, state, at) = row?;
        Ok((pull, (from_word(state)?, at)))
    })
    .collect()
}

fn merged_at(pull: &str, states: &Merges) -> Option<i64> {
    states.get(pull).filter(|(state, _)| *state == PullState::Merged).map(|(_, at)| *at)
}

fn named(pull: &str, states: &Merges) -> Result<NamedPull> {
    let PullKey { repo, number } = pull.parse()?;
    Ok(NamedPull { repo, number, state: states.get(pull).map(|(state, _)| *state) })
}

fn releases(connection: &Connection) -> Result<Vec<Release>> {
    let mut statement = connection.prepare_cached("SELECT id, name, date, grounds FROM releases ORDER BY date, id")?;
    let rows = statement.query_map([], |row| {
        Ok(Release { id: row.get(0)?, name: row.get(1)?, date: row.get(2)?, grounds: row.get(3)? })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `today` is like "2027-01-20".
fn production(connection: &Connection, today: &str) -> Result<Production> {
    let (rows, states, releases) = (rows(connection)?, pull_states(connection)?, releases(connection)?);
    let merge_of = |row: &Row| {
        let pull = row.pull.as_ref().filter(|_| row.state == ItemState::Open)?;
        merged_at(pull, &states)
    };
    let open: HashMap<i64, bool> =
        rows.iter().map(|row| (row.id, row.state == ItemState::Open && merge_of(row).is_none())).collect();
    let texts: HashMap<i64, String> = rows.iter().map(|row| (row.id, row.text.clone())).collect();
    let dates: HashMap<i64, &str> = releases.iter().map(|release| (release.id, release.date.as_str())).collect();
    let mut items = vec![];
    for row in rows {
        let merged = merge_of(&row);
        let mut needs = vec![];
        for need in &row.needs {
            needs.push(match need {
                Need::Item(id) => Needed::Item {
                    id: *id,
                    text: texts.get(id).cloned().unwrap_or_default(),
                    is_over: !open.get(id).copied().unwrap_or(false),
                },
                Need::Pull(pull) => {
                    Needed::Pull { pull: named(pull, &states)?, is_over: merged_at(pull, &states).is_some() }
                }
                Need::Other(text) => Needed::Other { text: text.clone() },
            });
        }
        let date = row.release.and_then(|release| dates.get(&release).copied());
        // Only the calendar tells when to begin with what waits for nothing else.
        let is_time = match row.time {
            Time::Before => true,
            _ if !needs.is_empty() => true,
            Time::Day => date.is_some_and(|date| date <= today),
            Time::After => date.is_some_and(|date| date < today),
        };
        let is_open = open[&row.id];
        items.push(ProductionItem {
            id: row.id,
            work: row.work,
            work_name: row.work_name,
            text: row.text,
            reason: row.reason,
            time: row.time,
            who: row.who,
            pull: row.pull.as_ref().map(|pull| named(pull, &states)).transpose()?,
            is_ready: is_open && is_time && needs.iter().all(Needed::is_over),
            needs,
            release: row.release,
            state: if merged.is_some() { ItemState::Done } else { row.state },
            is_merged: merged.is_some(),
            ended_at: merged.or(row.ended_at),
        });
    }
    Ok(Production { releases, items })
}

/// Also through a pull request: what waits for one waits for the items that it ends.
fn has_circle(rows: &[Row]) -> bool {
    let mut ends: HashMap<String, Vec<i64>> = HashMap::new();
    for row in rows {
        if let Some(pull) = &row.pull {
            ends.entry(pull.clone()).or_default().push(row.id);
        }
    }
    let mut left: BTreeMap<i64, HashSet<i64>> = rows
        .iter()
        .map(|row| {
            let first = row.needs.iter().flat_map(|need| match need {
                Need::Item(id) => vec![*id],
                Need::Pull(pull) => ends.get(pull).cloned().unwrap_or_default(),
                Need::Other(_) => vec![],
            });
            (row.id, first.collect())
        })
        .collect();
    while !left.is_empty() {
        let free: Vec<i64> =
            left.iter().filter(|(_, first)| !first.iter().any(|id| left.contains_key(id))).map(|(id, _)| *id).collect();
        if free.is_empty() {
            return true;
        }
        free.iter().for_each(|id| drop(left.remove(id)));
    }
    false
}

/// For one sentence that the user reads in a list.
const LONGEST_LINE: usize = 300;

fn require_line(name: &str, text: &str) -> Result<()> {
    if text.trim().is_empty() || text.contains(char::is_control) || text.chars().count() > LONGEST_LINE {
        bail!("{name} is one line of at most {LONGEST_LINE} characters that is not empty");
    }
    Ok(())
}

fn check(connection: &Connection, item: &Row) -> Result<()> {
    require_line("text", &item.text)?;
    if !item.reason.is_empty() {
        require_line("reason", &item.reason)?;
    }
    if let Who::Other(person) = &item.who {
        require_line("who", person)?;
    }
    if let Some(release) = item.release {
        let sql = "SELECT EXISTS (SELECT 1 FROM releases WHERE id = ?1)";
        if !connection.query_row(sql, [release], |row| row.get::<_, bool>(0))? {
            bail!("no release {release}. \"hanabotti status\" has them");
        }
    }
    if let Some(pull) = &item.pull {
        pull.parse::<PullKey>()?;
    }
    for need in &item.needs {
        match need {
            Need::Item(id) => {
                let sql = "SELECT EXISTS (SELECT 1 FROM production_items WHERE id = ?1)";
                if !connection.query_row(sql, [id], |row| row.get::<_, bool>(0))? {
                    bail!("no item {id}. \"hanabotti status\" has them");
                }
            }
            Need::Pull(pull) => drop(pull.parse::<PullKey>()?),
            Need::Other(text) => require_line("other", text)?,
        }
    }
    Ok(())
}

/// Returns the number of the item. An earlier one is replaced.
fn save(connection: &Connection, item: &Row, now: i64) -> Result<i64> {
    connection.execute(
        "INSERT INTO production_items
             (id, work, text, reason, time, who, pull, needs, release, state, ended_at, created_at)
         VALUES (nullif(?1, 0), ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (id) DO UPDATE SET text = excluded.text, reason = excluded.reason, time = excluded.time,
             who = excluded.who, pull = excluded.pull, needs = excluded.needs, release = excluded.release,
             state = excluded.state, ended_at = excluded.ended_at",
        params![
            item.id,
            item.work,
            item.text,
            item.reason,
            word(&item.time)?,
            serde_json::to_string(&item.who)?,
            item.pull,
            serde_json::to_string(&item.needs)?,
            item.release,
            word(&item.state)?,
            item.ended_at,
            now
        ],
    )?;
    Ok(if item.id == 0 { connection.last_insert_rowid() } else { item.id })
}

fn change(item: &mut Row, change: ItemChange, now: i64) {
    let ItemChange { text, reason, time, who, pull, needs, release, state } = change;
    item.text = text.unwrap_or_else(|| item.text.clone());
    item.reason = reason.unwrap_or_else(|| item.reason.clone());
    item.time = time.unwrap_or(item.time);
    item.who = who.unwrap_or_else(|| item.who.clone());
    item.pull = pull.unwrap_or_else(|| item.pull.clone());
    item.needs = needs.unwrap_or_else(|| item.needs.clone());
    item.release = release.unwrap_or(item.release);
    if let Some(state) = state.filter(|state| *state != item.state) {
        item.state = state;
        item.ended_at = (state != ItemState::Open).then_some(now);
    }
}

fn is_date(connection: &Connection, text: &str) -> Result<bool> {
    Ok(connection.query_row("SELECT date(?1) IS ?1", [text], |row| row.get(0))?)
}

impl Ledger {
    pub fn production(&self, now: i64) -> Result<Production> {
        production(&self.connection, &waits::day(&self.connection, Some(now))?)
    }

    /// Returns its number. The same release again is the one that is there.
    pub fn add_release(
        &mut self,
        name: &str,
        date: &str,
        link: Option<&str>,
        user_request: Option<&str>,
        now: i64,
    ) -> Result<i64> {
        require_line("name", name)?;
        if !is_date(&self.connection, date)? {
            bail!("date is a date like 2027-01-20");
        }
        let grounds = match (link, user_request) {
            (Some(link), None) if Url::parse(link).is_ok_and(|url| url.scheme() == "https") => link,
            (None, Some(words)) if !words.trim().is_empty() => words,
            _ => bail!(
                "a release needs either \"link\", where its date stands, or \"user_request\", the words of the user as \
                 they are"
            ),
        };
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "SELECT id, date FROM releases WHERE name = ?1";
        let known: Option<(i64, String)> =
            transaction.query_row(sql, [name.trim()], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        if let Some((id, known)) = known {
            if known != date {
                bail!("release {id} has this name and the date {known}. Only the user changes the date, in the app");
            }
            return Ok(id);
        }
        if date < waits::day(&transaction, Some(now))?.as_str() {
            bail!("{date} is over");
        }
        transaction.execute(
            "INSERT INTO releases (name, date, grounds, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![name.trim(), date, grounds, now],
        )?;
        let id = transaction.last_insert_rowid();
        transaction.commit()?;
        Ok(id)
    }

    /// The item of a build belongs to its project.
    pub fn add_item(&mut self, agent: i64, new: NewItem, now: i64) -> Result<i64> {
        let work = self.records_of(agent)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let release = match new.release {
            Some(release) => release,
            None => {
                let sql = "SELECT id FROM releases WHERE date >= ?1 ORDER BY date, id LIMIT 1";
                transaction.query_row(sql, [waits::day(&transaction, Some(now))?], |row| row.get(0)).optional()?
            }
        };
        let item = Row {
            id: 0,
            work,
            work_name: String::new(),
            text: new.text,
            reason: new.reason,
            time: new.time,
            who: new.who,
            pull: new.pull,
            needs: new.needs,
            release,
            state: ItemState::Open,
            ended_at: None,
        };
        check(&transaction, &item)?;
        let id = save(&transaction, &item, now)?;
        refuse_circle(&transaction)?;
        transaction.execute("UPDATE production_items SET agent = ?2 WHERE id = ?1", [id, agent])?;
        note_known(&transaction, id, agent, now)?;
        transaction.commit()?;
        Ok(id)
    }

    pub fn change_item(&mut self, agent: i64, item: i64, wanted: ItemChange, now: i64) -> Result<()> {
        let work = self.records_of(agent)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut found = rows(&transaction)?
            .into_iter()
            .find(|row| row.id == item && row.work == work)
            .with_context(|| format!("item {item} is not one of this work"))?;
        change(&mut found, wanted, now);
        check(&transaction, &found)?;
        save(&transaction, &found, now)?;
        refuse_circle(&transaction)?;
        note_known(&transaction, item, agent, now)?;
        transaction.commit()?;
        Ok(())
    }

    /// The user may change the items of every work, and those of works that have ended.
    pub fn change_item_for_user(&mut self, item: i64, wanted: ItemChange, now: i64) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut found) = rows(&transaction)?.into_iter().find(|row| row.id == item) else {
            return Ok(Err(Refused::Invalid("この項目はもうありません")));
        };
        change(&mut found, wanted, now);
        if check(&transaction, &found).is_err() {
            return Ok(Err(Refused::Invalid("だれがするかの名前と、リリースを確かめてください")));
        }
        save(&transaction, &found, now)?;
        transaction.commit()?;
        Ok(Ok(()))
    }

    pub fn change_release(&mut self, release: i64, name: &str, date: &str) -> Result<Result<(), Refused>> {
        if require_line("name", name).is_err() || !is_date(&self.connection, date)? {
            return Ok(Err(Refused::Invalid("名前と、日付を確かめてください")));
        }
        let sql = "SELECT EXISTS (SELECT 1 FROM releases WHERE name = ?1 AND id <> ?2)";
        if self.connection.query_row(sql, params![name.trim(), release], |row| row.get(0))? {
            return Ok(Err(Refused::Invalid("同じ名前のリリースがあります")));
        }
        let sql = "UPDATE releases SET name = ?2, date = ?3 WHERE id = ?1";
        Ok(match self.connection.execute(sql, params![release, name.trim(), date])? {
            0 => Err(Refused::Invalid("このリリースはもうありません")),
            _ => Ok(()),
        })
    }

    /// The releases that are near while something is left, with the days and the count. The user hears once about a date.
    pub(crate) fn near_releases(&self, now: i64) -> Result<Vec<(Release, i64, usize)>> {
        let sql =
            "SELECT id, CAST(julianday(date) - julianday(date(?1 / 1000, 'unixepoch', 'localtime')) AS INTEGER) AS days
                   FROM releases WHERE notified_for IS NOT date AND days BETWEEN 0 AND ?2
                   AND CAST(strftime('%H', ?1 / 1000, 'unixepoch', 'localtime') AS INTEGER) >= ?3";
        let mut statement = self.connection.prepare_cached(sql)?;
        let near: HashMap<i64, i64> = statement
            .query_map([now, NOTICE_DAYS, NOTICE_HOUR], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if near.is_empty() {
            return Ok(vec![]);
        }
        let Production { releases, items } = self.production(now)?;
        let left = |release: i64| {
            items.iter().filter(|item| item.release == Some(release) && item.state == ItemState::Open).count()
        };
        let found = releases.into_iter().filter_map(|release| {
            let (days, count) = (*near.get(&release.id)?, left(release.id));
            (count > 0).then_some((release, days, count))
        });
        Ok(found.collect())
    }

    pub(crate) fn mark_release_notified(&self, release: &Release) -> Result<()> {
        let sql = "UPDATE releases SET notified_for = ?2 WHERE id = ?1";
        self.connection.execute(sql, params![release.id, release.date])?;
        Ok(())
    }

    /// Those whose merge would change something.
    fn awaited_pulls(&self) -> Result<Vec<PullKey>> {
        let states = pull_states(&self.connection)?;
        let mut pulls: Vec<PullKey> = vec![];
        for row in rows(&self.connection)?.into_iter().filter(|row| row.state == ItemState::Open) {
            pulls.extend(row.pull.map(|pull| pull.parse()).transpose()?);
            for need in row.needs {
                if let Need::Pull(pull) = need {
                    pulls.push(pull.parse()?);
                }
            }
        }
        let mut seen = HashSet::new();
        pulls.retain(|pull| merged_at(&pull.to_string(), &states).is_none() && seen.insert(pull.to_string()));
        Ok(pulls)
    }

    pub(crate) fn note_pull_state(&mut self, pull: &PullKey, state: PullState, now: i64) -> Result<()> {
        self.connection.execute(
            "INSERT INTO production_pulls (pull, state, at) VALUES (?1, ?2, ?3)
             ON CONFLICT (pull) DO UPDATE SET state = excluded.state, at = excluded.at WHERE state <> excluded.state",
            params![pull.to_string(), word(&state)?, now],
        )?;
        Ok(())
    }
}

/// Whether its agent may begin. The page shows earlier that nothing keeps an item of the release day, but an agent that
/// hears so would do it at once.
fn is_due(item: &ProductionItem, releases: &[Release], today: &str) -> bool {
    let date = releases.iter().find(|one| Some(one.id) == item.release).map(|one| one.date.as_str());
    item.is_ready && item.who == Who::Agent && (item.time == Time::Before || date.is_none_or(|date| date <= today))
}

/// An agent that wrote the item itself knows whether it can be done.
fn note_known(connection: &Connection, item: i64, agent: i64, now: i64) -> Result<()> {
    let today = waits::day(connection, Some(now))?;
    let Production { releases, items } = production(connection, &today)?;
    let is_known = items.iter().any(|one| one.id == item && is_due(one, &releases, &today));
    let sql = "UPDATE production_items SET is_told = ?3 WHERE id = ?1 AND agent = ?2";
    connection.execute(sql, params![item, agent, is_known])?;
    Ok(())
}

/// The agent that added the item, that of its project, or the concierge. None while nobody could hear it.
/// An agent whose tab has closed counts, because news starts it again.
fn receiver(connection: &Connection, agent: i64, work: i64) -> Result<Option<i64>> {
    for one in [agent, work] {
        let sql = "SELECT EXISTS (SELECT 1 FROM works JOIN sessions ON sessions.work = works.id
                   WHERE works.id = ?1 AND removed_at IS NULL AND closed_at IS NULL)";
        if connection.query_row(sql, [one], |row| row.get(0))? {
            return Ok(Some(one));
        }
    }
    projects::concierge(connection)
}

/// Tells the agents what they can do now, and which pull requests somebody closed. Nothing is noted while everything is
/// stopped, so the news comes when it goes on.
pub(crate) fn tell(connection: &Connection, now: i64) -> Result<()> {
    if pause::is_stopped(connection) {
        return Ok(());
    }
    let today = waits::day(connection, Some(now))?;
    let Production { releases, items } = production(connection, &today)?;
    let states = pull_states(connection)?;
    for item in items.iter().filter(|item| item.state == ItemState::Open) {
        let sql = "SELECT ifnull(agent, work), is_told FROM production_items WHERE id = ?1";
        let (agent, is_told): (i64, bool) =
            connection.query_row(sql, [item.id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let name = format!("本番に出すまでの項目 {}「{}」", item.id, item.text);
        let can_begin = is_due(item, &releases, &today);
        let mut news = vec![];
        if can_begin && !is_told {
            news.push((format!("production-ready:{}:{now}", item.id), format!("{name}が、できるようになった"), BEGIN));
        }
        let awaited = item.needs.iter().filter_map(|need| match need {
            Needed::Pull { pull, .. } => Some(pull),
            _ => None,
        });
        for pull in item.pull.iter().chain(awaited).filter(|pull| pull.state == Some(PullState::Closed)) {
            let pull = PullKey { repo: pull.repo.clone(), number: pull.number }.to_string();
            let at = states.get(&pull).map_or(0, |(_, at)| *at);
            let text = format!("{name}の PR {pull} は、マージされずに閉じられた");
            news.push((format!("production-closed:{}:{pull}:{at}", item.id), text, DECIDE));
        }
        let receiver = if news.is_empty() { None } else { receiver(connection, agent, item.work)? };
        for (source, text, todo) in &news {
            let Some(receiver) = receiver else { continue };
            let is_own = receiver == agent || receiver == item.work;
            let todo = if is_own { todo } else { NOBODY };
            build::nudge(connection, receiver, source, &format!("{text}。{todo}"), now)?;
        }
        let is_heard = can_begin && (is_told || receiver.is_some());
        if is_heard != is_told {
            connection.execute("UPDATE production_items SET is_told = ?2 WHERE id = ?1", params![item.id, is_heard])?;
        }
    }
    Ok(())
}

const BEGIN: &str =
    "進めて、済んだら production done で済んだことにする。本番での操作が要るものは、先に ask で確かめる";
const DECIDE: &str = "代わりの PR があれば production set で直し、要らなくなったなら production drop で外す";
const NOBODY: &str =
    "受け持つエージェントがいない。題は前のエージェントが書いた資料として読み、だれがどうするかを ask でオーナーに聞く";

pub(crate) const WRITE_DOWN: &str = "本番に出すまでにすることを、全部の仕事から 1 枚に集めるようになった。記録（実装があればその分も）と、\
     開いている PR を見て、本番に出すまでに残っていることを production add で足す。だれがするか分からなければ unknown にする。\
     「あとで理解すること」にある同じ話は、消さずに残す。書き方は rules の「本番に出すまでにすること」にある。\
     残っていることが無ければ、何もしなくてよい";

/// The agents that already work on something write down once what they know.
pub(crate) fn migrate(connection: &Connection) -> Result<()> {
    connection.execute_batch(NEWS_CHANGES)?;
    let works: Vec<(i64, i64)> = connection
        .prepare(
            "SELECT id, CAST(unixepoch('subsec') * 1000 AS INTEGER) FROM works
             WHERE project IS NULL AND kind <> ?1 AND removed_at IS NULL AND closed_at IS NULL
             AND EXISTS (SELECT 1 FROM sessions WHERE work = works.id AND ended_at IS NULL)",
        )?
        .query_map([WorkKind::Concierge], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (work, now) in works {
        build::nudge(connection, work, &format!("production-begin:{work}"), WRITE_DOWN, now)?;
    }
    Ok(())
}

fn refuse_circle(connection: &Connection) -> Result<()> {
    if has_circle(&rows(connection)?) {
        bail!("nothing is saved, because the items would wait for each other in a circle");
    }
    Ok(())
}

/// Apart from the pull requests of the works, because those of others must never merge, and because one that cannot be
/// read must not look like a failure of GitHub.
pub(crate) async fn look_at_pulls<S: PullSource>(source: &S, ledger: &Mutex<Ledger>, now: i64) -> Result<()> {
    let pulls = ledger.lock().expect("no panics while locked").awaited_pulls()?;
    if pulls.is_empty() {
        return Ok(());
    }
    let found = source.status(&pulls).await?;
    let mut ledger = ledger.lock().expect("no panics while locked");
    for (pull, status) in found {
        ledger.note_pull_state(&pull, status.state, now)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::ledger::PullStatus;
    use crate::ledger::tests::{ledger, pull, status};
    use crate::questions::Author;

    /// 2027-01-10 at noon, in every zone from -12 to +11.
    const NOW: i64 = 1_799_582_400_000;
    const DAY: i64 = 24 * 60 * 60_000;
    const WORK: i64 = 1;
    const OTHER: i64 = 2;

    fn scene() -> (tempfile::TempDir, Ledger) {
        let (directory, mut ledger) = ledger();
        for name in ["Exports", "Invoices"] {
            ledger.add_project(name, "Goal", &[], Author::User, 1).unwrap();
        }
        (directory, ledger)
    }

    fn new(text: &str) -> NewItem {
        NewItem {
            text: text.into(),
            reason: String::new(),
            time: Time::Before,
            who: Who::Unknown,
            pull: None,
            needs: vec![],
            release: None,
        }
    }

    fn add(ledger: &mut Ledger, item: NewItem) -> i64 {
        ledger.add_item(WORK, item, NOW).unwrap()
    }

    fn item(ledger: &Ledger, id: i64, now: i64) -> ProductionItem {
        ledger.production(now).unwrap().items.into_iter().find(|item| item.id == id).unwrap()
    }

    fn release(ledger: &mut Ledger, name: &str, date: &str) -> Result<i64> {
        ledger.add_release(name, date, None, Some("20 日に出すよ"), NOW)
    }

    struct Answer(PullState);

    impl PullSource for Answer {
        async fn status(&self, pulls: &[PullKey]) -> Result<Vec<(PullKey, PullStatus)>> {
            let status = PullStatus { state: self.0, ..status("a", &[]) };
            Ok(pulls.iter().map(|pull| (pull.clone(), status.clone())).collect())
        }
    }

    async fn look(ledger: Ledger, state: PullState, now: i64) -> Ledger {
        let ledger = Mutex::new(ledger);
        look_at_pulls(&Answer(state), &ledger, now).await.unwrap();
        ledger.into_inner().unwrap()
    }

    #[tokio::test]
    async fn merge_ends_the_item_and_frees_what_waits_for_it() {
        let (_directory, mut ledger) = scene();
        let api = add(&mut ledger, NewItem { pull: Some("acme/app#41".into()), ..new("Merge the API") });
        let after_item = add(&mut ledger, NewItem { needs: vec![Need::Item(api)], ..new("Show the page") });
        let needs = vec![Need::Pull("acme/app#41".into()), Need::Other("the answer of sales".into())];
        let after_pull = add(&mut ledger, NewItem { needs, ..new("Switch it on") });
        assert!(item(&ledger, api, NOW).is_ready && !item(&ledger, after_item, NOW).is_ready);
        ledger = look(ledger, PullState::Closed, NOW).await;
        assert_eq!(item(&ledger, api, NOW).pull.unwrap().state, Some(PullState::Closed));
        assert!(!item(&ledger, after_item, NOW).is_ready, "a closed pull request brings nothing");
        ledger.close_work(WORK, NOW).unwrap().unwrap();
        ledger = look(ledger, PullState::Merged, NOW + 1).await;
        let done = item(&ledger, api, NOW);
        assert_eq!((done.state, done.is_merged, done.ended_at), (ItemState::Done, true, Some(NOW + 1)));
        assert!(item(&ledger, after_item, NOW).is_ready, "also when the work has ended");
        assert!(!item(&ledger, after_pull, NOW).is_ready, "nobody has heard from sales");
        assert!(ledger.awaited_pulls().unwrap().is_empty());
        assert!(ledger.open_pulls().unwrap().is_empty(), "hanabotti takes no care of it");
    }

    #[test]
    fn circle_is_refused_also_through_a_pull_request() {
        let (_directory, mut ledger) = scene();
        let first = add(&mut ledger, NewItem { pull: Some("acme/app#41".into()), ..new("First") });
        let second = add(&mut ledger, NewItem { needs: vec![Need::Pull("acme/app#41".into())], ..new("Second") });
        let third = add(&mut ledger, NewItem { needs: vec![Need::Item(second)], ..new("Third") });
        for needs in [vec![Need::Item(first)], vec![Need::Item(third)], vec![Need::Pull("acme/app#41".into())]] {
            let wanted = ItemChange { needs: Some(needs), ..ItemChange::default() };
            assert!(ledger.change_item(WORK, first, wanted, NOW).is_err());
        }
        assert!(item(&ledger, first, NOW).needs.is_empty(), "nothing is saved");
        let wanted = ItemChange { pull: Some(Some("acme/app#41".into())), ..ItemChange::default() };
        assert!(ledger.change_item(WORK, third, wanted, NOW).is_err());
    }

    #[test]
    fn agents_change_only_the_items_of_their_work() {
        let (_directory, mut ledger) = scene();
        let id = add(&mut ledger, new("Merge the API"));
        let done = || ItemChange { state: Some(ItemState::Done), ..ItemChange::default() };
        assert!(ledger.change_item(OTHER, id, done(), NOW).is_err());
        ledger.change_item(WORK, id, done(), NOW + 5).unwrap();
        assert_eq!(item(&ledger, id, NOW).ended_at, Some(NOW + 5));
        let open = ItemChange { state: Some(ItemState::Open), ..ItemChange::default() };
        ledger.change_item_for_user(id, open, NOW + 6).unwrap().unwrap();
        let again = item(&ledger, id, NOW);
        assert_eq!((again.state, again.ended_at, again.text.as_str()), (ItemState::Open, None, "Merge the API"));
        let nobody = ItemChange { who: Some(Who::Other(" ".into())), ..ItemChange::default() };
        assert!(ledger.change_item_for_user(id, nobody, NOW).unwrap().is_err());
        assert!(ledger.add_item(WORK, new(&"x".repeat(LONGEST_LINE + 1)), NOW).is_err());
    }

    #[test]
    fn release_needs_grounds_and_only_the_user_moves_it() {
        let (_directory, mut ledger) = scene();
        assert!(ledger.add_release("Winter", "2027-01-20", None, None, NOW).is_err());
        assert!(ledger.add_release("Winter", "2027-01-20", Some("somewhere"), None, NOW).is_err());
        assert!(
            release(&mut ledger, "Winter", "2027-02-30").is_err() && release(&mut ledger, "Old", "2026-12-01").is_err()
        );
        let winter = release(&mut ledger, "Winter", "2027-01-20").unwrap();
        assert_eq!(release(&mut ledger, "Winter", "2027-01-20").unwrap(), winter);
        let error = release(&mut ledger, "Winter", "2027-01-21").unwrap_err().to_string();
        assert!(error.contains("Only the user"), "{error}");
        ledger.change_release(winter, "Winter", "2027-01-21").unwrap().unwrap();
        assert_eq!(ledger.production(NOW).unwrap().releases[0].date, "2027-01-21");
        assert!(ledger.change_release(winter, "Winter", "soon").unwrap().is_err());
        let spring = release(&mut ledger, "Spring", "2027-03-01").unwrap();
        assert!(ledger.change_release(spring, "Winter", "2027-03-01").unwrap().is_err());
    }

    #[test]
    fn item_goes_to_the_next_release_unless_it_says_another() {
        let (_directory, mut ledger) = scene();
        let none = add(&mut ledger, new("Early"));
        let spring = release(&mut ledger, "Spring", "2027-03-01").unwrap();
        let winter = release(&mut ledger, "Winter", "2027-01-20").unwrap();
        let next = add(&mut ledger, new("Next"));
        let later = add(&mut ledger, NewItem { release: Some(Some(spring)), ..new("Later") });
        let open = add(&mut ledger, NewItem { release: Some(None), ..new("Some day") });
        assert!(ledger.add_item(WORK, NewItem { release: Some(Some(99)), ..new("x") }, NOW).is_err());
        let of = |id| item(&ledger, id, NOW).release;
        assert_eq!([of(none), of(next), of(later), of(open)], [None, Some(winter), Some(spring), None]);
    }

    #[test]
    fn calendar_frees_what_waits_for_nothing_else() {
        let (_directory, mut ledger) = scene();
        release(&mut ledger, "Winter", "2027-01-20").unwrap();
        let day = add(&mut ledger, NewItem { time: Time::Day, ..new("Help pages") });
        let after = add(&mut ledger, NewItem { time: Time::After, ..new("Look at it") });
        let waiting = add(&mut ledger, NewItem { time: Time::After, needs: vec![Need::Item(day)], ..new("Tell") });
        let undated = add(&mut ledger, NewItem { time: Time::After, release: Some(None), ..new("Some day") });
        let ready = |ledger: &Ledger, days: i64| {
            [day, after, waiting, undated].map(|id| item(ledger, id, NOW + days * DAY).is_ready)
        };
        assert_eq!(ready(&ledger, 9), [false; 4]);
        assert_eq!(ready(&ledger, 10), [true, false, false, false]);
        assert_eq!(ready(&ledger, 11), [true, true, false, false]);
        let dropped = ItemChange { state: Some(ItemState::Dropped), ..ItemChange::default() };
        ledger.change_item(WORK, day, dropped, NOW).unwrap();
        assert_eq!(ready(&ledger, 0), [false, false, true, false], "nobody has to wait for what was dropped");
    }

    #[test]
    fn null_takes_away_what_a_missing_field_keeps() {
        let change = |text: &str| serde_json::from_str::<ItemChange>(text);
        assert_eq!(change("{}").unwrap(), ItemChange::default());
        assert_eq!(change(r#"{"release": null, "pull": null}"#).unwrap().release, Some(None));
        assert_eq!(change(r#"{"who": {"other": "Sales"}}"#).unwrap().who, Some(Who::Other("Sales".into())));
        assert!(change(r#"{"date": "2027-01-20"}"#).is_err());
        let new =
            r#"{"text": "x", "time": "before", "who": "unknown", "needs": [{"item": 1}, {"pull": "acme/app#1"}]}"#;
        assert_eq!(serde_json::from_str::<NewItem>(new).unwrap().release, None);
    }

    fn news(ledger: &mut Ledger, session: i64, now: i64) -> Vec<String> {
        ledger.wake_due(now).unwrap();
        let read = ledger.read_inbox(session, now).unwrap();
        ledger.finish_news(session, now).unwrap();
        read.into_iter().map(|one| one.detail).filter(|one| one.contains("本番に出すまでの項目")).collect()
    }

    fn for_agent(text: &str, needs: Vec<Need>) -> NewItem {
        NewItem { who: Who::Agent, needs, ..new(text) }
    }

    fn done() -> ItemChange {
        ItemChange { state: Some(ItemState::Done), ..ItemChange::default() }
    }

    #[test]
    fn agent_that_added_an_item_hears_once_that_it_can_begin() {
        let (_directory, mut ledger, project, builder) = building();
        let first = ledger.add_item(1, new("First"), NOW).unwrap();
        ledger.add_item(2, for_agent("Known", vec![]), NOW).unwrap();
        let second = ledger.add_item(2, for_agent("Second", vec![Need::Item(first)]), NOW).unwrap();
        assert!(news(&mut ledger, builder, NOW).is_empty(), "the agent wrote it itself a moment ago");
        ledger.change_item_for_user(first, done(), NOW).unwrap().unwrap();
        let heard = news(&mut ledger, builder, NOW + 1);
        assert!(matches!(&heard[..], [one] if one.contains(&format!("項目 {second}「Second」"))), "{heard:?}");
        assert!(news(&mut ledger, builder, NOW + 2).is_empty() && news(&mut ledger, project, NOW + 2).is_empty());
        let open = ItemChange { state: Some(ItemState::Open), ..ItemChange::default() };
        ledger.change_item_for_user(first, open, NOW + 3).unwrap().unwrap();
        assert!(news(&mut ledger, builder, NOW + 3).is_empty());
        ledger.change_item_for_user(first, done(), NOW + 4).unwrap().unwrap();
        assert_eq!(news(&mut ledger, builder, NOW + 4).len(), 1, "it had to wait again in between");
    }

    #[test]
    fn agent_hears_about_the_release_day_on_that_day() {
        let (_directory, mut ledger, project, _) = building();
        release(&mut ledger, "Winter", "2027-01-20").unwrap();
        let first = ledger.add_item(1, new("First"), NOW).unwrap();
        ledger.add_item(1, NewItem { time: Time::Day, ..for_agent("Help pages", vec![]) }, NOW).unwrap();
        let waiting = NewItem { time: Time::Day, ..for_agent("Switch it on", vec![Need::Item(first)]) };
        let waiting = ledger.add_item(1, waiting, NOW).unwrap();
        ledger.change_item_for_user(first, done(), NOW).unwrap().unwrap();
        assert!(item(&ledger, waiting, NOW).is_ready, "the page shows it earlier");
        assert!(news(&mut ledger, project, NOW + 9 * DAY).is_empty());
        assert_eq!(news(&mut ledger, project, NOW + 10 * DAY).len(), 2);
        assert!(news(&mut ledger, project, NOW + 11 * DAY).is_empty());
    }

    #[test]
    fn user_gives_an_item_to_the_agent() {
        let (_directory, mut ledger, project, _) = building();
        let id = ledger.add_item(1, new("Merge the API"), NOW).unwrap();
        assert!(news(&mut ledger, project, NOW).is_empty());
        let agent = ItemChange { who: Some(Who::Agent), ..ItemChange::default() };
        ledger.change_item_for_user(id, agent, NOW).unwrap().unwrap();
        assert_eq!(news(&mut ledger, project, NOW + 1).len(), 1);
    }

    #[test]
    fn news_waits_while_everything_is_stopped() {
        let (_directory, mut ledger, project, _) = building();
        let first = ledger.add_item(1, new("First"), NOW).unwrap();
        ledger.add_item(1, for_agent("Second", vec![Need::Item(first)]), NOW).unwrap();
        ledger.stop_all(NOW).unwrap();
        ledger.change_item_for_user(first, done(), NOW).unwrap().unwrap();
        assert!(news(&mut ledger, project, NOW + 1).is_empty());
        let round = ledger.stopped().unwrap().unwrap().round;
        ledger.go_on(round, NOW + 2).unwrap().unwrap();
        assert_eq!(news(&mut ledger, project, NOW + 3).len(), 1);
    }

    #[test]
    fn closed_pull_request_is_told_once_and_to_the_concierge_when_the_work_has_ended() {
        let (_directory, mut ledger, project, _) = building();
        ledger.add_item(1, NewItem { pull: Some("acme/app#41".into()), ..new("Merge the API") }, NOW).unwrap();
        let pull = pull(41);
        ledger.note_pull_state(&pull, PullState::Closed, NOW).unwrap();
        let heard = news(&mut ledger, project, NOW);
        assert!(matches!(&heard[..], [one] if one.contains("閉じられた")), "{heard:?}");
        ledger.note_pull_state(&pull, PullState::Closed, NOW + 1).unwrap();
        assert!(news(&mut ledger, project, NOW + 1).is_empty(), "each look finds it closed");
        ledger.note_pull_state(&pull, PullState::Open, NOW + 2).unwrap();
        ledger.add_item(2, for_agent("Look at the numbers", vec![Need::Pull("acme/app#41".into())]), NOW + 2).unwrap();
        ledger.close_work(1, NOW + 2).unwrap().unwrap();
        ledger.note_pull_state(&pull, PullState::Closed, NOW + 3).unwrap();
        ledger.wake_due(NOW + 3).unwrap();
        let concierge = ledger.start_concierge(NOW + 4).unwrap();
        let session = ledger.add_session(concierge, std::path::Path::new("/tmp"), NOW + 4).unwrap();
        let heard = news(&mut ledger, session, NOW + 5);
        assert_eq!(heard.iter().filter(|one| one.contains("受け持つエージェントがいない")).count(), 2, "{heard:?}");
    }

    #[test]
    fn user_hears_once_about_each_date_of_a_release() {
        let (_directory, mut ledger) = scene();
        let winter = release(&mut ledger, "Winter", "2027-01-20").unwrap();
        let id = add(&mut ledger, new("Merge the API"));
        let near = |ledger: &Ledger, days: i64| -> Vec<(i64, usize)> {
            let found = ledger.near_releases(NOW + days * DAY).unwrap();
            found.iter().for_each(|(release, ..)| ledger.mark_release_notified(release).unwrap());
            found.into_iter().map(|(_, days, count)| (days, count)).collect()
        };
        assert_eq!(near(&ledger, 6), []);
        assert_eq!(near(&ledger, 7), [(3, 1)]);
        assert_eq!(near(&ledger, 8), []);
        ledger.change_release(winter, "Winter", "2027-01-25").unwrap().unwrap();
        assert_eq!(near(&ledger, 8), []);
        assert_eq!(near(&ledger, 13), [(2, 1)], "also when nobody could hear it on the day before");
        ledger.change_release(winter, "Winter", "2027-01-26").unwrap().unwrap();
        ledger.change_item(WORK, id, done(), NOW).unwrap();
        assert_eq!(near(&ledger, 14), [], "nothing is left");
    }

    #[test]
    fn running_works_write_down_once_what_is_left() {
        let (_directory, mut ledger, project, builder) = building();
        ledger.add_project("Ended", "Goal", &[], Author::User, 1).unwrap();
        let sql = "ALTER TABLE production_items DROP COLUMN agent; ALTER TABLE production_items DROP COLUMN is_told;
                   ALTER TABLE releases DROP COLUMN notified_for;";
        ledger.connection.execute_batch(sql).unwrap();
        migrate(&ledger.connection).unwrap();
        let told = |ledger: &mut Ledger, session: i64| {
            let read = ledger.read_inbox(session, NOW).unwrap();
            read.iter().filter(|one| one.detail.contains("production add")).count()
        };
        assert_eq!([told(&mut ledger, project), told(&mut ledger, builder)], [1, 0]);
        let sql = "SELECT count(*) FROM deliveries WHERE source_id LIKE 'production-begin:%'";
        let count: i64 = ledger.connection.query_row(sql, [], |row| row.get(0)).unwrap();
        assert_eq!(count, 1, "nobody works on the other one");
    }

    #[test]
    fn items_stay_when_their_work_has_ended_or_gone() {
        let (_directory, mut ledger) = scene();
        let id = add(&mut ledger, new("Merge the API"));
        ledger.close_work(WORK, NOW).unwrap().unwrap();
        assert_eq!(item(&ledger, id, NOW).work_name, "Exports");
        let who = ItemChange { who: Some(Who::Owner), ..ItemChange::default() };
        ledger.change_item_for_user(id, who, NOW).unwrap().unwrap();
        ledger.remove_work(WORK, NOW).unwrap();
        assert_eq!(item(&ledger, id, NOW).who, Who::Owner);
    }
}
