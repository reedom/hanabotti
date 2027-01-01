//! Reads tickets from Linear, and writes there: comments, tickets and documents of the agents.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::config;
use crate::ledger::Ledger;
use crate::outbox::{Approved, Draft, NewTicket, Parent, PostError, Sent, Service};
use crate::projects;

const KEY: &str = "hanabotti-linear-key";
const URL: &str = "https://api.linear.app/graphql";
/// Where a trial run connects to, in place of Linear.
pub const TRIAL_URL_VARIABLE: &str = "HANABOTTI_LINEAR_URL";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Linear allows 2,500 requests in an hour.
const POLL_INTERVAL: Duration = Duration::from_secs(60);

/// What a copy of a ticket needs.
macro_rules! ticket_fields {
    () => {
        "identifier title url updatedAt state{name type} assignee{displayName} parent{identifier title}"
    };
}
const DOCUMENT: &str = "query($id:String!){document(id:$id){title content trashed archivedAt}}";
const ADD_DOCUMENT: &str =
    "mutation($input:DocumentCreateInput!){documentCreate(input:$input){success document{slugId url}}}";
const CHANGE_DOCUMENT: &str =
    "mutation($id:String!,$input:DocumentUpdateInput!){documentUpdate(id:$id,input:$input){success}}";
const TICKETS: &str = concat!(
    "query($filter:IssueFilter,$after:String){issues(first:100,after:$after,filter:$filter){",
    "pageInfo{hasNextPage endCursor} nodes{",
    ticket_fields!(),
    "}}}"
);
/// Linear keeps a deleted ticket among the archived ones for a while.
const TRASHED: &str = "query($filter:IssueFilter){issues(first:100,includeArchived:true,filter:$filter){\
    nodes{identifier trashed}}}";
const STATES: &str = "query($teams:[String!]){workflowStates(first:250,filter:{team:{key:{in:$teams}}}){\
    nodes{name type position team{key}}}}";
const ISSUE: &str =
    "query($id:String!){issue(id:$id){identifier title url project{id name} team{id key states{nodes{id name}}}}}";
const WORDS: &str = "query($id:String!){issue(id:$id){identifier title description}}";
const ASSIGNEE: &str = "query($id:String!){viewer{id} issue(id:$id){identifier assignee{id}}}";
const HOLDERS: &str = "query($id:String!){viewer{id} issue(id:$id){identifier parent{identifier} assignee{id} creator{id} \
    relations(first:100){nodes{type}} team{states{nodes{name type}}}}}";
const COMMENT: &str = "query($hash:String){comment(hash:$hash){id body issue{identifier} parent{id} \
    user{displayName} botActor{name} externalUser{displayName}}}";
const TEAMS: &str = "query($key:String!){teams(filter:{key:{eq:$key}}){nodes{id}}}";
const USERS: &str =
    "query($filter:UserFilter){users(first:100,filter:$filter){nodes{id name displayName isAssignable}}}";
/// Also those who have left, whose addresses are as private.
const HAVE_ADDRESS: &str = "query($filter:UserFilter){users(first:1,includeDisabled:true,filter:$filter){nodes{id}}}";
const VIEWER: &str = "query{viewer{id name displayName isAssignable}}";
const PROJECTS: &str = "query($filter:ProjectFilter){projects(first:100,filter:$filter){nodes{id name url}}}";
const MILESTONES: &str =
    "query($filter:ProjectMilestoneFilter){projectMilestones(first:100,filter:$filter){nodes{id name}}}";
const ADD_COMMENT: &str = "mutation($input:CommentCreateInput!){commentCreate(input:$input){success comment{id url}}}";
const ADD_ISSUE: &str =
    concat!("mutation($input:IssueCreateInput!){issueCreate(input:$input){success issue{", ticket_fields!(), "}}}");
const CHANGE_ISSUE: &str = concat!(
    "mutation($id:String!,$input:IssueUpdateInput!){issueUpdate(id:$id,input:$input){success issue{",
    ticket_fields!(),
    "}}}"
);

pub(crate) const SCHEMA: &str = "
CREATE TABLE tickets (
    key TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    state_type TEXT NOT NULL,
    assignee TEXT,
    parent TEXT,
    url TEXT NOT NULL
);
ALTER TABLE work_tickets ADD COLUMN is_agents INTEGER NOT NULL DEFAULT 0;
";

/// The tickets whose words are those of an agent. `work` keeps the records, so that the next agent may go on.
pub(crate) const ADDED_CHANGES: &str = "
CREATE TABLE added_tickets (key TEXT PRIMARY KEY, work INTEGER NOT NULL REFERENCES works (id));
ALTER TABLE work_tickets DROP COLUMN is_agents;
";

/// The documents of Linear whose words are those of an agent. `work` keeps the records, as for the tickets.
pub(crate) const DOCUMENT_CHANGES: &str = "
CREATE TABLE added_linear_documents (slug TEXT PRIMARY KEY, work INTEGER NOT NULL REFERENCES works (id));
";

/// The next reading fills them.
pub(crate) const LIST_CHANGES: &str = "
ALTER TABLE tickets ADD COLUMN state_progress INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tickets ADD COLUMN parent_title TEXT;
ALTER TABLE tickets ADD COLUMN updated_at TEXT NOT NULL DEFAULT '';
ALTER TABLE tasks ADD COLUMN ticket TEXT;
";

/// A copy of what Linear said last. Nothing here changes it but the next reading.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Ticket {
    pub key: String,
    pub title: String,
    /// The name that the team gave to the state.
    pub state: String,
    /// "triage", "backlog", "unstarted", "started", "completed", "canceled" or "duplicate".
    pub state_type: String,
    pub assignee: Option<String>,
    pub parent: Option<String>,
    pub url: String,
    /// How close the state is to the next kind of state, from 1 to 999. Unlike the positions of Linear, it compares
    /// across teams. 0 until the next reading.
    pub state_progress: u32,
    pub parent_title: Option<String>,
    /// As Linear writes it, like "2026-12-25T01:02:03.000Z".
    pub updated_at: String,
}

/// Where a state stands in its team: the team, the kind, and the name.
type States = BTreeMap<(String, String, String), u32>;

