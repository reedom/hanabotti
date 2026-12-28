//! What agents ask the user, and the answers.
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::build;
use crate::changes;
use crate::closing;
use crate::delivery::{self, Step};
use crate::documents::{self, DocumentRef};
use crate::ledger::{Check, DeliveryKind, Ledger, PullKey, failure_id};
use crate::moving::{self, Look, MovePlan};
use crate::outbox::{self, Draft, SendState, Sending};
use crate::pictures;
use crate::projects::TaskState;
use crate::quotes::{self, Quote};

/// Hooks report every 5 seconds while they hold a prompt.
pub const HOLD_LIMIT_MS: i64 = 20_000;
const HOLD_REPORT_INTERVAL_MS: i64 = 5_000;
const ENDED_COUNT: u32 = 20;
const HISTORY_COUNT: u32 = 10;
pub const TRY_AGAIN: &str = "もう一度直させる";
pub const LOOK_MYSELF: &str = "自分で見る";
pub const MERGE_AGAIN: &str = "もう一度マージする";
pub const BUILD_TO_QA: &str = "QA 環境での確認まで自動で進める";
pub const BUILD_TO_PULL: &str = "PR の作成まで進める";
pub const BUILD_LATER: &str = "まだ始めない";
pub const ACTION_DONE: &str = "済ませた";
pub const ACTION_REFUSED: &str = "今はできない";
/// The page adds it to the choices of a question that takes several, so that choosing nothing is an answer too.
pub const NONE_CHOSEN: &str = "どれも選ばない";
pub const ASK_TOOL: &str = "AskUserQuestion";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    Question,
    Permission,
    /// A check failed so often that the agent stopped trying.
    Stuck,
    /// The reach of a pull request ends here, and there is a next step.
    /// Whether to go on after the reach. Nobody asks this any more, but older answers are still there.
    Advance,
    MergeFailed,
    /// A text that goes to other people once the user approves it.
    Send,
    /// Whether the build of a project may start.
    Build,
    /// Whether a pull request goes to the work of the agent that asks.
    Move,
    /// Something that the agent decided and the user should understand later. It waits for nothing.
    Lesson,
}

/// How well the user should understand a lesson.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Depth {
    /// Users see it, or it is hard to change later.
    Must,
    Skim,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct BuildPlan {
    /// The folder in which the new agent works.
    pub cwd: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    Open,
    Answered,
    /// It needs no answer any more.
    Closed,
    /// A lesson. It is never open, so that nothing waits for it.
    Unread,
    Read,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub label: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Prompt {
    pub text: String,
    pub choices: Vec<Choice>,
    pub is_multiple: bool,
}

/// What stands still until the user answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Blocks {
    pub text: String,
    /// They wait for the answer. Empty when the work has no tasks, or when hanabotti asks.
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number[]"))]
    pub tasks: Vec<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UserActionKind {
    Login,
    Grant,
    Connect,
}

/// Something that only the user can do, and that needs no decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct UserAction {
    pub kind: UserActionKind,
    pub service: String,
    /// The account or the environment, if there are several.
    #[serde(default)]
    pub target: String,
    pub steps: String,
}

impl UserAction {
    /// The steps may differ in their words.
    fn is_same(&self, other: &UserAction) -> bool {
        let is_equal = |left: &str, right: &str| left.trim().eq_ignore_ascii_case(right.trim());
        self.kind == other.kind && is_equal(&self.service, &other.service) && is_equal(&self.target, &other.target)
    }
}

/// A small table that explains something.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Panel {
    pub title: String,
    pub rows: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ToolCall {
    pub name: String,
    #[cfg_attr(test, ts(type = "unknown"))]
    pub input: Value,
    #[serde(default)]
    pub cwd: String,
    /// Empty for the main conversation.
    pub agent: String,
    /// False when only the terminal can answer.
    pub can_answer: bool,
}

