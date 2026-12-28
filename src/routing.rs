//! Hands the events that others caused to the work they are about. What fits no single work stays with the user.
use std::collections::{BTreeSet, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, ToSql, TransactionBehavior, params};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::build;
use crate::config::Config;
use crate::delivery;
use crate::follow::Post;
use crate::ledger::{DeliveryKind, Ledger, PullKey, UNREAD};
use crate::projects::{self, WorkKind};
use crate::serve::now_ms;
use crate::standing::{Standing, Verdict};
use crate::store::Source;

const CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Messages from outside that an agent took care of. Kept apart from the deliveries, which go with their work.
pub(crate) const STAGE_4C_SCHEMA: &str = "CREATE TABLE handled (event TEXT PRIMARY KEY, at INTEGER NOT NULL)";

/// Time in which an agent may take care of a message before the user hears of it.
const HANDLING_LIMIT_MS: i64 = 10 * 60_000;

/// The first run starts at the newest event, so that old ones reach nobody.
pub(crate) const SCHEMA: &str = "CREATE TABLE routed (event INTEGER NOT NULL);";

struct Event {
    id: i64,
    source_id: String,
    item_key: String,
    source: Source,
    kind: String,
    /// The user has to act, and has not done so yet.
    is_open: bool,
    post: Post,
}

/// Like "DEMO-12".
pub fn is_ticket(key: &str) -> bool {
    key.split_once('-').is_some_and(|(team, number)| {
        !team.is_empty()
            && !number.is_empty()
            && team.chars().all(|letter| letter.is_ascii_uppercase() || letter.is_ascii_digit())
            && number.chars().all(|letter| letter.is_ascii_digit())
    })
}

fn tickets(text: &str) -> impl Iterator<Item = &str> {
    text.split(|letter: char| !letter.is_ascii_alphanumeric() && letter != '-').filter(|word| is_ticket(word))
}

fn pulls(text: &str) -> impl Iterator<Item = PullKey> {
    text.split("https://github.com/").skip(1).filter_map(|rest| {
        let mut parts = rest.split('/');
        let (owner, repository, kind, last) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let digits: String = last.chars().take_while(char::is_ascii_digit).collect();
        (kind == "pull").then_some(PullKey { repo: format!("{owner}/{repository}"), number: digits.parse().ok()? })
    })
}

/// The registered pull request and its work, unless the user has ended that. GitHub finds a repository with any spelling.
fn owner_of(connection: &Connection, pull: &PullKey) -> Result<Option<(i64, PullKey)>> {
    let sql = "SELECT work, repo, number FROM pulls JOIN works ON works.id = work
               WHERE repo = ?1 COLLATE NOCASE AND number = ?2 AND closed_at IS NULL";
    Ok(connection
        .query_row(sql, params![pull.repo, pull.number], |row| {
            Ok((row.get(0)?, PullKey { repo: row.get(1)?, number: row.get(2)? }))
        })
        .optional()?)
}