fn progress(nodes: &[Value]) -> States {
    let mut kinds: BTreeMap<(String, String), Vec<(f64, String)>> = BTreeMap::new();
    for node in nodes {
        let kind = kinds.entry((text(&node["team"]["key"]), text(&node["type"]))).or_default();
        kind.push((node["position"].as_f64().unwrap_or_default(), text(&node["name"])));
    }
    let mut states = States::new();
    for ((team, kind), mut names) in kinds {
        names.sort_by(|left, right| left.0.total_cmp(&right.0));
        let count = names.len();
        for (at, (_, name)) in names.into_iter().enumerate() {
            let progress = ((at + 1) * 1000 / (count + 1)) as u32;
            states.insert((team.clone(), kind.clone(), name), progress);
        }
    }
    states
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LinearState {
    Ok,
    Failing,
    /// The Keychain has no key, so nothing was ever read.
    NoKey,
}

const COLUMNS: &str = "key, title, state, state_type, assignee, parent, url, state_progress, parent_title, updated_at";

fn read(row: &Row<'_>) -> rusqlite::Result<Ticket> {
    Ok(Ticket {
        key: row.get(0)?,
        title: row.get(1)?,
        state: row.get(2)?,
        state_type: row.get(3)?,
        assignee: row.get(4)?,
        parent: row.get(5)?,
        url: row.get(6)?,
        state_progress: row.get(7)?,
        parent_title: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

/// The tickets of a project and the tickets below them.
pub(crate) fn tickets_of(connection: &Connection, work: i64) -> Result<Vec<Ticket>> {
    let mut statement = connection.prepare(&format!(
        "SELECT {COLUMNS} FROM tickets
         WHERE key IN (SELECT key FROM work_tickets WHERE work = ?1)
            OR parent IN (SELECT key FROM work_tickets WHERE work = ?1)
         ORDER BY length(key), key"
    ))?;
    let tickets = statement.query_map([work], read)?;
    Ok(tickets.collect::<rusqlite::Result<_>>()?)
}

fn insert(connection: &Connection, ticket: &Ticket) -> Result<()> {
    connection.execute(
        &format!("INSERT OR REPLACE INTO tickets ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"),
        params![
            ticket.key,
            ticket.title,
            ticket.state,
            ticket.state_type,
            ticket.assignee,
            ticket.parent,
            ticket.url,
            ticket.state_progress,
            ticket.parent_title,
            ticket.updated_at
        ],
    )?;
    Ok(())
}

/// What decides whether the concierge may change the state of a ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holders {
    /// Assigned to the user, or to nobody and written by the user.
    pub is_of_user: bool,
    pub parent: Option<String>,
    /// Whether it is marked as a duplicate of another ticket.
    pub has_original: bool,
    /// The states that Linear keeps for duplicates.
    pub duplicate_states: Vec<String>,
}

impl Ledger {
    /// The concierge has no tickets of its own. It may change those of the user that no work takes care of.
    pub fn require_unattended(&self, ticket: &str, state: &str, holders: &Holders) -> Result<()> {
        // An agent may write to the tickets of its work and to those below. A project stands for its build.
        let sql = "SELECT DISTINCT home.id, home.name FROM works
                   JOIN works AS home ON home.id = ifnull(works.project, works.id)
                   WHERE works.closed_at IS NULL AND works.removed_at IS NULL AND works.id IN (
                       SELECT work FROM work_tickets WHERE key IN (?1, ?2) UNION SELECT work FROM pulls WHERE ticket = ?1)
                   ORDER BY home.id";
        let works: Vec<String> = self
            .connection
            .prepare(sql)?
            .query_map(params![ticket, holders.parent], |row| {
                Ok(format!("{} ({})", row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        if !works.is_empty() {
            bail!(
                "{ticket} belongs to the work {}. Ask its agent to change the state, with \"hanabotti tell --to WORK\"",
                works.join(", ")
            );
        }
        if !holders.is_of_user {
            bail!(
                "{ticket} is neither assigned to the user, nor written by the user and assigned to nobody. Only the user changes it, in Linear"
            );
        }
        if holders.duplicate_states.iter().any(|name| name == state) && !holders.has_original {
            bail!(
                "Linear takes the state {state} only for a ticket that is marked as a duplicate of another one, and sets it by itself then. Tell the user to mark {ticket} in Linear, or use a state for canceled tickets if the user agrees"
            );
        }
        Ok(())
    }

    /// Whether an agent may write to the ticket: one that the work or its project names, and those below.
    pub fn may_change_ticket(&self, work: i64, ticket: &str) -> Result<bool> {
        // A build works on the tickets of its project.
        let sql = "WITH own (work) AS (SELECT ?1 UNION SELECT project FROM works WHERE id = ?1)
                   SELECT count(*) > 0 FROM (
                       SELECT key FROM work_tickets JOIN own USING (work)
                       UNION SELECT ticket FROM pulls WHERE work = ?1
                       UNION SELECT tickets.key FROM tickets JOIN work_tickets ON parent = work_tickets.key
                             JOIN own USING (work)
                   ) WHERE key = ?2";
        Ok(self.connection.query_row(sql, params![work, ticket], |row| row.get(0))?)
    }

    pub fn require_ticket(&self, work: i64, ticket: &str) -> Result<()> {
        if !self.may_change_ticket(work, ticket)? {
            bail!(
                "{ticket} does not belong to this work. If the work is about it, add it with \"hanabotti project ticket {ticket}\""
            );
        }
        Ok(())
    }

    /// Remembers that the words of the ticket come from an agent of the work.
    pub fn save_added_ticket(&mut self, work: i64, ticket: &Ticket) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        projects::link_ticket(&transaction, work, &ticket.key)?;
        transaction
            .execute("INSERT OR REPLACE INTO added_tickets (key, work) VALUES (?1, ?2)", params![ticket.key, work])?;
        insert(&transaction, ticket)?;
        transaction.commit()?;
        Ok(())
    }

    /// The words of people are theirs, also in a ticket that the work names.
    pub fn require_added_ticket(&self, work: i64, ticket: &str) -> Result<()> {
        let sql = "SELECT count(*) > 0 FROM added_tickets WHERE key = ?2 AND work = ifnull(
                       (SELECT project FROM works WHERE id = ?1), ?1)";
        let is_added: bool = self.connection.query_row(sql, params![work, ticket], |row| row.get(0))?;
        if !is_added {
            bail!("{ticket} was not added by an agent of this work, so its title and description stay as they are");
        }
        // The work may have let go of it since.
        self.require_ticket(work, ticket)
    }

    /// Takes the ticket off the works that name it. What they wrote about it stays.
    fn forget_deleted_tickets(&mut self, tickets: &BTreeSet<String>) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for ticket in tickets {
            transaction.execute("DELETE FROM work_tickets WHERE key = ?1", [ticket])?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Remembers that the words of the document come from an agent of the project.
    pub fn save_added_document(&self, work: i64, slug: &str) -> Result<()> {
        let records = self.records_of(work)?;
        self.connection
            .execute("INSERT INTO added_linear_documents (slug, work) VALUES (?1, ?2)", params![slug, records])?;
        Ok(())
    }

    /// Returns the slug of the document in the link. The words of people and of other projects are theirs.
    pub fn require_added_document(&self, work: i64, link: &str) -> Result<String> {
        let slug = link_slug(link, "document").context("this is no link of a document in Linear")?;
        let sql = "SELECT count(*) > 0 FROM added_linear_documents WHERE slug = ?1 AND work = ?2";
        let is_added: bool = self.connection.query_row(sql, params![slug, self.records_of(work)?], |row| row.get(0))?;
        if !is_added {
            bail!("this document was not added by an agent of this project with \"hanabotti linear-doc add\"");
        }
        Ok(slug.to_string())
    }

    /// The tickets that the works name.
    fn named_tickets(&self) -> Result<Vec<String>> {
        let mut statement = self.connection.prepare(
            "SELECT DISTINCT key FROM work_tickets JOIN works ON works.id = work WHERE removed_at IS NULL ORDER BY key",
        )?;
        let keys = statement.query_map([], |row| row.get(0))?;
        Ok(keys.collect::<rusqlite::Result<_>>()?)
    }

    /// So that the agent that changed the ticket sees it at once.
    pub fn save_ticket(&mut self, ticket: &Ticket) -> Result<()> {
        insert(&self.connection, ticket)
    }

    /// Writes only when something changed, because every write makes the page load again.
    fn save_tickets(&mut self, tickets: &BTreeSet<Ticket>) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let known: BTreeSet<Ticket> = {
            let mut statement = transaction.prepare(&format!("SELECT {COLUMNS} FROM tickets"))?;
            let rows = statement.query_map([], read)?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if known == *tickets {
            return Ok(());
        }
        transaction.execute("DELETE FROM tickets", [])?;
        for ticket in tickets {
            insert(&transaction, ticket)?;
        }
        transaction.commit()?;
        Ok(())
    }
}

#[derive(Debug)]
pub enum LinearError {
    NoKey,
    /// Linear did not do it.
    Refused(String),
    /// Linear may have done it.
    Unclear(String),
}

impl std::fmt::Display for LinearError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinearError::NoKey => write!(formatter, "the Keychain has no item named {KEY}"),
            LinearError::Refused(reason) => write!(formatter, "Linear refused: {reason}"),
            LinearError::Unclear(reason) => write!(formatter, "no clear answer from Linear: {reason}"),
        }
    }
}

impl std::error::Error for LinearError {}

pub struct Linear {
    client: reqwest::Client,
    url: String,
    key: String,
}

fn split_key(key: &str) -> Option<(&str, u32)> {
    let (team, number) = key.split_once('-')?;
    Some((team, number.parse().ok()?))
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn ticket(node: &Value) -> Ticket {
    Ticket {
        key: text(&node["identifier"]),
        title: text(&node["title"]),
        state: text(&node["state"]["name"]),
        state_type: text(&node["state"]["type"]),
        assignee: node["assignee"]["displayName"].as_str().map(str::to_string),
        parent: node["parent"]["identifier"].as_str().map(str::to_string),
        url: text(&node["url"]),
        state_progress: 0,
        parent_title: node["parent"]["title"].as_str().map(str::to_string),
        updated_at: text(&node["updatedAt"]),
    }
}

/// Where a new document goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentPlace {
    Ticket,
    /// The project of the ticket in Linear.
    Project,
}

/// The field and the ID of what a new document belongs to.
pub struct DocumentParent(&'static str, String);

#[derive(Debug)]
pub struct AddedDocument {
    pub slug: String,
    pub link: String,
}

/// The words of a ticket or a document, as an agent read them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Words {
    pub title: String,
    pub description: String,
    /// Changes with the words.
    pub version: String,
}

impl Words {
    /// Linear offers no change that depends on the old words, so this leaves only the moment in between.
    fn check_rewrite(&self, version: &str, new: [Option<&str>; 2], reading: &str) -> Result<()> {
        if self.version != version {
            bail!("somebody changed it since then. Read it again with \"{reading}\", and keep what they wrote");
        }
        let before = [self.title.as_str(), self.description.as_str()];
        let is_new = |line: &&str| !before.iter().any(|words| words.lines().any(|known| known == *line));
        if new.into_iter().flatten().flat_map(str::lines).filter(is_new).any(may_mention_person) {
            bail!("the new words may call a person. Write to them in a comment with \"hanabotti draft\"");
        }
        Ok(())
    }
}

fn words(title: &Value, description: &Value) -> Words {
    let (title, description) = (text(title), text(description));
    let version = Sha256::digest(json!([title, description]).to_string());
    let version = version.iter().map(|byte| format!("{byte:02x}")).collect();
    Words { title, description, version }
}

/// What an agent asked for, by name.
#[derive(Debug, Default)]
pub struct WantedFields {
    pub assignee: Option<String>,
    pub project: Option<String>,
    pub milestone: Option<String>,
}

/// Something of Linear. The name is for messages, and Linear gets the ID.
#[derive(Debug, PartialEq, Eq)]
struct Named {
    id: String,
    name: String,
}

/// What a new ticket starts with. Linear decides about the rest, as for a ticket that a person adds.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fields {
    assignee: Option<Named>,
    project: Option<Named>,
    milestone: Option<Named>,
}

fn choice(node: &Value) -> Named {
    Named { id: text(&node["id"]), name: text(&node["name"]) }
}

/// The display name is unique, and the full name tells who it is.
fn person(node: &Value) -> Named {
    let (display_name, name) = (text(&node["displayName"]), text(&node["name"]));
    let name = if name == display_name { display_name } else { format!("{display_name}（{name}）") };
    Named { id: text(&node["id"]), name }
}

/// The ID at the end of "https://linear.app/acme/project/exports-0a1b2c3d4e5f/overview".
fn link_slug<'a>(link: &'a str, kind: &str) -> Option<&'a str> {
    let mut parts = link.strip_prefix("https://linear.app/")?.split(['/', '?', '#']).skip(1);
    let name = parts.next().filter(|part| *part == kind).and_then(|_| parts.next())?;
    name.rsplit('-').next().filter(|slug| !slug.is_empty())
}

/// The agent gets the candidates, because only one of them can be meant.
fn only_one<'a>(kind: &str, wanted: &str, found: &[&'a Value], candidates: &[String]) -> Result<&'a Value> {
    match (found, candidates) {
        ([one], _) if one["id"].as_str().is_some_and(|id| !id.is_empty()) => Ok(one),
        (_, []) => bail!("Linear has no {kind} {wanted:?}, and nothing like it"),
        ([], _) => bail!("Linear has no {kind} {wanted:?}. There are: {}", candidates.join(", ")),
        _ => bail!("{wanted:?} is not the only {kind} with this name. Choose one: {}", candidates.join(", ")),
    }
}

impl Linear {
    fn new(url: &str, key: &str) -> Linear {
        let client = reqwest::Client::builder().timeout(TIMEOUT).build().expect("the TLS setup is fixed");
        Linear { client, url: url.to_string(), key: key.to_string() }
    }

    /// A trial run never sees the real key. May wait for the user to unlock the Keychain.
    pub fn from_environment() -> Result<Linear, LinearError> {
        if !config::is_trial() {
            let key = config::find_token(KEY).map_err(|error| LinearError::Refused(error.to_string()))?;
            return key.map(|key| Linear::new(URL, &key)).ok_or(LinearError::NoKey);
        }
        config::stand_in(TRIAL_URL_VARIABLE).map(|url| Linear::new(&url, "trial")).ok_or(LinearError::NoKey)
    }