impl ToolCall {
    /// The input of a finished question holds the answers as well.
    fn is_same(&self, other: &ToolCall) -> bool {
        let is_same_input = if self.name == ASK_TOOL {
            self.input["questions"] == other.input["questions"]
        } else {
            self.input == other.input
        };
        self.name == other.name && self.agent == other.agent && is_same_input
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct NewQuestion {
    pub kind: QuestionKind,
    pub pull: Option<PullKey>,
    pub title: String,
    /// What happens after the answer.
    pub effect: String,
    pub background: String,
    pub advice: String,
    pub prompts: Vec<Prompt>,
    pub panels: Vec<Panel>,
    #[serde(default)]
    pub draft: Option<Draft>,
    #[serde(default)]
    pub build: Option<BuildPlan>,
    #[serde(default)]
    pub moving: Option<MovePlan>,
    /// Only for a lesson.
    #[serde(default)]
    pub depth: Option<Depth>,
    /// The question whose answer led to this one.
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub follows: Option<i64>,
    pub tool: Option<ToolCall>,
    #[serde(default)]
    pub blocks: Option<Blocks>,
    #[serde(default)]
    pub action: Option<UserAction>,
    /// The first question that asked for the same action, while it was open. Only `insert` sets it.
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub same_as: Option<i64>,
}

impl NewQuestion {
    /// For a question of hanabotti, whose work has no task for it.
    pub fn blocking(self, text: &str) -> NewQuestion {
        NewQuestion { blocks: Some(Blocks { text: text.into(), tasks: vec![] }), ..self }
    }
}

/// `reason` says why the user should know it.
pub fn about_lesson(depth: Depth, title: String, text: String, reason: String) -> NewQuestion {
    NewQuestion {
        kind: QuestionKind::Lesson,
        pull: None,
        title,
        effect: reason,
        background: text,
        advice: String::new(),
        prompts: vec![],
        panels: vec![],
        draft: None,
        build: None,
        moving: None,
        depth: Some(depth),
        follows: None,
        tool: None,
        blocks: None,
        action: None,
        same_as: None,
    }
}

/// The choices are fixed, because one of them lets pull requests merge.
pub fn about_build(plan: BuildPlan, background: String, advice: String) -> NewQuestion {
    let title = "この案件の実装を始めますか".to_string();
    let choice = |label: &str, detail: &str| Choice { label: label.into(), detail: detail.into() };
    NewQuestion {
        kind: QuestionKind::Build,
        pull: None,
        title: title.clone(),
        effect: "始めると、新しいエージェントが作業に分けて実装する。選んだ範囲は、この案件で作るすべての PR に使う。ほかのリポジトリの PR も含む"
            .into(),
        background,
        advice,
        prompts: vec![Prompt {
            text: title,
            choices: vec![
                choice(BUILD_TO_QA, "条件がそろえばマージし、dev 環境と QA 環境で動作を確かめる。リポジトリの設定がこれより狭ければ、その範囲まで"),
                choice(BUILD_TO_PULL, "PR ができたら、終わったことを知らせる。マージはしない。先へは画面で範囲を広げる"),
                choice(BUILD_LATER, "仕様の検討を続ける。文を添えるとエージェントに届く"),
            ],
            is_multiple: false,
        }],
        panels: vec![],
        draft: None,
        build: Some(plan),
        moving: None,
        depth: None,
        follows: None,
        tool: None,
        blocks: None,
        action: None,
        same_as: None,
    }
    .blocking("実装の開始")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct PromptAnswer {
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Prompts(Vec<PromptAnswer>),
    Allow,
    Deny {
        reason: String,
    },
    /// Sends the draft with this text.
    Send {
        text: String,
        /// When the attempt was approved whose result the user saw. None before the first one.
        #[serde(default)]
        #[cfg_attr(test, ts(type = "number | null"))]
        seen: Option<i64>,
    },
    /// The user has seen the message, although nobody reported that it went out.
    Arrived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Author {
    User,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AnsweredBy {
    User,
    /// The agent stores what the user told it directly. Nobody can check that.
    Agent,
    /// hanabotti found out by itself that the user has done it.
    Service,
    /// Nobody was asked, because the comment may go out without the approval of the user.
    Rule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Message {
    pub author: Author,
    pub text: String,
    /// What the user marked to ask about it.
    pub quote: Option<Quote>,
    pub panels: Vec<Panel>,
    pub documents: Vec<DocumentRef>,
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Question {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    pub state: QuestionState,
    /// A hook in the session waits for the answer.
    pub is_held: bool,
    /// Something stands still until the answer, in this work or in one that asked for the same.
    pub is_blocking: bool,
    /// The question whose card stands for this one, because it asked for the same action before.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub shown_with: Option<i64>,
    /// Whether the agent of the pull request that this is about has said what it changes.
    pub is_pull_explained: bool,
    #[serde(flatten)]
    pub content: NewQuestion,
    pub answer: Option<Answer>,
    pub answered_by: Option<AnsweredBy>,
    pub messages: Vec<Message>,
    pub documents: Vec<DocumentRef>,
    /// What the user pasted into the answer.
    pub pictures: Vec<DocumentRef>,
    /// What became of an approved draft.
    pub sending: Option<Sending>,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at: i64,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub ended_at: Option<i64>,
}

impl Question {
    /// A small thing that only the user can do. Agents may forget to say what waits for it, so that does not matter.
    pub fn comes_first(&self) -> bool {
        self.state == QuestionState::Open && self.content.action.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    NotOpen,
    /// The hook that waited is gone, so only the terminal can answer.
    Unreachable,
    Invalid(&'static str),
}

/// What no longer waits in a session.
pub enum Settled<'a> {
    Tool(&'a ToolCall),
    /// The main conversation. Its subagents may still wait.
    Main,
    /// The screen shows no prompt of the main conversation. Only the ones listed until then are over.
    Unseen {
        until: i64,
    },
    All,
}

/// Whether a row of `questions` is about a row of `pulls`. `stops` lists them when the agent said so. Without it, a
/// draft or a question of the service may name one in `content`, and the others are about all of them.
pub(crate) const IS_ABOUT: &str = "
    CASE WHEN questions.stops IS NULL
        THEN ifnull(json_extract(content, '$.pull.repo') = pulls.repo
                    AND json_extract(content, '$.pull.number') = pulls.number, 1)
        ELSE EXISTS (SELECT 1 FROM json_each(questions.stops) WHERE value = pulls.repo || '#' || pulls.number) END";

/// What the columns named `stops` keep. Fails for a pull request that belongs neither to the work nor to its build.
pub(crate) fn names_of_stops(connection: &Connection, work: i64, stops: Option<&[PullKey]>) -> Result<Option<String>> {
    let sql = "SELECT count(*) > 0 FROM pulls JOIN works ON works.id = pulls.work
               WHERE ?1 IN (works.id, works.project) AND repo = ?2 AND number = ?3";
    let Some(pulls) = stops else { return Ok(None) };
    for pull in pulls {
        if !connection.query_row(sql, params![work, pull.repo, pull.number], |row| row.get::<_, bool>(0))? {
            bail!("{pull} does not belong to this work");
        }
    }
    let names: Vec<String> = pulls.iter().map(PullKey::to_string).collect();
    Ok(Some(serde_json::to_string(&names)?))
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE questions (
    id INTEGER PRIMARY KEY,
    source_id TEXT UNIQUE,
    work INTEGER NOT NULL REFERENCES works (id),
    session INTEGER REFERENCES sessions (id),
    kind TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'open',
    content TEXT NOT NULL,
    answer TEXT,
    answered_by TEXT,
    created_at INTEGER NOT NULL,
    held_at INTEGER,
    taken_at INTEGER,
    is_finished INTEGER NOT NULL DEFAULT 0,
    ended_at INTEGER,
    notified_at INTEGER
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    question INTEGER NOT NULL REFERENCES questions (id),
    author TEXT NOT NULL,
    text TEXT NOT NULL,
    panels TEXT NOT NULL,
    at INTEGER NOT NULL
);
";

const COLUMNS: &str = "id, work, state, session IS NOT NULL, content, answer, answered_by,
    created_at, ended_at, held_at";

/// Control characters, and those that change the direction of the text or show nothing.
pub(crate) fn is_invisible(letter: char) -> bool {
    letter.is_control()
        || matches!(letter, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// Unit variants only, so that SQL can compare the plain word.
pub(crate) fn word<T: Serialize>(value: &T) -> Result<String> {
    match serde_json::to_value(value)? {
        Value::String(word) => Ok(word),
        other => bail!("not a word: {other}"),
    }
}

pub(crate) fn from_word<T: for<'a> Deserialize<'a>>(word: String) -> Result<T> {
    Ok(serde_json::from_value(Value::String(word))?)
}

struct Stored {
    question: Question,
    held_at: Option<i64>,
}

type Columns = (i64, i64, String, bool, String, Option<String>, Option<String>, i64, Option<i64>, Option<i64>);

fn columns(row: &Row) -> rusqlite::Result<Columns> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
    ))
}

fn messages(connection: &Connection, question: i64) -> Result<Vec<Message>> {
    let mut statement = connection
        .prepare("SELECT author, text, panels, at, id, quote FROM messages WHERE question = ?1 ORDER BY id")?;
    let rows = statement.query_map([question], |row| {
        let quote: Option<String> = row.get(5)?;
        Ok((row.get::<_, String>(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?, row.get(4)?, quote))
    })?;
    rows.map(|row| {
        let (author, text, panels, at, id, quote) = row?;
        let documents = documents::shown_with(connection, question, Some(id))?;
        let quote = quote.map(|quote| serde_json::from_str(&quote)).transpose()?;
        Ok(Message { author: from_word(author)?, text, quote, panels: serde_json::from_str(&panels)?, documents, at })
    })
    .collect()
}

/// Tasks tell better than the words of the agent, because they go on without a new question.
fn is_blocking(connection: &Connection, question: i64, content: &NewQuestion) -> Result<bool> {
    if content.blocks.as_ref().is_some_and(|blocks| blocks.tasks.is_empty()) {
        return Ok(true);
    }
    let sql = "SELECT EXISTS (SELECT 1 FROM tasks WHERE question = ?1 AND state = ?2)";
    Ok(connection.query_row(sql, params![question, TaskState::Waiting], |row| row.get(0))?)
}

/// The questions that one card stands for, the oldest first. All have the same state, so that none that is still open
/// hides behind one that has ended for its own work.
fn same(connection: &Connection, question: i64, content: &NewQuestion, state: QuestionState) -> Result<Vec<i64>> {
    if content.action.is_none() {
        return Ok(vec![question]);
    }
    let mut statement = connection.prepare(
        "SELECT id FROM questions WHERE (id = ?1 OR json_extract(content, '$.same_as') = ?1) AND state = ?2
         ORDER BY id",
    )?;
    let ids = statement.query_map(params![content.same_as.unwrap_or(question), word(&state)?], |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

fn read(connection: &Connection, row: Columns) -> Result<Stored> {
    let (id, work, state, is_held, content, answer, answered_by, created_at, ended_at, held_at) = row;
    let state = from_word(state)?;
    let content: NewQuestion = serde_json::from_str(&content)?;
    let same = if state == QuestionState::Closed { vec![] } else { same(connection, id, &content, state)? };
    let shown_with = same.first().copied().filter(|first| *first != id);
    let mut is_blocking = state == QuestionState::Open && (is_held || self::is_blocking(connection, id, &content)?);
    if state == QuestionState::Open && shown_with.is_none() {
        for other in same.into_iter().filter(|other| *other != id) {
            is_blocking = is_blocking || find(connection, other)?.is_some_and(|other| other.question.is_blocking);
        }
    }
    let question = Question {
        id,
        work,
        state,
        is_held,
        is_blocking,
        shown_with,
        is_pull_explained: content.pull.as_ref().map(|pull| changes::is_explained(connection, pull)).transpose()?
            == Some(true),
        content,
        answer: answer.map(|answer| serde_json::from_str(&answer)).transpose()?,
        answered_by: answered_by.map(from_word).transpose()?,
        messages: messages(connection, id)?,
        documents: documents::shown_with(connection, id, None)?,
        pictures: pictures::of_answer(connection, id)?,
        sending: outbox::sending(connection, id)?,
        created_at,
        ended_at,
    };
    Ok(Stored { question, held_at })
}

fn find(connection: &Connection, question: i64) -> Result<Option<Stored>> {
    let row = connection
        .query_row(&format!("SELECT {COLUMNS} FROM questions WHERE id = ?1"), [question], columns)
        .optional()?;
    row.map(|row| read(connection, row)).transpose()
}

pub(crate) fn get(connection: &Connection, question: i64) -> Result<Question> {
    let stored = find(connection, question)?.with_context(|| format!("no question {question}"))?;
    Ok(stored.question)
}

fn list(connection: &Connection, condition: &str) -> Result<Vec<Stored>> {
    let mut statement = connection.prepare(&format!("SELECT {COLUMNS} FROM questions WHERE {condition}"))?;
    let rows = statement.query_map([], columns)?.collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter().map(|row| read(connection, row)).collect()
}

fn open_actions(connection: &Connection) -> Result<Vec<Question>> {
    let condition = "state = 'open' AND json_extract(content, '$.action') IS NOT NULL ORDER BY id";
    Ok(list(connection, condition)?.into_iter().map(|stored| stored.question).collect())
}

/// Ends the question of an agent and tells it.
fn settle(connection: &Connection, question: &Question, answer: &Answer, by: AnsweredBy, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE questions SET state = 'answered', answer = ?2, answered_by = ?3, ended_at = ?4 WHERE id = ?1",
        params![question.id, serde_json::to_string(answer)?, word(&by)?, now],
    )?;
    delivery::take_ready_back_for(connection, question.id)?;
    deliver(connection, &format!("answer:{}", question.id), question, DeliveryKind::Answered, "", now)
}

pub(crate) fn insert(
    connection: &Connection,
    work: i64,
    session: Option<i64>,
    question: &NewQuestion,
    source_id: Option<&str>,
    now: i64,
) -> Result<Option<i64>> {
    if let Some(follows) = question.follows {
        let earlier = find(connection, follows)?.map(|stored| stored.question);
        if !earlier.is_some_and(|earlier| earlier.work == work && earlier.content.kind != QuestionKind::Lesson) {
            bail!("this work has no question {follows} to follow");
        }
    }
    let same_as = match &question.action {
        Some(action) => open_actions(connection)?.into_iter().find_map(|earlier| {
            let is_same = earlier.content.action.as_ref().is_some_and(|earlier| earlier.is_same(action));
            is_same.then(|| earlier.content.same_as.unwrap_or(earlier.id))
        }),
        None => None,
    };
    let question = &NewQuestion { same_as, ..question.clone() };
    let id = connection
        .query_row(
            "INSERT INTO questions (source_id, work, session, kind, content, created_at, held_at, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, iif(?3 IS NULL, NULL, ?6), iif(?4 = 'lesson', 'unread', 'open'))
             ON CONFLICT (source_id) DO UPDATE SET state = 'open', work = excluded.work, content = excluded.content,
                 created_at = excluded.created_at, ended_at = NULL, notified_at = NULL
             WHERE state = 'closed' RETURNING id",
            params![source_id, work, session, word(&question.kind)?, serde_json::to_string(question)?, now],
            |row| row.get(0),
        )
        .optional()?;
    Ok(id)
}

pub(crate) fn deliver(
    connection: &Connection,
    source_id: &str,
    question: &Question,
    kind: DeliveryKind,
    detail: &str,
    now: i64,
) -> Result<()> {
    let pull = question.content.pull.as_ref();
    connection.execute(
        "INSERT INTO deliveries (source_id, work, repo, number, question, kind, detail, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            source_id,
            question.work,
            pull.map(|pull| &pull.repo),
            pull.map(|pull| pull.number),
            question.id,
            serde_json::to_string(&kind)?,
            detail,
            now
        ],
    )?;
    Ok(())
}

/// False when it had ended before.
pub(crate) fn close(connection: &Connection, question: i64, now: i64) -> rusqlite::Result<bool> {
    let count = connection.execute(
        "UPDATE questions SET state = 'closed', ended_at = ?2 WHERE id = ?1 AND state = 'open'",
        [question, now],
    )?;
    Ok(count > 0)
}

pub(crate) fn close_all_of(connection: &Connection, work: i64, now: i64) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE questions SET state = 'closed', ended_at = ?2 WHERE work = ?1 AND state = 'open'",
        [work, now],
    )?;
    Ok(())
}

/// What the agents of the works asked, without the prompts of their tools and what they wanted the user to learn. The one
/// that ended last comes first.
pub(crate) fn all_of(connection: &Connection, works: &[i64]) -> Result<Vec<Question>> {
    let works: Vec<String> = works.iter().map(i64::to_string).collect();
    let condition = format!(
        "work IN ({}) AND session IS NULL AND state IN ('open', 'answered', 'closed') AND answered_by IS NOT 'rule'
         ORDER BY state <> 'open', ended_at DESC, id DESC",
        works.join(", ")
    );
    Ok(list(connection, &condition)?.into_iter().map(|stored| stored.question).collect())
}

/// The reason why the answer does not fit the question.
fn mismatch(question: &Question, answer: &Answer, pictures: &[Vec<u8>]) -> Option<&'static str> {
    if !pictures.is_empty() && (question.is_held || !matches!(answer, Answer::Prompts(_))) {
        return Some("この答えには画像を付けられません");
    }
    if let Some(problem) = pictures::problem(pictures) {
        return Some(problem);
    }
    let attempt = question.sending.as_ref().map(|sending| sending.approved_at);
    let is_unknown = question.sending.as_ref().is_some_and(|sending| sending.state == SendState::Unknown);
    let question = &question.content;
    if question.kind == QuestionKind::Send {
        return match answer {
            Answer::Send { seen, .. } if *seen != attempt => Some("送信の結果が変わりました。表示を確かめてください"),
            Answer::Send { text, .. } => {
                outbox::problem(question.draft.as_ref().map(|draft| draft.service).unwrap_or_default(), text)
            }
            Answer::Deny { .. } => None,
            Answer::Arrived if is_unknown => None,
            _ => Some("この確認には使えない答えです"),
        };
    }
    if question.tool.as_ref().is_some_and(|tool| !tool.can_answer) {
        return Some("この確認にはエージェントのタブで答えてください");
    }
    match answer {
        Answer::Allow if question.kind == QuestionKind::Permission => None,
        Answer::Deny { .. } if question.tool.is_some() => None,
        Answer::Prompts(answers) if question.kind != QuestionKind::Permission => {
            if answers.len() != question.prompts.len() {
                return Some("答えていない質問があります");
            }
            question.prompts.iter().zip(answers).find_map(|(prompt, answer)| {
                let is_known = |label: &String| {
                    prompt.choices.iter().any(|choice| choice.label == *label)
                        || (prompt.is_multiple && !prompt.choices.is_empty() && label == NONE_CHOSEN)
                };
                if answer.choices.is_empty() && answer.text.trim().is_empty() && pictures.is_empty() {
                    Some("答えていない質問があります")
                } else if !answer.choices.iter().all(is_known) {
                    Some("選択肢にない答えです")
                } else if answer.choices.len() > 1 && !prompt.is_multiple {
                    Some("選べるのは 1 つだけです")
                } else if answer.choices.len() > 1 && answer.choices.iter().any(|label| label == NONE_CHOSEN) {
                    Some("「どれも選ばない」は、ほかの選択肢と一緒に選べません")
                } else {
                    None
                }
            })
        }
        _ => Some("この確認には使えない答えです"),
    }
}

/// Lets the merge go on if the user chose that. Returns whether the agent has something to read.
fn settle_failed_merge(connection: &Connection, question: &Question, answers: &[PromptAnswer]) -> Result<bool> {
    let is_again = answers.iter().any(|answer| answer.choices.iter().any(|choice| choice == MERGE_AGAIN));
    if let Some(pull) = question.content.pull.as_ref().filter(|_| is_again) {
        delivery::merge_again(connection, pull)?;
    }
    Ok(answers.iter().any(|answer| !answer.text.trim().is_empty()))
}

/// Starts the build that the user chose. Its agent reads the answer first.
fn settle_build(connection: &Connection, question: &Question, answers: &[PromptAnswer], now: i64) -> Result<()> {
    let is_chosen = |label: &str| answers.iter().any(|answer| answer.choices.iter().any(|choice| choice == label));
    let reach = match () {
        () if is_chosen(BUILD_TO_QA) => Step::Qa,
        () if is_chosen(BUILD_TO_PULL) => Step::Pull,
        () => return Ok(()),
    };
    let plan = question.content.build.as_ref().context("the question names no folder")?;
    let build = build::start_build(connection, question.work, plan, reach, now)?;
    let question = Question { work: build, ..question.clone() };
    deliver(connection, &format!("build:{}", question.id), &question, DeliveryKind::Answered, "", now)
}

/// Lets the agent try again, unless the user takes over. Returns whether the agent has something to read.
fn settle_stuck(connection: &Connection, question: &Question, answers: &[PromptAnswer]) -> Result<bool> {
    let is_taken_over = answers.iter().any(|answer| answer.choices.iter().any(|choice| choice == LOOK_MYSELF));
    if let Some(pull) = question.content.pull.as_ref().filter(|_| !is_taken_over) {
        // The next poll finds the failure as a new one and tells the agent.
        let key = params![pull.repo, pull.number];
        connection.execute("DELETE FROM failures WHERE repo = ?1 AND number = ?2", key)?;
        connection.execute("UPDATE pulls SET needs_user = 0 WHERE repo = ?1 AND number = ?2", key)?;
    }
    Ok(answers.iter().any(|answer| !answer.text.trim().is_empty()))
}

pub(crate) fn check_owner(connection: &Connection, session: i64, question: i64) -> Result<Question> {
    let work: Option<i64> = connection
        .query_row("SELECT work FROM sessions WHERE id = ?1 AND ended_at IS NULL", [session], |row| row.get(0))
        .optional()?;
    match find(connection, question)? {
        Some(stored) if work == Some(stored.question.work) => Ok(stored.question),
        _ => bail!("this work has no question {question}"),
    }
}

impl Ledger {
    /// None when a question from the same source is open or answered. A closed one opens again.
    pub fn ask(&mut self, work: i64, question: &NewQuestion, source_id: Option<&str>, now: i64) -> Result<Option<i64>> {
        insert(&self.connection, work, None, question, source_id, now)
    }

    /// Lists a prompt that a hook of the session waits for.
    pub fn hold(&mut self, session: i64, question: &NewQuestion, now: i64) -> Result<i64> {
        let work = self.work_of(session)?;
        let id = insert(&self.connection, work, Some(session), question, None, now)?;
        Ok(id.expect("a question without a source is always new"))
    }

    pub fn question(&self, question: i64) -> Result<Option<Question>> {
        Ok(find(&self.connection, question)?.map(|stored| stored.question))
    }

    /// Answers as the page does, which counts the question itself among those that the card showed.
    pub fn answer(&mut self, question: i64, answer: &Answer, now: i64) -> Result<Result<(), Refused>> {
        self.answer_all(question, &[question], answer, &[], now)
    }

    /// The user has done what the question asks for. Does nothing when it has ended.
    pub fn confirm_done(&mut self, question: i64, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let question = get(&transaction, question)?;
        if question.state == QuestionState::Open && question.content.action.is_some() {
            let done = PromptAnswer { choices: vec![ACTION_DONE.into()], text: String::new() };
            settle(&transaction, &question, &Answer::Prompts(vec![done]), AnsweredBy::Service, now)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Open questions that ask for something only the user can do.
    pub fn open_actions(&self) -> Result<Vec<Question>> {
        open_actions(&self.connection)
    }

    /// The answer also goes to those of `seen` that ask for the same action. They are the ones that the card showed, so
    /// that nothing is answered that the user has not seen.
    pub fn answer_all(
        &mut self,
        question: i64,
        seen: &[i64],
        answer: &Answer,
        pictures: &[Vec<u8>],
        now: i64,
    ) -> Result<Result<(), Refused>> {
        self.answer_after_look(question, seen, answer, pictures, None, now)
    }

    /// `look` is what GitHub just said about the pull request that the answer moves. Without it, none moves.
    pub fn answer_after_look(
        &mut self,
        question: i64,
        seen: &[i64],
        answer: &Answer,
        pictures: &[Vec<u8>],
        look: Option<&Look>,
        now: i64,
    ) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(Stored { question, held_at }) = find(&transaction, question)? else {
            return Ok(Err(Refused::NotOpen));
        };
        if question.state != QuestionState::Open {
            return Ok(Err(Refused::NotOpen));
        }
        if let Some(reason) = mismatch(&question, answer, pictures) {
            return Ok(Err(Refused::Invalid(reason)));
        }
        if question.is_held && held_at.is_none_or(|held_at| now - held_at > HOLD_LIMIT_MS) {
            return Ok(Err(Refused::Unreachable));
        }
        if look.is_none() && moving::pull_to_move(&question, answer).is_some() {
            return Ok(Err(Refused::Invalid(moving::UNSURE)));
        }
        transaction.execute(
            "UPDATE questions SET state = 'answered', answer = ?2, answered_by = 'user', ended_at = ?3 WHERE id = ?1",
            params![question.id, serde_json::to_string(answer)?, now],
        )?;
        let is_delivered = match (question.content.kind, answer) {
            // The agent hears about it once it went out.
            (QuestionKind::Send, Answer::Send { text, .. }) => {
                outbox::approve(&transaction, question.id, text, now)?;
                false
            }
            (QuestionKind::Send, Answer::Arrived) => {
                outbox::arrive(&transaction, &question, now)?;
                false
            }
            (QuestionKind::Stuck, Answer::Prompts(answers)) => {
                settle_stuck(&transaction, &question, answers)? || !pictures.is_empty()
            }
            (QuestionKind::Build, Answer::Prompts(answers)) => {
                settle_build(&transaction, &question, answers, now)?;
                true
            }
            (QuestionKind::Move, _) => {
                moving::settle(&transaction, &question, answer, look, now)?;
                true
            }
            (QuestionKind::MergeFailed, Answer::Prompts(answers)) => {
                settle_failed_merge(&transaction, &question, answers)? || !pictures.is_empty()
            }
            _ => !question.is_held,
        };
        if is_delivered {
            // An answer without words changes nothing about the code.
            if !matches!(answer, Answer::Deny { reason } if reason.trim().is_empty()) {
                delivery::take_ready_back_for(&transaction, question.id)?;
            }
            let source_id = format!("answer:{}", question.id);
            deliver(&transaction, &source_id, &question, DeliveryKind::Answered, "", now)?;
            pictures::add_to_delivery(&transaction, &source_id, pictures, now)?;
        }
        for other in same(&transaction, question.id, &question.content, QuestionState::Open)? {
            // The page counts the question itself among `seen`, and it has its answer already.
            if other != question.id && seen.contains(&other) {
                settle(&transaction, &get(&transaction, other)?, answer, AnsweredBy::User, now)?;
                pictures::add_to_delivery(&transaction, &format!("answer:{other}"), pictures, now)?;
            }
        }
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// Keeps one open question while checks of the pull request fail again and again.
    pub fn ask_about_stuck(&mut self, pull: &PullKey, head: &str, stuck: &[Check], now: i64) -> Result<()> {
        let open = list(&self.connection, "state = 'open' AND kind = 'stuck'")?;
        let open = open.into_iter().find(|stored| stored.question.content.pull.as_ref() == Some(pull));
        let Some(first) = stuck.iter().min_by_key(|check| &check.name) else {
            if let Some(open) = open {
                close(&self.connection, open.question.id, now)?;
            }
            return Ok(());
        };
        if open.is_some() {
            return Ok(());
        }
        let work = self.connection.query_row(
            "SELECT work FROM pulls WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number],
            |row| row.get(0),
        );
        // The work may have been removed while GitHub answered.
        let Some(work) = work.optional()? else { return Ok(()) };
        let names: Vec<&str> = stuck.iter().map(|check| check.name.as_str()).collect();
        let choice = |label: &str, detail: &str| Choice { label: label.into(), detail: detail.into() };
        let title = "CI が 3 回続けて失敗しました。どうしますか".to_string();
        let question = NewQuestion {
            kind: QuestionKind::Stuck,
            pull: Some(pull.clone()),
            title: title.clone(),
            effect: "答えるまで、エージェントはこの失敗に手を付けない".into(),
            background: format!(
                "エージェントが 2 回直しても、同じチェックが通りません。\n失敗しているチェック: {}",
                names.join("、")
            ),
            advice: String::new(),
            prompts: vec![Prompt {
                text: title,
                choices: vec![
                    choice(TRY_AGAIN, "エージェントがもう 2 回まで直す。手がかりがあれば文で伝える"),
                    choice(LOOK_MYSELF, "エージェントは直さない。文を添えるとエージェントに届く"),
                ],
                is_multiple: false,
            }],
            panels: vec![],
            draft: None,
            build: None,
            moving: None,
            depth: None,
            follows: None,
            tool: None,
            blocks: None,
            action: None,
            same_as: None,
        };
        let question = question.blocking("CI の失敗への対応");
        self.ask(work, &question, Some(&format!("stuck:{}", failure_id(pull, head, first))), now)?;
        Ok(())
    }

    /// Stores what the user told the agent directly, so nothing is delivered.
    pub fn record_spoken(&mut self, session: i64, question: i64, answer: &Answer, now: i64) -> Result<()> {
        let question = check_owner(&self.connection, session, question)?;
        if question.is_held || question.content.kind != QuestionKind::Question {
            bail!("only the user can answer this, in the app");
        }
        // Agents of other works do not take the word of this one.
        match self.answer(question.id, answer, now)? {
            Ok(()) => {}
            Err(Refused::Invalid(reason)) => bail!("{reason}"),
            Err(_) => bail!("the question {} is not open", question.id),
        }
        self.connection.execute(
            "UPDATE deliveries SET read_at = ?2 WHERE question = ?1 AND read_at IS NULL",
            [question.id, now],
        )?;
        self.connection.execute("UPDATE questions SET answered_by = 'agent' WHERE id = ?1", [question.id])?;
        Ok(())
    }

    /// Passes a message of the user to the agent, with what the user marked for it. The question stays as it is, open
    /// or not.
    pub fn comment(
        &mut self,
        question: i64,
        text: &str,
        quote: Option<&Quote>,
        now: i64,
    ) -> Result<Result<(), Refused>> {
        self.comment_with(question, text, quote, None, &[], now)
    }

    /// `picture` is the part that the user marked in a picture, and `pasted` is what they added to their words.
    pub fn comment_with(
        &mut self,
        question: i64,
        text: &str,
        quote: Option<&Quote>,
        picture: Option<&[u8]>,
        pasted: &[Vec<u8>],
        now: i64,
    ) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(Stored { question, .. }) = find(&transaction, question)? else {
            return Ok(Err(Refused::NotOpen));
        };
        if closing::is_closed(&transaction, question.work)? {
            return Ok(Err(Refused::Invalid("この案件は終えたので、エージェントに聞けません")));
        }
        let sql = "SELECT removed_at IS NOT NULL FROM works WHERE id = ?1";
        if transaction.query_row(sql, [question.work], |row| row.get(0))? {
            return Ok(Err(Refused::Invalid("この仕事は片付けたので、エージェントに聞けません")));
        }
        if question.is_held {
            // The agent is in the middle of a turn and cannot read its inbox.
            return Ok(Err(Refused::Invalid("この確認では、エージェントに聞けません")));
        }
        if text.trim().is_empty() && pasted.is_empty() {
            return Ok(Err(Refused::Invalid("文がありません")));
        }
        if let Some(reason) = pictures::problem(pasted) {
            return Ok(Err(Refused::Invalid(reason)));
        }
        if let Some(reason) = quotes::mismatch(&transaction, quotes::Home::Question(question.id), quote, picture)? {
            return Ok(Err(Refused::Invalid(reason)));
        }
        let message = insert_message(&transaction, question.id, Author::User, text, &[], now)?;
        if let Some(quote) = quote {
            let sql = "UPDATE messages SET quote = ?2 WHERE id = ?1";
            transaction.execute(sql, params![message, serde_json::to_string(quote)?])?;
        }
        if let Some(picture) = picture {
            documents::add_picture(&transaction, question.id, message, documents::PART, picture, now)?;
        }
        pictures::add_to_message(&transaction, question.id, message, pasted, now)?;
        // Other open questions stop a merge by themselves. After the answer, the user only wants to know more.
        let has_ended = matches!(question.state, QuestionState::Answered | QuestionState::Closed);
        if matches!(question.content.kind, QuestionKind::Send | QuestionKind::Lesson) && !has_ended {
            delivery::take_ready_back_for(&transaction, question.id)?;
        }
        deliver(&transaction, &format!("comment:{message}"), &question, DeliveryKind::Asked, text, now)?;
        transaction.commit()?;
        Ok(Ok(()))
    }

    pub fn mark_lesson_read(&mut self, lesson: i64, now: i64) -> Result<()> {
        self.connection.execute(
            "UPDATE questions SET state = 'read', ended_at = ?2 WHERE id = ?1 AND state = 'unread'",
            [lesson, now],
        )?;
        Ok(())
    }

    /// Unread ones with the oldest first, then the ones that were read last. Those of removed works stay.
    pub fn lessons(&self) -> Result<Vec<Question>> {
        let mut lessons = list(&self.connection, "state = 'unread' ORDER BY id")?;
        let read = format!("state = 'read' ORDER BY ended_at DESC, id DESC LIMIT {ENDED_COUNT}");
        lessons.extend(list(&self.connection, &read)?);
        Ok(lessons.into_iter().map(|stored| stored.question).collect())
    }

    /// Fails unless the pull requests belong to the work or its build. A wrong name would let the right one merge.
    pub fn check_stops(&self, work: i64, stops: Option<&[PullKey]>) -> Result<()> {
        names_of_stops(&self.connection, work, stops).map(|_| ())
    }

    /// Which pull requests wait for the answer and for the agent to finish with it. None stands for all of the work.
    pub fn set_stops(&mut self, session: i64, question: i64, stops: Option<&[PullKey]>) -> Result<()> {
        let question = check_owner(&self.connection, session, question)?;
        if question.content.kind != QuestionKind::Question {
            bail!("only a question stops pull requests");
        }
        let names = names_of_stops(&self.connection, question.work, stops)?;
        // The page shows a single one next to the question.
        let shown = stops.and_then(|pulls| if let [pull] = pulls { Some(pull.clone()) } else { None });
        let content = NewQuestion { pull: shown, ..question.content };
        self.connection.execute(
            "UPDATE questions SET stops = ?2, content = ?3 WHERE id = ?1",
            params![question.id, names, serde_json::to_string(&content)?],
        )?;
        Ok(())
    }

    /// The agent no longer needs an answer.
    pub fn withdraw(&mut self, session: i64, question: i64, now: i64) -> Result<()> {
        let question = check_owner(&self.connection, session, question)?;
        if question.sending.as_ref().is_some_and(|sending| sending.state == SendState::Unknown) {
            bail!("nobody knows whether the message went out. The user has to look first");
        }
        let is_of_agent =
            matches!(question.content.kind, QuestionKind::Question | QuestionKind::Send | QuestionKind::Move);
        if question.is_held || !is_of_agent {
            bail!("only a question or a draft of the agent can be withdrawn");
        }
        if !close(&self.connection, question.id, now)? {
            bail!("the question has ended. Read the inbox, or ask a new one");
        }
        Ok(())
    }

    /// Also reports that the hook is alive. An answer that comes back counts as taken.
    pub fn held_answer(&mut self, question: i64, now: i64) -> Result<(QuestionState, Option<Answer>)> {
        self.connection.execute(
            "UPDATE questions SET held_at = ?2 WHERE id = ?1 AND state = 'open' AND held_at <= ?2 - ?3",
            [question, now, HOLD_REPORT_INTERVAL_MS],
        )?;
        let taken: Option<String> = self
            .connection
            .query_row(
                "UPDATE questions SET taken_at = ?2 WHERE id = ?1 AND state = 'answered' RETURNING answer",
                [question, now],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(answer) = taken {
            return Ok((QuestionState::Answered, Some(serde_json::from_str(&answer)?)));
        }
        let state: String =
            self.connection.query_row("SELECT state FROM questions WHERE id = ?1", [question], |row| row.get(0))?;
        // An answer that came in between is taken the next time.
        let is_closed = from_word::<QuestionState>(state)? == QuestionState::Closed;
        Ok((if is_closed { QuestionState::Closed } else { QuestionState::Open }, None))
    }

    pub fn is_taken(&self, question: i64) -> Result<bool> {
        let sql = "SELECT taken_at IS NOT NULL FROM questions WHERE id = ?1";
        Ok(self.connection.query_row(sql, [question], |row| row.get(0))?)
    }

    /// Undoes an answer that no hook has taken. False when one has.
    pub fn take_back(&mut self, question: i64) -> Result<bool> {
        self.connection.execute(
            "UPDATE questions SET state = 'open', answer = NULL, answered_by = NULL, ended_at = NULL
             WHERE id = ?1 AND state = 'answered' AND taken_at IS NULL",
            [question],
        )?;
        Ok(!self.is_taken(question)?)
    }

    /// The hook stops waiting, so nobody will take an answer.
    pub fn release(&mut self, question: i64, now: i64) -> Result<()> {
        self.connection.execute(
            "UPDATE questions SET state = 'closed', answer = NULL, answered_by = NULL, ended_at = ?2
             WHERE id = ?1 AND state != 'closed' AND taken_at IS NULL",
            [question, now],
        )?;
        Ok(())
    }

    pub fn close_held(&mut self, session: i64, settled: Settled<'_>, now: i64) -> Result<()> {
        // A tool that the app allowed runs until its own hook reports the end.
        let running = format!("session = {session} AND state = 'answered' AND NOT is_finished ORDER BY id");
        let running = list(&self.connection, &running)?.into_iter().map(|stored| stored.question);
        let running = running.filter(|question| !matches!(question.answer, Some(Answer::Deny { .. })));
        let open = list(&self.connection, &format!("session = {session} AND state = 'open' ORDER BY id"))?;
        let open = open.into_iter().map(|stored| stored.question);
        for question in running.chain(open) {
            let Some(tool) = &question.content.tool else { continue };
            let is_settled = match &settled {
                Settled::Tool(finished) => tool.is_same(finished),
                Settled::Main => tool.agent.is_empty(),
                Settled::Unseen { until } => {
                    tool.agent.is_empty() && question.state == QuestionState::Open && question.created_at <= *until
                }
                Settled::All => true,
            };
            if !is_settled {
                continue;
            }
            if question.state == QuestionState::Open {
                close(&self.connection, question.id, now)?;
            } else {
                self.connection.execute("UPDATE questions SET is_finished = 1 WHERE id = ?1", [question.id])?;
            }
            // One tool ended, and an equal one may still wait.
            if matches!(settled, Settled::Tool(_)) {
                break;
            }
        }
        Ok(())
    }

    /// Open questions that were not notified yet, with the names of their works.
    pub fn quiet_questions(&self) -> Result<Vec<(Question, String)>> {
        let questions = list(&self.connection, "state = 'open' AND notified_at IS NULL ORDER BY id")?;
        let shown = questions.into_iter().filter(|stored| stored.question.shown_with.is_none());
        let with_name = shown.map(|Stored { question, .. }| {
            let sql = "SELECT name FROM works WHERE id = ?1";
            let name = self.connection.query_row(sql, [question.work], |row| row.get(0))?;
            Ok((question, name))
        });
        with_name.collect()
    }

    pub fn mark_question_notified(&mut self, question: i64, now: i64) -> Result<()> {
        self.connection.execute("UPDATE questions SET notified_at = ?2 WHERE id = ?1", [question, now])?;
        Ok(())
    }

    /// None without an open prompt. Otherwise when the last one of the main conversation was listed, if any.
    pub fn open_prompts(&self, session: i64) -> Result<Option<Option<i64>>> {
        let sql = "SELECT count(*), max(iif(json_extract(content, '$.tool.agent') = '', created_at, NULL))
                   FROM questions WHERE state = 'open' AND session = ?1";
        let (count, last): (i64, Option<i64>) =
            self.connection.query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok((count > 0).then_some(last))
    }

    /// The tab that shows the prompt. None when the screen does not tell whether it still waits.
    pub fn block_of_prompt(&self, question: i64) -> Result<Option<String>> {
        let sql = "SELECT block FROM questions JOIN sessions ON sessions.id = questions.session
                   WHERE questions.id = ?1 AND json_extract(content, '$.tool.agent') = ''";
        Ok(self.connection.query_row(sql, [question], |row| row.get(0)).optional()?.flatten())
    }

    /// What the agents of a work asked: the open questions, then the last answers. `posted` lists what nobody was asked.
    pub fn history(&self, work: i64) -> Result<Vec<Question>> {
        // What the user said when a build started is stored with its project.
        let own = format!(
            "(work = {work} OR (kind = 'build' AND work = (SELECT project FROM works WHERE id = {work})))
             AND session IS NULL"
        );
        let mut questions = list(&self.connection, &format!("{own} AND state = 'open' ORDER BY id"))?;
        questions.extend(list(
            &self.connection,
            &format!(
                "{own} AND state = 'answered' AND answered_by IS NOT 'rule'
                 ORDER BY kind = 'build' DESC, ended_at DESC, id DESC LIMIT {HISTORY_COUNT}"
            ),
        )?);
        Ok(questions.into_iter().map(|stored| stored.question).collect())
    }

    /// Open questions with the oldest first, then the ones that ended last.
    pub fn questions(&self) -> Result<Vec<Question>> {
        let mut questions = list(&self.connection, "state = 'open' ORDER BY id")?;
        questions.extend(list(
            &self.connection,
            &format!("state IN ('answered', 'closed') AND answered_by IS NOT 'rule' ORDER BY ended_at DESC, id DESC LIMIT {ENDED_COUNT}"),
        )?);
        Ok(questions.into_iter().map(|stored| stored.question).collect())
    }
}

pub(crate) fn insert_message(
    connection: &Connection,
    question: i64,
    author: Author,
    text: &str,
    panels: &[Panel],
    now: i64,
) -> Result<i64> {
    connection.execute(
        "INSERT INTO messages (question, author, text, panels, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![question, word(&author)?, text, serde_json::to_string(panels)?, now],
    )?;
    Ok(connection.last_insert_rowid())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::delivery::NewPull;
    use crate::ledger::DeliveryKind;
    use crate::ledger::tests::{ledger, pull};
    use serde_json::json;
    use std::path::Path;

    fn choices(labels: &[&str]) -> Vec<Choice> {
        labels.iter().map(|label| Choice { label: (*label).into(), detail: String::new() }).collect()
    }

    pub(crate) fn sorting() -> NewQuestion {
        NewQuestion {
            kind: QuestionKind::Question,
            pull: Some(pull(1)),
            title: "Which order?".into(),
            effect: String::new(),
            background: "The ticket does not say.".into(),
            advice: String::new(),
            prompts: vec![Prompt {
                text: "Which order?".into(),
                choices: choices(&["Updated", "Created"]),
                is_multiple: false,
            }],
            panels: vec![],
            draft: None,
            build: None,
            moving: None,
            depth: None,
            follows: None,
            tool: None,
            blocks: None,
            action: None,
            same_as: None,
        }
    }

    /// Asks for the login of an account.
    pub(crate) fn login(target: &str) -> NewQuestion {
        let action = UserAction {
            kind: UserActionKind::Login,
            service: "gcloud".into(),
            target: target.into(),
            steps: format!("`gcloud auth login {target}`"),
        };
        let choices = choices(&[ACTION_DONE, ACTION_REFUSED]);
        let prompts = vec![Prompt { text: "Log in".into(), choices, is_multiple: false }];
        NewQuestion { prompts, action: Some(action), ..sorting() }.blocking("The check")
    }

    /// Two works with their agents.
    pub(crate) fn two_works() -> (tempfile::TempDir, Ledger, [i64; 2], [i64; 2]) {
        let (directory, mut ledger) = ledger();
        let works = ["Label", "Export"].map(|name| ledger.add_work(name, 1).unwrap());
        let sessions = works.map(|work| ledger.add_session(work, Path::new("/tmp"), 1).unwrap());
        (directory, ledger, works, sessions)
    }

    fn shown(ledger: &Ledger) -> Vec<(i64, QuestionState, Option<i64>)> {
        let mut all: Vec<_> =
            ledger.questions().unwrap().iter().map(|one| (one.id, one.state, one.shown_with)).collect();
        all.sort_by_key(|(id, ..)| *id);
        all
    }

    #[test]
    fn same_action_is_one_card_whose_answer_reaches_all_works() {
        let (_directory, mut ledger, works, sessions) = two_works();
        let first =
            ledger.ask_with(works[0], &NewQuestion { blocks: None, ..login("me@example.com") }, &[], 2).unwrap();
        let second = ledger.ask_with(works[1], &login(" Me@example.com"), &[], 3).unwrap();
        let other = ledger.ask_with(works[1], &login("you@example.com"), &[], 4).unwrap();
        use QuestionState::{Answered, Open};
        assert_eq!(shown(&ledger), [(first, Open, None), (second, Open, Some(first)), (other, Open, None)]);
        // The first one alone keeps nothing from going on.
        let card = ledger.question(first).unwrap().unwrap();
        assert!(card.is_blocking && card.comes_first());
        let notified: Vec<i64> = ledger.quiet_questions().unwrap().iter().map(|(question, _)| question.id).collect();
        assert_eq!(notified, [first, other]);
        ledger.answer_all(first, &[first, second, other], &pick(ACTION_REFUSED), &[], 5).unwrap().unwrap();
        assert_eq!(shown(&ledger), [(first, Answered, None), (second, Answered, Some(first)), (other, Open, None)]);
        for (session, question) in sessions.into_iter().zip([first, second]) {
            let news = ledger.read_inbox(session, 6).unwrap();
            assert_eq!(news.iter().map(|one| one.question).collect::<Vec<_>>(), [Some(question)]);
        }
        // After a refusal, the next one is a new card.
        let again = ledger.ask_with(works[0], &login("me@example.com"), &[], 7).unwrap();
        assert_eq!(ledger.question(again).unwrap().unwrap().shown_with, None);
    }

    #[test]
    fn card_stays_while_another_work_waits() {
        let (_directory, mut ledger, works, sessions) = two_works();
        let ids = works.map(|work| ledger.ask_with(work, &login("me@example.com"), &[], 2).unwrap());
        ledger.withdraw(sessions[0], ids[0], 3).unwrap();
        assert_eq!(shown(&ledger), [(ids[0], QuestionState::Closed, None), (ids[1], QuestionState::Open, None)]);
        let third = ledger.ask_with(works[0], &login("me@example.com"), &[], 4).unwrap();
        assert_eq!(ledger.question(third).unwrap().unwrap().shown_with, Some(ids[1]));
    }

    #[test]
    fn agent_records_what_it_heard_for_itself_only() {
        let (_directory, mut ledger, works, sessions) = two_works();
        let ids = works.map(|work| ledger.ask_with(work, &login("me@example.com"), &[], 2).unwrap());
        ledger.record_spoken(sessions[0], ids[0], &pick(ACTION_DONE), 3).unwrap();
        // The other one comes out from behind the card that ended.
        assert_eq!(shown(&ledger), [(ids[0], QuestionState::Answered, None), (ids[1], QuestionState::Open, None)]);
        let quiet: Vec<i64> = ledger.quiet_questions().unwrap().iter().map(|(question, _)| question.id).collect();
        assert_eq!(quiet, [ids[1]]);
    }

    #[test]
    fn answer_is_told_at_most_once_when_the_card_names_its_own_question() {
        let build = || about_build(BuildPlan { cwd: "/w/app".into() }, "Ready.".into(), String::new());
        for (ask, answer, told) in [
            (None, pick("Updated"), 1),
            (Some(build()), pick(BUILD_LATER), 1),
            (Some(login("me@example.com")), pick(ACTION_DONE), 1),
            (Some(permission("ls", "")), Answer::Allow, 0),
        ] {
            let (_directory, mut ledger, work, session) = managed();
            let question = match ask {
                Some(held) if held.tool.is_some() => ledger.hold(session, &held, 2).unwrap(),
                Some(content) => ledger.ask(work, &content, None, 2).unwrap().unwrap(),
                None => ledger.ask(work, &sorting(), None, 2).unwrap().unwrap(),
            };
            ledger.answer_all(question, &[question], &answer, &[], 3).unwrap().unwrap();
            assert_eq!(states(&ledger), [(question, QuestionState::Answered)]);
            assert_eq!(ledger.read_inbox(session, 4).unwrap().len(), told, "{answer:?}");
        }
    }

    #[test]
    fn request_that_the_user_has_not_seen_stays_open() {
        let (_directory, mut ledger, works, _) = two_works();
        let ids = works.map(|work| ledger.ask_with(work, &login("me@example.com"), &[], 2).unwrap());
        ledger.answer_all(ids[0], &[ids[0]], &pick(ACTION_DONE), &[], 3).unwrap().unwrap();
        assert_eq!(shown(&ledger), [(ids[0], QuestionState::Answered, None), (ids[1], QuestionState::Open, None)]);
    }

    fn permission(command: &str, agent: &str) -> NewQuestion {
        let tool = ToolCall {
            name: "Bash".into(),
            input: json!({ "command": command }),
            cwd: "/w/app".into(),
            agent: agent.into(),
            can_answer: true,
        };
        NewQuestion { kind: QuestionKind::Permission, prompts: vec![], tool: Some(tool), ..sorting() }
    }

    #[test]
    fn question_from_before_blocks_can_be_read_and_answered() {
        let (_directory, mut ledger, work, session) = managed();
        let asked = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        let old = "UPDATE questions SET content = json_remove(content, '$.blocks', '$.action')";
        ledger.connection.execute(old, []).unwrap();
        let question = ledger.question(asked).unwrap().unwrap();
        assert_eq!((question.content, question.is_blocking), (sorting(), false));
        ledger.answer(asked, &pick("Updated"), 3).unwrap().unwrap();
        assert_eq!(ledger.read_inbox(session, 4).unwrap().len(), 1);
    }

    #[test]
    fn held_prompt_blocks_until_it_ends() {
        let (_directory, mut ledger, _, session) = managed();
        let held = ledger.hold(session, &permission("ls", ""), 2).unwrap();
        let question = ledger.question(held).unwrap().unwrap();
        assert!(question.is_blocking && !question.comes_first());
        ledger.answer(held, &Answer::Allow, 3).unwrap().unwrap();
        assert!(!ledger.question(held).unwrap().unwrap().is_blocking);
    }

    fn pick(label: &str) -> Answer {
        Answer::Prompts(vec![PromptAnswer { choices: vec![label.into()], text: String::new() }])
    }

    /// A ledger with one work, one pull request, and one agent.
    fn managed() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.register("Label", &[NewPull::new(pull(1), None)], 1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        (directory, ledger, work, session)
    }

    fn states(ledger: &Ledger) -> Vec<(i64, QuestionState)> {
        let mut states: Vec<_> = ledger.questions().unwrap().iter().map(|one| (one.id, one.state)).collect();
        states.sort_by_key(|(id, _)| *id);
        states
    }

    fn asked_to_build() -> (tempfile::TempDir, Ledger, i64, i64) {
        let (directory, mut ledger) = ledger();
        let project = ledger.add_project("Exports", "Everyone can export", &[], Author::User, 1).unwrap();
        let session = ledger.add_session(project, Path::new("/tmp"), 1).unwrap();
        ledger.set_block(session, "block:1", "session:1").unwrap();
        let question = about_build(BuildPlan { cwd: "/w/app".into() }, "All is decided.".into(), String::new());
        let question = ledger.ask_to_build(project, &question, 2).unwrap();
        (directory, ledger, session, question)
    }

    #[test]
    fn build_starts_with_the_answer_of_the_user() {
        for (label, reach) in [(BUILD_TO_QA, Step::Qa), (BUILD_TO_PULL, Step::Pull)] {
            let (_directory, mut ledger, session, question) = asked_to_build();
            assert!(ledger.record_spoken(session, question, &pick(label), 3).is_err(), "an agent cannot start it");
            ledger.answer(question, &pick(label), 3).unwrap().unwrap();
            assert_eq!(ledger.answer(question, &pick(label), 4).unwrap(), Err(Refused::NotOpen));
            let works = ledger.board().unwrap();
            assert_eq!(works.len(), 2);
            let build = &works[1].about;
            assert_eq!(
                (build.kind, build.project, build.reach),
                (crate::projects::WorkKind::Build, Some(1), Some(reach))
            );
            assert_eq!(
                (build.goal.as_str(), works[0].about.phase),
                ("Everyone can export", crate::projects::Phase::Build)
            );
            let started = ledger.sessions().unwrap().remove(1);
            assert_eq!(started.cwd.to_str(), Some("/w/app"));
            let group = ledger.group_of(started.work).unwrap();
            assert_eq!((group.place.as_deref(), group.blocks), (Some("session:1"), vec!["block:1".to_string()]));
            for session in [session, started.id] {
                assert_eq!(ledger.read_inbox(session, 5).unwrap()[0].question, Some(question));
            }
            let again = about_build(BuildPlan { cwd: "/w/app".into() }, "More.".into(), String::new());
            assert!(ledger.ask_to_build(1, &again, 6).is_err());
            assert!(ledger.ask_to_build(2, &again, 6).is_err());
            ledger.remove_work(1, 7).unwrap();
            assert!(ledger.board().unwrap().is_empty() && ledger.sessions().unwrap().is_empty());
        }
    }

    #[test]
    fn build_does_not_start_without_a_clear_yes() {
        let (_directory, mut ledger, session, question) = asked_to_build();
        let again = about_build(BuildPlan { cwd: "/w/app".into() }, "More.".into(), String::new());
        assert!(ledger.ask_to_build(1, &again, 3).is_err(), "one question at a time");
        ledger.comment(question, "Why now?", None, 3).unwrap().unwrap();
        assert_eq!(ledger.question(question).unwrap().unwrap().state, QuestionState::Open);
        assert_eq!(ledger.read_inbox(session, 3).unwrap()[0].kind, DeliveryKind::Asked);
        let words = Answer::Prompts(vec![PromptAnswer { choices: vec![], text: "Go".into() }]);
        ledger.answer(question, &words, 4).unwrap().unwrap();
        let answered = ledger.question(question).unwrap().unwrap();
        assert_eq!((answered.state, answered.answer), (QuestionState::Answered, Some(words)));
        let inbox = ledger.read_inbox(session, 5).unwrap();
        assert_eq!(inbox.iter().map(|one| one.kind).collect::<Vec<_>>(), [DeliveryKind::Answered]);
        let later = ledger.ask_to_build(1, &again, 6).unwrap();
        ledger.answer(later, &pick(BUILD_LATER), 7).unwrap().unwrap();
        assert_eq!(ledger.board().unwrap().len(), 1);
        ledger.ask_to_build(1, &again, 8).unwrap();
    }

    #[test]
    fn answer_reaches_the_session_of_the_work() {
        let (_directory, mut ledger, work, session) = managed();
        let question = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        ledger.answer(question, &pick("Updated"), 3).unwrap().unwrap();
        let inbox = ledger.read_inbox(session, 4).unwrap();
        assert_eq!(
            inbox.iter().map(|one| (one.kind, one.question)).collect::<Vec<_>>(),
            [(DeliveryKind::Answered, Some(question))]
        );
        assert_eq!(ledger.question(question).unwrap().unwrap().answer, Some(pick("Updated")));
    }

    #[test]
    fn answer_waits_for_a_session() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let question = ledger.ask(work, &NewQuestion { pull: None, ..sorting() }, None, 2).unwrap().unwrap();
        ledger.answer(question, &pick("Updated"), 3).unwrap().unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 4).unwrap();
        assert_eq!(ledger.read_inbox(session, 5).unwrap().len(), 1);
    }

    #[test]
    fn second_answer_is_refused() {
        let (_directory, mut ledger, work, _) = managed();
        let question = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        ledger.answer(question, &pick("Updated"), 3).unwrap().unwrap();
        assert_eq!(ledger.answer(question, &pick("Created"), 4).unwrap(), Err(Refused::NotOpen));
        assert_eq!(ledger.question(question).unwrap().unwrap().answer, Some(pick("Updated")));
        assert_eq!(ledger.answer(99, &pick("Created"), 4).unwrap(), Err(Refused::NotOpen));
    }

    #[test]
    fn answer_must_fit_the_prompts() {
        let (_directory, mut ledger, work, session) = managed();
        let question = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        let one = |labels: &[&str], text: &str| PromptAnswer {
            choices: labels.iter().map(|label| (*label).to_string()).collect(),
            text: text.into(),
        };
        for wrong in [
            Answer::Prompts(vec![]),
            Answer::Prompts(vec![one(&["Updated"], ""), one(&["Updated"], "")]),
            Answer::Prompts(vec![one(&["Newest"], "")]),
            Answer::Prompts(vec![one(&[], " ")]),
            Answer::Prompts(vec![one(&["Updated", "Created"], "")]),
            Answer::Allow,
            Answer::Deny { reason: "no".into() },
        ] {
            assert!(matches!(ledger.answer(question, &wrong, 3).unwrap(), Err(Refused::Invalid(_))), "{wrong:?}");
        }
        let held = ledger.hold(session, &permission("ls", ""), 3).unwrap();
        assert!(matches!(ledger.answer(held, &pick("Updated"), 3).unwrap(), Err(Refused::Invalid(_))));
        let mut plan = permission("ls", "");
        plan.tool.as_mut().unwrap().can_answer = false;
        let plan = ledger.hold(session, &plan, 3).unwrap();
        assert!(matches!(ledger.answer(plan, &Answer::Allow, 3).unwrap(), Err(Refused::Invalid(_))));
        ledger.answer(question, &Answer::Prompts(vec![one(&[], "By name")]), 3).unwrap().unwrap();
    }

    #[test]
    fn none_of_several_choices_is_an_answer_of_its_own() {
        let (_directory, mut ledger, work, session) = managed();
        let pick = |labels: &[&str], text: &str| {
            let choices = labels.iter().map(|label| (*label).to_string()).collect();
            Answer::Prompts(vec![PromptAnswer { choices, text: text.into() }])
        };
        let single = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        let refused = ledger.answer(single, &pick(&[NONE_CHOSEN], ""), 3).unwrap();
        assert!(matches!(refused, Err(Refused::Invalid(_))));

        let mut several = sorting();
        several.prompts[0].is_multiple = true;
        let several = ledger.ask(work, &several, None, 2).unwrap().unwrap();
        for wrong in [&[NONE_CHOSEN, "Updated"][..], &["Updated", NONE_CHOSEN], &[NONE_CHOSEN, NONE_CHOSEN]] {
            let refused = ledger.answer(several, &pick(wrong, ""), 3).unwrap();
            assert!(matches!(refused, Err(Refused::Invalid(_))), "{wrong:?}");
        }
        let none = pick(&[NONE_CHOSEN], "Next month");
        ledger.answer(several, &none, 3).unwrap().unwrap();
        assert_eq!(ledger.question(several).unwrap().unwrap().answer, Some(none));
        let news = ledger.read_inbox(session, 4).unwrap();
        assert_eq!((news.len(), news[0].kind), (1, DeliveryKind::Answered));
    }

    #[test]
    fn lesson_waits_for_nothing_and_can_be_asked_about() {
        let (_directory, mut ledger, work, session) = managed();
        let new = about_lesson(Depth::Must, "72 hours".into(), "Text".into(), "Users see it".into());
        let lesson = ledger.ask_with(work, &new, &[], 2).unwrap();
        assert!(ledger.questions().unwrap().is_empty() && ledger.quiet_questions().unwrap().is_empty());
        assert!(ledger.history(work).unwrap().is_empty());
        assert_eq!(ledger.answer(lesson, &Answer::Allow, 3).unwrap(), Err(Refused::NotOpen));
        let states = |ledger: &Ledger| ledger.lessons().unwrap().iter().map(|one| one.state).collect::<Vec<_>>();
        assert_eq!(states(&ledger), [QuestionState::Unread]);
        for at in [4, 5] {
            ledger.mark_lesson_read(lesson, at).unwrap();
            assert_eq!(states(&ledger), [QuestionState::Read]);
            assert_eq!(ledger.lessons().unwrap()[0].ended_at, Some(4));
        }
        ledger.comment(lesson, "Why 72?", None, 6).unwrap().unwrap();
        let news = ledger.read_inbox(session, 7).unwrap();
        assert_eq!((news[0].kind, news[0].question), (DeliveryKind::Asked, Some(lesson)));
        ledger.reply(session, lesson, "Support asked", &[], &[], 8).unwrap();
        ledger.remove_work(work, 9).unwrap();
        // The user has not seen the answer yet.
        assert_eq!(states(&ledger), [QuestionState::Unread]);
        assert_eq!(ledger.lessons().unwrap()[0].messages.len(), 2);
        assert!(matches!(ledger.comment(lesson, "And now?", None, 10).unwrap(), Err(Refused::Invalid(_))));
    }

    #[test]
    fn held_question_needs_a_live_hook() {
        let (_directory, mut ledger, _, session) = managed();
        let lost = ledger.hold(session, &permission("ls", ""), 1_000).unwrap();
        assert_eq!(ledger.answer(lost, &Answer::Allow, 91_001).unwrap(), Err(Refused::Unreachable));
        assert_eq!(ledger.held_answer(lost, 91_001).unwrap(), (QuestionState::Open, None));
        ledger.answer(lost, &Answer::Allow, 91_002).unwrap().unwrap();
        assert_eq!(ledger.held_answer(lost, 91_003).unwrap(), (QuestionState::Answered, Some(Answer::Allow)));
        assert_eq!(ledger.read_inbox(session, 91_004).unwrap(), []);
    }

    #[test]
    fn same_source_asks_once() {
        let (_directory, mut ledger, work, _) = managed();
        assert!(ledger.ask(work, &sorting(), Some("stuck:1"), 2).unwrap().is_some());
        assert_eq!(ledger.ask(work, &sorting(), Some("stuck:1"), 3).unwrap(), None);
        assert_eq!(ledger.questions().unwrap().len(), 1);
    }

    #[test]
    fn comment_and_reply_stay_with_the_question() {
        let (_directory, mut ledger, work, session) = managed();
        let question = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        ledger.comment(question, "What do the others do?", None, 3).unwrap().unwrap();
        let inbox = ledger.read_inbox(session, 4).unwrap();
        assert_eq!((inbox[0].kind, inbox[0].detail.as_str()), (DeliveryKind::Asked, "What do the others do?"));
        let panel = Panel { title: "Others".into(), rows: vec![("Deals".into(), "Updated".into())] };
        ledger.reply(session, question, "The same", std::slice::from_ref(&panel), &[], 5).unwrap();
        let stored = ledger.question(question).unwrap().unwrap();
        assert_eq!(stored.state, QuestionState::Open);
        let messages: Vec<_> = stored.messages.iter().map(|one| (one.author, one.text.as_str())).collect();
        assert_eq!(messages, [(Author::User, "What do the others do?"), (Author::Agent, "The same")]);
        assert_eq!(stored.messages[1].panels, [panel]);
        let held = ledger.hold(session, &permission("ls", ""), 6).unwrap();
        assert!(matches!(ledger.comment(held, "Why?", None, 6).unwrap(), Err(Refused::Invalid(_))));
    }

    #[test]
    fn question_that_has_ended_can_be_asked_about_and_stays_as_it_is() {
        let (_directory, mut ledger, work, session) = managed();
        let answered = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        ledger.answer(answered, &pick("Updated"), 3).unwrap().unwrap();
        let closed = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        ledger.withdraw(session, closed, 3).unwrap();
        ledger.read_inbox(session, 4).unwrap();
        for question in [answered, closed] {
            let before = ledger.question(question).unwrap().unwrap();
            ledger.comment(question, "What is this?", None, 5).unwrap().unwrap();
            let news = ledger.read_inbox(session, 6).unwrap();
            assert_eq!((news[0].kind, news[0].question), (DeliveryKind::Asked, Some(question)));
            ledger.reply(session, question, "The date", &[], &[], 7).unwrap();
            let after = ledger.question(question).unwrap().unwrap();
            assert_eq!(after.messages.len(), 2);
            assert_eq!(Question { messages: vec![], ..after }, before);
        }
        let held = ledger.hold(session, &permission("ls", ""), 8).unwrap();
        ledger.close_held(session, Settled::All, 9).unwrap();
        assert!(matches!(ledger.comment(held, "Why?", None, 9).unwrap(), Err(Refused::Invalid(_))));
        ledger.remove_work(work, 10).unwrap();
        assert!(matches!(ledger.comment(answered, "Why?", None, 11).unwrap(), Err(Refused::Invalid(_))));
        assert_eq!(ledger.comment(99, "Why?", None, 11).unwrap(), Err(Refused::NotOpen));
    }

    #[test]
    fn other_works_cannot_reply_or_withdraw() {
        let (_directory, mut ledger, work, session) = managed();
        let question = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        let other = ledger.add_work("Other", 1).unwrap();
        let stranger = ledger.add_session(other, Path::new("/tmp"), 1).unwrap();
        assert!(ledger.reply(stranger, question, "x", &[], &[], 3).is_err());
        assert!(ledger.withdraw(stranger, question, 3).is_err());
        ledger.withdraw(session, question, 3).unwrap();
        assert_eq!(states(&ledger), [(question, QuestionState::Closed)]);
    }

    #[test]
    fn question_follows_one_of_the_same_work() {
        let (_directory, mut ledger, work, _) = managed();
        let other = ledger.add_work("Other", 1).unwrap();
        let after = |question| NewQuestion { follows: Some(question), pull: None, ..sorting() };
        let first = ledger.ask(work, &NewQuestion { pull: None, ..sorting() }, None, 2).unwrap().unwrap();
        for (work, question) in [(other, first), (work, 99)] {
            let error = ledger.ask(work, &after(question), None, 3).unwrap_err().to_string();
            assert!(error.contains("no question"), "{error}");
        }
        let lesson = about_lesson(Depth::Skim, "a".into(), "b".into(), "c".into());
        let lesson = ledger.ask(work, &lesson, None, 3).unwrap().unwrap();
        assert!(ledger.ask(work, &after(lesson), None, 4).is_err(), "nobody answers a lesson");
        assert!(close(&ledger.connection, first, 5).unwrap());
        let next = ledger.ask(work, &after(first), None, 6).unwrap().unwrap();
        assert_eq!(ledger.question(next).unwrap().unwrap().content.follows, Some(first));
    }

    #[test]
    fn close_held_matches_the_tool_input() {
        let (_directory, mut ledger, _, session) = managed();
        let first = ledger.hold(session, &permission("ls", ""), 2).unwrap();
        let second = ledger.hold(session, &permission("pwd", ""), 2).unwrap();
        let mut asked = sorting();
        let questions = json!([{ "question": "Which order?" }]);
        let call = |input| ToolCall {
            name: "AskUserQuestion".into(),
            input,
            cwd: String::new(),
            agent: String::new(),
            can_answer: true,
        };
        asked.tool = Some(call(json!({ "questions": questions })));
        let third = ledger.hold(session, &asked, 2).unwrap();
        ledger.close_held(session, Settled::Tool(permission("pwd", "").tool.as_ref().unwrap()), 3).unwrap();
        let answered = call(json!({ "questions": questions, "answers": { "Which order?": "Updated" } }));
        ledger.close_held(session, Settled::Tool(&answered), 3).unwrap();
        assert_eq!(
            states(&ledger),
            [(first, QuestionState::Open), (second, QuestionState::Closed), (third, QuestionState::Closed)]
        );
    }

    #[test]
    fn main_turn_keeps_the_holds_of_subagents() {
        let (_directory, mut ledger, work, session) = managed();
        let main = ledger.hold(session, &permission("ls", ""), 2).unwrap();
        let sub = ledger.hold(session, &permission("ls", "agent-1"), 2).unwrap();
        let asked = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        ledger.close_held(session, Settled::Main, 3).unwrap();
        assert_eq!(
            states(&ledger),
            [(main, QuestionState::Closed), (sub, QuestionState::Open), (asked, QuestionState::Open)]
        );
        ledger.close_held(session, Settled::All, 4).unwrap();
        assert_eq!(states(&ledger)[1..], [(sub, QuestionState::Closed), (asked, QuestionState::Open)]);
    }

    #[test]
    fn removed_work_closes_its_questions() {
        let (_directory, mut ledger, work, _) = managed();
        let question = ledger.ask(work, &sorting(), None, 2).unwrap().unwrap();
        ledger.remove_work(work, 3).unwrap();
        assert_eq!(states(&ledger), [(question, QuestionState::Closed)]);
    }

    #[test]
    fn open_questions_come_first_and_oldest_first() {
        let (_directory, mut ledger, work, _) = managed();
        let ids: Vec<i64> = (2..26).map(|now| ledger.ask(work, &sorting(), None, now).unwrap().unwrap()).collect();
        for (at, id) in ids[..22].iter().enumerate() {
            ledger.answer(*id, &pick("Updated"), 100 + i64::try_from(at).unwrap()).unwrap().unwrap();
        }
        let listed: Vec<i64> = ledger.questions().unwrap().iter().map(|one| one.id).collect();
        assert_eq!(listed[..3], [ids[22], ids[23], ids[21]]);
        assert_eq!(listed.len(), 22);
    }

    /// `PostToolUse` names no prompt, so the one that the app allowed counts first.
    #[test]
    fn finished_tool_closes_one_of_two_equal_prompts() {
        let (_directory, mut ledger, _, session) = managed();
        let first = ledger.hold(session, &permission("ls", ""), 2).unwrap();
        let second = ledger.hold(session, &permission("ls", ""), 2).unwrap();
        ledger.answer(first, &Answer::Allow, 3).unwrap().unwrap();
        let finished = permission("ls", "").tool.unwrap();
        ledger.close_held(session, Settled::Tool(&finished), 4).unwrap();
        assert_eq!(states(&ledger), [(first, QuestionState::Answered), (second, QuestionState::Open)]);
        ledger.close_held(session, Settled::Tool(&finished), 5).unwrap();
        assert_eq!(states(&ledger), [(first, QuestionState::Answered), (second, QuestionState::Closed)]);
    }

    #[test]
    fn answer_that_no_hook_took_can_be_taken_back() {
        let (_directory, mut ledger, _, session) = managed();
        let lost = ledger.hold(session, &permission("ls", ""), 2).unwrap();
        ledger.answer(lost, &Answer::Allow, 3).unwrap().unwrap();
        assert!(ledger.take_back(lost).unwrap());
        let question = ledger.question(lost).unwrap().unwrap();
        assert_eq!((question.state, question.answer, question.ended_at), (QuestionState::Open, None, None));
        ledger.answer(lost, &Answer::Allow, 4).unwrap().unwrap();
        assert_eq!(ledger.held_answer(lost, 5).unwrap(), (QuestionState::Answered, Some(Answer::Allow)));
        assert!(!ledger.take_back(lost).unwrap());
        assert_eq!(states(&ledger), [(lost, QuestionState::Answered)]);
    }

    #[test]
    fn stopped_hook_closes_its_prompt_and_drops_an_answer_it_never_took() {
        let (_directory, mut ledger, _, session) = managed();
        let open = ledger.hold(session, &permission("ls", ""), 2).unwrap();
        let answered = ledger.hold(session, &permission("ls", "a1"), 2).unwrap();
        ledger.answer(answered, &Answer::Allow, 3).unwrap().unwrap();
        for id in [open, answered] {
            ledger.release(id, 4).unwrap();
            assert!(ledger.take_back(id).unwrap());
        }
        assert_eq!(states(&ledger), [(open, QuestionState::Closed), (answered, QuestionState::Closed)]);
        assert_eq!(ledger.question(answered).unwrap().unwrap().answer, None);
    }

    /// As WebKit and the Mac app write them.
    #[test]
    fn answers_of_the_app_are_understood() {
        let read = |json: &str| serde_json::from_str::<Answer>(json).unwrap();
        let send = |seen| Answer::Send { text: "a".into(), seen };
        assert_eq!(read(r#"{"send":{"seen":null,"text":"a"}}"#), send(None));
        assert_eq!(read(r#"{"send":{"text":"a","seen":1798032684318}}"#), send(Some(1_798_032_684_318)));
        assert_eq!(read(r#"{"deny":{"reason":""}}"#), Answer::Deny { reason: String::new() });
        assert_eq!(read(r#""arrived""#), Answer::Arrived);
    }

    #[test]
    fn closed_question_opens_again_when_its_source_asks_again() {
        let (_directory, mut ledger, work, session) = managed();
        let question = ledger.ask(work, &sorting(), Some("stuck:1"), 2).unwrap().unwrap();
        ledger.mark_question_notified(question, 2).unwrap();
        ledger.withdraw(session, question, 3).unwrap();
        assert_eq!(ledger.ask(work, &sorting(), Some("stuck:1"), 4).unwrap(), Some(question));
        assert_eq!(states(&ledger), [(question, QuestionState::Open)]);
        assert_eq!(ledger.quiet_questions().unwrap().len(), 1);
        ledger.answer(question, &pick("Updated"), 5).unwrap().unwrap();
        assert_eq!(ledger.ask(work, &sorting(), Some("stuck:1"), 6).unwrap(), None);
    }

    #[test]
    fn history_holds_the_last_ten_answers_of_the_work() {
        let (_directory, mut ledger, work, session) = managed();
        let other = ledger.add_work("Other", 1).unwrap();
        let ids: Vec<i64> = (2..14).map(|now| ledger.ask(work, &sorting(), None, now).unwrap().unwrap()).collect();
        for id in &ids[..11] {
            ledger.answer(*id, &pick("Updated"), 20 + id).unwrap().unwrap();
        }
        for now in 50..75 {
            let held = ledger.hold(session, &permission("ls", ""), now).unwrap();
            ledger.answer(held, &Answer::Allow, now).unwrap().unwrap();
            let theirs = ledger.ask(other, &NewQuestion { pull: None, ..sorting() }, None, now).unwrap().unwrap();
            ledger.answer(theirs, &pick("Updated"), now).unwrap().unwrap();
        }
        let listed: Vec<i64> = ledger.history(work).unwrap().iter().map(|one| one.id).collect();
        let newest_first = ids[1..11].iter().rev();
        assert_eq!(listed, [ids[11]].iter().chain(newest_first).copied().collect::<Vec<_>>());
    }
}