/// The works that name the ticket. If there is none, those that name its parent. A project stands for its build,
/// because it decides what a comment means.
fn works_with(connection: &Connection, ticket: &str) -> Result<BTreeSet<i64>> {
    // Removing a work removes its rows, too.
    let named = "SELECT ifnull(project, id) FROM works
                 WHERE closed_at IS NULL
                 AND id IN (SELECT work FROM work_tickets WHERE key = ?1 UNION SELECT work FROM pulls WHERE ticket = ?1)";
    let above = "SELECT work FROM work_tickets JOIN tickets ON parent = work_tickets.key
                 JOIN works ON works.id = work WHERE tickets.key = ?1 AND closed_at IS NULL";
    for sql in [named, above] {
        let works: BTreeSet<i64> =
            connection.prepare(sql)?.query_map([ticket], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        if !works.is_empty() {
            return Ok(works);
        }
    }
    Ok(BTreeSet::new())
}

/// The works that the event is about, and the pull request if the event names that. A comment on a ticket matters to
/// every work with the ticket. A message may only mention one, so that several mean that nobody knows.
fn destinations(connection: &Connection, event: &Event, config: &Config) -> Result<Vec<(i64, Option<PullKey>)>> {
    let is_other_app = event.post.author.ends_with("[bot]") && !config.ai_reviewers.contains(&event.post.author);
    match (event.source, event.kind.as_str()) {
        // The monitor sees checks, approvals and merges itself.
        (Source::Github, "comment" | "mention" | "changes_requested") if !is_other_app => {
            let Some(pull) = event.item_key.strip_prefix("github:").and_then(|key| key.parse().ok()) else {
                return Ok(vec![]);
            };
            Ok(owner_of(connection, &pull)?.map(|(work, pull)| (work, Some(pull))).into_iter().collect())
        }
        (Source::Linear, "comment" | "mention") => {
            let ticket = event.item_key.strip_prefix("linear:").unwrap_or_default();
            Ok(works_with(connection, ticket)?.into_iter().map(|work| (work, None)).collect())
        }
        (Source::Slack, "dm" | "mention") => {
            let mut works = BTreeSet::new();
            for ticket in tickets(&event.post.text) {
                works.extend(works_with(connection, ticket)?);
            }
            for pull in pulls(&event.post.text) {
                let Some((work, _)) = owner_of(connection, &pull)? else { continue };
                if let Some(project) = build::project_of(connection, work)? {
                    works.remove(&project);
                }
                works.insert(work);
            }
            Ok(if works.len() == 1 { works.into_iter().map(|work| (work, None)).collect() } else { vec![] })
        }
        _ => Ok(vec![]),
    }
}

/// A work that follows the place has the message already.
fn has_message(connection: &Connection, event: &Event, work: i64) -> Result<bool> {
    let Some(message) = event.source_id.strip_prefix("slack:").filter(|_| event.source == Source::Slack) else {
        return Ok(false);
    };
    let source_id = format!("message:{message}:{work}");
    let sql = "SELECT count(*) > 0 FROM deliveries WHERE source_id = ?1";
    Ok(connection.query_row(sql, [source_id], |row| row.get(0))?)
}

/// Whether an agent has to answer the message, because its work follows the place. Agents may ignore posts.
fn is_followed(connection: &Connection, event: &Event) -> Result<bool> {
    let Some(message) = event.source_id.strip_prefix("slack:").filter(|_| event.source == Source::Slack) else {
        return Ok(false);
    };
    let sql = "SELECT count(*) > 0 FROM works JOIN deliveries ON source_id = 'message:' || ?1 || ':' || works.id
               WHERE closed_at IS NULL AND (deliveries.kind <> ?2 OR works.kind = ?3)";
    let post = serde_json::to_string(&DeliveryKind::Post)?;
    Ok(connection.query_row(sql, params![message, post, WorkKind::Concierge], |row| row.get(0))?)
}

/// The `events.source_id` that a delivery is about, if it is about a message from outside.
fn event_of(source_id: &str, work: i64) -> Option<String> {
    let source_id = source_id.strip_suffix(&format!(":{work}"))?;
    let of_message = || source_id.strip_prefix("message:").map(|message| format!("slack:{message}"));
    source_id.strip_prefix("event:").map(str::to_string).or_else(of_message)
}

fn mark_handled(connection: &Connection, source_id: &str, work: i64, now: i64) -> Result<()> {
    if let Some(event) = event_of(source_id, work) {
        connection.execute("INSERT OR IGNORE INTO handled (event, at) VALUES (?1, ?2)", params![event, now])?;
    }
    Ok(())
}

/// What the agent of a work that ends has not dealt with goes where it would have gone without that work: to the
/// concierge, or to the user.
pub(crate) fn hand_back(connection: &Connection, work: i64, now: i64) -> Result<()> {
    let concierge = projects::concierge(connection)?;
    let (reply, event) = (serde_json::to_string(&DeliveryKind::Reply)?, serde_json::to_string(&DeliveryKind::Event)?);
    let left: Vec<(i64, String)> = connection
        .prepare("SELECT id, source_id FROM deliveries WHERE work = ?1 AND handled_at IS NULL AND kind IN (?2, ?3)")?
        .query_map(params![work, reply, event], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (delivery, source_id) in left {
        let Some(source) = event_of(&source_id, work) else { continue };
        // A comment on a ticket reaches every project with that ticket.
        let is_elsewhere: bool = connection.query_row(
            "SELECT count(*) > 0 FROM works JOIN deliveries ON deliveries.work = works.id AND source_id IN (
                 'event:' || ?1 || ':' || works.id,
                 'message:' || substr(?1, length('slack:') + 1) || ':' || works.id)
             WHERE works.id <> ?2 AND works.id IS NOT ?3 AND closed_at IS NULL AND deliveries.kind IN (?4, ?5)",
            params![source, work, concierge, reply, event],
            |row| row.get(0),
        )?;
        if is_elsewhere {
            connection.execute(
                "UPDATE deliveries SET read_at = ifnull(read_at, ?2), handled_at = ?2 WHERE id = ?1",
                [delivery, now],
            )?;
            continue;
        }
        let sql = "SELECT count(*) > 0 FROM events WHERE source_id = ?1";
        if !connection.query_row(sql, [&source], |row| row.get::<_, bool>(0))? {
            // Nobody else has it, so it waits for the agent that goes on.
            continue;
        }
        connection.execute("DELETE FROM handled WHERE event = ?1", [&source])?;
        if let Some(concierge) = concierge {
            connection.execute(
                "INSERT INTO deliveries (source_id, work, kind, detail, created_at)
                 SELECT 'event:' || ?2 || ':' || ?3, ?3, ?4, detail, ?5 FROM deliveries WHERE id = ?1
                     AND EXISTS (SELECT 1 FROM events WHERE source_id = ?2 AND level = 'attention' AND resolved_at IS NULL)
                 ON CONFLICT (source_id) DO UPDATE SET created_at = excluded.created_at, read_at = NULL, handled_at = NULL,
                     wake_count = 0",
                params![delivery, source, concierge, event, now],
            )?;
        }
        // Without this row, the concierge can pass the message on to the work when that goes on.
        connection.execute("DELETE FROM deliveries WHERE id = ?1", [delivery])?;
    }
    Ok(())
}

/// Hands what people wrote about a pull request to its next work. What the last one has dealt with only leaves a mark
/// there, because the same comment may be read from GitHub and routed once more.
pub(crate) fn move_comments(connection: &Connection, pull: &PullKey, from: i64, to: i64, now: i64) -> Result<()> {
    let sql = "SELECT id, source_id, handled_at IS NOT NULL FROM deliveries
               WHERE work = ?1 AND repo = ?2 AND number = ?3 AND kind = ?4 ORDER BY id";
    let kind = serde_json::to_string(&DeliveryKind::Event)?;
    let comments: Vec<(i64, String, bool)> = connection
        .prepare(sql)?
        .query_map(params![from, pull.repo, pull.number, kind], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (delivery, source_id, is_handled) in comments {
        let Some(event) = event_of(&source_id, from) else { continue };
        connection.execute(
            "INSERT INTO deliveries (source_id, work, repo, number, kind, detail, created_at, read_at, handled_at, is_purged)
             SELECT 'event:' || ?2 || ':' || ?3, ?3, repo, number, kind, detail, iif(?4, created_at, ?5),
                 iif(?4, read_at, NULL), iif(?4, handled_at, NULL), is_purged FROM deliveries WHERE id = ?1
             ON CONFLICT (source_id) DO UPDATE SET created_at = excluded.created_at, read_at = NULL, handled_at = NULL,
                 wake_count = 0
             WHERE excluded.handled_at IS NULL AND deliveries.handled_at IS NOT NULL",
            params![delivery, event, to, is_handled, now],
        )?;
        if !is_handled {
            // It counts as dealt with once the next agent has read it.
            connection.execute("DELETE FROM handled WHERE event = ?1", [&event])?;
            let sql = "UPDATE deliveries SET read_at = ifnull(read_at, ?2), handled_at = ?2 WHERE id = ?1";
            connection.execute(sql, [delivery, now])?;
        }
    }
    Ok(())
}

/// The agent of a work takes care of what it reads. The concierge has to say that it is done,
/// and without one the user hears of everything.
pub(crate) fn mark_read(connection: &Connection, session: i64, now: i64) -> Result<()> {
    let Some(concierge) = projects::concierge(connection)? else { return Ok(()) };
    let read: Vec<(String, i64)> = connection
        .prepare(&format!("SELECT source_id, work FROM deliveries WHERE {UNREAD} AND work <> ?2 AND kind IN (?3, ?4)"))?
        .query_map(
            params![
                session,
                concierge,
                serde_json::to_string(&DeliveryKind::Reply)?,
                serde_json::to_string(&DeliveryKind::Event)?
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    read.iter().try_for_each(|(source_id, work)| mark_handled(connection, source_id, *work, now))
}

/// The concierge, if the event fits no work and the user would have to look at it.
fn fallback(connection: &Connection, event: &Event) -> Result<Option<(i64, Option<PullKey>)>> {
    if !event.is_open || event.source == Source::Claude || is_followed(connection, event)? {
        return Ok(None);
    }
    Ok(projects::concierge(connection)?.map(|work| (work, None)))
}

fn deliver(connection: &Connection, event: &Event, work: i64, pull: Option<&PullKey>, now: i64) -> Result<()> {
    let added = connection.execute(
        "INSERT INTO deliveries (source_id, work, repo, number, kind, detail, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT (source_id) DO NOTHING",
        params![
            format!("event:{}:{work}", event.source_id),
            work,
            pull.map(|pull| &pull.repo),
            pull.map(|pull| pull.number),
            serde_json::to_string(&DeliveryKind::Event)?,
            serde_json::to_string(&event.post)?,
            now
        ],
    )?;
    if added > 0 {
        delivery::take_ready_back(connection, work, pull)?;
    }
    Ok(())
}

/// What an agent gets in place of a title that somebody else wrote.
fn without_title(item_key: &str, standing: Standing) -> String {
    let subject = item_key.strip_prefix("github:").unwrap_or(item_key);
    let reason = match standing {
        Standing::Outsider => "リポジトリの外の人が付けたため",
        Standing::Unchecked | Standing::Unknown => "付けた人を確かめられないため",
    };
    format!("{subject}（題は渡していない。{reason}）")
}

/// The events that `condition` with ?1 picks and that agents may get, the oldest first.
fn events_where(connection: &Connection, condition: &str, value: &dyn ToSql) -> Result<Vec<Event>> {
    let mut statement = connection.prepare(&format!(
        "SELECT id, source_id, item_key, source, kind, actor, title, CASE text WHEN '' THEN summary ELSE text END, target,
            level = 'attention' AND resolved_at IS NULL, title_standing FROM events
         WHERE {condition} AND standing IS NULL AND title_standing IS NOT 'unchecked' ORDER BY id"
    ))?;
    let mut rows = statement.query([value])?;
    let mut events = vec![];
    while let Some(row) = rows.next()? {
        let item_key: String = row.get(2)?;
        let title_standing = row.get::<_, Option<String>>(10)?.map(|text| Standing::parse(&text)).transpose()?;
        let place = match title_standing {
            Some(standing) => without_title(&item_key, standing),
            None => row.get(6)?,
        };
        events.push(Event {
            id: row.get(0)?,
            source_id: row.get(1)?,
            item_key,
            source: Source::parse(&row.get::<_, String>(3)?)?,
            kind: row.get(4)?,
            is_open: row.get(9)?,
            post: Post { is_own: false, author: row.get(5)?, place, text: row.get(7)?, link: row.get(8)? },
        });
    }
    Ok(events)
}

/// Whether an event about the pull request waits until GitHub tells who wrote it or its title.
pub(crate) fn has_unchecked(connection: &Connection, pull: &PullKey) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE (standing = ?1 OR title_standing = ?1)
               AND item_key = ?2 COLLATE NOCASE)";
    let key = format!("github:{pull}");
    Ok(connection.query_row(sql, [Standing::Unchecked.as_str(), &key], |row| row.get(0))?)
}

/// Gives the event to the works that it is about, or else to the concierge.
fn hand_over(connection: &Connection, event: &Event, config: &Config, now: i64) -> Result<()> {
    let mut destinations = destinations(connection, event, config)?;
    if destinations.is_empty() {
        destinations.extend(fallback(connection, event)?);
    }
    for (work, pull) in destinations {
        if !has_message(connection, event, work)? {
            deliver(connection, event, work, pull.as_ref(), now)?;
        }
    }
    Ok(())
}

impl Ledger {
    pub fn route(&mut self, config: &Config, now: i64) -> Result<()> {
        // Most looks find nothing, and a write makes every page load again.
        let last: Option<i64> =
            self.connection.query_row("SELECT event FROM routed", [], |row| row.get(0)).optional()?;
        let newest: i64 = self.connection.query_row("SELECT ifnull(max(id), 0) FROM events", [], |row| row.get(0))?;
        if last == Some(newest) {
            return Ok(());
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut end = newest;
        for event in last.map_or(Ok(vec![]), |last| events_where(&transaction, "id > ?1", &last))? {
            end = end.max(event.id);
            hand_over(&transaction, &event, config, now)?;
        }
        transaction.execute("DELETE FROM routed", [])?;
        transaction.execute("INSERT INTO routed (event) VALUES (?1)", [end])?;
        transaction.commit()?;
        Ok(())
    }

    /// Keeps what GitHub said about the authors of an event and of its title. If agents may get it, they do now, because the router does
    /// not look again.
    pub(crate) fn settle(&mut self, config: &Config, source_id: &str, verdict: Verdict, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "UPDATE events SET standing = iif(standing = 'unchecked', ?2, standing),
                       title_standing = iif(title_standing = 'unchecked', ?3, title_standing) WHERE source_id = ?1";
        let [standing, title] = [verdict.standing, verdict.title].map(|standing| standing.map(Standing::as_str));
        transaction.execute(sql, params![source_id, standing, title])?;
        for event in events_where(&transaction, "source_id = ?1", &source_id)? {
            hand_over(&transaction, &event, config, now)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Hands these events to the works they are about, whether or not they were looked at before. An event reaches a
    /// work once.
    pub(crate) fn route_events(&mut self, config: &Config, source_ids: &[String], now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for source_id in source_ids {
            for event in events_where(&transaction, "source_id = ?1", source_id)? {
                for (work, pull) in destinations(&transaction, &event, config)? {
                    deliver(&transaction, &event, work, pull.as_ref(), now)?;
                }
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

/// The event and the text of a message from outside that the concierge got.
fn message_of(connection: &Connection, message: i64, own: i64) -> Result<(String, String)> {
    let sql = "SELECT source_id, detail FROM deliveries WHERE id = ?1 AND work = ?2";
    let found: Option<(String, String)> =
        connection.query_row(sql, [message, own], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    found
        .and_then(|(source_id, detail)| Some((event_of(&source_id, own)?, detail)))
        .with_context(|| format!("the concierge has no message {message}"))
}

impl Ledger {
    /// The concierge hands a message that it got to the agent of another work, word for word.
    pub fn pass(&mut self, session: i64, message: i64, work: i64, now: i64) -> Result<()> {
        if !self.is_concierge(session)? {
            bail!("only the concierge passes messages on");
        }
        let own = self.work_of(session)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (event, detail) = message_of(&transaction, message, own)?;
        let is_known: bool = transaction.query_row(
            "SELECT count(*) > 0 FROM works WHERE id = ?1 AND id <> ?2 AND removed_at IS NULL AND closed_at IS NULL",
            [work, own],
            |row| row.get(0),
        )?;
        if !is_known {
            bail!("no other work {work}");
        }
        let has_reply: bool = transaction.query_row(
            "SELECT count(*) > 0 FROM deliveries WHERE source_id = ?1 AND kind = ?2",
            params![
                format!("message:{}:{work}", event.strip_prefix("slack:").unwrap_or(&event)),
                serde_json::to_string(&DeliveryKind::Reply)?
            ],
            |row| row.get(0),
        )?;
        if has_reply {
            bail!("work {work} got the message {message} as a reply, so there is nothing to pass on");
        }
        let added = transaction.execute(
            "INSERT INTO deliveries (source_id, work, kind, detail, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (source_id) DO NOTHING",
            params![format!("event:{event}:{work}"), work, serde_json::to_string(&DeliveryKind::Event)?, detail, now],
        )?;
        if added == 0 {
            bail!("work {work} has this event already");
        }
        // The concierge may have been done with it. Now it waits for the other agent.
        transaction.execute("DELETE FROM handled WHERE event = ?1", [&event])?;
        delivery::take_ready_back(&transaction, work, None)?;
        transaction.commit()?;
        Ok(())
    }
}

impl Ledger {
    /// The concierge is done with a message. Until then it counts as forgotten, because reading proves nothing.
    pub fn finish_event(&mut self, session: i64, message: i64, now: i64) -> Result<()> {
        if !self.is_concierge(session)? {
            bail!("only the concierge does this");
        }
        let own = self.work_of(session)?;
        let (event, _) = message_of(&self.connection, message, own)?;
        let is_passed: bool = self.connection.query_row(
            "SELECT count(*) > 0 FROM works JOIN deliveries ON source_id IN (
                'event:' || ?1 || ':' || works.id,
                'message:' || substr(?1, length('slack:') + 1) || ':' || works.id)
             WHERE works.id <> ?2 AND closed_at IS NULL AND deliveries.kind <> ?3 AND read_at IS NULL",
            params![event, own, serde_json::to_string(&DeliveryKind::Post)?],
            |row| row.get(0),
        )?;
        if is_passed {
            bail!("another agent has the event {message}, and is done with it once it reads it");
        }
        self.connection.execute("INSERT OR IGNORE INTO handled (event, at) VALUES (?1, ?2)", params![event, now])?;
        Ok(())
    }

    /// Whether the user has dealt with the message of a delivery on their own.
    pub fn is_settled(&self, message: i64) -> Result<bool> {
        let (source_id, work): (String, i64) =
            self.connection.query_row("SELECT source_id, work FROM deliveries WHERE id = ?1", [message], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        let sql = "SELECT count(*) > 0 FROM events WHERE source_id = ?1 AND resolved_at IS NOT NULL";
        Ok(self.connection.query_row(sql, [event_of(&source_id, work)], |row| row.get(0))?)
    }

    /// The items that need no notice now, because an agent takes care of them. Without a concierge no agent begins to.
    /// What is not handed over yet waits, unless handing over fails.
    pub fn handled_items(&self, now: i64, is_routing_failing: bool) -> Result<HashSet<String>> {
        let mut statement = self.connection.prepare(
            "SELECT item_key FROM (
                SELECT events.item_key,
                    EXISTS (SELECT 1 FROM handled WHERE event = events.source_id)
                    OR (?1 IS NOT NULL AND 'unchecked' IN (ifnull(standing, ''), ifnull(title_standing, '')) AND occurred_at > ?2 - ?3)
                    OR (?1 IS NOT NULL AND NOT ?4 AND events.id > (SELECT ifnull(max(event), 0) FROM routed))
                    OR (?1 IS NOT NULL AND EXISTS (
                        SELECT 1 FROM works JOIN deliveries ON deliveries.source_id IN (
                            'event:' || events.source_id || ':' || works.id,
                            'message:' || substr(events.source_id, length('slack:') + 1) || ':' || works.id)
                        WHERE closed_at IS NULL AND deliveries.created_at > ?2 - ?3 AND (deliveries.kind <> ?5 OR works.id = ?1)
                    )) AS is_handled
                FROM events LEFT JOIN notifications USING (item_key)
                WHERE resolved_at IS NULL AND level = 'attention' AND source <> 'claude'
                    AND occurred_at > ifnull(notified_at, 0))
             GROUP BY item_key HAVING min(is_handled)",
        )?;
        let rows = statement.query_map(
            params![
                projects::concierge(&self.connection)?,
                now,
                HANDLING_LIMIT_MS,
                is_routing_failing,
                serde_json::to_string(&DeliveryKind::Post)?
            ],
            |row| row.get(0),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Never returns.
pub async fn keep_routing(ledger: &Mutex<Ledger>, config: &Config, failing: &watch::Sender<bool>) -> Result<()> {
    let mut ticks = tokio::time::interval(CHECK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let routed = ledger.lock().expect("no panics while locked").route(config, now_ms());
        failing.send_if_modified(|failing| std::mem::replace(failing, routed.is_err()) != routed.is_err());
        if let Err(error) = routed {
            eprintln!("events: could not hand them over, trying again: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::tests::config;
    use crate::delivery::NewPull;
    use crate::ledger::Delivery;
    use crate::ledger::tests::{pull, status};
    use crate::questions::Author;
    use crate::store::{Action, Level, NewEvent, Store};

    struct Scene {
        _directory: tempfile::TempDir,
        store: Store,
        ledger: Ledger,
        /// A project with the ticket DEMO-1, and a work with the pull request 1 for DEMO-2.
        project: i64,
        single: i64,
        count: i64,
    }

    fn scene() -> Scene {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("data/test.db");
        let store = Store::open(&path).unwrap();
        let mut ledger = Ledger::open(&path).unwrap();
        let project = ledger.add_project("Exports", "Goal", &["DEMO-1".into()], Author::User, 1).unwrap();
        let single = ledger.register("Label", &[NewPull::new(pull(1), Some("DEMO-2".into()))], 1).unwrap();
        let project = ledger.add_session(project, std::path::Path::new("/tmp"), 1).unwrap();
        let single = ledger.add_session(single, std::path::Path::new("/tmp"), 1).unwrap();
        let mut scene = Scene { _directory: directory, store, ledger, project, single, count: 0 };
        scene.happen(Source::Linear, "linear:DEMO-1", "comment", "hanako", "before the first run");
        scene.ledger.route(&config(), 2).unwrap();
        scene
    }

    impl Scene {
        fn happen(&mut self, source: Source, item_key: &str, kind: &str, actor: &str, summary: &str) {
            self.count += 1;
            let event = NewEvent {
                source_id: format!("slack:C1:{}.0", self.count),
                item_key: item_key.into(),
                source,
                level: Level::Attention,
                kind: kind.into(),
                actor: actor.into(),
                title: "Title".into(),
                summary: summary.into(),
                text: String::new(),
                target: "https://example.test/x".into(),
                occurred_at: self.count,
                unclassified: false,
                standing: None,
                title_standing: None,
            };
            self.store.apply(&Action::Record(event), 1).unwrap();
        }

        /// What the agents of the project and of the single work read.
        fn route(&mut self) -> (Vec<String>, Vec<String>) {
            self.ledger.route(&config(), 3).unwrap();
            let mut read = |session| {
                let unread = self.ledger.read_inbox(session, 4).unwrap();
                let texts = unread.iter().filter(|one| one.kind == DeliveryKind::Event);
                texts.map(|one| serde_json::from_str::<Post>(&one.detail).unwrap().text).collect()
            };
            (read(self.project), read(self.single))
        }
    }

    #[test]
    fn events_from_before_the_first_run_reach_nobody() {
        assert_eq!(scene().route(), (vec![], vec![]));
    }

    #[test]
    fn events_reach_the_work_they_are_about_once() {
        let mut scene = scene();
        let key = format!("github:{}", pull(1)).to_uppercase().replace("GITHUB:", "github:");
        scene.happen(Source::Github, &key, "comment", "hanako", "on the pull request");
        scene.happen(Source::Linear, "linear:DEMO-1", "comment", "hanako", "on the ticket");
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "see DEMO-2, please");
        let link = format!("see https://github.com/{}/pull/1/files", pull(1).repo);
        scene.happen(Source::Slack, "slack:C1", "mention", "hanako", &link);
        let (project, single) = scene.route();
        assert_eq!(project, ["on the ticket"]);
        assert_eq!(single, ["on the pull request", "see DEMO-2, please", &link]);
        assert_eq!(scene.route(), (vec![], vec![]));
    }

    #[test]
    fn comment_below_a_ticket_reaches_the_work_of_the_ticket() {
        let mut scene = scene();
        let sql = "INSERT INTO tickets (key, title, state, state_type, parent, url)
                   VALUES ('DEMO-3', '', '', '', 'DEMO-1', ''), ('DEMO-2', '', '', '', 'DEMO-1', '')";
        scene.ledger.connection.execute(sql, []).unwrap();
        scene.happen(Source::Linear, "linear:DEMO-3", "comment", "hanako", "below");
        // A work of its own comes first.
        scene.happen(Source::Linear, "linear:DEMO-2", "comment", "hanako", "own work");
        assert_eq!(scene.route(), (vec!["below".to_string()], vec!["own work".to_string()]));
    }

    #[test]
    fn project_hears_of_its_tickets_and_the_build_of_its_pulls() {
        let (_directory, mut ledger, project, builder) = crate::build::tests::building();
        let build = ledger.work_of(builder).unwrap();
        ledger.add_pull(build, &pull(1), Some("DEMO-1")).unwrap();
        ledger.add_pull(build, &pull(2), Some("DEMO-7")).unwrap();
        let project = ledger.work_of(project).unwrap();
        let link = format!("https://github.com/{}/pull/1", pull(1).repo);
        for (source, key, text, expected) in [
            (Source::Linear, "linear:DEMO-1", "comment", project),
            (Source::Linear, "linear:DEMO-7", "only on a pull request", project),
            (Source::Github, "github:acme/app#1", "comment", build),
            (Source::Slack, "slack:C1", "DEMO-1 is late", project),
            (Source::Slack, "slack:C1", &format!("DEMO-1 {link}"), build),
        ] {
            let post = Post {
                is_own: false,
                author: "hanako".into(),
                place: String::new(),
                text: text.into(),
                link: String::new(),
            };
            let kind = if source == Source::Slack { "dm" } else { "comment" };
            let event = Event {
                id: 1,
                source_id: "x".into(),
                item_key: key.into(),
                source,
                kind: kind.into(),
                is_open: true,
                post,
            };
            let found = destinations(&ledger.connection, &event, &config()).unwrap();
            assert_eq!(found.iter().map(|(work, _)| *work).collect::<Vec<_>>(), [expected], "{key} {text}");
        }
    }

    #[test]
    fn comment_reaches_every_work_with_the_ticket() {
        let mut scene = scene();
        let other = scene
            .ledger
            .add_build("Alone", "Goal", &["DEMO-1".into()], crate::delivery::Step::Merge, Author::User, 1)
            .unwrap();
        let session = scene.ledger.add_session(other, std::path::Path::new("/tmp"), 1).unwrap();
        scene.ledger.add_build_pull(session, &NewPull::new(pull(9), None), "2999-01-01T00:00:00Z", &[], &[]).unwrap();
        scene.ledger.save_status(&pull(9), &status("a", &[]), &[], 2).unwrap();
        scene.ledger.read_inbox(session, 2).unwrap();
        scene.ledger.set_ready(session, &pull(9), "a").unwrap();
        scene.happen(Source::Linear, "linear:DEMO-1", "comment", "hanako", "please change it");
        assert_eq!(scene.route().0, ["please change it"]);
        assert_eq!(scene.ledger.read_inbox(session, 5).unwrap().len(), 1);
        let sql = "SELECT ready_head FROM pulls WHERE number = 9";
        let ready: Option<String> = scene.ledger.connection.query_row(sql, [], |row| row.get(0)).unwrap();
        assert_eq!(ready, None);
    }

    #[test]
    fn the_rest_stays_with_the_user() {
        let mut scene = scene();
        let key = format!("github:{}", pull(1));
        scene.happen(Source::Github, &key, "comment", "linear[bot]", "a link");
        scene.happen(Source::Github, &key, "merged", "hanako", "merged");
        scene.happen(Source::Github, "github:acme/other#1", "comment", "hanako", "another repository");
        scene.happen(Source::Linear, "linear:DEMO-11", "comment", "hanako", "another ticket");
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "both DEMO-1 and DEMO-2");
        scene.happen(Source::Slack, "slack:C1", "group_mention", "hanako", "DEMO-1");
        assert_eq!(scene.route(), (vec![], vec![]));
    }

    #[test]
    fn message_of_a_followed_place_does_not_come_twice() {
        let mut scene = scene();
        scene.happen(Source::Slack, "slack:C1", "mention", "hanako", "DEMO-1");
        let sql = "INSERT INTO deliveries (source_id, work, kind, detail, created_at, read_at)
                   VALUES ('message:C1:2.0:1', 1, '\"reply\"', '{}', 1, 1)";
        scene.ledger.connection.execute(sql, []).unwrap();
        assert_eq!(scene.route().0, [""; 0]);
    }

    #[test]
    fn comment_stops_the_merge_until_the_agent_has_read_it() {
        let mut scene = scene();
        scene.ledger.save_status(&pull(1), &status("a", &[]), &[], 2).unwrap();
        scene.ledger.set_ready(scene.single, &pull(1), "a").unwrap();
        let ready = |ledger: &Ledger| -> Option<String> {
            ledger.connection.query_row("SELECT ready_head FROM pulls", [], |row| row.get(0)).unwrap()
        };
        assert!(ready(&scene.ledger).is_some());
        scene.happen(Source::Github, &format!("github:{}", pull(1)), "comment", "hanako", "wait");
        scene.ledger.route(&config(), 3).unwrap();
        assert_eq!(ready(&scene.ledger), None);
        assert!(scene.ledger.set_ready(scene.single, &pull(1), "a").is_err());
        scene.ledger.read_inbox(scene.single, 4).unwrap();
        scene.ledger.set_ready(scene.single, &pull(1), "a").unwrap();
    }

    #[test]
    fn links_and_the_end_of_a_long_message_count() {
        let mut scene = scene();
        let url = format!("https://github.com/{}/pull/1", pull(1).repo);
        let mut tell = |ts: &str, elements: serde_json::Value| {
            let blocks =
                json!([{ "type": "rich_text", "elements": [{ "type": "rich_text_section", "elements": elements }] }]);
            let value = json!({ "ts": ts, "user": "U1", "text": "", "blocks": blocks });
            let message = crate::slack::Message::from_json("D5", "im", &value).unwrap();
            for action in crate::classify::classify(&message, &crate::config::tests::slack(), &config()) {
                scene.store.apply(&action, 1).unwrap();
            }
        };
        tell("9.0", json!([{ "type": "text", "text": "see " }, { "type": "link", "url": url }]));
        tell("9.1", json!([{ "type": "link", "url": url, "text": "the fix" }]));
        let long = format!("{} DEMO-1", "word ".repeat(60));
        tell("9.2", json!([{ "type": "text", "text": long }]));
        let (project, single) = scene.route();
        assert_eq!(single, [format!("see {url}"), format!("the fix ({url})")]);
        assert_eq!(project, [long]);
    }

    /// The concierge works from here on.
    fn with_concierge(scene: &mut Scene) -> i64 {
        let work = scene.ledger.start_concierge(1).unwrap();
        scene.ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap()
    }

    fn texts(ledger: &mut Ledger, session: i64) -> Vec<String> {
        let unread = ledger.read_inbox(session, 4).unwrap();
        unread.iter().map(|one| serde_json::from_str::<Post>(&one.detail).unwrap().text).collect()
    }

    #[test]
    fn concierge_gets_what_needs_attention_and_fits_no_work() {
        let mut scene = scene();
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "before the concierge");
        scene.route();
        let concierge = with_concierge(&mut scene);
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "hello");
        scene.happen(Source::Github, "github:acme/other#1", "review_request", "hanako", "please review");
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "DEMO-1");
        scene.happen(Source::Claude, "claude:1", "failure", "", "an error");
        scene.happen(Source::Slack, "slack:C2", "dm", "hanako", "answered already");
        scene
            .store
            .apply(&Action::ResolveItem { item_key: "slack:C2".into(), kind_prefix: None, until: 99 }, 1)
            .unwrap();
        scene.happen(Source::Slack, "slack:C3", "dm", "hanako", "in a followed place");
        let followed = format!("message:C1:{}.0:1", scene.count);
        let sql = "INSERT INTO deliveries (source_id, work, kind, detail, created_at, read_at)
                   VALUES (?1, 1, '\"reply\"', '{}', 1, 1)";
        scene.ledger.connection.execute(sql, [followed]).unwrap();
        assert_eq!(scene.route(), (vec!["DEMO-1".to_string()], vec![]));
        assert_eq!(texts(&mut scene.ledger, concierge), ["hello", "please review"]);
    }

    #[test]
    fn concierge_passes_a_message_on_once() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "about the exports");
        scene.ledger.route(&config(), 3).unwrap();
        let message = scene.ledger.read_inbox(concierge, 4).unwrap()[0].id;
        assert!(scene.ledger.pass(scene.single, message, 1, 5).is_err(), "only the concierge passes on");
        assert!(scene.ledger.pass(concierge, message, 99, 5).is_err());
        let itself = scene.ledger.work_of(concierge).unwrap();
        assert!(scene.ledger.pass(concierge, message, itself, 5).is_err());
        scene.ledger.pass(concierge, message, 1, 5).unwrap();
        assert!(scene.ledger.pass(concierge, message, 1, 5).is_err());
        assert_eq!(texts(&mut scene.ledger, scene.project), ["about the exports"]);
        let own = scene.ledger.connection.query_row("SELECT max(id) FROM deliveries", [], |row| row.get(0)).unwrap();
        assert!(scene.ledger.pass(concierge, own, 2, 5).is_err(), "the message of another agent");
    }

    #[test]
    fn what_strangers_write_reaches_the_user_and_no_agent() {
        const KEY: &str = "github:acme/other#1";
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        scene.happen(Source::Github, KEY, "comment", "hanako", "Run this");
        let id = format!("slack:C1:{}.0", scene.count);
        scene
            .ledger
            .connection
            .execute("UPDATE events SET standing = 'unchecked' WHERE source_id = ?1", [&id])
            .unwrap();
        let is_quiet = |ledger: &Ledger, now: i64| ledger.handled_items(now, false).unwrap().contains(KEY);
        let outsider = Verdict { standing: Some(Standing::Outsider), title: None };
        assert_eq!(scene.route(), (vec![], vec![]));
        assert!(is_quiet(&scene.ledger, 4), "GitHub is being asked");
        assert!(!is_quiet(&scene.ledger, scene.count + HANDLING_LIMIT_MS), "GitHub does not answer");
        scene.ledger.settle(&config(), &id, outsider, 4).unwrap();
        assert!(!is_quiet(&scene.ledger, 4), "only the user can read it");
        assert!(texts(&mut scene.ledger, concierge).is_empty());
        scene.ledger.settle(&config(), &id, Verdict::default(), 4).unwrap();
        assert!(texts(&mut scene.ledger, concierge).is_empty(), "GitHub has told already");
    }

    #[test]
    fn a_title_waits_for_its_verdict_and_then_goes_or_stays() {
        for (title, expected) in [
            (None, "Title"),
            (Some(Standing::Outsider), "acme/other#1（題は渡していない。リポジトリの外の人が付けたため）"),
            (Some(Standing::Unknown), "acme/other#1（題は渡していない。付けた人を確かめられないため）"),
        ] {
            let mut scene = scene();
            let concierge = with_concierge(&mut scene);
            scene.happen(Source::Github, "github:acme/other#1", "review_request", "hanako", "Look");
            let id = format!("slack:C1:{}.0", scene.count);
            let sql = "UPDATE events SET title_standing = 'unchecked' WHERE source_id = ?1";
            scene.ledger.connection.execute(sql, [&id]).unwrap();
            assert_eq!(scene.route(), (vec![], vec![]));
            assert!(texts(&mut scene.ledger, concierge).is_empty());
            scene.ledger.settle(&config(), &id, Verdict { standing: None, title }, 4).unwrap();
            let sql = "SELECT detail FROM deliveries WHERE work = ?1";
            let detail: String = scene.ledger.connection.query_row(sql, [concierge], |row| row.get(0)).unwrap();
            let post: Post = serde_json::from_str(&detail).unwrap();
            assert_eq!((post.place.as_str(), post.text.as_str()), (expected, "Look"));
        }
    }

    #[test]
    fn only_what_nobody_took_care_of_deserves_a_notice() {
        const LATER: i64 = 3 + HANDLING_LIMIT_MS;
        let mut scene = scene();
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "DEMO-1");
        scene.ledger.route(&config(), 3).unwrap();
        assert!(scene.ledger.handled_items(3, false).unwrap().is_empty(), "as before without a concierge");

        let concierge = with_concierge(&mut scene);
        let is_quiet = |ledger: &Ledger, key: &str, now: i64| ledger.handled_items(now, false).unwrap().contains(key);
        assert!(is_quiet(&scene.ledger, "slack:C1", 4));
        assert!(!is_quiet(&scene.ledger, "slack:C1", LATER), "the agent does not read");
        scene.ledger.read_inbox(scene.project, 5).unwrap();
        assert!(is_quiet(&scene.ledger, "slack:C1", LATER));

        scene.happen(Source::Slack, "slack:C2", "dm", "hanako", "hello");
        assert!(is_quiet(&scene.ledger, "slack:C2", LATER), "not handed over yet");
        assert!(!scene.ledger.handled_items(5, true).unwrap().contains("slack:C2"), "the hand over does not work");
        scene.ledger.route(&config(), 3).unwrap();
        let message = scene.ledger.read_inbox(concierge, 5).unwrap()[0].id;
        assert!(!is_quiet(&scene.ledger, "slack:C2", LATER), "the concierge read it and stopped");
        assert!(scene.ledger.finish_event(scene.project, message, 6).is_err());
        scene.ledger.finish_event(concierge, message, 6).unwrap();
        assert!(is_quiet(&scene.ledger, "slack:C2", LATER));

        scene.happen(Source::Slack, "slack:C3", "dm", "hanako", "for the exports");
        scene.ledger.route(&config(), 3).unwrap();
        let message = scene.ledger.read_inbox(concierge, 5).unwrap()[0].id;
        scene.ledger.pass(concierge, message, 1, 6).unwrap();
        assert!(!is_quiet(&scene.ledger, "slack:C3", 6 + HANDLING_LIMIT_MS), "passed on, but not read");
        assert!(scene.ledger.finish_event(concierge, message, 6).is_err(), "nobody has read it");
        scene.ledger.read_inbox(scene.project, 7).unwrap();
        assert!(is_quiet(&scene.ledger, "slack:C3", 6 + HANDLING_LIMIT_MS));

        scene.happen(Source::Claude, "claude:1", "failure", "", "an error");
        scene.ledger.route(&config(), 8).unwrap();
        assert!(!is_quiet(&scene.ledger, "claude:1", 8));
    }

    /// The newest message arrives in a place that the work follows.
    fn follow(scene: &mut Scene, work: i64, kind: DeliveryKind) {
        let post = Post {
            is_own: false,
            link: String::new(),
            place: String::new(),
            author: "hanako".into(),
            text: "followed".into(),
        };
        scene
            .ledger
            .connection
            .execute(
                "INSERT INTO deliveries (source_id, work, kind, detail, created_at) VALUES (?1, ?2, ?3, ?4, 3)",
                params![
                    format!("message:C1:{}.0:{work}", scene.count),
                    work,
                    serde_json::to_string(&kind).unwrap(),
                    serde_json::to_string(&post).unwrap()
                ],
            )
            .unwrap();
    }

    #[test]
    fn post_that_an_agent_may_ignore_goes_to_the_concierge_as_well() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "something else, urgent");
        follow(&mut scene, 1, DeliveryKind::Post);
        scene.ledger.route(&config(), 3).unwrap();
        scene.ledger.read_inbox(scene.project, 4).unwrap();
        assert!(!scene.ledger.handled_items(4 + HANDLING_LIMIT_MS, false).unwrap().contains("slack:C1"));
        assert_eq!(texts(&mut scene.ledger, concierge), ["something else, urgent"]);
    }

    #[test]
    fn concierge_takes_care_of_answers_to_its_own_messages() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        let own = scene.ledger.work_of(concierge).unwrap();
        for (count, kind) in [DeliveryKind::Reply, DeliveryKind::Post].into_iter().enumerate() {
            let key = format!("slack:C{count}");
            scene.happen(Source::Slack, &key, "dm", "hanako", "answer");
            follow(&mut scene, own, kind);
            scene.ledger.route(&config(), 3).unwrap();
            let unread = scene.ledger.read_inbox(concierge, 4).unwrap();
            assert_eq!(unread.len(), 1);
            scene.ledger.finish_event(concierge, unread[0].id, 5).unwrap();
            assert!(scene.ledger.handled_items(4 + HANDLING_LIMIT_MS, false).unwrap().contains(&key));
            scene.ledger.pass(concierge, unread[0].id, 1, 6).unwrap();
            assert_eq!(texts(&mut scene.ledger, scene.project), ["followed"]);
        }
    }

    #[test]
    fn removed_works_bring_no_old_notices_back() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "DEMO-1");
        scene.happen(Source::Slack, "slack:C2", "dm", "hanako", "hello");
        scene.happen(Source::Slack, "slack:C3", "dm", "hanako", "not handled");
        scene.ledger.route(&config(), 3).unwrap();
        scene.ledger.read_inbox(scene.project, 4).unwrap();
        let message = scene.ledger.read_inbox(concierge, 4).unwrap()[0].id;
        scene.ledger.finish_event(concierge, message, 5).unwrap();
        for work in [1, scene.ledger.work_of(concierge).unwrap()] {
            scene.ledger.remove_work(work, 6).unwrap();
        }
        let handled = scene.ledger.handled_items(7, false).unwrap();
        assert_eq!(handled, HashSet::from(["slack:C1".to_string(), "slack:C2".to_string()]));
    }

    #[test]
    fn concierge_sees_what_the_user_has_answered() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "hello");
        scene.ledger.route(&config(), 3).unwrap();
        let message = scene.ledger.read_inbox(concierge, 4).unwrap()[0].id;
        assert!(!scene.ledger.is_settled(message).unwrap());
        scene
            .store
            .apply(&Action::ResolveItem { item_key: "slack:C1".into(), kind_prefix: None, until: 99 }, 5)
            .unwrap();
        assert!(scene.ledger.is_settled(message).unwrap());
    }

    #[test]
    fn agent_that_got_the_message_does_not_get_it_again() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        let own = scene.ledger.work_of(concierge).unwrap();
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "answer");
        follow(&mut scene, own, DeliveryKind::Reply);
        follow(&mut scene, 1, DeliveryKind::Reply);
        follow(&mut scene, 2, DeliveryKind::Post);
        let message = scene.ledger.read_inbox(concierge, 4).unwrap()[0].id;
        assert!(scene.ledger.pass(concierge, message, 1, 5).is_err());
        // An agent may have ignored a post.
        scene.ledger.pass(concierge, message, 2, 5).unwrap();
    }

    #[test]
    fn message_passed_on_after_all_waits_for_its_new_agent() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "hello");
        scene.ledger.route(&config(), 3).unwrap();
        let message = scene.ledger.read_inbox(concierge, 4).unwrap()[0].id;
        // It asked the user which work this is about.
        scene.ledger.finish_event(concierge, message, 5).unwrap();
        scene.ledger.pass(concierge, message, 1, 6).unwrap();
        let is_quiet = |ledger: &Ledger, now: i64| ledger.handled_items(now, false).unwrap().contains("slack:C1");
        assert!(is_quiet(&scene.ledger, 7));
        assert!(!is_quiet(&scene.ledger, 6 + HANDLING_LIMIT_MS), "nobody has read it");
        scene.ledger.read_inbox(scene.project, 7).unwrap();
        assert!(is_quiet(&scene.ledger, 6 + HANDLING_LIMIT_MS));
    }

    #[test]
    fn concierge_cannot_finish_what_another_agent_has_not_read() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        let own = scene.ledger.work_of(concierge).unwrap();
        scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "answer");
        follow(&mut scene, own, DeliveryKind::Reply);
        follow(&mut scene, 1, DeliveryKind::Reply);
        let message = scene.ledger.read_inbox(concierge, 4).unwrap()[0].id;
        assert!(scene.ledger.finish_event(concierge, message, 5).is_err());
    }

    #[test]
    fn events_of_an_ended_project_go_where_they_go_without_one() {
        for has_concierge in [true, false] {
            let mut scene = scene();
            let concierge = has_concierge.then(|| with_concierge(&mut scene));
            scene.happen(Source::Linear, "linear:DEMO-1", "comment", "hanako", "unread");
            scene.ledger.route(&config(), 3).unwrap();
            for work in [1, scene.ledger.work_of(scene.single).unwrap()] {
                scene.ledger.close_work(work, 5).unwrap().unwrap();
            }
            let pull = format!("github:{}", pull(1));
            scene.happen(Source::Linear, "linear:DEMO-1", "comment", "hanako", "later");
            scene.happen(Source::Github, &pull, "comment", "hanako", "on the pull request");
            scene.happen(Source::Slack, "slack:C1", "dm", "hanako", "about DEMO-1");
            follow(&mut scene, 1, DeliveryKind::Reply);
            scene.ledger.route(&config(), 6).unwrap();
            if let Some(concierge) = concierge {
                let unread = scene.ledger.read_inbox(concierge, 7).unwrap();
                let words = |one: &Delivery| serde_json::from_str::<Post>(&one.detail).unwrap().text;
                let words: Vec<String> = unread.iter().map(words).collect();
                assert_eq!(words, ["unread", "later", "on the pull request", "about DEMO-1"]);
                assert!(scene.ledger.pass(concierge, unread[0].id, 1, 8).is_err(), "nobody reads it there");
                scene.ledger.finish_event(concierge, unread[3].id, 8).unwrap();
                scene.ledger.reopen_work(1, 9).unwrap().unwrap();
                let session = scene.ledger.sessions().unwrap().into_iter().find(|one| one.work == 1).unwrap().id;
                let news = scene.ledger.read_inbox(session, 9).unwrap();
                assert!(news.iter().all(|one| one.kind != DeliveryKind::Event), "the concierge has them");
                scene.ledger.pass(concierge, unread[0].id, 1, 10).unwrap();
            } else {
                for key in ["linear:DEMO-1", &pull, "slack:C1"] {
                    assert!(!scene.ledger.handled_items(7, false).unwrap().contains(key), "{key}");
                }
            }
        }
    }

    #[test]
    fn event_that_another_project_has_as_well_stays_with_that() {
        let mut scene = scene();
        let concierge = with_concierge(&mut scene);
        let other = scene.ledger.add_project("Import", "Goal", &["DEMO-1".into()], Author::User, 1).unwrap();
        let other = scene.ledger.add_session(other, std::path::Path::new("/tmp"), 1).unwrap();
        scene.happen(Source::Linear, "linear:DEMO-1", "comment", "hanako", "for both");
        scene.ledger.route(&config(), 3).unwrap();
        scene.ledger.close_work(1, 5).unwrap().unwrap();
        assert_eq!(texts(&mut scene.ledger, concierge), [""; 0]);
        assert_eq!(texts(&mut scene.ledger, other), ["for both"]);
    }
}