    async fn call(&self, query: &str, variables: Value) -> Result<Value, LinearError> {
        let request = self.client.post(&self.url).header("authorization", &self.key);
        let sent = request.json(&json!({ "query": query, "variables": variables })).send().await;
        let response = sent.map_err(|error| {
            let is_unsent = error.is_connect() || error.is_builder();
            let reason = error.without_url().to_string();
            if is_unsent { LinearError::Refused(reason) } else { LinearError::Unclear(reason) }
        })?;
        let status = response.status();
        let mut answer: Value = response.json().await.unwrap_or_default();
        let error = &answer["errors"][0];
        if !error.is_null() || !status.is_success() {
            let reason = error["extensions"]["userPresentableMessage"].as_str().or(error["message"].as_str());
            let reason = reason.map_or_else(|| status.to_string(), str::to_string);
            let is_refused = status.is_client_error() || error["extensions"]["userError"] == true;
            return Err(if is_refused { LinearError::Refused(reason) } else { LinearError::Unclear(reason) });
        }
        if !answer["data"].is_object() {
            return Err(LinearError::Unclear("unexpected answer".to_string()));
        }
        Ok(answer["data"].take())
    }

    /// The named tickets and those directly below them. A ticket that Linear does not show is left out.
    async fn tickets(&self, keys: &[String]) -> Result<BTreeSet<Ticket>> {
        let named = keys.iter().filter_map(|key| split_key(key)).flat_map(|(team, number)| {
            let same = json!({ "team": { "key": { "eq": team } }, "number": { "eq": number } });
            [same.clone(), json!({ "parent": same })]
        });
        let named: Vec<Value> = named.collect();
        if named.is_empty() {
            // Without a condition, Linear may return every ticket.
            return Ok(BTreeSet::new());
        }
        let filter = json!({ "or": named });
        let mut found = BTreeSet::new();
        let mut after = Value::Null;
        loop {
            let data = self.call(TICKETS, json!({ "filter": filter, "after": after })).await?;
            let issues = &data["issues"];
            let nodes = issues["nodes"].as_array().context("Linear returned no list")?;
            found.extend(nodes.iter().map(ticket));
            if issues["pageInfo"]["hasNextPage"] != true {
                break;
            }
            let next = issues["pageInfo"]["endCursor"].clone();
            if next.is_null() || next == after {
                bail!("Linear did not say where the next page starts");
            }
            after = next;
        }
        let teams: BTreeSet<&str> = found.iter().filter_map(|one| one.key.split('-').next()).collect();
        if teams.is_empty() {
            return Ok(found);
        }
        let data = self.call(STATES, json!({ "teams": teams })).await?;
        let states = progress(data["workflowStates"]["nodes"].as_array().context("Linear returned no states")?);
        let placed = found.into_iter().map(|one| {
            let team = one.key.split('-').next().unwrap_or_default().to_string();
            let state_progress = states.get(&(team, one.state_type.clone(), one.state.clone())).copied();
            Ticket { state_progress: state_progress.unwrap_or_default(), ..one }
        });
        Ok(placed.collect())
    }

    /// Those that Linear says are deleted. One that it does not show, or that is only archived, is not among them.
    async fn deleted_tickets(&self, keys: &[&String]) -> Result<BTreeSet<String>> {
        let mut deleted = BTreeSet::new();
        for some in keys.chunks(100) {
            let named: Vec<Value> = some
                .iter()
                .filter_map(|key| split_key(key))
                .map(|(team, number)| json!({ "team": { "key": { "eq": team } }, "number": { "eq": number } }))
                .collect();
            if named.is_empty() {
                continue;
            }
            let data = self.call(TRASHED, json!({ "filter": { "or": named } })).await?;
            let nodes = data["issues"]["nodes"].as_array().context("Linear returned no list")?;
            let trashed = nodes.iter().filter(|node| node["trashed"] == true).map(|node| text(&node["identifier"]));
            deleted.extend(trashed.filter(|key| some.contains(&key)));
        }
        Ok(deleted)
    }

    /// Asks Linear about the place, because the user approves what the page shows about it.
    pub async fn draft(&self, link: &str, reply: String) -> Result<Draft> {
        let (key, hash) = address(link).context("\"to\" is no link of a ticket or a comment on one")?;
        let issue = self.call(ISSUE, json!({ "id": key })).await?["issue"].take();
        let mut thread = None;
        let mut parent = None;
        if let Some(hash) = &hash {
            let comment = self.call(COMMENT, json!({ "hash": hash })).await?["comment"].take();
            if comment["issue"]["identifier"] != issue["identifier"] {
                bail!("the comment does not belong to {key}");
            }
            let names = [
                &comment["user"]["displayName"],
                &comment["externalUser"]["displayName"],
                &comment["botActor"]["name"],
            ];
            let author = names.into_iter().find_map(Value::as_str).unwrap_or("不明").to_string();
            // Linear takes replies only to the comment that starts the thread.
            let root = comment["parent"]["id"].as_str().or(comment["id"].as_str());
            thread = Some(root.context("Linear returned a comment without an ID")?.to_string());
            parent = Some(Parent { author, text: text(&comment["body"]) });
        }
        let key = text(&issue["identifier"]);
        // Not the link of the agent, whose words could say anything about the ticket.
        let link = text(&issue["url"]) + &hash.map(|hash| format!("#comment-{hash}")).unwrap_or_default();
        Ok(Draft {
            service: Service::Linear,
            place: format!("Linear {key}「{}」", text(&issue["title"])),
            channel: key,
            thread_ts: thread,
            link,
            parent,
            names: vec![],
            text: reply,
            is_direct: false,
            ticket: None,
            reason: None,
            expects_reply: true,
        })
    }

    async fn nodes(&self, query: &str, list: &str, filter: Value) -> Result<Vec<Value>> {
        let mut data = self.call(query, json!({ "filter": filter })).await?;
        match data[list]["nodes"].take() {
            Value::Array(nodes) => Ok(nodes),
            _ => bail!("Linear returned no list"),
        }
    }

    /// Adds nothing, so whatever goes wrong here may be tried again.
    pub async fn find_fields(&self, ticket: &NewTicket, wanted: &WantedFields) -> Result<Fields> {
        let WantedFields { assignee, project, milestone } = wanted;
        let mut fields = Fields::default();
        for name in [assignee, project, milestone].into_iter().flatten() {
            if name.trim().is_empty() {
                bail!("the assignee, the project and the milestone must have a name, or be left out");
            }
        }
        if let Some(name) = assignee {
            fields.assignee = Some(self.assignee(name).await?);
        }
        if let Some(name) = project {
            fields.project = Some(self.project(name, &ticket.team).await?);
        }
        if let Some(name) = milestone {
            if fields.project.is_none() {
                fields.project = Some(self.project_of_parent(ticket).await?);
            }
            let project = fields.project.as_ref().context("the milestone needs a project")?;
            fields.milestone = Some(self.milestone(name, project).await?);
        }
        Ok(fields)
    }

    async fn assignee(&self, name: &str) -> Result<Named> {
        if name == "me" {
            let viewer = self.call(VIEWER, json!({})).await?["viewer"].take();
            return Ok(person(only_one("person", name, &[&viewer], &[])?));
        }
        let (display_name, is_display_name) = match name.strip_prefix('@') {
            Some(display_name) => (display_name, true),
            None => (name, false),
        };
        let mut exact = vec![json!({ "displayName": { "eq": display_name } })];
        if !is_display_name {
            exact.push(json!({ "name": { "eq": name } }));
        }
        let can_have_tickets = |people: Vec<Value>| -> Vec<Value> {
            people.into_iter().filter(|one| one["isAssignable"] == true).collect()
        };
        let people = can_have_tickets(self.nodes(USERS, "users", json!({ "or": exact })).await?);
        let is_meant = |one: &&Value| one["displayName"] == display_name || (!is_display_name && one["name"] == name);
        let found: Vec<&Value> = people.iter().filter(is_meant).collect();
        let similar = match found[..] {
            [] => {
                let part = json!({ "containsIgnoreCase": display_name.split_whitespace().next().unwrap_or_default() });
                let filter = json!({ "or": [{ "displayName": part }, { "name": part }] });
                can_have_tickets(self.nodes(USERS, "users", filter).await?)
            }
            _ => found.iter().map(|one| (*one).clone()).collect(),
        };
        let candidates: Vec<String> = similar.iter().map(|one| format!("@{}", person(one).name)).collect();
        Ok(person(only_one("person", name, &found, &candidates)?))
    }

    async fn project(&self, name: &str, team: &str) -> Result<Named> {
        let in_team = json!({ "some": { "key": { "eq": team } } });
        let slug = link_slug(name, "project");
        let filter = match slug {
            Some(slug) => json!({ "accessibleTeams": in_team, "slugId": { "eq": slug } }),
            None => json!({ "accessibleTeams": in_team, "name": { "eq": name } }),
        };
        let projects = self.nodes(PROJECTS, "projects", filter).await?;
        let is_meant = |one: &&Value| match slug {
            Some(slug) => one["url"].as_str().and_then(|url| link_slug(url, "project")) == Some(slug),
            None => one["name"] == name,
        };
        let found: Vec<&Value> = projects.iter().filter(is_meant).collect();
        let similar = match (&found[..], slug) {
            ([], None) => {
                let part = json!({ "containsIgnoreCase": name.split_whitespace().next().unwrap_or_default() });
                self.nodes(PROJECTS, "projects", json!({ "accessibleTeams": in_team, "name": part })).await?
            }
            _ => found.iter().map(|one| (*one).clone()).collect(),
        };
        let candidates: Vec<String> =
            similar.iter().map(|one| format!("{} {}", text(&one["name"]), text(&one["url"]))).collect();
        Ok(choice(only_one(&format!("project of the team {team}"), name, &found, &candidates)?))
    }

    async fn project_of_parent(&self, ticket: &NewTicket) -> Result<Named> {
        let parent = ticket.parent.as_ref().context("a milestone needs a project, or a parent that has one")?;
        let issue = self.call(ISSUE, json!({ "id": parent })).await?["issue"].take();
        if issue["project"]["id"].as_str().is_none() {
            bail!("{parent} has no project, so the milestone needs one");
        }
        Ok(choice(&issue["project"]))
    }

    async fn milestone(&self, name: &str, project: &Named) -> Result<Named> {
        let filter = json!({ "project": { "id": { "eq": project.id } } });
        let milestones = self.nodes(MILESTONES, "projectMilestones", filter).await?;
        let found: Vec<&Value> = milestones.iter().filter(|one| one["name"] == name).collect();
        let candidates: Vec<String> = milestones.iter().map(|one| text(&one["name"])).collect();
        Ok(choice(only_one(&format!("milestone of the project {}", project.name), name, &found, &candidates)?))
    }

    async fn team(&self, ticket: &NewTicket) -> Result<String, LinearError> {
        let teams = self.call(TEAMS, json!({ "key": ticket.team })).await?;
        let id = teams["teams"]["nodes"][0]["id"].as_str().map(str::to_string);
        id.ok_or_else(|| LinearError::Refused(format!("there is no team {}", ticket.team)))
    }

    pub async fn add_ticket(&self, new: &NewTicket, fields: &Fields, description: &str) -> Result<Ticket, LinearError> {
        // Nothing exists yet, whatever goes wrong here.
        let team = self.team(new).await.map_err(|error| match error {
            LinearError::Unclear(reason) => LinearError::Refused(reason),
            other => other,
        })?;
        let mut input = json!({ "teamId": team, "title": new.title, "description": description });
        if let Some(parent) = &new.parent {
            input["parentId"] = json!(parent);
        }
        // Null would keep Linear from deciding.
        for (key, field) in [
            ("assigneeId", &fields.assignee),
            ("projectId", &fields.project),
            ("projectMilestoneId", &fields.milestone),
        ] {
            if let Some(choice) = field {
                input[key] = json!(choice.id);
            }
        }
        let made = self.call(ADD_ISSUE, json!({ "input": input })).await?["issueCreate"].take();
        let ticket = ticket(&made["issue"]);
        if made["success"] != true || ticket.key.is_empty() || ticket.url.is_empty() {
            return Err(LinearError::Unclear("unexpected answer".to_string()));
        }
        Ok(ticket)
    }

    /// Compares the IDs, because names are not unique. Fails when Linear does not tell both of them.
    pub async fn is_assigned_to_me(&self, key: &str) -> Result<bool> {
        let data = self.call(ASSIGNEE, json!({ "id": key })).await?;
        let me = data["viewer"]["id"].as_str().filter(|id| !id.is_empty()).context("Linear did not say who I am")?;
        if data["issue"]["identifier"] != key {
            bail!("Linear has no ticket {key}");
        }
        Ok(data["issue"]["assignee"]["id"] == me)
    }

    /// Whether one of the addresses belongs to a person in the workspace.
    pub async fn has_person_at(&self, addresses: &[&str]) -> Result<bool> {
        let same: Vec<Value> =
            addresses.iter().map(|address| json!({ "email": { "eqIgnoreCase": address } })).collect();
        Ok(!self.nodes(HAVE_ADDRESS, "users", json!({ "or": same })).await?.is_empty())
    }

    /// Who has the ticket, for an agent without tickets of its own. Compares the IDs, and fails when Linear does not
    /// tell all of it.
    pub async fn holders(&self, key: &str) -> Result<Holders> {
        let data = self.call(HOLDERS, json!({ "id": key })).await?;
        let me = data["viewer"]["id"].as_str().filter(|id| !id.is_empty()).context("Linear did not say who I am")?;
        let issue = &data["issue"];
        if issue["identifier"] != key {
            bail!("Linear has no ticket {key}");
        }
        let assignee = issue.get("assignee").context("Linear did not say who has the ticket")?;
        let is_of_user = if assignee.is_null() { issue["creator"]["id"] == me } else { assignee["id"] == me };
        let nodes = |list: &Value| list["nodes"].as_array().cloned().context("Linear did not tell all of the ticket");
        let duplicates = nodes(&issue["team"]["states"])?.into_iter().filter(|state| state["type"] == "duplicate");
        Ok(Holders {
            is_of_user,
            parent: issue["parent"]["identifier"].as_str().map(str::to_string),
            has_original: nodes(&issue["relations"])?.iter().any(|relation| relation["type"] == "duplicate"),
            duplicate_states: duplicates.filter_map(|state| state["name"].as_str().map(str::to_string)).collect(),
        })
    }

    pub async fn words(&self, key: &str) -> Result<Words> {
        let issue = self.call(WORDS, json!({ "id": key })).await?["issue"].take();
        if issue["identifier"].as_str().is_none() || issue["title"].as_str().is_none() {
            bail!("Linear has no ticket {key}");
        }
        Ok(words(&issue["title"], &issue["description"]))
    }

    /// Replaces the words that the agent read.
    pub async fn rewrite(
        &self,
        key: &str,
        version: &str,
        title: Option<&str>,
        description: Option<&str>,
    ) -> Result<Ticket> {
        if title.is_none() && description.is_none() {
            bail!("nothing to write: give a title, a description or both");
        }
        let reading = format!("hanabotti ticket read {key}");
        self.words(key).await?.check_rewrite(version, [title, description], &reading)?;
        let mut input = json!({});
        for (field, words) in [("title", title), ("description", description)] {
            if let Some(words) = words {
                input[field] = json!(words);
            }
        }
        let done = self.call(CHANGE_ISSUE, json!({ "id": key, "input": input })).await?;
        if done["issueUpdate"]["success"] != true {
            bail!("Linear did not change the ticket");
        }
        Ok(ticket(&done["issueUpdate"]["issue"]))
    }

    pub async fn document_parent(&self, ticket: &str, place: DocumentPlace) -> Result<DocumentParent> {
        if place == DocumentPlace::Ticket {
            return Ok(DocumentParent("issueId", ticket.to_string()));
        }
        let project = self.call(ISSUE, json!({ "id": ticket })).await?["issue"]["project"].take();
        let id = project["id"].as_str().with_context(|| format!("{ticket} has no project in Linear"))?;
        Ok(DocumentParent("projectId", id.to_string()))
    }

    pub async fn add_document(
        &self,
        parent: &DocumentParent,
        title: &str,
        content: &str,
    ) -> Result<AddedDocument, LinearError> {
        let mut input = json!({ "title": title, "content": content });
        input[parent.0] = json!(parent.1);
        let made = self.call(ADD_DOCUMENT, json!({ "input": input })).await?["documentCreate"].take();
        let added = AddedDocument { slug: text(&made["document"]["slugId"]), link: text(&made["document"]["url"]) };
        if made["success"] != true || added.slug.is_empty() || added.link.is_empty() {
            return Err(LinearError::Unclear("unexpected answer".to_string()));
        }
        Ok(added)
    }

    /// The content is in `description`.
    pub async fn document(&self, slug: &str) -> Result<Words> {
        let document = self.call(DOCUMENT, json!({ "id": slug })).await?["document"].take();
        if document["title"].as_str().is_none() {
            bail!("Linear has no such document");
        }
        if document["trashed"] == true || !document["archivedAt"].is_null() {
            bail!("somebody deleted the document");
        }
        Ok(words(&document["title"], &document["content"]))
    }

    /// Replaces the words that the agent read.
    pub async fn rewrite_document(
        &self,
        slug: &str,
        version: &str,
        title: Option<&str>,
        content: Option<&str>,
    ) -> Result<()> {
        if title.is_none() && content.is_none() {
            bail!("nothing to write: give a title, a content or both");
        }
        let current = self.document(slug).await?;
        current.check_rewrite(version, [title, content], "hanabotti linear-doc read LINK")?;
        let mut input = json!({});
        for (field, words) in [("title", title), ("content", content)] {
            if let Some(words) = words {
                input[field] = json!(words);
            }
        }
        let done = self.call(CHANGE_DOCUMENT, json!({ "id": slug, "input": input })).await?;
        if done["documentUpdate"]["success"] != true {
            bail!("Linear did not change the document");
        }
        Ok(())
    }

    pub async fn set_state(&self, key: &str, state: &str) -> Result<Ticket> {
        let issue = self.call(ISSUE, json!({ "id": key })).await?["issue"].take();
        let states = issue["team"]["states"]["nodes"].as_array().context("Linear returned no states")?;
        let names: Vec<&str> = states.iter().filter_map(|one| one["name"].as_str()).collect();
        let found = states.iter().find(|one| one["name"] == state);
        let id = &found.with_context(|| format!("the states of this team are {}", names.join(", ")))?["id"];
        let done = self.call(CHANGE_ISSUE, json!({ "id": key, "input": { "stateId": id } })).await?;
        if done["issueUpdate"]["success"] != true {
            bail!("Linear did not change the state");
        }
        Ok(ticket(&done["issueUpdate"]["issue"]))
    }

    /// Writes as the user, and never tries again.
    pub async fn post(&self, approved: &Approved) -> Result<Sent, PostError> {
        let sent = match &approved.ticket {
            // Older versions let the user approve tickets, and one may still wait.
            Some(new) => {
                self.add_ticket(new, &Fields::default(), &approved.text).await.map(|ticket| (ticket.key, ticket.url))
            }
            None => self.add_comment(approved).await,
        };
        let (ts, link) = sent.map_err(|error| match error {
            LinearError::Unclear(reason) => PostError::Unknown(reason),
            other => PostError::NotSent(other.to_string()),
        })?;
        Ok(Sent { ts, link })
    }

    async fn add_comment(&self, approved: &Approved) -> Result<(String, String), LinearError> {
        let mut input = json!({ "issueId": approved.channel, "body": approved.text });
        if let Some(thread) = &approved.thread_ts {
            input["parentId"] = json!(thread);
        }
        let made = self.call(ADD_COMMENT, json!({ "input": input })).await?["commentCreate"].take();
        match (made["comment"]["id"].as_str(), made["comment"]["url"].as_str()) {
            (Some(id), Some(url)) if made["success"] == true => Ok((id.to_string(), url.to_string())),
            _ => Err(LinearError::Unclear("unexpected answer".to_string())),
        }
    }
}

/// Linear makes a mention of the link of a person, and tells them. A link has many spellings,
/// so only the plain link of a ticket is known to call nobody.
pub fn may_mention_person(text: &str) -> bool {
    let text = text.to_lowercase();
    let is_ticket_link = |rest: &str| {
        let link = rest.split(|letter: char| letter.is_whitespace() || ")>]\"、。）」".contains(letter)).next();
        let parts: Vec<&str> = link.unwrap_or_default().split('/').collect();
        let is_plain = |part: &str| {
            !part.is_empty() && part.chars().all(|letter| letter.is_alphanumeric() || "-_".contains(letter))
        };
        matches!(parts[..], ["", workspace, "issue", ref names @ ..]
            if matches!(names.len(), 1 | 2) && is_plain(workspace) && names.iter().all(|name| is_plain(name)))
    };
    // `%` could hide the name of the host.
    let has_hidden_link = text.split("://").skip(1).any(|rest| rest.split('/').next().unwrap_or(rest).contains('%'));
    has_hidden_link || text.split("linear.app").skip(1).any(|rest| !is_ticket_link(rest))
}

pub fn is_linear(to: &str) -> bool {
    to.starts_with("https://linear.app/")
}

/// The ticket and the comment in a link like "https://linear.app/acme/issue/DEMO-1/title#comment-0a1b2c3d".
fn address(link: &str) -> Option<(String, Option<String>)> {
    let (path, fragment) = match link.strip_prefix("https://linear.app/")?.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (link.strip_prefix("https://linear.app/")?, None),
    };
    let mut parts = path.split(['/', '?']).skip(1);
    let key = parts.next().filter(|kind| *kind == "issue").and_then(|_| parts.next())?.to_uppercase();
    split_key(&key)?;
    let hash = match fragment {
        Some(fragment) => {
            let hash = fragment.strip_prefix("comment-")?;
            (!hash.is_empty() && hash.chars().all(|letter| letter.is_ascii_hexdigit() || letter == '-'))
                .then_some(())?;
            Some(hash.to_string())
        }
        None => None,
    };
    Some((key, hash))
}

/// Reads the Keychain without stopping the rest of the service.
pub async fn connect() -> Result<Linear, LinearError> {
    let reading = tokio::time::timeout(TIMEOUT, tokio::task::spawn_blocking(Linear::from_environment)).await;
    match reading {
        Ok(Ok(linear)) => linear,
        _ => Err(LinearError::Refused("the Keychain did not answer".to_string())),
    }
}

async fn refresh(ledger: &Mutex<Ledger>) -> Result<()> {
    let keys = ledger.lock().expect("no panics while locked").named_tickets()?;
    read_tickets(ledger, &connect().await?, &keys).await
}

async fn read_tickets(ledger: &Mutex<Ledger>, linear: &Linear, keys: &[String]) -> Result<()> {
    let tickets = if keys.is_empty() { BTreeSet::new() } else { linear.tickets(keys).await? };
    ledger.lock().expect("no panics while locked").save_tickets(&tickets)?;
    let missing: Vec<&String> = keys.iter().filter(|key| !tickets.iter().any(|ticket| ticket.key == **key)).collect();
    let deleted = linear.deleted_tickets(&missing).await?;
    if deleted.is_empty() {
        return Ok(());
    }
    ledger.lock().expect("no panics while locked").forget_deleted_tickets(&deleted)
}

/// Never returns.
pub async fn keep_reading(ledger: &Mutex<Ledger>, state: &watch::Sender<LinearState>) -> Result<()> {
    let mut ticks = tokio::time::interval(POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let next = match refresh(ledger).await {
            Ok(()) => LinearState::Ok,
            Err(error) if matches!(error.downcast_ref(), Some(LinearError::NoKey)) => LinearState::NoKey,
            Err(error) => {
                eprintln!("linear: could not read the tickets: {error:#}");
                LinearState::Failing
            }
        };
        state.send_if_modified(|state| std::mem::replace(state, next) != next);
    }
}

#[cfg(test)]
mod tests {
    use axum::{Json, Router, routing::post};
    use std::sync::Arc;

    use super::*;
    use crate::ledger::tests::ledger;
    use crate::questions::Author;

    /// Answers by the first part of a query that matches, and keeps the variables of each request.
    async fn linear(answers: Vec<(&'static str, Value)>) -> (Linear, Arc<Mutex<Vec<Value>>>) {
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let requests = seen.clone();
        let answer = move |Json(body): Json<Value>| {
            let query = body["query"].as_str().unwrap().to_string();
            requests.lock().unwrap().push(body["variables"].clone());
            let found = answers.iter().find(|(part, _)| query.contains(part));
            let answer = found.map(|(_, answer)| answer.clone()).unwrap_or(json!({ "errors": [{ "message": "?" }] }));
            async move { Json(answer) }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/graphql", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, Router::new().route("/graphql", post(answer))).await });
        (Linear::new(&url, "secret"), seen)
    }

    fn node(key: &str, parent: Option<&str>) -> Value {
        json!({ "identifier": key, "title": "Title", "url": "https://linear.app/x", "state": { "name": "Todo", "type": "unstarted" },
            "assignee": null, "parent": parent.map(|parent| json!({ "identifier": parent })) })
    }

    fn page(nodes: Vec<Value>) -> Value {
        json!({ "data": { "issues": { "pageInfo": { "hasNextPage": false }, "nodes": nodes } } })
    }

    fn issue() -> (&'static str, Value) {
        let states = json!({ "nodes": [{ "id": "s1", "name": "Todo" }, { "id": "s2", "name": "Done" }] });
        (
            "issue(id",
            json!({ "data": { "issue": { "identifier": "DEMO-1", "title": "Export", "url": "https://linear.app/acme/issue/DEMO-1/export",
            "team": { "id": "t1", "key": "DEMO", "states": states } } } }),
        )
    }

    #[tokio::test]
    async fn project_shows_its_tickets_and_those_below() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_project("Exports", "Goal", &["DEMO-1".into()], Author::User, 1).unwrap();
        ledger.add_project("Other", "Goal", &["DEMO-9".into()], Author::User, 1).unwrap();
        let nodes = vec![node("DEMO-10", Some("DEMO-1")), node("DEMO-1", None), node("DEMO-9", None)];
        let (linear, seen) = linear(vec![("issues(", page(nodes)), workflow_states()]).await;
        let tickets = linear.tickets(&ledger.named_tickets().unwrap()).await.unwrap();
        ledger.save_tickets(&tickets).unwrap();
        let keys: Vec<String> =
            tickets_of(&ledger.connection, work).unwrap().into_iter().map(|ticket| ticket.key).collect();
        assert_eq!(keys, ["DEMO-1", "DEMO-10"]);
        let same = json!({ "team": { "key": { "eq": "DEMO" } }, "number": { "eq": 1 } });
        assert_eq!(seen.lock().unwrap()[0]["filter"]["or"][1], json!({ "parent": same }));
    }

    #[tokio::test]
    async fn assignee_is_compared_by_id_and_a_missing_answer_fails() {
        let answer = |me: Value, key: &str, assignee: Value| json!({ "data": { "viewer": me, "issue": { "identifier": key, "assignee": assignee } } });
        let me = json!({ "id": "u1", "displayName": "hana" });
        for (answer, expected) in [
            (answer(me.clone(), "DEMO-1", json!({ "id": "u1" })), Some(true)),
            (answer(me.clone(), "DEMO-1", json!({ "id": "u2", "displayName": "hana" })), Some(false)),
            (answer(me.clone(), "DEMO-1", Value::Null), Some(false)),
            (answer(me.clone(), "DEMO-2", json!({ "id": "u1" })), None),
            (answer(Value::Null, "DEMO-1", Value::Null), None),
            (answer(json!({ "id": "" }), "DEMO-1", json!({ "id": "" })), None),
            (json!({ "errors": [{ "message": "down" }] }), None),
        ] {
            let (linear, _) = linear(vec![("viewer", answer.clone())]).await;
            assert_eq!(linear.is_assigned_to_me("DEMO-1").await.ok(), expected, "{answer}");
            let obstacle = crate::unapproved::obstacle_in_linear(&linear, "DEMO-1", "Done").await;
            assert_eq!(obstacle.is_none(), expected == Some(true), "{obstacle:?}");
        }
    }

    #[tokio::test]
    async fn address_of_a_person_in_the_workspace_needs_the_approval() {
        let mine = json!({ "data": { "viewer": { "id": "u1" }, "issue": { "identifier": "DEMO-1", "assignee": { "id": "u1" } } } });
        let text = "Signed in as Sales@example.com, then _b@example.com_";
        for (people, expected) in [
            (json!({ "data": { "users": { "nodes": [] } } }), None),
            (json!({ "data": { "users": { "nodes": [{ "id": "u2" }] } } }), Some("メールアドレスがある")),
            (json!({ "data": { "users": null } }), Some("確かめられなかった")),
            (json!({ "errors": [{ "message": "down" }] }), Some("確かめられなかった")),
        ] {
            let (linear, seen) = linear(vec![("viewer", mine.clone()), ("users(", people.clone())]).await;
            let obstacle = crate::unapproved::obstacle_in_linear(&linear, "DEMO-1", text).await;
            assert_eq!(obstacle.is_some(), expected.is_some(), "{people}: {obstacle:?}");
            assert!(obstacle.unwrap_or_default().contains(expected.unwrap_or_default()), "{people}");
            let is = |address: &str| json!({ "email": { "eqIgnoreCase": address } });
            let wanted = json!({ "or": [is("Sales@example.com"), is("_b@example.com"), is("b@example.com")] });
            assert_eq!(seen.lock().unwrap()[1]["filter"], wanted);
        }
        let (linear, seen) = linear(vec![("viewer", mine)]).await;
        assert_eq!(crate::unapproved::obstacle_in_linear(&linear, "DEMO-1", "Done").await, None);
        assert_eq!(seen.lock().unwrap().len(), 1, "without an address there is nobody to look for");
    }

    #[tokio::test]
    async fn the_concierge_changes_only_tickets_of_the_user_that_nobody_takes_care_of() {
        let (_directory, mut ledger) = ledger();
        ledger.add_project("Exports", "Goal", &["DEMO-2".into()], Author::User, 1).unwrap();
        let ended = ledger.add_project("Ended", "Goal", &["DEMO-3".into()], Author::User, 1).unwrap();
        ledger.connection.execute("UPDATE works SET closed_at = 2 WHERE id = ?1", [ended]).unwrap();
        let states = json!({ "nodes": [{ "name": "Done", "type": "completed" }, { "name": "Canceled", "type": "canceled" },
            { "name": "Duplicate", "type": "duplicate" }] });
        let me = json!({ "id": "u1" });
        let other = json!({ "id": "u2" });
        let ticket = |key: &str, assignee: &Value, creator: &Value| {
            json!({ "identifier": key, "parent": null, "assignee": assignee, "creator": creator,
                "relations": { "nodes": [{ "type": "related" }] }, "team": { "states": states } })
        };
        let own = |key: &str| ticket(key, &me, &other);
        let with = |mut ticket: Value, field: &str, value: Value| {
            ticket[field] = value;
            ticket
        };
        let mut silent = own("DEMO-1");
        silent.as_object_mut().unwrap().remove("assignee");
        for (key, issue, state, refusal) in [
            ("DEMO-1", own("DEMO-1"), "Done", None),
            ("DEMO-1", own("DEMO-1"), "Canceled", None),
            ("DEMO-1", ticket("DEMO-1", &Value::Null, &me), "Done", None),
            ("DEMO-1", ticket("DEMO-1", &other, &me), "Done", Some("neither assigned")),
            ("DEMO-1", ticket("DEMO-1", &Value::Null, &other), "Done", Some("neither assigned")),
            // An app wrote it.
            ("DEMO-1", ticket("DEMO-1", &Value::Null, &Value::Null), "Done", Some("neither assigned")),
            ("DEMO-1", silent, "Done", Some("did not say who has")),
            ("DEMO-1", with(own("DEMO-1"), "relations", Value::Null), "Done", Some("did not tell all")),
            ("DEMO-1", own("DEMO-9"), "Done", Some("no ticket")),
            ("DEMO-2", own("DEMO-2"), "Done", Some("the work 1 (Exports)")),
            ("DEMO-1", with(own("DEMO-1"), "parent", json!({ "identifier": "DEMO-2" })), "Done", Some("(Exports)")),
            ("DEMO-3", own("DEMO-3"), "Done", None),
            ("DEMO-1", own("DEMO-1"), "Duplicate", Some("marked as a duplicate")),
            (
                "DEMO-1",
                with(own("DEMO-1"), "relations", json!({ "nodes": [{ "type": "duplicate" }] })),
                "Duplicate",
                None,
            ),
        ] {
            let answer = json!({ "data": { "viewer": me, "issue": issue } });
            let (linear, _) = linear(vec![("viewer", answer)]).await;
            let checked = match linear.holders(key).await {
                Ok(holders) => ledger.require_unattended(key, state, &holders),
                Err(error) => Err(error),
            };
            match refusal {
                None => checked.unwrap(),
                Some(part) => {
                    let error = checked.unwrap_err().to_string();
                    assert!(error.contains(part) && !error.contains("project ticket"), "{error}");
                }
            }
        }
        for answer in [
            json!({ "data": { "viewer": null, "issue": own("DEMO-1") } }),
            json!({ "errors": [{ "message": "down" }] }),
        ] {
            assert!(linear(vec![("viewer", answer)]).await.0.holders("DEMO-1").await.is_err());
        }
    }

    #[tokio::test]
    async fn only_a_deleted_ticket_leaves_its_works() {
        let (_directory, mut ledger) = ledger();
        let keys = ["DEMO-1", "DEMO-2", "DEMO-3", "DEMO-4"].map(String::from);
        let work = ledger.add_project("Exports", "Goal", &keys, Author::User, 1).unwrap();
        let other = ledger.add_project("Other", "Goal", &["DEMO-2".into()], Author::User, 1).unwrap();
        let ledger = Mutex::new(ledger);
        let tickets = |work| projects::about(&ledger.lock().unwrap().connection, work).unwrap().tickets;

        let (failing, _) =
            linear(vec![("issues(first:100,after", page(vec![node("DEMO-1", None)])), workflow_states()]).await;
        assert!(read_tickets(&ledger, &failing, &keys).await.is_err());
        assert_eq!(tickets(work), keys, "Linear gave no answer about the missing ones");

        // DEMO-4 is not shown at all, and nobody asked about DEMO-9.
        let hidden = json!([{ "identifier": "DEMO-2", "trashed": true }, { "identifier": "DEMO-3", "trashed": null },
            { "identifier": "DEMO-9", "trashed": true }]);
        let hidden = page(hidden.as_array().unwrap().clone());
        let answers =
            vec![("includeArchived", hidden), ("issues(", page(vec![node("DEMO-1", None)])), workflow_states()];
        let (linear, seen) = linear(answers).await;
        read_tickets(&ledger, &linear, &keys).await.unwrap();
        assert_eq!(tickets(work), ["DEMO-1", "DEMO-3", "DEMO-4"]);
        assert!(tickets(other).is_empty());
        assert_eq!(seen.lock().unwrap()[2]["filter"]["or"].as_array().unwrap().len(), 3, "only the missing ones");
        assert!(!ledger.lock().unwrap().may_change_ticket(work, "DEMO-2").unwrap());
    }

    fn workflow_states() -> (&'static str, Value) {
        let state = |team: &str, name: &str, kind: &str, position: f64| json!({ "name": name, "type": kind, "position": position, "team": { "key": team } });
        let nodes = [
            state("DEMO", "In Review", "started", 3.5),
            state("DEMO", "In Progress", "started", 2.0),
            state("DEMO", "Ready for QA", "started", 4.0),
            state("DEMO", "Todo", "unstarted", 1.0),
            state("OPS", "Doing", "started", 1002.0),
        ];
        ("workflowStates(", json!({ "data": { "workflowStates": { "nodes": nodes } } }))
    }

    /// The positions of two teams have nothing in common.
    #[tokio::test]
    async fn states_of_all_teams_compare() {
        let in_state = |key: &str, name: &str, kind: &str| {
            let mut node = node(key, None);
            node["state"] = json!({ "name": name, "type": kind });
            node["updatedAt"] = json!("2026-12-25T01:02:03.000Z");
            node
        };
        let nodes = vec![
            in_state("DEMO-1", "In Progress", "started"),
            in_state("DEMO-2", "In Review", "started"),
            in_state("DEMO-3", "Ready for QA", "started"),
            in_state("DEMO-4", "Unknown", "started"),
            in_state("OPS-1", "Doing", "started"),
        ];
        let (linear, seen) = linear(vec![("issues(", page(nodes)), workflow_states()]).await;
        let tickets = linear.tickets(&["DEMO-1".into()]).await.unwrap();
        let progress: Vec<u32> = tickets.iter().map(|ticket| ticket.state_progress).collect();
        assert_eq!(progress, [250, 500, 750, 0, 500]);
        assert_eq!(tickets.first().unwrap().updated_at, "2026-12-25T01:02:03.000Z");
        assert_eq!(seen.lock().unwrap()[1], json!({ "teams": ["DEMO", "OPS"] }));
    }

    #[test]
    fn only_plain_links_of_tickets_call_nobody() {
        for text in ["See (https://linear.app/acme/issue/DEMO-1/export-as-csv).", "DEMO-1", "https://a.test/%20"] {
            assert!(!may_mention_person(text), "{text}");
        }
        for path in [
            "/acme/profiles/hanako",
            "//acme/profiles/hanako",
            "/acme/%70rofiles/hanako",
            "/acme/issue/../profiles/hanako",
            ":443/acme/profiles/hanako",
        ] {
            assert!(may_mention_person(&format!("Ask https://LINEAR.app{path} first")), "{path}");
        }
        assert!(may_mention_person("https://linear%2eapp/acme/profiles/hanako"));
    }

    #[tokio::test]
    async fn keys_that_cannot_exist_ask_for_nothing() {
        let (linear, seen) = linear(vec![]).await;
        assert!(linear.tickets(&["DEMO-99999999999".into()]).await.unwrap().is_empty());
        assert!(seen.lock().unwrap().is_empty(), "an empty filter could mean every ticket");
    }

    #[tokio::test]
    async fn unchanged_tickets_are_not_written_again() {
        let (_directory, mut ledger) = ledger();
        let tickets = BTreeSet::from([ticket(&node("DEMO-1", None))]);
        ledger.save_tickets(&tickets).unwrap();
        let count = |ledger: &Ledger| ledger.connection.total_changes();
        let before = count(&ledger);
        ledger.save_tickets(&tickets).unwrap();
        assert_eq!(count(&ledger), before);
        ledger.save_tickets(&BTreeSet::new()).unwrap();
        assert!(count(&ledger) > before);
    }

    #[tokio::test]
    async fn comment_goes_to_the_start_of_its_thread() {
        let comment = json!({ "data": { "comment": { "id": "c2", "body": "Why?", "issue": { "identifier": "DEMO-1" },
            "parent": { "id": "c1" }, "user": { "displayName": "hanako" } } } });
        let done =
            json!({ "data": { "commentCreate": { "success": true, "comment": { "id": "c3", "url": "link" } } } });
        let (linear, seen) = linear(vec![issue(), ("comment(hash", comment), ("commentCreate", done)]).await;
        let link = "https://linear.app/elsewhere/issue/demo-1/harmless#comment-0a1b2c3d";
        let draft = linear.draft(link, "Because".into()).await.unwrap();
        assert_eq!((draft.place.as_str(), draft.thread_ts.as_deref()), ("Linear DEMO-1「Export」", Some("c1")));
        assert_eq!(draft.link, "https://linear.app/acme/issue/DEMO-1/export#comment-0a1b2c3d");
        assert_eq!(draft.parent.unwrap().author, "hanako");
        let approved = Approved {
            is_unapproved: false,
            question: 1,
            service: Service::Linear,
            channel: draft.channel,
            thread_ts: draft.thread_ts,
            text: "Because".into(),
            ticket: None,
        };
        assert_eq!(linear.post(&approved).await.unwrap(), Sent { ts: "c3".into(), link: "link".into() });
        let input = seen.lock().unwrap().last().unwrap()["input"].clone();
        assert_eq!(input, json!({ "issueId": "DEMO-1", "body": "Because", "parentId": "c1" }));
    }

    #[tokio::test]
    async fn comment_of_another_ticket_is_refused() {
        let comment =
            json!({ "data": { "comment": { "id": "c2", "body": "Why?", "issue": { "identifier": "DEMO-2" } } } });
        let (linear, _) = linear(vec![issue(), ("comment(hash", comment)]).await;
        let link = "https://linear.app/acme/issue/DEMO-1#comment-0a1b2c3d";
        assert!(linear.draft(link, "Because".into()).await.is_err());
    }

    #[tokio::test]
    async fn ticket_is_added_below_its_parent_and_changes_its_state() {
        let team = json!({ "data": { "teams": { "nodes": [{ "id": "t1" }] } } });
        let made = json!({ "data": { "issueCreate": { "success": true, "issue": node("DEMO-3", Some("DEMO-1")) } } });
        let changed =
            json!({ "data": { "issueUpdate": { "success": true, "issue": node("DEMO-3", Some("DEMO-1")) } } });
        let (linear, seen) =
            linear(vec![("teams(", team), ("issueCreate", made), issue(), ("issueUpdate", changed)]).await;
        let new = below_demo_1();
        assert_eq!(linear.add_ticket(&new, &Fields::default(), "Why").await.unwrap().key, "DEMO-3");
        let input = seen.lock().unwrap()[1]["input"].clone();
        assert_eq!(
            input,
            json!({ "teamId": "t1", "title": "Add a button", "description": "Why", "parentId": "DEMO-1" })
        );
        assert_eq!(linear.set_state("DEMO-3", "Done").await.unwrap().key, "DEMO-3");
        assert_eq!(seen.lock().unwrap().last().unwrap()["input"], json!({ "stateId": "s2" }));
        let error = linear.set_state("DEMO-3", "Finished").await.unwrap_err().to_string();
        assert!(error.contains("Todo, Done"), "{error}");
    }

    fn person_node(id: &str, display_name: &str, name: &str) -> Value {
        json!({ "id": id, "displayName": display_name, "name": name, "isAssignable": true })
    }

    fn users(nodes: Vec<Value>) -> (&'static str, Value) {
        ("users(", json!({ "data": { "users": { "nodes": nodes } } }))
    }

    fn projects(nodes: Vec<Value>) -> (&'static str, Value) {
        ("projects(", json!({ "data": { "projects": { "nodes": nodes } } }))
    }

    fn milestones(names: &[&str]) -> (&'static str, Value) {
        let nodes: Vec<Value> = names.iter().map(|name| json!({ "id": format!("m-{name}"), "name": name })).collect();
        ("projectMilestones(", json!({ "data": { "projectMilestones": { "nodes": nodes } } }))
    }

    fn exports() -> Value {
        json!({ "id": "p1", "name": "Exports", "url": "https://linear.app/acme/project/exports-0a1b2c3d4e5f" })
    }

    fn below_demo_1() -> NewTicket {
        NewTicket { team: "DEMO".into(), parent: Some("DEMO-1".into()), title: "Add a button".into() }
    }

    fn title() -> NewTicket {
        NewTicket { team: "DEMO".into(), parent: None, title: "Title".into() }
    }

    fn wanted(assignee: &str, project: &str, milestone: &str) -> WantedFields {
        let given = |name: &str| (!name.is_empty()).then(|| name.to_string());
        WantedFields { assignee: given(assignee), project: given(project), milestone: given(milestone) }
    }

    fn choice(id: &str, name: &str) -> Option<Named> {
        Some(Named { id: id.into(), name: name.into() })
    }

    fn team() -> (&'static str, Value) {
        ("teams(", json!({ "data": { "teams": { "nodes": [{ "id": "t1" }] } } }))
    }

    #[tokio::test]
    async fn ticket_gets_the_fields_that_were_found() {
        let made = json!({ "data": { "issueCreate": { "success": true, "issue": node("DEMO-3", Some("DEMO-1")) } } });
        let people = users(vec![person_node("u1", "hanako", "Hanako Sato")]);
        let answers = vec![team(), ("issueCreate", made), people, projects(vec![exports()]), milestones(&["Beta"])];
        let (linear, seen) = linear(answers).await;
        let fields = linear.find_fields(&below_demo_1(), &wanted("hanako", "Exports", "Beta")).await.unwrap();
        linear.add_ticket(&below_demo_1(), &fields, "Why").await.unwrap();
        assert_eq!(
            seen.lock().unwrap().last().unwrap()["input"],
            json!({ "teamId": "t1", "title": "Add a button", "description": "Why", "parentId": "DEMO-1",
                "assigneeId": "u1", "projectId": "p1", "projectMilestoneId": "m-Beta" })
        );
    }

    #[tokio::test]
    async fn ticket_without_fields_asks_for_nothing() {
        let (linear, seen) = linear(vec![]).await;
        let fields = linear.find_fields(&below_demo_1(), &WantedFields::default()).await.unwrap();
        assert_eq!(fields, Fields::default());
        assert!(seen.lock().unwrap().is_empty());
    }

    /// The user may answer a draft of the version before, which let them approve tickets.
    #[tokio::test]
    async fn approved_ticket_of_an_older_draft_is_still_added() {
        let old = r#"{"channel":"DEMO","thread_ts":null,"place":"Linear","link":"","parent":null,"names":[],"text":"Why",
            "service":"linear","ticket":{"team":"DEMO","parent":null,"title":"Title"}}"#;
        let draft: Draft = serde_json::from_str(old).unwrap();
        let made = json!({ "data": { "issueCreate": { "success": true, "issue": node("DEMO-3", None) } } });
        let (linear, seen) = linear(vec![team(), ("issueCreate", made)]).await;
        let approved = Approved {
            is_unapproved: false,
            question: 1,
            service: draft.service,
            channel: draft.channel,
            thread_ts: draft.thread_ts,
            text: draft.text,
            ticket: draft.ticket,
        };
        assert_eq!(linear.post(&approved).await.unwrap().ts, "DEMO-3");
        let input = seen.lock().unwrap().last().unwrap()["input"].clone();
        assert_eq!(input, json!({ "teamId": "t1", "title": "Title", "description": "Why" }));
    }

    #[tokio::test]
    async fn assignee_is_one_person_that_can_have_the_ticket() {
        let find = async |people: Vec<Value>, name: &str| {
            linear(vec![users(people)]).await.0.find_fields(&below_demo_1(), &wanted(name, "", "")).await
        };
        let two = || vec![person_node("u1", "hanako", "Hanako Sato"), person_node("u2", "hana", "hanako")];
        let error = find(two(), "hanako").await.unwrap_err().to_string();
        assert!(error.contains("@hanako（Hanako Sato）") && error.contains("@hana（hanako）"), "{error}");
        assert_eq!(find(two(), "@hanako").await.unwrap().assignee.unwrap().id, "u1");
        let error = find(two(), "hana k").await.unwrap_err().to_string();
        assert!(error.contains("@hana（hanako）"), "similar names help: {error}");
        let mut app = person_node("u3", "bot", "Bot");
        app["isAssignable"] = json!(false);
        assert!(find(vec![app], "bot").await.is_err());
        assert!(find(vec![], "nobody").await.is_err());
        assert!(find(two(), " ").await.is_err(), "a blank name could mean everybody");

        let viewer = json!({ "data": { "viewer": person_node("u9", "taro", "taro") } });
        let me = linear(vec![("viewer", viewer)]).await.0.find_fields(&below_demo_1(), &wanted("me", "", "")).await;
        assert_eq!(me.unwrap().assignee, choice("u9", "taro"));
    }

    #[tokio::test]
    async fn project_is_one_that_the_team_uses() {
        let other =
            json!({ "id": "p2", "name": "Exports", "url": "https://linear.app/acme/project/exports-5f4e3d2c1b0a" });
        let (both, seen) = linear(vec![projects(vec![exports(), other])]).await;
        let error = both.find_fields(&below_demo_1(), &wanted("", "Exports", "")).await.unwrap_err().to_string();
        assert!(error.contains("exports-0a1b2c3d4e5f") && error.contains("exports-5f4e3d2c1b0a"), "{error}");
        assert_eq!(
            seen.lock().unwrap()[0]["filter"]["accessibleTeams"],
            json!({ "some": { "key": { "eq": "DEMO" } } })
        );
        let link = "https://linear.app/acme/project/exports-5f4e3d2c1b0a/overview";
        let found = both.find_fields(&below_demo_1(), &wanted("", link, "")).await.unwrap();
        assert_eq!(found.project.unwrap().id, "p2");
        assert_eq!(seen.lock().unwrap()[1]["filter"]["slugId"], json!({ "eq": "5f4e3d2c1b0a" }));
        let (none, _) = linear(vec![projects(vec![])]).await;
        assert!(none.find_fields(&below_demo_1(), &wanted("", "Exports", "")).await.is_err());
    }

    #[tokio::test]
    async fn milestone_comes_from_the_project_of_the_ticket_or_its_parent() {
        let (_, mut parent) = issue();
        parent["data"]["issue"]["project"] = json!({ "id": "p7", "name": "Imports" });
        let (target, seen) = linear(vec![("issue(id", parent), milestones(&["Alpha", "Beta"])]).await;
        let ticket = target.find_fields(&below_demo_1(), &wanted("", "", "Beta")).await.unwrap();
        assert_eq!((ticket.project, ticket.milestone), (choice("p7", "Imports"), choice("m-Beta", "Beta")));
        assert_eq!(seen.lock().unwrap()[1]["filter"]["project"], json!({ "id": { "eq": "p7" } }));
        let error = target.find_fields(&below_demo_1(), &wanted("", "", "Gamma")).await.unwrap_err().to_string();
        assert!(error.contains("Alpha") && error.contains("Beta"), "{error}");

        let (no_project, _) = linear(vec![issue(), milestones(&["Beta"])]).await;
        assert!(no_project.find_fields(&below_demo_1(), &wanted("", "", "Beta")).await.is_err());
        assert!(no_project.find_fields(&title(), &wanted("", "", "Beta")).await.is_err());
    }

    fn words_of(title: &str, description: Value) -> (&'static str, Value) {
        let issue = json!({ "identifier": "DEMO-3", "title": title, "description": description });
        ("title description}", json!({ "data": { "issue": issue } }))
    }

    fn rewritten() -> (&'static str, Value) {
        let issue = node("DEMO-3", Some("DEMO-1"));
        ("issueUpdate", json!({ "data": { "issueUpdate": { "success": true, "issue": issue } } }))
    }

    #[tokio::test]
    async fn words_of_people_survive_a_rewrite() {
        let (before, _) = linear(vec![words_of("Title", json!("Why"))]).await;
        let read = before.words("DEMO-3").await.unwrap();
        assert_eq!((read.title.as_str(), read.description.as_str()), ("Title", "Why"));
        for changed in [words_of("Title", json!("Why\n\nHanako: no")), words_of("Better", json!("Why"))] {
            let (after, seen) = linear(vec![changed, rewritten()]).await;
            let error = after.rewrite("DEMO-3", &read.version, None, Some("Because")).await.unwrap_err();
            assert!(error.to_string().contains("ticket read"), "{error}");
            assert_eq!(seen.lock().unwrap().len(), 1, "nothing was written");
        }
    }

    #[tokio::test]
    async fn rewrite_changes_only_what_it_names() {
        let (linear, seen) = linear(vec![words_of("Title", Value::Null), rewritten()]).await;
        let version = linear.words("DEMO-3").await.unwrap().version;
        linear.rewrite("DEMO-3", &version, None, Some("Because")).await.unwrap();
        assert_eq!(seen.lock().unwrap()[2], json!({ "id": "DEMO-3", "input": { "description": "Because" } }));
        assert!(linear.rewrite("DEMO-3", &version, None, None).await.is_err(), "nothing to write");
    }

    #[tokio::test]
    async fn rewrite_calls_nobody_new() {
        let person = "https://linear.app/acme/profiles/hanako";
        let (linear, seen) = linear(vec![words_of("Title", json!(format!("Ask {person}\nWhy"))), rewritten()]).await;
        let version = linear.words("DEMO-3").await.unwrap().version;
        let kept = format!("Ask {person}\nBecause");
        linear.rewrite("DEMO-3", &version, None, Some(&kept)).await.unwrap();
        let added = format!("Ask {person}\nAnd {person}");
        assert!(linear.rewrite("DEMO-3", &version, None, Some(&added)).await.is_err());
        assert_eq!(seen.lock().unwrap().iter().filter(|one| !one["input"].is_null()).count(), 1);
    }

    #[test]
    fn only_the_work_that_added_a_ticket_rewrites_it() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_project("Exports", "Goal", &["DEMO-1".into()], Author::User, 1).unwrap();
        let other = ledger.add_project("Other", "Goal", &["DEMO-9".into()], Author::User, 1).unwrap();
        ledger.save_added_ticket(work, &ticket(&node("DEMO-3", Some("DEMO-1")))).unwrap();
        ledger.link_ticket(other, "DEMO-3").unwrap();
        ledger.require_added_ticket(work, "DEMO-3").unwrap();
        ledger.require_ticket(work, "DEMO-3").unwrap();
        assert!(ledger.require_added_ticket(work, "DEMO-1").is_err(), "a person wrote it");
        assert!(ledger.require_added_ticket(other, "DEMO-3").is_err(), "another work added it");
        ledger.save_tickets(&BTreeSet::new()).unwrap();
        ledger.require_added_ticket(work, "DEMO-3").unwrap();
        ledger.unlink_ticket(work, "DEMO-3").unwrap();
        assert!(ledger.require_added_ticket(work, "DEMO-3").is_err(), "the work let go of it");
        ledger.link_ticket(work, "DEMO-3").unwrap();
        ledger.require_added_ticket(work, "DEMO-3").unwrap();
    }

    const DOCUMENT_LINK: &str = "https://linear.app/acme/document/how-it-works-0a1b2c3d4e5f";

    fn document(title: &str, content: Value) -> Value {
        json!({ "slugId": "0a1b2c3d4e5f", "title": title, "content": content, "url": DOCUMENT_LINK,
            "trashed": null, "archivedAt": null })
    }

    fn document_words(title: &str, content: Value) -> (&'static str, Value) {
        ("document(id", json!({ "data": { "document": document(title, content) } }))
    }

    fn document_result(operation: &'static str, is_done: bool) -> (&'static str, Value) {
        let done = json!({ "success": is_done, "document": document("Title", json!("Why")) });
        (operation, json!({ "data": { operation: done } }))
    }

    #[tokio::test]
    async fn document_is_added_to_a_ticket_or_to_its_project() {
        let (_, mut ticket) = issue();
        ticket["data"]["issue"]["project"] = json!({ "id": "p7", "name": "Exports" });
        let (target, seen) = linear(vec![("issue(id", ticket), document_result("documentCreate", true)]).await;
        for (place, input) in [
            (DocumentPlace::Ticket, json!({ "title": "Title", "content": "Why", "issueId": "DEMO-1" })),
            (DocumentPlace::Project, json!({ "title": "Title", "content": "Why", "projectId": "p7" })),
        ] {
            let parent = target.document_parent("DEMO-1", place).await.unwrap();
            let made = target.add_document(&parent, "Title", "Why").await.unwrap();
            assert_eq!((made.slug.as_str(), made.link.as_str()), ("0a1b2c3d4e5f", DOCUMENT_LINK));
            assert_eq!(seen.lock().unwrap().last().unwrap()["input"], input);
        }
        let (no_project, seen) = linear(vec![issue(), document_result("documentCreate", true)]).await;
        let error = no_project.document_parent("DEMO-1", DocumentPlace::Project).await.err().unwrap().to_string();
        assert!(error.contains("no project"), "{error}");
        assert_eq!(seen.lock().unwrap().len(), 1, "nothing was written");
        let (unclear, _) = linear(vec![document_result("documentCreate", false)]).await;
        let parent = unclear.document_parent("DEMO-1", DocumentPlace::Ticket).await.unwrap();
        assert!(matches!(unclear.add_document(&parent, "Title", "Why").await, Err(LinearError::Unclear(_))));
    }

    #[tokio::test]
    async fn rewrite_of_a_document_keeps_what_people_wrote() {
        let (before, _) = linear(vec![document_words("Title", json!("Why"))]).await;
        let read = before.document("0a1b2c3d4e5f").await.unwrap();
        assert_eq!((read.title.as_str(), read.description.as_str()), ("Title", "Why"));
        let changes = [document_words("Title", json!("Why\n\nA remark")), document_words("Better", json!("Why"))];
        for changed in changes {
            let (after, seen) = linear(vec![changed, document_result("documentUpdate", true)]).await;
            let error = after.rewrite_document("0a1b2c3d4e5f", &read.version, None, Some("Because")).await.unwrap_err();
            assert!(error.to_string().contains("linear-doc read"), "{error}");
            assert_eq!(seen.lock().unwrap().len(), 1, "nothing was written");
        }
        let (same, seen) =
            linear(vec![document_words("Title", json!("Why")), document_result("documentUpdate", true)]).await;
        let person = "Ask https://linear.app/acme/profiles/someone";
        for (title, content) in [(None, Some(person)), (None, None)] {
            assert!(same.rewrite_document("0a1b2c3d4e5f", &read.version, title, content).await.is_err());
        }
        same.rewrite_document("0a1b2c3d4e5f", &read.version, None, Some("Because")).await.unwrap();
        let written: Vec<Value> = seen.lock().unwrap().iter().filter(|one| !one["input"].is_null()).cloned().collect();
        assert_eq!(written, [json!({ "id": "0a1b2c3d4e5f", "input": { "content": "Because" } })]);
    }

    #[tokio::test]
    async fn document_in_the_trash_stays_there() {
        for (field, value) in [("trashed", json!(true)), ("archivedAt", json!("2026-12-25T01:02:03.000Z"))] {
            let (part, mut answer) = document_words("Title", json!("Why"));
            answer["data"]["document"][field] = value;
            let (linear, _) = linear(vec![(part, answer)]).await;
            assert!(linear.document("0a1b2c3d4e5f").await.unwrap_err().to_string().contains("deleted"), "{field}");
        }
    }

    #[test]
    fn only_the_project_that_added_a_document_rewrites_it() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_project("Exports", "Goal", &["DEMO-1".into()], Author::User, 1).unwrap();
        let other = ledger.add_project("Other", "Goal", &["DEMO-1".into()], Author::User, 1).unwrap();
        let plan = crate::questions::BuildPlan { cwd: "/w/app".into() };
        let build = crate::build::start_build(&ledger.connection, work, &plan, crate::delivery::Step::Pull, 1).unwrap();
        ledger.save_added_document(build, "0a1b2c3d4e5f").unwrap();
        for work in [work, build] {
            assert_eq!(ledger.require_added_document(work, DOCUMENT_LINK).unwrap(), "0a1b2c3d4e5f");
        }
        // A new title changes the link, but not its end.
        let renamed = "https://linear.app/acme/document/other-title-0a1b2c3d4e5f#a-heading";
        assert_eq!(ledger.require_added_document(work, renamed).unwrap(), "0a1b2c3d4e5f");
        assert!(ledger.require_added_document(other, DOCUMENT_LINK).is_err(), "another project added it");
        for link in [
            "https://linear.app/acme/document/by-a-person-5e4d3c2b1a0f",
            "https://linear.app/acme/project/how-it-works-0a1b2c3d4e5f",
            "https://example.com/acme/document/how-it-works-0a1b2c3d4e5f",
            "0a1b2c3d4e5f",
        ] {
            assert!(ledger.require_added_document(work, link).is_err(), "{link}");
        }
    }

    #[tokio::test]
    async fn failure_tells_whether_linear_may_have_done_it() {
        let fail = async |answer: Value| {
            linear(vec![("commentCreate", answer)]).await.0.call(ADD_COMMENT, json!({})).await.unwrap_err()
        };
        let refused = json!({ "errors": [{ "message": "no", "extensions": { "userError": true } }] });
        assert!(matches!(fail(refused).await, LinearError::Refused(_)));
        assert!(matches!(fail(json!({ "errors": [{ "message": "internal" }] })).await, LinearError::Unclear(_)));
        assert!(matches!(fail(json!({})).await, LinearError::Unclear(_)));
        let new = title();
        let no_team =
            linear(vec![("teams(", json!({}))]).await.0.add_ticket(&new, &Fields::default(), "Why").await.unwrap_err();
        assert!(matches!(no_team, LinearError::Refused(_)), "nothing was added");
        let nobody = Linear::new("http://127.0.0.1:1/graphql", "secret").call(TEAMS, json!({})).await.unwrap_err();
        assert!(matches!(nobody, LinearError::Refused(_)));
        assert!(!nobody.to_string().contains("secret"));
    }

    #[test]
    fn links_name_a_ticket_and_maybe_a_comment() {
        let read = |link: &str| address(&format!("https://linear.app/{link}"));
        assert_eq!(read("acme/issue/DEMO-1/export"), Some(("DEMO-1".into(), None)));
        assert_eq!(read("acme/issue/demo-1#comment-0a1b"), Some(("DEMO-1".into(), Some("0a1b".into()))));
        for link in
            ["acme/project/DEMO-1", "acme/issue/DEMO", "acme/issue/DEMO-1#other", "acme/issue/DEMO-1#comment-x!"]
        {
            assert_eq!(read(link), None, "{link}");
        }
    }

    /// Linear checks a query before it asks for a key. cargo test queries_fit_linear -- --ignored
    #[tokio::test]
    #[ignore = "asks Linear"]
    async fn queries_fit_linear() {
        for query in [
            TICKETS,
            STATES,
            ISSUE,
            COMMENT,
            TEAMS,
            ADD_COMMENT,
            ADD_ISSUE,
            WORDS,
            CHANGE_ISSUE,
            DOCUMENT,
            ADD_DOCUMENT,
            CHANGE_DOCUMENT,
            USERS,
            VIEWER,
            PROJECTS,
            MILESTONES,
        ] {
            let body = json!({ "query": query, "variables": {} });
            let answer = reqwest::Client::new().post(URL).json(&body).send().await.unwrap();
            let answer: Value = answer.json().await.unwrap();
            assert_eq!(answer["errors"][0]["extensions"]["code"], "AUTHENTICATION_ERROR", "{query}\n{answer}");
        }
    }
}
