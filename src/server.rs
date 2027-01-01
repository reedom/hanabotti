//! The local page and its API.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE, Engine};
use futures_util::{Stream, stream};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};

use crate::agent;
use crate::app_key;
use crate::away::Away;
use crate::build::StartedBuild;
use crate::build::{Instruction, Told};
use crate::changes::Explanation;
use crate::chosen::Chosen;
use crate::closing::ClosedWork;
use crate::delivery::{Finish, Left, Step};
use crate::documents::{self, MAX_BYTES, Media};
use crate::failures;
use crate::ledger::{Ledger, PullKey, WorkCard};
use crate::limit_waits::Waiting;
use crate::limits::Limit;
use crate::linear::LinearState;
use crate::moving::Lookout;
use crate::notifier::{Notice, Outages, due, due_questions};
use crate::opener;
use crate::outbox::SendState;
use crate::pause::Stopped;
use crate::pictures::MAX_COUNT;
use crate::production::{ItemChange, Production, Release};
use crate::projects::WorkKind;
use crate::questions::{Answer, Question, QuestionKind, QuestionState, Refused};
use crate::quotes::Quote;
use crate::reach::{ReachBy, ReachChange};
use crate::replies::{Conversation, QuietReplies, Reply, Unseen, Window};
use crate::repository_stops::{RepositoryStop, RepositoryStops};
use crate::resume::Stage;
use crate::search::{Found, FoundKind, Search};
use crate::serve::now_ms;
use crate::slack::socket::ConnectionState;
use crate::store::{Item, Level, Source, Store};
use crate::talks::{Span, TalkCount};
use crate::terminal::{Screen, Shown, Terminal};
use crate::timeline::Times;
use crate::topics::{Topic, TopicRef};
use crate::unapproved::Posted;
use crate::usage::{self, Used};

pub const PORT: u16 = 47822;
/// The hook looks for an answer twice a second.
const TAKE_LIMIT: Duration = Duration::from_secs(4);
const TAKE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NoticeBody {
    pub title: String,
    pub body: String,
    pub item_key: Option<String>,
    /// The app chooses the sound for it.
    pub is_urgent: bool,
    /// The app takes the notice away when none of these questions is open any more.
    pub questions: Vec<i64>,
    /// The same for replies that the user has not seen.
    pub replies: Vec<i64>,
    /// What a click shows. Without it, the app decides from `item_key`.
    pub page: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Push {
    Changed,
    Notice(NoticeBody),
    /// The app opens this document in a tab.
    Document(i64),
}

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Mutex<Store>>,
    pub ledger: Arc<Mutex<Ledger>>,
    /// The last request to GitHub failed, so the board shows an older state.
    pub github_failing: watch::Receiver<bool>,
    /// The loop that looks at notifications and review requests has a flag of its own, so that neither hides the other.
    pub inbox_failing: watch::Receiver<bool>,
    /// New messages do not reach the agents, so the user has to hear of them.
    pub routing_failing: watch::Receiver<bool>,
    pub linear: watch::Receiver<LinearState>,
    /// The version that a new Claude Code would have.
    pub installed_claude: watch::Receiver<Option<String>>,
    pub linear_workspace: Option<String>,
    pub parallel_tasks: usize,
    pub repository_stops: Arc<RepositoryStops>,
    pub slack: watch::Receiver<ConnectionState>,
    /// Missed messages could not be fetched, so the list may be incomplete.
    pub is_incomplete: watch::Receiver<bool>,
    pub pushes: broadcast::Sender<Push>,
    /// How many Mac apps listen. Without one, notices wait.
    pub app_clients: Arc<AtomicUsize>,
    /// How many Mac apps can open a document. One that may not show notifications can.
    pub tab_clients: Arc<AtomicUsize>,
    /// None while filming, when nothing opens outside of the app.
    pub terminal: Option<Chosen>,
    /// What the user has to do before agents can open there.
    pub terminal_trouble: watch::Receiver<Option<String>>,
    /// Holds the hash of the key that answers need.
    pub key_file: PathBuf,
    pub port: u16,
    /// Whether this is the hanabotti for trying things out, which looks like the usual one otherwise.
    pub is_trial: bool,
    /// Reads what the pull requests change.
    /// Looks at a pull request before an answer moves it.
    pub lookout: Arc<Lookout>,
}

impl AppState {
    fn is_github_failing(&self) -> bool {
        *self.github_failing.borrow() || *self.inbox_failing.borrow()
    }
}

/// A custom header cannot be sent across origins without a preflight request, which this server never answers.
const CLIENT_HEADER: &str = "x-hanabotti";

/// Base64 takes four letters for three bytes. The rest is for the words.
const MAX_BYTES_WITH_PICTURES: usize = (MAX_BYTES / 3 * 4) * (MAX_COUNT + 1) + 1024 * 1024;

const HTML: &str = "text/html; charset=utf-8";
const SCRIPT: &str = "text/javascript; charset=utf-8";
const STYLE: &str = "text/css; charset=utf-8";

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/projects/{work}", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/app.js", get(|| async { asset(SCRIPT, include_str!("../web/dist/app.js")) }))
        .route("/style.css", get(|| async { asset(STYLE, include_str!("../web/dist/style.css")) }))
        .route("/inbox", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/lessons", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/documents/{document}", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/documents/{document}/body", get(show_document))
        .route("/api/documents/{document}", get(show_explained))
        .route("/questions/{question}", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/api/questions/{question}", get(show_question))
        .route("/search", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/api/search", get(search))
        .route("/api/lessons/read", post(read_lesson))
        .route("/api/board", get(show_board))
        .route("/api/told", get(show_told))
        .route("/api/conversation", get(show_conversation))
        .route("/api/replies/seen", post(see_replies))
        .route("/api/topics", get(show_topics))
        .route("/api/topics/shelve", post(shelve_topic))
        .route("/api/topics/unshelve", post(unshelve_topic))
        .route("/api/posted", get(show_posted))
        .route("/api/focus", post(focus_agent))
        .route("/api/questions/answer", post(answer_question).layer(DefaultBodyLimit::max(MAX_BYTES_WITH_PICTURES)))
        .route("/api/questions/comment", post(comment_question).layer(DefaultBodyLimit::max(MAX_BYTES_WITH_PICTURES)))
        .route("/api/reach", post(change_reach))
        .route("/api/instructions", post(instruct_agent).layer(DefaultBodyLimit::max(MAX_BYTES_WITH_PICTURES)))
        .route("/api/close", post(close_work))
        .route("/api/reopen", post(reopen_work))
        .route("/api/stop", post(stop_all))
        .route("/api/resume", post(go_on))
        .route("/api/records", get(show_records))
        .route("/api/usage", get(show_usage))
        .route("/api/present", post(note_present))
        .route("/api/away/read", post(read_away))
        .route("/production", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/api/production", post(change_production))
        .route("/awaited", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/usage", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/pulls/{owner}/{name}/{number}", get(|| async { asset(HTML, include_str!("../web/dist/index.html")) }))
        .route("/api/explanation", get(show_explanation))
        .route("/api/times", get(show_times))
        .route("/api/state", get(show_state))
        .route("/api/events", get(events))
        .route("/api/open", post(open_item))
        .route("/api/done", post(finish_item))
        .layer(middleware::from_fn_with_state(state.port, reject_foreign_requests))
        .with_state(state)
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    let headers = [
        (header::CONTENT_TYPE, content_type),
        (header::CONTENT_SECURITY_POLICY, "default-src 'self'; frame-ancestors 'none'"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, body)
}

/// The page of an agent runs its own scripts, but reaches nothing: neither the network nor this service.
const DOCUMENT_POLICY: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
    img-src data:; font-src data:; media-src data:; form-action 'none'; base-uri 'none'; frame-ancestors 'self'; \
    sandbox allow-scripts";

async fn show_document(State(state): State<AppState>, Path(id): Path<i64>) -> Result<impl IntoResponse, ApiError> {
    let document = state.ledger.lock().expect("no panics while locked").document(id)?;
    let (media, body) = document.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "図がありません".to_string()))?;
    let headers = [
        (header::CONTENT_TYPE, media.content_type()),
        (header::CONTENT_SECURITY_POLICY, DOCUMENT_POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    Ok((headers, if media == Media::Html { documents::dressed(&body) } else { body }))
}

/// What a document belongs to. Only a reply has an `instruction`.
#[derive(Serialize)]
#[serde(untagged)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
enum Explained {
    Question(Box<Question>),
    Reply(Reply),
}

/// The board does not list every old question or reply.
async fn show_explained(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Json<Explained>, ApiError> {
    let ledger = state.ledger.lock().expect("no panics while locked");
    let question = ledger.question_of_document(id)?.map(|question| ledger.question(question)).transpose()?.flatten();
    let explained = match question {
        Some(question) => Some(Explained::Question(Box::new(question))),
        None => ledger.reply_of_document(id)?.map(Explained::Reply),
    };
    Ok(Json(explained.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "図がありません".to_string()))?))
}

/// Any question or lesson, also one that the lists do not have any more.
async fn show_question(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Json<Question>, ApiError> {
    let question = state.ledger.lock().expect("no panics while locked").question(id)?;
    Ok(Json(question.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "質問がありません".to_string()))?))
}

#[derive(Deserialize)]
struct SearchRequest {
    words: String,
    kind: Option<FoundKind>,
    work: Option<i64>,
    limit: usize,
}

async fn search(
    State(state): State<AppState>,
    Query(SearchRequest { words, kind, work, limit }): Query<SearchRequest>,
) -> Result<Json<Found>, ApiError> {
    // Agents wait for the ledger in their hooks, so it is free again before the words are compared.
    let records = state.ledger.lock().expect("no panics while locked").searchable()?;
    Ok(Json(records.find(&Search { words, kind, work }, limit)))
}

#[derive(Deserialize)]
struct LessonRequest {
    lesson: i64,
}

async fn read_lesson(
    State(state): State<AppState>,
    Json(request): Json<LessonRequest>,
) -> Result<StatusCode, ApiError> {
    state.ledger.lock().expect("no panics while locked").mark_lesson_read(request.lesson, now_ms())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reject_foreign_requests(State(port): State<u16>, request: Request, next: Next) -> Response {
    if is_own_request(request.method(), request.headers(), port) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

/// Other sites can reach a local port from the browser. The host check stops DNS rebinding.
fn is_own_request(method: &Method, headers: &HeaderMap, port: u16) -> bool {
    let hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let is_one_of = |name: &str, allowed: &[&str]| {
        headers.get(name).is_some_and(|value| value.to_str().is_ok_and(|value| allowed.contains(&value)))
    };
    let is_host = |value: &str| hosts.iter().any(|host| host == value);
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let is_own_origin = header("origin").and_then(|origin| origin.strip_prefix("http://")).is_some_and(is_host);
    let is_read = method == Method::GET;
    let is_own_site = !headers.contains_key("sec-fetch-site") || is_one_of("sec-fetch-site", &["same-origin", "none"]);
    header("host").is_some_and(is_host)
        && is_own_site
        && (is_own_origin || (is_read && !headers.contains_key("origin")))
        && (is_read || is_one_of(CLIENT_HEADER, &["1"]))
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> ApiError {
        eprintln!("server: {error:#}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "内部エラー".to_string())
    }
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
struct StateBody {
    slack: &'static str,
    attention: usize,
    /// How many questions wait for an answer.
    questions: usize,
    /// All of them, with those that another one stands for.
    #[cfg_attr(test, ts(type = "number[]"))]
    open_questions: Vec<i64>,
    #[cfg_attr(test, ts(type = "number[]"))]
    unseen_replies: Vec<i64>,
    /// Only for a request that says whether it wants the ones that are done. The app reads this after every change, and
    /// needs none of them.
    items: Vec<Item>,
    /// How many there are of those that need no attention, of which `items` has the newest.
    infos: usize,
    unclassified: usize,
    /// 0 for a request without the ones that are done.
    done: usize,
}

/// How many messages of a list that keeps growing the page gets at first.
const LATEST_ITEMS: usize = 100;

/// Leaves out what is old, except for what the user may still have to do something about.
fn newest(items: Vec<Item>, limit: usize) -> Vec<Item> {
    let (mut infos, mut done) = (0, 0);
    let is_shown = |item: &Item| {
        if !item.done && (item.level == Level::Attention || item.unclassified) {
            return true;
        }
        let count = if item.done { &mut done } else { &mut infos };
        *count += 1;
        *count <= limit
    };
    items.into_iter().filter(is_shown).collect()
}

async fn show_state(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<StateBody>, ApiError> {
    let wants_items = query.contains_key("done");
    let include_done = query.get("done").is_some_and(|value| value == "1");
    let limit = query.get("limit").and_then(|limit| limit.parse().ok()).unwrap_or(LATEST_ITEMS);
    let items = state.store.lock().expect("no panics while locked").items(include_done)?;
    let slack = match *state.slack.borrow() {
        ConnectionState::Off => "off",
        ConnectionState::Connecting => "connecting",
        ConnectionState::Connected if *state.is_incomplete.borrow() => "incomplete",
        ConnectionState::Connected => "connected",
        ConnectionState::AuthFailed(_) => "auth_failed",
    };
    let attention = attention(&items);
    let (questions, unseen_replies) = {
        let ledger = state.ledger.lock().expect("no panics while locked");
        (ledger.questions()?, ledger.unseen_reply_ids()?)
    };
    let open: Vec<&Question> = questions.iter().filter(|question| question.state == QuestionState::Open).collect();
    let questions = open.iter().filter(|question| question.shown_with.is_none()).count();
    let open_questions = open.iter().map(|question| question.id).collect();
    let infos = items.iter().filter(|item| !item.done && item.level == Level::Info);
    let unclassified = infos.clone().filter(|item| item.unclassified).count();
    let infos = infos.count();
    let done = items.iter().filter(|item| item.done).count();
    let items = if wants_items { newest(items, limit) } else { vec![] };
    Ok(Json(StateBody {
        slack,
        attention,
        questions,
        open_questions,
        unseen_replies,
        items,
        infos,
        unclassified,
        done,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
enum GithubState {
    Ok,
    Failing,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
struct BoardBody {
    works: Vec<WorkCard>,
    /// The ones that the user has ended, the latest first. `/api/records` has the rest.
    closed: Vec<ClosedWork>,
    /// Open ones first, the oldest at the top.
    questions: Vec<Question>,
    /// Unread ones first.
    lessons: Vec<Question>,
    /// The latest that agents told each other in each project, the latest first. Not a part of the works, because the
    /// agents read those.
    told: Vec<Told>,
    /// The latest comments of each project that went out without the approval of the user, the latest first.
    posted: Vec<Posted>,
    /// How many of both there are.
    talk_counts: Vec<TalkCount>,
    /// The agents whose replies the user has not seen. `/api/conversation` has the texts.
    unseen: Vec<Unseen>,
    /// None while everything may move.
    stopped: Option<Stopped>,
    /// The latest time in which the user was away. None before the first one.
    away: Option<Away>,
    /// What is left to do until something is in production.
    production: Production,
    /// Only the windows that Claude Code told about. None of them may have come yet.
    limits: Vec<Limit>,
    github: GithubState,
    linear: LinearState,
    linear_workspace: Option<String>,
    /// The version that a new agent would have. None until an agent has told where it is.
    installed_claude: Option<String>,
    /// How many tasks of all builds may run at the same time.
    #[cfg_attr(test, ts(type = "number"))]
    parallel_tasks: usize,
    /// How far the works go that begin from now on without a question to the user.
    first_reach: Step,
    /// Where new pull requests of a work stop earlier because of the settings, whatever the user chose for the work.
    repository_stops: Vec<RepositoryStop>,
    /// Whether this is the hanabotti for trying things out.
    is_trial: bool,
    /// The name of the app with the tabs of the agents.
    terminal: &'static str,
    /// What the user has to do before agents can open there.
    terminal_trouble: Option<String>,
    /// How many items in the inbox need the user.
    #[cfg_attr(test, ts(type = "number"))]
    attention: usize,
}

fn attention(items: &[Item]) -> usize {
    items.iter().filter(|item| !item.done && item.level == Level::Attention).count()
}

async fn show_board(State(state): State<AppState>) -> Result<Json<BoardBody>, ApiError> {
    let (works, closed, questions, lessons, talks, unseen, stopped, limits, away, first_reach, folders, production) = {
        let ledger = state.ledger.lock().expect("no panics while locked");
        (
            ledger.board()?,
            ledger.closed_works()?,
            ledger.questions()?,
            ledger.lessons()?,
            ledger.talks()?,
            ledger.unseen_replies()?,
            ledger.stopped()?,
            ledger.limits(now_ms())?,
            ledger.away()?,
            ledger.first_reach()?,
            ledger.build_folders()?,
            ledger.production(now_ms())?,
        )
    };
    let repository_stops = state.repository_stops.of_works(&works, &folders);
    let attention = attention(&state.store.lock().expect("no panics while locked").items(false)?);
    let github = if state.is_github_failing() { GithubState::Failing } else { GithubState::Ok };
    let linear = *state.linear.borrow();
    Ok(Json(BoardBody {
        works,
        closed,
        questions,
        lessons,
        told: talks.told,
        posted: talks.posted,
        talk_counts: talks.counts,
        unseen,
        stopped,
        production,
        limits,
        away,
        github,
        linear,
        linear_workspace: state.linear_workspace,
        installed_claude: state.installed_claude.borrow().clone(),
        parallel_tasks: state.parallel_tasks,
        first_reach,
        repository_stops,
        is_trial: state.is_trial,
        terminal: state.terminal.as_ref().map_or("Rex", Chosen::name),
        terminal_trouble: state.terminal_trouble.borrow().clone(),
        attention,
    }))
}

#[derive(Deserialize)]
struct UsageRequest {
    /// When the day of the user began.
    today: i64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
struct UsageBody {
    today: Vec<Used>,
    /// The last seven times 24 hours.
    week: Vec<Used>,
}

async fn show_usage(
    State(state): State<AppState>,
    Query(request): Query<UsageRequest>,
) -> Result<Json<UsageBody>, ApiError> {
    let ledger = state.ledger.lock().expect("no panics while locked");
    Ok(Json(UsageBody { today: ledger.used(request.today)?, week: ledger.used(now_ms() - usage::WEEK)? }))
}

/// All that a project that has ended keeps.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
struct RecordsBody {
    /// The project, then its build.
    works: Vec<WorkCard>,
    /// The one that ended last comes first.
    questions: Vec<Question>,
    told: Vec<Told>,
    posted: Vec<Posted>,
    talk_counts: Vec<TalkCount>,
}

#[derive(Deserialize)]
struct WorkRequest {
    work: i64,
}

async fn show_records(
    State(state): State<AppState>,
    Query(request): Query<WorkRequest>,
) -> Result<Json<RecordsBody>, ApiError> {
    let records = state.ledger.lock().expect("no panics while locked").records(request.work)?;
    let records = records.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "終えた案件ではありません".to_string()))?;
    Ok(Json(RecordsBody {
        works: records.works,
        questions: records.questions,
        told: records.talks.told,
        posted: records.talks.posted,
        talk_counts: records.talks.counts,
    }))
}

/// Null when the agent has said nothing about it.
async fn show_explanation(
    State(state): State<AppState>,
    Query(pull): Query<PullKey>,
) -> Result<Json<Option<Explanation>>, ApiError> {
    Ok(Json(state.ledger.lock().expect("no panics while locked").explanation(&pull)?))
}

async fn show_times(
    State(state): State<AppState>,
    Query(request): Query<WorkRequest>,
) -> Result<Json<Times>, ApiError> {
    Ok(Json(state.ledger.lock().expect("no panics while locked").times(request.work)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProductionRequest {
    #[serde(default)]
    item: Option<ItemOfUser>,
    #[serde(default)]
    release: Option<ReleaseOfUser>,
}

/// What the page does not send stays as it was.
#[derive(Deserialize)]
struct ItemOfUser {
    id: i64,
    #[serde(flatten)]
    change: ItemChange,
}

#[derive(Deserialize)]
struct ReleaseOfUser {
    id: i64,
    name: String,
    date: String,
}

async fn change_production(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ProductionRequest>,
) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    let mut ledger = state.ledger.lock().expect("no panics while locked");
    if let Some(ItemOfUser { id, change }) = request.item {
        ledger.change_item_for_user(id, change, now_ms())??;
    }
    if let Some(ReleaseOfUser { id, name, date }) = request.release {
        ledger.change_release(id, &name, &date)??;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn stop_all(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    state.ledger.lock().expect("no panics while locked").stop_all(now_ms())?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct GoOnRequest {
    /// The stop that the page shows.
    round: i64,
}

async fn go_on(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<GoOnRequest>,
) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    state.ledger.lock().expect("no panics while locked").go_on(request.round, now_ms())??;
    Ok(StatusCode::NO_CONTENT)
}

/// Ends a project and stops its agents. The board tells when a tab is left.
async fn close_work(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<WorkRequest>,
) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    state.ledger.lock().expect("no panics while locked").close_work(request.work, now_ms())??;
    if let Some(terminal) = &state.terminal {
        agent::close_tabs(terminal, &state.ledger).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn reopen_work(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<WorkRequest>,
) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    state.ledger.lock().expect("no panics while locked").reopen_work(request.work, now_ms())??;
    Ok(StatusCode::NO_CONTENT)
}

async fn show_told(State(state): State<AppState>, Query(span): Query<Span>) -> Result<Json<Vec<Told>>, ApiError> {
    Ok(Json(state.ledger.lock().expect("no panics while locked").told_in(span)?))
}

async fn show_posted(State(state): State<AppState>, Query(span): Query<Span>) -> Result<Json<Vec<Posted>>, ApiError> {
    Ok(Json(state.ledger.lock().expect("no panics while locked").posted_in(span)?))
}

#[derive(Deserialize)]
struct ConversationQuery {
    work: i64,
    topic: Option<i64>,
    /// Names the thread by its first instruction, for a page that does not know the number yet.
    begun_with: Option<String>,
    from: Option<i64>,
    #[serde(default)]
    older: bool,
}

async fn show_conversation(
    State(state): State<AppState>,
    Query(ConversationQuery { work, topic, begun_with, from, older }): Query<ConversationQuery>,
) -> Result<Json<Conversation>, ApiError> {
    let ledger = state.ledger.lock().expect("no panics while locked");
    let wanted = topic.map(TopicRef::Id).or(begun_with.map(TopicRef::BegunWith));
    let topic = wanted.map(|wanted| ledger.find_topic(work, &wanted)).transpose()?.flatten();
    let topic = topic.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "このスレッドはありません".to_string()))?;
    Ok(Json(ledger.conversation(Window { topic, from, older })?))
}

#[derive(Deserialize)]
struct TopicsQuery {
    work: i64,
}

async fn show_topics(
    State(state): State<AppState>,
    Query(query): Query<TopicsQuery>,
) -> Result<Json<Vec<Topic>>, ApiError> {
    Ok(Json(state.ledger.lock().expect("no panics while locked").topics(query.work)?))
}

#[derive(Deserialize)]
struct ShelveRequest {
    topic: i64,
    /// The numbers of the last ones that the page shows. 0 without a reply.
    instruction: i64,
    reply: i64,
}

async fn shelve_topic(
    State(state): State<AppState>,
    Json(request): Json<ShelveRequest>,
) -> Result<StatusCode, ApiError> {
    let mut ledger = state.ledger.lock().expect("no panics while locked");
    ledger.shelve_topic(request.topic, request.instruction, request.reply, now_ms())?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct UnshelveRequest {
    topic: i64,
}

async fn unshelve_topic(
    State(state): State<AppState>,
    Json(request): Json<UnshelveRequest>,
) -> Result<StatusCode, ApiError> {
    state.ledger.lock().expect("no panics while locked").unshelve_topic(request.topic)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SeenRequest {
    /// The thread.
    topic: i64,
    /// The number of the latest reply that the page shows.
    last: i64,
}

async fn see_replies(State(state): State<AppState>, Json(request): Json<SeenRequest>) -> Result<StatusCode, ApiError> {
    let mut ledger = state.ledger.lock().expect("no panics while locked");
    ledger.mark_replies_seen(request.topic, request.last, now_ms())?;
    Ok(StatusCode::NO_CONTENT)
}

/// The user does something in the app, which is in front.
async fn note_present(State(state): State<AppState>) -> Result<StatusCode, ApiError> {
    state.ledger.lock().expect("no panics while locked").note_present(now_ms())?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AwayRequest {
    away: i64,
}

async fn read_away(State(state): State<AppState>, Json(request): Json<AwayRequest>) -> Result<StatusCode, ApiError> {
    state.ledger.lock().expect("no panics while locked").mark_away_read(request.away)?;
    Ok(StatusCode::NO_CONTENT)
}

fn require_key(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let key = headers.get(app_key::HEADER).and_then(|key| key.to_str().ok());
    if app_key::is_valid(&state.key_file, key) {
        return Ok(());
    }
    Err(ApiError(StatusCode::FORBIDDEN, "Hanabotti アプリからだけ受け付けます".to_string()))
}

impl From<Refused> for ApiError {
    fn from(refused: Refused) -> ApiError {
        let (status, reason) = match refused {
            Refused::NotOpen => (StatusCode::CONFLICT, "すでに回答済みか、答えが要らなくなっています"),
            Refused::Unreachable => {
                (StatusCode::CONFLICT, "エージェントの確認とつながっていません。エージェントのタブで答えてください")
            }
            Refused::Invalid(reason) => (StatusCode::UNPROCESSABLE_ENTITY, reason),
        };
        ApiError(status, reason.to_string())
    }
}

#[derive(Deserialize)]
struct AnswerRequest {
    question: i64,
    /// The questions that the card stood for.
    #[serde(default)]
    seen: Vec<i64>,
    answer: Answer,
    #[serde(default)]
    pictures: Vec<String>,
}

/// They come in the Base64 for URLs, because the app writes each slash of the common one as two letters.
fn decode(pictures: &[String]) -> Result<Vec<Vec<u8>>, ApiError> {
    let pictures: Result<_, _> = pictures.iter().map(|picture| BASE64_URL_SAFE.decode(picture)).collect();
    pictures.map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "画像を読めません".to_string()))
}

async fn answer_question(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<AnswerRequest>,
) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    let pictures = decode(&request.pictures)?;
    let lock = || state.ledger.lock().expect("no panics while locked");
    let block = lock().block_of_prompt(request.question)?;
    if let (Some(block), Some(terminal)) = (block, &state.terminal) {
        // A command that was allowed in the terminal reports only when it ends. Without its answer, the hook decides.
        let screen = terminal.screen(&block).await;
        if screen.is_ok_and(|screen| !matches!(screen, Screen::Other | Screen::Trust)) {
            let reason = "エージェントのタブに確認が出ていません。回答済みでないか、タブで確かめてください";
            return Err(ApiError(StatusCode::CONFLICT, reason.to_string()));
        }
    }
    // Before the ledger is locked for the answer. What does not move anything needs no answer of GitHub.
    let pull = lock().pull_to_look_at(request.question, &request.answer)?;
    let look = match pull {
        Some(pull) => {
            let look = state.lookout.look(&pull).await;
            look.inspect_err(|error| eprintln!("github: could not look at {pull} before it moves: {error:#}")).ok()
        }
        None => None,
    };
    let AnswerRequest { question, seen, answer, .. } = &request;
    lock().answer_after_look(*question, seen, answer, &pictures, look.as_ref(), now_ms())??;
    let is_held = lock().question(request.question)?.is_some_and(|question| question.is_held);
    if is_held && !is_taken(&state, request.question).await? {
        return Err(Refused::Unreachable.into());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Waits for the hook, because only its word makes an answer count. Takes the answer back when it does not come.
async fn is_taken(state: &AppState, question: i64) -> anyhow::Result<bool> {
    let deadline = tokio::time::Instant::now() + TAKE_LIMIT;
    while tokio::time::Instant::now() < deadline {
        if state.ledger.lock().expect("no panics while locked").is_taken(question)? {
            return Ok(true);
        }
        tokio::time::sleep(TAKE_INTERVAL).await;
    }
    Ok(!state.ledger.lock().expect("no panics while locked").take_back(question)?)
}

#[derive(Deserialize)]
struct CommentRequest {
    question: i64,
    text: String,
    #[serde(default)]
    quote: Option<Quote>,
    /// The part of a picture that the user marked, in the common Base64.
    #[serde(default)]
    picture: Option<String>,
    #[serde(default)]
    pictures: Vec<String>,
}

#[derive(Deserialize)]
struct ReachRequest {
    pulls: Vec<PullReach>,
    #[serde(default)]
    build: Option<BuildReach>,
    #[serde(default)]
    task: Option<TaskReach>,
    #[serde(default)]
    outside: Option<Outside>,
    /// How far the works go that begin from now on without a question to the user.
    #[serde(default)]
    first: Option<Step>,
    #[serde(default)]
    work: Option<WorkReach>,
}

/// How far all of a project or of a work of its own goes. Null takes back what an agent made shorter.
#[derive(Deserialize)]
struct WorkReach {
    id: i64,
    reach: Option<Step>,
}

/// Whether one pull request may go on although it changes files outside of `safe_paths`.
#[derive(Deserialize)]
struct Outside {
    #[serde(flatten)]
    pull: PullKey,
    /// The files that the user saw. Null takes it back.
    paths: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct PullReach {
    #[serde(flatten)]
    pull: PullKey,
    /// Null for the reach of the work.
    reach: Option<Step>,
    by: ReachBy,
    /// Leaves it alone if its reach is its own.
    #[serde(default)]
    is_shared: bool,
}

/// How far the later pull requests of a build go.
#[derive(Deserialize)]
struct BuildReach {
    id: i64,
    reach: Step,
}

/// How far the pull request of a task goes. Null for the reach of the work.
#[derive(Deserialize)]
struct TaskReach {
    id: i64,
    reach: Option<Step>,
}

/// Lets pull requests go further without the user, or less far.
async fn change_reach(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ReachRequest>,
) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    let mut ledger = state.ledger.lock().expect("no panics while locked");
    let changes: Vec<_> = request
        .pulls
        .into_iter()
        .map(|PullReach { pull, reach, by, is_shared }| ReachChange { pull, reach, by, is_shared })
        .collect();
    ledger.set_reaches(&changes, now_ms())??;
    if let Some(build) = request.build {
        ledger.set_build_reach(build.id, build.reach)?;
    }
    if let Some(task) = request.task {
        ledger.set_task_reach(task.id, task.reach)??;
    }
    if let Some(first) = request.first {
        ledger.set_first_reach(first)?;
    }
    if let Some(work) = request.work {
        ledger.set_range(work.id, work.reach, now_ms())??;
    }
    match request.outside {
        Some(Outside { pull, paths: Some(paths) }) => ledger.allow_outside(&pull, &paths, now_ms())??,
        Some(Outside { pull, paths: None }) => ledger.forbid_outside(&pull, now_ms())??,
        None => {}
    }
    Ok(StatusCode::NO_CONTENT)
}

fn decode_part(picture: Option<String>) -> Result<Option<Vec<u8>>, ApiError> {
    let picture = picture.map(|picture| BASE64_STANDARD.decode(picture)).transpose();
    picture.map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "画像を読めません".to_string()))
}

async fn comment_question(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CommentRequest>,
) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    let picture = decode_part(request.picture)?;
    let pasted = decode(&request.pictures)?;
    let mut ledger = state.ledger.lock().expect("no panics while locked");
    let quote = request.quote.as_ref();
    ledger.comment_with(request.question, &request.text, quote, picture.as_deref(), &pasted, now_ms())??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct InstructionRequest {
    work: i64,
    text: String,
    quote: Option<Quote>,
    /// The marked part of a picture, in Base64.
    picture: Option<String>,
    #[serde(default)]
    pictures: Vec<String>,
    /// Made by the page, and the same when it sends the same words again.
    id: String,
    /// The thread that it goes on with. None begins one.
    topic: Option<TopicRef>,
}

/// The agent takes this for an order of the user.
async fn instruct_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<InstructionRequest>,
) -> Result<StatusCode, ApiError> {
    require_key(&state, &headers)?;
    let part = decode_part(request.picture)?;
    let pictures = decode(&request.pictures)?;
    let instruction = Instruction {
        text: &request.text,
        quote: request.quote.as_ref(),
        part: part.as_deref(),
        pictures: &pictures,
        topic: request.topic.as_ref(),
    };
    let mut ledger = state.ledger.lock().expect("no panics while locked");
    ledger.instruct_with(request.work, &instruction, &request.id, now_ms())??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct FocusRequest {
    work: i64,
}

async fn focus_agent(
    State(state): State<AppState>,
    Json(request): Json<FocusRequest>,
) -> Result<Json<Shown>, ApiError> {
    let works = state.ledger.lock().expect("no panics while locked").board()?;
    let block = works.into_iter().find(|work| work.id == request.work).and_then(|work| work.session?.block);
    let command = block.as_deref().and_then(opener::parse_target);
    let command =
        command.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "エージェントのタブがありません".to_string()))?;
    open_target(&command, &state).await
}

async fn open_target(command: &opener::OpenCommand, state: &AppState) -> Result<Json<Shown>, ApiError> {
    let Some(terminal) = &state.terminal else {
        return Err(ApiError(StatusCode::CONFLICT, "撮影用の hanabotti では開きません".to_string()));
    };
    let shown = opener::open(command, terminal)
        .await
        .map_err(|error| ApiError(StatusCode::BAD_GATEWAY, format!("開けませんでした: {error:#}")))?;
    Ok(Json(shown))
}

#[derive(Deserialize)]
struct ItemRequest {
    key: String,
}

async fn finish_item(State(state): State<AppState>, Json(request): Json<ItemRequest>) -> Result<StatusCode, ApiError> {
    state.store.lock().expect("no panics while locked").mark_done(&request.key, now_ms())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn open_item(State(state): State<AppState>, Json(request): Json<ItemRequest>) -> Result<Json<Shown>, ApiError> {
    let items = state.store.lock().expect("no panics while locked").items(true)?;
    let item = items.into_iter().find(|item| item.key == request.key);
    let item = item.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "項目が見つかりません".to_string()))?;
    let command = opener::parse_target(&item.target)
        .ok_or_else(|| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "開ける対象がありません".to_string()))?;
    open_target(&command, &state).await
}

/// Counts an app for as long as its stream lives.
struct AppClient(Arc<AtomicUsize>);

impl AppClient {
    fn new(count: Arc<AtomicUsize>) -> AppClient {
        count.fetch_add(1, Ordering::SeqCst);
        AppClient(count)
    }
}

impl Drop for AppClient {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn events(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, axum::Error>>>, ApiError> {
    let client = query.get("client").map(String::as_str);
    let takes_notices = client == Some("app");
    let is_app = takes_notices || client == Some("quiet-app");
    if is_app && !headers.contains_key(CLIENT_HEADER) {
        // Otherwise a page of another site could count as the app and swallow its notices.
        return Err(ApiError(StatusCode::FORBIDDEN, String::new()));
    }
    // Subscribing before counting means that a counted app never misses a notice.
    let pushes = state.pushes.subscribe();
    let clients =
        (takes_notices.then(|| AppClient::new(state.app_clients)), is_app.then(|| AppClient::new(state.tab_clients)));
    let stream = stream::unfold((pushes, clients), |(mut pushes, clients)| async move {
        loop {
            let event = match pushes.recv().await {
                // After falling behind, reloading the state brings the client up to date.
                Ok(Push::Changed) | Err(RecvError::Lagged(_)) => Ok(Event::default().event("changed").data("{}")),
                Ok(Push::Notice(notice)) if clients.0.is_some() => Event::default().event("notice").json_data(notice),
                Ok(Push::Document(id)) if clients.1.is_some() => {
                    Ok(Event::default().event("document").data(id.to_string()))
                }
                Ok(Push::Notice(_) | Push::Document(_)) => continue,
                Err(RecvError::Closed) => return None,
            };
            return Some((event, (pushes, clients)));
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn trust_body(terminal: Option<&Chosen>, work: i64, name: &str, folder: &str) -> NoticeBody {
    let first = match terminal {
        Some(terminal) if terminal.is_out_of_sight() => format!("画面の「{} で開く」を押し、", terminal.name()),
        _ => String::new(),
    };
    NoticeBody {
        title: format!("フォルダの確認待ち {name}"),
        body: format!("{folder} を信頼するかを、{first}エージェントのタブで選んでください"),
        item_key: Some(format!("work:{work}")),
        ..NoticeBody::default()
    }
}

/// Sends what is due to the Mac app. Without an app nothing is marked, so it is sent later.
pub fn send_notices(state: &AppState, outages: &mut Outages, now: i64) -> anyhow::Result<()> {
    // Without an app they wait for a while.
    if state.tab_clients.load(Ordering::SeqCst) > 0 {
        for document in state.ledger.lock().expect("no panics while locked").take_openings(now)? {
            let _ = state.pushes.send(Push::Document(document));
        }
    }
    // The time of an outage counts without an app as well.
    let is_slack_down = !matches!(*state.slack.borrow(), ConnectionState::Connected | ConnectionState::Off);
    let is_slack_due = outages.slack.is_due(is_slack_down, now);
    let is_github_due = outages.github.is_due(state.is_github_failing(), now);
    if state.app_clients.load(Ordering::SeqCst) == 0 {
        return Ok(());
    }
    let send = |notice: NoticeBody| state.pushes.send(Push::Notice(notice)).is_ok();
    if is_slack_due && send(outage_body("Slack", "slack")) {
        outages.slack.mark_notified();
    }
    if is_github_due && send(outage_body("GitHub", "github")) {
        outages.github.mark_notified();
    }
    {
        // Read first, so that a message that arrives in between counts as not handed over.
        let mut items = state.store.lock().expect("no panics while locked").items(false)?;
        let is_routing_failing = *state.routing_failing.borrow();
        let handled = state.ledger.lock().expect("no panics while locked").handled_items(now, is_routing_failing)?;
        let mut store = state.store.lock().expect("no panics while locked");
        items.retain(|item| !handled.contains(&item.key));
        for notice in due(&items, now) {
            let keys = match &notice {
                Notice::One(item) => vec![item.key.clone()],
                Notice::Digest { keys } => keys.clone(),
            };
            if send(notice_body(&notice)) {
                store.mark_notified(&keys, now)?;
            }
        }
    }
    let mut ledger = state.ledger.lock().expect("no panics while locked");
    for limit in ledger.high_limits(now)? {
        // The notice about the agents that wait for its end says more.
        if ledger.is_waited_for(limit.resets_at)? || send(limit_body(&limit)) {
            ledger.mark_limit_notified(&limit)?;
        }
    }
    for (release, days, count) in ledger.near_releases(now)? {
        if send(release_body(&release, days, count)) {
            ledger.mark_release_notified(&release)?;
        }
    }
    let waited = |(question, _): &(Question, String)| now - question.created_at;
    // What keeps work from going on never hides in a sum.
    let (first, others) = ledger.quiet_questions()?.into_iter().partition(|(question, _)| question.comes_first());
    let (first, late_first) = due_questions(first, waited);
    let (on_time, late) = due_questions(others, waited);
    for (question, work) in first.iter().chain(&late_first).chain(&on_time) {
        if send(question_body(question, work)) {
            ledger.mark_question_notified(question.id, now)?;
        }
    }
    if let Some((oldest, _)) = late.first()
        && send(NoticeBody {
            title: format!("回答待ち {} 件", late.len()),
            body: "エージェントが答えを待っています".to_string(),
            item_key: Some(format!("question:{}", oldest.id)),
            questions: late.iter().map(|(question, _)| question.id).collect(),
            ..NoticeBody::default()
        })
    {
        for (question, _) in &late {
            ledger.mark_question_notified(question.id, now)?;
        }
    }
    let (on_time, late) = due_questions(ledger.quiet_replies()?, |replies| now - replies.since);
    for replies in &on_time {
        if send(replies_body(replies)) {
            ledger.mark_replies_notified(&replies.ids, now)?;
        }
    }
    let ids: Vec<i64> = late.iter().flat_map(|replies| replies.ids.clone()).collect();
    if !ids.is_empty()
        && send(NoticeBody {
            title: format!("新しい返事 {} 件", ids.len()),
            body: late.iter().map(|replies| replies.name.as_str()).collect::<Vec<_>>().join("、"),
            // An app that knows no `page` opens the list for every key of a work.
            item_key: Some("work:replies".to_string()),
            replies: ids.clone(),
            page: Some("/".to_string()),
            ..NoticeBody::default()
        })
    {
        ledger.mark_replies_notified(&ids, now)?;
    }
    for (work, name, folder) in ledger.works_to_trust()? {
        if send(trust_body(state.terminal.as_ref(), work, &name, &folder)) {
            ledger.mark_trust_notified(work)?;
        }
    }
    for waiting in ledger.limit_waits_to_tell(now)? {
        if send(limit_waits_body(&waiting)) {
            for (work, _) in &waiting.works {
                ledger.mark_limit_wait_notified(*work)?;
            }
        }
    }
    for (work, name, error) in ledger.silent_works()? {
        let trouble = ledger.workspace_trouble(work)?;
        let explanation = ledger.limit_trouble(work, now)?.unwrap_or_else(|| failures::explanation(error.as_deref()));
        let what = if trouble.is_some() {
            "エージェントを起動できない"
        } else if error.is_some() {
            "エージェントがエラーで止まった"
        } else {
            "エージェントが反応しない"
        };
        let notice = NoticeBody {
            title: format!("{what} {name}"),
            body: trouble.unwrap_or_else(|| explanation.to_string()),
            item_key: Some(format!("work:{work}")),
            ..NoticeBody::default()
        };
        if send(notice) {
            ledger.mark_silence_notified(work)?;
        }
    }
    for (session, work, name, stage) in ledger.failed_restarts()? {
        let what = if stage == Stage::StartedOver {
            "会話を引き継げず、記録から新しく始めました"
        } else {
            "いまの会話のまま、起動し直す前の状態で動いています"
        };
        let notice = NoticeBody {
            title: format!("エージェントを起動し直せなかった {name}"),
            body: format!("{what}。ほかのエージェントも、次に新しくなるまで自動では起動し直しません"),
            item_key: Some(format!("work:{work}")),
            ..NoticeBody::default()
        };
        if send(notice) {
            ledger.mark_restart_notified(session)?;
        }
    }
    for StartedBuild { build, project, name, reach, folder } in ledger.started_builds()? {
        let stop = state.repository_stops.in_folder(&folder).filter(|stop| stop.reach < reach);
        let end = stop.as_ref().map_or(reach, |stop| stop.reach);
        let body = match &stop {
            Some(stop) => format!("{} の設定で、そこで止まる。選んである範囲は {}まで", stop.repo, reach.short_name()),
            None => "自動で進む範囲は、案件の画面で変えられる".to_string(),
        };
        let notice = NoticeBody {
            title: format!("実装を始めた（{}まで） {name}", end.short_name()),
            body,
            item_key: Some(format!("work:{build}")),
            page: Some(format!("/projects/{project}")),
            ..NoticeBody::default()
        };
        if send(notice) {
            ledger.mark_start_notified(build)?;
        }
    }
    for (work, name, finish) in ledger.finished_works()? {
        // Where the buttons are that let them go on.
        let page = if finish.stopped > 0 { ledger.page_of_pulls(work)? } else { None };
        if send(finish_body(work, &name, &finish, page)) {
            ledger.mark_finish_notified(work)?;
        }
    }
    Ok(())
}

/// Reports why nothing moves, and asks for nothing.
fn limit_waits_body(waiting: &Waiting) -> NoticeBody {
    let goes_on = format!("{} に自動で続けます", waiting.goes_on);
    if let [(work, name)] = waiting.works.as_slice() {
        return NoticeBody {
            title: format!("Claude の上限で待っている {name}"),
            body: goes_on,
            item_key: Some(format!("work:{work}")),
            ..NoticeBody::default()
        };
    }
    let names: Vec<&str> = waiting.works.iter().map(|(_, name)| name.as_str()).collect();
    NoticeBody {
        title: format!("Claude の上限で待っているエージェント {} 体", names.len()),
        body: format!("{goes_on}: {}", names.join("、")),
        // An app that knows no `page` opens the list for every key of a work.
        item_key: Some("work:limits".to_string()),
        page: Some("/".to_string()),
        ..NoticeBody::default()
    }
}

/// Reports what is done, and asks for nothing.
fn finish_body(work: i64, name: &str, finish: &Finish, page: Option<String>) -> NoticeBody {
    let pulls = if finish.count == 1 { "PR ".to_string() } else { format!("PR {} 件", finish.count) };
    let stop =
        finish.stopped_at.map_or("それぞれの範囲".to_string(), |step| format!("{}まで", step.short_name()));
    let left: Vec<&str> = finish
        .left
        .iter()
        .map(|left| match left {
            Left::Review => "レビュー",
            Left::Merge => "マージ",
            Left::Dev => "dev の確認",
            Left::Qa => "QA の確認",
        })
        .collect();
    let unseen: Vec<&str> = finish.unseen.iter().map(|step| if *step == Step::Qa { "QA" } else { "dev" }).collect();
    let is_stopped = finish.stopped > 0;
    let mut body = match (is_stopped, unseen.is_empty()) {
        (true, _) if finish.stopped < finish.count => {
            format!("{pulls}のうち {} 件は、{stop}で止まっています", finish.stopped)
        }
        (true, _) => format!("{pulls}は、{stop}で止まっています"),
        (false, true) => format!("{pulls}は、すべて終わりました"),
        (false, false) => format!("{pulls}は、範囲の終わりまで進みました"),
    };
    // The step is over, but its check did not take place.
    if !unseen.is_empty() {
        body += &format!("。環境では確かめていない段階: {}", unseen.join("、"));
    }
    if !left.is_empty() {
        body += &format!("。まだしていないこと: {}", left.join("、"));
    }
    NoticeBody {
        title: if is_stopped { format!("{stop}で止まっている {name}") } else { format!("完了 {name}") },
        body,
        item_key: Some(format!("work:{work}")),
        page,
        ..NoticeBody::default()
    }
}

fn outage_body(name: &str, key: &str) -> NoticeBody {
    NoticeBody {
        title: format!("{name} から受信できていない"),
        body: "5 分以上続いています。新しい出来事に気づけません".to_string(),
        item_key: Some(format!("service:{key}")),
        ..NoticeBody::default()
    }
}

fn limit_body(limit: &Limit) -> NoticeBody {
    let name = match limit.name.as_str() {
        "five_hour" => "5 時間の枠",
        "seven_day" => "7 日の枠",
        _ => "費用の枠",
    };
    NoticeBody {
        title: format!("Claude の{name}を {:.0}% 使った", limit.used.floor()),
        body: "上限に当たると、エージェントが止まります。「すべて止める」を押すと、すべての案件を先に止められます"
            .to_string(),
        item_key: Some(format!("limit:{}", limit.name)),
        page: Some("/usage".to_string()),
        ..NoticeBody::default()
    }
}

fn release_body(release: &Release, days: i64, count: usize) -> NoticeBody {
    let when = if days == 0 { "は今日".to_string() } else { format!("まで あと {days} 日") };
    NoticeBody {
        title: format!("{}{when}。残り {count} 件", release.name),
        body: "本番に出すまでにすることが残っています".to_string(),
        item_key: Some(format!("release:{}", release.id)),
        page: Some("/production".to_string()),
        ..NoticeBody::default()
    }
}

fn replies_body(replies: &QuietReplies) -> NoticeBody {
    let path = match replies.kind {
        WorkKind::Concierge => "/".to_string(),
        _ => format!("/projects/{}", replies.work),
    };
    // A notice takes the place of the last one with its key, and must not take that of another thread.
    let topic = replies.topics.first().filter(|_| replies.topics.len() == 1);
    let (page, key) = match topic {
        Some(topic) => (format!("{path}#talk-{topic}"), format!("topic:{topic}:replies")),
        None => (format!("{path}#talk"), format!("work:{}:replies", replies.work)),
    };
    NoticeBody {
        title: format!("返事 {}", replies.name),
        body: replies.text.clone(),
        item_key: Some(key),
        replies: replies.ids.clone(),
        page: Some(page),
        ..NoticeBody::default()
    }
}

/// Leaves out the command, because a notification may show on a locked screen.
fn question_body(question: &Question, work: &str) -> NoticeBody {
    if question.comes_first() {
        let text = question.content.blocks.as_ref().map(|blocks| &blocks.text);
        return NoticeBody {
            title: format!("先に対応 {work}"),
            body: text.unwrap_or(&question.content.title).clone(),
            item_key: Some(format!("question:{}", question.id)),
            is_urgent: true,
            questions: vec![question.id],
            ..NoticeBody::default()
        };
    }
    let kind = match (question.content.kind, question.sending.as_ref().map(|sending| sending.state)) {
        (QuestionKind::Permission, _) => "許可待ち",
        (_, Some(SendState::NotSent)) => "送れなかった",
        (_, Some(SendState::Unknown)) => "届いたか分からない",
        _ => "回答待ち",
    };
    NoticeBody {
        title: format!("{kind} {work}"),
        body: question.content.title.clone(),
        item_key: Some(format!("question:{}", question.id)),
        questions: vec![question.id],
        ..NoticeBody::default()
    }
}

pub fn notice_body(notice: &Notice) -> NoticeBody {
    match notice {
        Notice::One(item) => {
            let source = match item.source {
                Source::Github => "GitHub",
                Source::Linear => "Linear",
                Source::Slack => "Slack",
                Source::Claude => "Claude",
            };
            let body =
                if item.actor.is_empty() { item.summary.clone() } else { format!("{}: {}", item.actor, item.summary) };
            NoticeBody {
                title: format!("{source} {}", item.title),
                body,
                item_key: Some(item.key.clone()),
                ..NoticeBody::default()
            }
        }
        Notice::Digest { keys } => NoticeBody {
            title: format!("不在中に {} 件", keys.len()),
            body: "対応が必要な連絡があります".to_string(),
            item_key: None,
            ..NoticeBody::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::NewExplanation;
    use crate::claude::Surroundings;
    use crate::delivery::NewPull;
    use crate::last_step::{LastReason, LastStep};
    use crate::questions::{Author, BuildPlan, Depth, NewQuestion, about_lesson};
    use crate::replies::NewReply;
    use crate::repository_stops::tests::{folder_of, stops};
    use crate::rex::Rex;
    use crate::rex::tests::write_program;
    use crate::store::{Action, NewEvent};
    use reqwest::{RequestBuilder, StatusCode};
    use serde_json::{Value, json};

    const HOST: &str = "127.0.0.1:47822";
    const ORIGIN: &str = "http://127.0.0.1:47822";

    struct Fixture {
        state: AppState,
        url: String,
        client: reqwest::Client,
        directory: tempfile::TempDir,
        slack: watch::Sender<ConnectionState>,
        incomplete: watch::Sender<bool>,
        github: watch::Sender<bool>,
        inbox: watch::Sender<bool>,
        _linear: watch::Sender<LinearState>,
        installed_claude: watch::Sender<Option<String>>,
        terminal_trouble: watch::Sender<Option<String>>,
    }

    impl Fixture {
        async fn new() -> Fixture {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("data/test.db");
            let store = Store::open(&path).unwrap();
            let ledger = Ledger::open(&path).unwrap();
            let (github, github_failing) = watch::channel(false);
            let (inbox, inbox_failing) = watch::channel(false);
            let (slack_state, slack) = watch::channel(ConnectionState::Connected);
            let (incomplete, is_incomplete) = watch::channel(false);
            let (_linear, linear) = watch::channel(LinearState::NoKey);
            let (claude_version, installed_claude) = watch::channel(None);
            let (trouble, terminal_trouble) = watch::channel(None);
            let state = AppState {
                is_trial: false,
                is_incomplete,
                store: Arc::new(Mutex::new(store)),
                ledger: Arc::new(Mutex::new(ledger)),
                github_failing,
                inbox_failing,
                routing_failing: watch::channel(false).1,
                linear,
                installed_claude,
                linear_workspace: Some("acme".into()),
                parallel_tasks: 4,
                repository_stops: Arc::default(),
                slack,
                pushes: broadcast::channel(16).0,
                app_clients: Arc::default(),
                tab_clients: Arc::default(),
                terminal: Some(Chosen::Rex(Rex { path: "/usr/bin/false".into() })),
                terminal_trouble,
                key_file: path.with_file_name(app_key::FILE_NAME),
                port: PORT,
                lookout: Arc::default(),
            };
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let app = router(state.clone());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Fixture {
                state,
                url,
                client: reqwest::Client::new(),
                directory,
                slack: slack_state,
                incomplete,
                github,
                inbox,
                _linear,
                installed_claude: claude_version,
                terminal_trouble: trouble,
            }
        }

        fn record(&self, key: &str, target: &str) {
            let event = NewEvent {
                source_id: key.into(),
                item_key: key.into(),
                source: Source::Github,
                level: Level::Attention,
                kind: "comment".into(),
                actor: "hanako".into(),
                title: "shop#12".into(),
                summary: "コメント".into(),
                text: String::new(),
                target: target.into(),
                occurred_at: 1_000,
                unclassified: false,
                standing: None,
                title_standing: None,
            };
            self.state.store.lock().unwrap().apply(&Action::Record(event), 1_000).unwrap();
        }

        fn get(&self, path: &str) -> RequestBuilder {
            self.client.get(format!("{}{path}", self.url)).header("host", HOST)
        }

        fn post(&self, path: &str, key: &str) -> RequestBuilder {
            let request = self.client.post(format!("{}{path}", self.url)).json(&json!({"key": key}));
            request.header("host", HOST).header("origin", ORIGIN).header("x-hanabotti", "1")
        }

        async fn list(&self, path: &str) -> Value {
            self.get(path).send().await.unwrap().json().await.unwrap()
        }
    }

    async fn status(request: RequestBuilder) -> StatusCode {
        request.send().await.unwrap().status()
    }

    /// Reads the stream until it is quiet.
    async fn read_events(mut response: reqwest::Response) -> String {
        let mut text = String::new();
        while let Ok(Ok(Some(chunk))) = tokio::time::timeout(Duration::from_millis(300), response.chunk()).await {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
        text
    }

    #[tokio::test]
    async fn state_lists_items_and_the_connection() {
        let fixture = Fixture::new().await;
        fixture.record("a", "https://x.test");
        let state = fixture.list("/api/state?done=0").await;
        assert_eq!((&state["slack"], &state["attention"]), (&json!("connected"), &json!(1)));
        assert_eq!((&state["items"][0]["key"], &state["items"][0]["level"]), (&json!("a"), &json!("attention")));
    }

    /// The app reads it after every change, and shows only the numbers.
    #[tokio::test]
    async fn state_for_the_app_has_no_items() {
        let fixture = Fixture::new().await;
        fixture.record("a", "https://x.test");
        let state = fixture.list("/api/state").await;
        assert_eq!((&state["attention"], &state["items"]), (&json!(1), &json!([])));
    }

    #[test]
    fn only_lists_that_keep_growing_are_cut() {
        let item = |key: &str, level: Level, done: bool, unclassified: bool| Item {
            key: key.into(),
            source: Source::Github,
            level,
            title: String::new(),
            summary: String::new(),
            actor: String::new(),
            target: String::new(),
            open_events: i64::from(!done),
            occurred_at: 1,
            attention_at: None,
            notified_at: None,
            done,
            unclassified,
            withheld: None,
            withheld_title: None,
        };
        let items = vec![
            item("info 1", Level::Info, false, false),
            item("done 1", Level::Info, true, false),
            item("info 2", Level::Info, false, false),
            item("done 2", Level::Info, true, true),
            item("attention", Level::Attention, false, false),
            item("unclassified", Level::Info, false, true),
        ];
        let keys: Vec<String> = newest(items, 1).into_iter().map(|item| item.key).collect();
        assert_eq!(keys, ["info 1", "done 1", "attention", "unclassified"]);
    }

    #[tokio::test]
    async fn state_counts_what_it_leaves_out() {
        let fixture = Fixture::new().await;
        for key in ["a", "b", "c"] {
            fixture.record(key, "https://x.test");
        }
        for key in ["a", "b"] {
            assert_eq!(status(fixture.post("/api/done", key)).await, 204);
        }
        let state = fixture.list("/api/state?done=1&limit=1").await;
        assert_eq!((&state["done"], state["items"].as_array().unwrap().len()), (&json!(2), 2));
        assert_eq!(fixture.list("/api/state?done=0").await["done"], 0);
    }

    #[tokio::test]
    async fn state_says_when_the_list_may_be_incomplete() {
        let fixture = Fixture::new().await;
        fixture.incomplete.send_replace(true);
        assert_eq!(fixture.list("/api/state").await["slack"], "incomplete");
    }

    #[tokio::test]
    async fn state_says_when_slack_is_not_used() {
        let fixture = Fixture::new().await;
        fixture.slack.send_replace(ConnectionState::Off);
        fixture.incomplete.send_replace(true);
        assert_eq!(fixture.list("/api/state").await["slack"], "off");
    }

    #[tokio::test]
    async fn page_forbids_foreign_scripts() {
        let fixture = Fixture::new().await;
        for path in ["/", "/projects/1", "/app.js", "/style.css", "/inbox"] {
            let response = fixture.get(path).send().await.unwrap();
            assert_eq!(response.status(), 200, "{path}");
            assert!(response.headers()["content-security-policy"].to_str().unwrap().starts_with("default-src 'self'"));
        }
    }

    /// Adds a work whose agent sits in `block`.
    fn add_work(fixture: &Fixture, block: &str) -> i64 {
        let mut ledger = fixture.state.ledger.lock().unwrap();
        let pulls = [crate::delivery::NewPull::new("acme/app#1".parse().unwrap(), Some("DEMO-1".to_string()))];
        let work = ledger.register("Label", &pulls, 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        ledger.set_block(session, block, "session:1").unwrap();
        work
    }

    #[tokio::test]
    async fn explanation_is_there_only_when_the_agent_wrote_one() {
        let fixture = Fixture::new().await;
        let work = add_work(&fixture, "block:1");
        let read = async || {
            let answer = fixture.get("/api/explanation?repo=acme/app&number=1").send().await.unwrap();
            let board = fixture.list("/api/board").await;
            (answer.json::<Value>().await.unwrap(), board["works"][0]["pulls"][0]["explained_at"].clone())
        };
        assert_eq!(read().await, (Value::Null, Value::Null));
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let session = ledger.sessions().unwrap().into_iter().find(|one| one.work == work).unwrap().id;
            let new = NewExplanation { what: "It is faster".into(), ..NewExplanation::default() };
            ledger.explain_pull(session, &"acme/app#1".parse().unwrap(), &"a".repeat(40), &new, 7).unwrap();
        }
        let (explanation, at) = read().await;
        assert_eq!((&explanation["what"], at), (&json!("It is faster"), json!(7)));
        let page = fixture.get("/pulls/acme/app/1").send().await.unwrap();
        assert_eq!(page.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn board_returns_works_and_pulls() {
        let fixture = Fixture::new().await;
        fixture.record("a", "https://x.test");
        add_work(&fixture, "block:1");
        let board = fixture.list("/api/board").await;
        assert_eq!((&board["github"], &board["attention"]), (&json!("ok"), &json!(1)));
        assert_eq!(board["linear_workspace"], "acme");
        assert_eq!(board["parallel_tasks"], 4);
        assert_eq!(board["works"][0]["pulls"][0]["ticket"], "DEMO-1");
        assert_eq!((&board["terminal"], &board["terminal_trouble"]), (&json!("Rex"), &json!(null)));
        fixture.terminal_trouble.send_replace(Some("Register the folder".into()));
        assert_eq!(fixture.list("/api/board").await["terminal_trouble"], "Register the folder");
        fixture.github.send_replace(true);
        assert_eq!(fixture.list("/api/board").await["github"], "failing");
        // Either of the two loops that read GitHub says so, and neither hides the other.
        fixture.github.send_replace(false);
        fixture.inbox.send_replace(true);
        assert_eq!(fixture.list("/api/board").await["github"], "failing");
    }

    #[tokio::test]
    async fn focus_uses_only_the_block_from_the_ledger() {
        let fixture = Fixture::new().await;
        let focus = |work: i64| {
            let request = fixture.client.post(format!("{}/api/focus", fixture.url)).json(&json!({ "work": work }));
            request.header("host", HOST).header("origin", ORIGIN)
        };
        // The fake `rex` always fails, which shows that it was called.
        let work = add_work(&fixture, "block:1");
        assert_eq!(status(focus(work).header("x-hanabotti", "1")).await, 502);
        assert_eq!(status(focus(work)).await, 403);
        assert_eq!(status(focus(99).header("x-hanabotti", "1")).await, 404);
    }

    #[tokio::test]
    async fn foreign_host_or_origin_is_rejected() {
        let fixture = Fixture::new().await;
        let request = fixture.client.get(format!("{}/api/state", fixture.url));
        assert_eq!(status(request.header("host", "evil.test:47822")).await, 403);
        for origin in ["https://evil.test", "http://127.0.0.1:47823", "https://127.0.0.1:47822", "127.0.0.1:47822"] {
            assert_eq!(status(fixture.get("/api/state").header("origin", origin)).await, 403, "{origin}");
        }
        assert_eq!(status(fixture.get("/api/state")).await, 200);
    }

    #[tokio::test]
    async fn post_without_origin_or_header_is_rejected() {
        let fixture = Fixture::new().await;
        fixture.record("a", "https://x.test");
        let bare = || {
            let request = fixture.client.post(format!("{}/api/done", fixture.url)).header("host", HOST);
            request.json(&json!({"key": "a"}))
        };
        assert_eq!(status(bare().header("x-hanabotti", "1")).await, 403);
        assert_eq!(status(bare().header("origin", ORIGIN)).await, 403);
        assert_eq!(status(bare().header("origin", "null").header("x-hanabotti", "1")).await, 403);
        assert_eq!(fixture.list("/api/state").await["attention"], 1);
    }

    #[tokio::test]
    async fn page_of_another_site_cannot_pose_as_the_app() {
        let fixture = Fixture::new().await;
        // An image or a no-cors request sends no origin.
        assert_eq!(status(fixture.get("/api/events?client=app")).await, 403);
        assert_eq!(status(fixture.get("/api/state").header("sec-fetch-site", "cross-site")).await, 403);
        assert_eq!(status(fixture.get("/api/state").header("sec-fetch-site", "same-origin")).await, 200);
        assert_eq!(fixture.state.app_clients.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn done_removes_the_item_from_the_default_list() {
        let fixture = Fixture::new().await;
        fixture.record("a", "https://x.test");
        assert_eq!(status(fixture.post("/api/done", "a")).await, 204);
        assert_eq!(fixture.list("/api/state?done=0").await["items"], json!([]));
        assert_eq!(fixture.list("/api/state?done=1").await["items"][0]["done"], true);
    }

    #[tokio::test]
    async fn opening_reports_failures() {
        let fixture = Fixture::new().await;
        fixture.record("script", "javascript:1");
        fixture.record("block", "block:1");
        assert_eq!(status(fixture.post("/api/open", "missing")).await, 404);
        assert_eq!(status(fixture.post("/api/open", "script")).await, 422);
        assert_eq!(status(fixture.post("/api/open", "block")).await, 502);
    }

    #[tokio::test]
    async fn notice_goes_only_to_the_app_client() {
        let fixture = Fixture::new().await;
        fixture.record("a", "https://x.test");
        send_notices(&fixture.state, &mut Outages::default(), 5_000).unwrap();
        assert_eq!(fixture.state.store.lock().unwrap().items(false).unwrap()[0].notified_at, None);

        let web = fixture.get("/api/events?client=web").send().await.unwrap();
        let app = fixture.get("/api/events?client=app").header("x-hanabotti", "1").send().await.unwrap();
        send_notices(&fixture.state, &mut Outages::default(), 5_000).unwrap();
        fixture.state.pushes.send(Push::Changed).unwrap();
        let (web, app) = tokio::join!(read_events(web), read_events(app));
        assert!(web.contains("event: changed") && !web.contains("event: notice"), "{web}");
        // Browsers drop an event that has no data line.
        assert!(web.contains("event: changed\ndata: "), "{web}");
        assert!(app.contains("event: changed") && app.contains(r#""item_key":"a""#), "{app}");
        assert_eq!(fixture.state.store.lock().unwrap().items(false).unwrap()[0].notified_at, Some(5_000));
    }

    #[tokio::test]
    async fn document_is_served_so_that_it_reaches_nothing() {
        let fixture = Fixture::new().await;
        let page = b"<!doctype html><p>Hello";
        let (lesson, document, loose) = {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let work = ledger.add_work("Label", 1).unwrap();
            let document = ledger.add_document(work, "Page", page, 1).unwrap();
            let loose = ledger.add_document(work, "Loose", page, 1).unwrap();
            let lesson = about_lesson(Depth::Must, "72 hours".into(), "Text".into(), "Users see it".into());
            let lesson = ledger.ask_with(work, &lesson, &[document], 2).unwrap();
            let session = ledger.add_session(work, std::path::Path::new("/tmp"), 2).unwrap();
            ledger.open_document(session, document, 3).unwrap();
            (lesson, document, loose)
        };
        let body = fixture.get(&format!("/documents/{document}/body")).send().await.unwrap();
        let policy = body.headers()["content-security-policy"].to_str().unwrap().to_string();
        for part in ["default-src 'none'", "form-action 'none'", "sandbox allow-scripts", "frame-ancestors 'self'"] {
            assert!(policy.contains(part), "{policy}");
        }
        assert!(!policy.contains("allow-same-origin"), "{policy}");
        assert_eq!(body.headers()["x-content-type-options"], "nosniff");
        assert!(body.text().await.unwrap().ends_with("<p>Hello"));
        let question: serde_json::Value =
            fixture.get(&format!("/api/documents/{document}")).send().await.unwrap().json().await.unwrap();
        assert_eq!(question["id"], lesson);
        assert_eq!(status(fixture.get(&format!("/api/documents/{loose}"))).await, 404);
        assert_eq!(status(fixture.get("/documents/99/body")).await, 404);

        // Nobody could open it before the app is there.
        send_notices(&fixture.state, &mut Outages::default(), 4).unwrap();
        assert_eq!(status(fixture.get("/api/events?client=quiet-app")).await, 403);
        let web = fixture.get("/api/events?client=web").send().await.unwrap();
        let app = fixture.get("/api/events?client=quiet-app").header("x-hanabotti", "1").send().await.unwrap();
        send_notices(&fixture.state, &mut Outages::default(), 5).unwrap();
        fixture.state.pushes.send(Push::Changed).unwrap();
        let (web, app) = tokio::join!(read_events(web), read_events(app));
        assert_eq!(fixture.state.app_clients.load(Ordering::SeqCst), 0, "it gets no notices");
        assert!(!web.contains("event: document"), "{web}");
        assert!(app.contains(&format!("event: document\ndata: {document}")), "{app}");
    }

    #[tokio::test]
    async fn write_from_another_connection_emits_changed() {
        let fixture = Fixture::new().await;
        let path = fixture.directory.path().join("data/test.db");
        let observer = Store::open(&path).unwrap();
        let mut hook = Store::open(&path).unwrap();
        let mut pushes = fixture.state.pushes.subscribe();
        let write_later = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            hook.apply_with_cursor(&Action::Ignore, "c", "1", 1).unwrap();
            pushes.recv().await.unwrap()
        };
        tokio::select! {
            result = crate::serve::push_changes(&fixture.state, observer) => panic!("{result:?}"),
            push = tokio::time::timeout(Duration::from_secs(3), write_later) => assert!(matches!(push, Ok(Push::Changed))),
        }
    }

    #[tokio::test]
    async fn closed_app_no_longer_counts() {
        let fixture = Fixture::new().await;
        let app = fixture.get("/api/events?client=app").header("x-hanabotti", "1").send().await.unwrap();
        assert_eq!(fixture.state.app_clients.load(Ordering::SeqCst), 1);
        drop(app);
        for _ in 0..50 {
            let _ = fixture.state.pushes.send(Push::Changed);
            tokio::time::sleep(Duration::from_millis(20)).await;
            if fixture.state.app_clients.load(Ordering::SeqCst) == 0 {
                return;
            }
        }
        panic!("the closed app is still counted");
    }

    #[test]
    fn digest_says_how_many() {
        let body = notice_body(&Notice::Digest { keys: vec!["a".into(), "b".into()] });
        assert_eq!((body.title.as_str(), body.item_key), ("不在中に 2 件", None));
    }

    const KEY: &str = "abc";
    const KEY_HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn ask(fixture: &Fixture) -> i64 {
        let work = add_work(fixture, "block:1");
        let question: crate::questions::NewQuestion = serde_json::from_value(json!({
            "kind": "question", "pull": null, "title": "Which order?", "effect": "", "background": "", "advice": "",
            "prompts": [{"text": "Which order?", "choices": [{"label": "Updated"}], "is_multiple": false}],
            "panels": [], "tool": null
        }))
        .unwrap();
        fixture.state.ledger.lock().unwrap().ask(work, &question, None, 1).unwrap().unwrap()
    }

    fn send(fixture: &Fixture, path: &str, body: &Value) -> RequestBuilder {
        let request = fixture.client.post(format!("{}{path}", fixture.url)).json(body);
        request.header("host", HOST).header("origin", ORIGIN).header("x-hanabotti", "1")
    }

    #[tokio::test]
    async fn answering_needs_the_key() {
        let fixture = Fixture::new().await;
        let question = ask(&fixture);
        let answer =
            json!({"question": question, "seen": [question], "answer": {"prompts": [{"choices": ["Updated"]}]}});
        let comment = json!({"question": question, "text": "Why?"});
        for has_file in [false, true] {
            if has_file {
                std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
            }
            for (path, body) in [("/api/questions/answer", &answer), ("/api/questions/comment", &comment)] {
                assert_eq!(status(send(&fixture, path, body)).await, 403);
                assert_eq!(status(send(&fixture, path, body).header(app_key::HEADER, KEY_HASH)).await, 403);
            }
        }
        let board = fixture.list("/api/board").await;
        assert_eq!((&board["questions"][0]["state"], &board["questions"][0]["messages"]), (&json!("open"), &json!([])));
        assert_eq!(fixture.list("/api/state").await["questions"], 1);
    }

    #[tokio::test]
    async fn answers_with_the_key_are_stored_and_late_ones_say_why() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        let question = ask(&fixture);
        let post = |path: &str, body: Value| send(&fixture, path, &body).header(app_key::HEADER, KEY);
        let answer = |choice: &str| {
            let answer =
                json!({"question": question, "seen": [question], "answer": {"prompts": [{"choices": [choice]}]}});
            post("/api/questions/answer", answer)
        };
        assert_eq!(status(post("/api/questions/comment", json!({"question": question, "text": "Why?"}))).await, 204);
        let quoted = |text: &str| {
            let quote = json!({"text": text, "before": "", "after": "", "is_cut": false, "document": null});
            post("/api/questions/comment", json!({"question": question, "text": "What?", "quote": quote}))
        };
        assert_eq!(status(quoted("Updated")).await, 204);
        assert_eq!(status(quoted(&"x".repeat(2_001))).await, 422);
        let shot = {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let work = ledger.question(question).unwrap().unwrap().work;
            let shot = ledger.add_document(work, "Shot", b"\x89PNG\r\n\x1a\n", 1).unwrap();
            ledger
                .ask_with(work, &crate::questions::tests::sorting(), &[shot], 1)
                .map(|question| (question, shot))
                .unwrap()
        };
        let marked = |bytes: usize| {
            let picture = BASE64_STANDARD.encode([b"\x89PNG\r\n\x1a\n".as_slice(), &vec![7; bytes - 8]].concat());
            let place = json!({"left": 0, "top": 0, "width": 9, "height": 9});
            let quote =
                json!({"text": "", "before": "", "after": "", "is_cut": false, "document": shot.1, "place": place});
            json!({"question": shot.0, "text": "What?", "quote": quote, "picture": picture})
        };
        assert_eq!(status(post("/api/questions/comment", marked(MAX_BYTES))).await, 204);
        assert_eq!(status(post("/api/questions/comment", marked(MAX_BYTES + 1))).await, 422);
        let broken = json!({"question": shot.0, "text": "What?", "picture": "?"});
        assert_eq!(status(post("/api/questions/comment", broken)).await, 422);
        let messages = fixture.list("/api/board").await["questions"][0]["messages"].take();
        assert_eq!((&messages[0]["quote"], &messages[1]["quote"]["text"]), (&Value::Null, &json!("Updated")));
        assert_eq!(status(answer("Newest")).await, 422);
        assert_eq!(status(answer("Updated")).await, 204);
        let late = answer("Updated").send().await.unwrap();
        assert_eq!(late.status(), 409);
        assert!(!late.text().await.unwrap().is_empty());
        assert_eq!(fixture.list("/api/state").await["questions"], 1, "the one with the picture still waits");
    }

    #[tokio::test]
    async fn pictures_go_with_the_words_up_to_the_limit() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        let question = ask(&fixture);
        let picture =
            |bytes: usize| BASE64_URL_SAFE.encode([b"\x89PNG\r\n\x1a\n".as_slice(), &vec![0xff; bytes - 8]].concat());
        let with = |body: &Value, pictures: Vec<String>| {
            let mut body = body.clone();
            body["pictures"] = json!(pictures);
            body
        };
        let ways = [
            ("/api/questions/comment", json!({ "question": question, "text": "" })),
            ("/api/instructions", json!({ "work": 1, "text": "", "id": "a" })),
            (
                "/api/questions/answer",
                json!({ "question": question, "seen": [question],
                        "answer": { "prompts": [{ "choices": [], "text": "" }] } }),
            ),
        ];
        let most = vec![picture(MAX_BYTES); MAX_COUNT];
        for (path, body) in &ways {
            let post = |body: Value| send(&fixture, path, &body).header(app_key::HEADER, KEY);
            assert_eq!(status(send(&fixture, path, &with(body, vec![picture(9)]))).await, 403, "{path}");
            assert_eq!(status(post(body.clone())).await, 422, "{path}: nothing at all");
            assert_eq!(status(post(with(body, vec![picture(MAX_BYTES + 1)]))).await, 422, "{path}");
            assert_eq!(status(post(with(body, vec![picture(9); MAX_COUNT + 1]))).await, 422, "{path}");
            assert_eq!(status(post(with(body, vec!["?".into()]))).await, 422, "{path}");
            let page = BASE64_URL_SAFE.encode("<!doctype html><p>x");
            assert_eq!(status(post(with(body, vec![page]))).await, 422, "{path}");
            assert_eq!(status(post(with(body, most.clone()))).await, 204, "{path}");
        }
        let board = fixture.list("/api/board").await;
        let count = |documents: &Value| documents.as_array().unwrap().len();
        assert_eq!(count(&board["questions"][0]["pictures"]), MAX_COUNT);
        assert_eq!(count(&board["questions"][0]["messages"][0]["documents"]), MAX_COUNT);
        assert_eq!(count(&board["told"][0]["pictures"]), MAX_COUNT);
    }

    #[tokio::test]
    async fn instruction_needs_the_app_and_an_agent() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        ask(&fixture);
        let idle = fixture.state.ledger.lock().unwrap().add_work("Idle", 1).unwrap();
        let body = |work: i64, text: &str, id: &str| json!({ "work": work, "text": text, "id": id });
        let send = |body: &Value| send(&fixture, "/api/instructions", body);
        assert_eq!(status(send(&body(1, "Sort", "a"))).await, 403);
        assert_eq!(status(send(&body(1, "Sort", "a")).header(app_key::HEADER, KEY_HASH)).await, 403);
        let foreign = fixture.client.post(format!("{}/api/instructions", fixture.url)).json(&body(1, "Sort", "a"));
        let foreign = foreign.header("host", HOST).header("origin", "https://x.test").header("x-hanabotti", "1");
        assert_eq!(status(foreign.header(app_key::HEADER, KEY)).await, 403);
        assert_eq!(fixture.list("/api/board").await["told"], json!([]));

        let refused = send(&body(idle, "Sort", "a")).header(app_key::HEADER, KEY).send().await.unwrap();
        assert_eq!(refused.status(), 422);
        assert!(refused.text().await.unwrap().contains("エージェントがいない"));
        assert_eq!(status(send(&body(1, "  ", "a")).header(app_key::HEADER, KEY)).await, 422);
        let mut quoted = body(1, "What?", "q");
        quoted["quote"] =
            json!({ "text": "x".repeat(2001), "before": "", "after": "", "is_cut": true, "document": null });
        assert_eq!(status(send(&quoted).header(app_key::HEADER, KEY)).await, 422);
        for _ in 0..2 {
            assert_eq!(status(send(&body(1, "Sort", "a")).header(app_key::HEADER, KEY)).await, 204);
        }
        let board = fixture.list("/api/board").await;
        assert_eq!(board["told"].as_array().unwrap().len(), 1);
        assert_eq!((&board["told"][0]["user_request"], &board["told"][0]["is_read"]), (&json!("Sort"), &json!(false)));
        assert_eq!(board["questions"][0]["state"], "open");
        assert_eq!(board["talk_counts"], json!([{ "work": 1, "told": 1, "posted": 0 }]));
        let span = format!("work=1&from={}&older=true", board["told"][0]["id"]);
        assert_eq!(fixture.list(&format!("/api/told?{span}")).await, board["told"]);
        assert_eq!(fixture.list(&format!("/api/posted?{span}")).await, json!([]));

        quoted["quote"] = json!({ "text": "Exports", "before": "", "after": "", "is_cut": false, "document": null, "source": "PR 1" });
        assert_eq!(status(send(&quoted).header(app_key::HEADER, KEY)).await, 204);
        let told = &fixture.list("/api/board").await["told"][0];
        assert_eq!((&told["quote"]["source"], &told["page_id"]), (&json!("PR 1"), &json!("q")));

        let mut next = body(1, "Go on", "n");
        next["topic"] = json!({ "begun_with": "nobody" });
        let refused = send(&next).header(app_key::HEADER, KEY).send().await.unwrap();
        assert_eq!(
            (refused.status().as_u16(), refused.text().await.unwrap().as_str()),
            (422, "このスレッドはありません")
        );
        next["topic"] = json!({ "begun_with": "q" });
        assert_eq!(status(send(&next).header(app_key::HEADER, KEY)).await, 204);
        let topics = fixture.list("/api/topics?work=1").await;
        assert_eq!((topics.as_array().unwrap().len(), &topics[0]["last"]), (2, &json!("Go on")));
    }

    #[tokio::test]
    async fn board_tells_the_version_of_each_agent_and_the_installed_one() {
        let fixture = Fixture::new().await;
        add_work(&fixture, "block:1");
        let board = fixture.list("/api/board").await;
        assert_eq!(
            (&board["installed_claude"], &board["works"][0]["session"]["version"]),
            (&json!(null), &json!(null))
        );
        fixture.installed_claude.send_replace(Some("2.1.358".into()));
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let session = ledger.sessions().unwrap()[0].id;
            let around = Surroundings { version: Some("2.1.357".into()), ..Surroundings::default() };
            ledger.hear_of_claude(session, &json!({}), &around, false, 2).unwrap();
        }
        let board = fixture.list("/api/board").await;
        assert_eq!(board["installed_claude"], "2.1.358");
        assert_eq!(board["works"][0]["session"]["version"], "2.1.357");
    }

    #[tokio::test]
    async fn reply_shows_with_its_instruction_and_its_document() {
        let fixture = Fixture::new().await;
        ask(&fixture);
        let (instruction, document) = {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            ledger.instruct(1, "Sort", &[], "a", 1).unwrap().unwrap();
            let instruction = ledger.told().unwrap()[0].id;
            let document = ledger.add_document(1, "Page", b"<!doctype html><p>Hello", 2).unwrap();
            let session = ledger.sessions().unwrap()[0].id;
            let reply = NewReply {
                text: "Done",
                panels: &[],
                documents: &[document],
                question: None,
                thread_title: None,
                range_card: None,
            };
            ledger.say(session, instruction, &reply, 3).unwrap();
            (instruction, document)
        };
        let board = fixture.list("/api/board").await;
        assert_eq!(board["unseen"], json!([{ "work": 1, "count": 1 }]));
        let topics = fixture.list("/api/topics?work=1").await;
        assert_eq!(
            (&topics[0]["title"], &topics[0]["last"], &topics[0]["unseen"]),
            (&json!("Sort"), &json!("Done"), &json!(1))
        );
        let topic = &topics[0]["id"];
        let conversation = fixture.list(&format!("/api/conversation?work=1&topic={topic}")).await;
        assert_eq!(fixture.list("/api/conversation?work=1&begun_with=a").await, conversation);
        for unknown in ["work=1", "work=1&topic=99", "work=1&begun_with=b", "work=2&begun_with=a"] {
            assert_eq!(status(fixture.get(&format!("/api/conversation?{unknown}"))).await, 404, "{unknown}");
        }
        let said = &conversation["said"];
        assert_eq!((&said[0]["kind"], &said[0]["user_request"]), (&json!("instruction"), &json!("Sort")));
        let reply = &said[1];
        assert_eq!((&reply["instruction"], &reply["text"]), (&json!(instruction), &json!("Done")));
        assert_eq!(reply["documents"][0]["id"], document);
        let explained = fixture.list(&format!("/api/documents/{document}")).await;
        assert_eq!((&explained["id"], &explained["instruction"]), (&reply["id"], &json!(instruction)));

        let seen = json!({ "topic": topic, "last": reply["id"] });
        assert_eq!(status(send(&fixture, "/api/replies/seen", &seen)).await, 204);
        assert_eq!(fixture.list("/api/board").await["unseen"], json!([]));

        let shelved = json!({ "topic": topic, "instruction": said[0]["id"], "reply": reply["id"] });
        for (path, body, is_shelved) in [("shelve", &shelved, true), ("unshelve", &json!({ "topic": topic }), false)] {
            assert_eq!(status(send(&fixture, &format!("/api/topics/{path}"), body)).await, 204);
            assert_eq!(fixture.list("/api/topics?work=1").await[0]["is_shelved"], is_shelved);
            let conversation = fixture.list(&format!("/api/conversation?work=1&topic={topic}")).await;
            assert_eq!(conversation["is_shelved"], is_shelved);
        }
    }

    fn reaches(board: &Value) -> Vec<String> {
        let pulls = board["works"][0]["pulls"].as_array().unwrap().iter();
        pulls.map(|pull| pull["reach"].as_str().unwrap().to_string()).collect()
    }

    /// Two pull requests. The second one ends with the merge.
    fn add_pulls(fixture: &Fixture) {
        let new = |number| NewPull::new(PullKey { repo: "acme/app".into(), number }, None);
        let short = NewPull { last: LastStep::of_repository(Step::Merge), ..new(2) };
        fixture.state.ledger.lock().unwrap().register("Label", &[new(1), short], 1).unwrap();
    }

    fn reach(step: &str) -> Value {
        let pull = |number: u32| json!({"repo": "acme/app", "number": number, "reach": step, "by": "user"});
        json!({"pulls": [pull(1), pull(2)]})
    }

    #[tokio::test]
    async fn pulls_can_go_differently_far_at_once() {
        let fixture = Fixture::new().await;
        add_pulls(&fixture);
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        let pull = |number: u32, step: &str| json!({"repo": "acme/app", "number": number, "reach": step, "by": "user"});
        let body = json!({"pulls": [pull(1, "qa"), pull(2, "merge")]});
        assert_eq!(status(send(&fixture, "/api/reach", &body).header(app_key::HEADER, KEY)).await, 204);
        assert_eq!(reaches(&fixture.list("/api/board").await), ["qa", "merge"]);
    }

    #[tokio::test]
    async fn only_the_app_changes_what_is_left_until_production() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let work = ledger.add_work("Exports", 1).unwrap();
            ledger.add_release("Winter", "2999-01-20", None, Some("20 日に出す"), 1).unwrap();
            let new = json!({"text": "Merge the API", "time": "before", "who": "unknown"});
            ledger.add_item(work, serde_json::from_value(new).unwrap(), 1).unwrap();
        }
        let post = |body: Value| send(&fixture, "/api/production", &body);
        let who = json!({"item": {"id": 1, "who": {"other": "Sales"}}});
        assert_eq!(status(post(who.clone())).await, 403);
        assert_eq!(status(post(who).header(app_key::HEADER, KEY)).await, 204);
        let undated = json!({"item": {"id": 1, "state": "done", "release": null}});
        assert_eq!(status(post(undated).header(app_key::HEADER, KEY)).await, 204);
        let release = json!({"release": {"id": 1, "name": "Winter", "date": "2999-01-21"}});
        assert_eq!(status(post(release).header(app_key::HEADER, KEY)).await, 204);
        assert_eq!(status(post(json!({"item": {"id": 9, "state": "done"}})).header(app_key::HEADER, KEY)).await, 422);
        let production = &fixture.list("/api/board").await["production"];
        assert_eq!(production["releases"][0]["date"], "2999-01-21");
        let item = &production["items"][0];
        assert_eq!((&item["who"]["other"], &item["state"]), (&json!("Sales"), &json!("done")));
        assert_eq!((&item["release"], &item["text"]), (&Value::Null, &json!("Merge the API")));
    }

    #[tokio::test]
    async fn reach_needs_the_key() {
        let fixture = Fixture::new().await;
        add_pulls(&fixture);
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        assert_eq!(status(send(&fixture, "/api/reach", &reach("merge"))).await, 403);
        assert_eq!(status(send(&fixture, "/api/reach", &reach("merge")).header(app_key::HEADER, KEY_HASH)).await, 403);
        assert_eq!(reaches(&fixture.list("/api/board").await), ["pull", "pull"]);
    }

    #[tokio::test]
    async fn only_the_app_allows_files_outside_of_the_folders() {
        let fixture = Fixture::new().await;
        add_pulls(&fixture);
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        let reason = LastReason::Outside { paths: vec!["a".into(), "b".into()], added: vec![], beyond: Step::Merge };
        let pull = PullKey { repo: "acme/app".into(), number: 1 };
        fixture.state.ledger.lock().unwrap().set_last(&pull, &LastStep::at_the_pull(reason)).unwrap();
        let body = |paths: Value| json!({"pulls": [], "outside": {"repo": "acme/app", "number": 1, "paths": paths}});
        let post = |paths: Value| send(&fixture, "/api/reach", &body(paths));
        let shown = async || {
            let pull = fixture.list("/api/board").await["works"][0]["pulls"][0].take();
            (pull["last"].clone(), pull["reach"].clone(), pull["allowed_paths"].clone())
        };
        let before = (json!("pull"), json!("pull"), json!([]));
        assert_eq!(status(post(json!(["a", "b"]))).await, 403);
        assert_eq!(status(post(json!(["a", "b"])).header(app_key::HEADER, KEY_HASH)).await, 403);
        assert_eq!(status(post(json!(["a"])).header(app_key::HEADER, KEY)).await, 422);
        assert_eq!(shown().await, before);
        assert_eq!(status(post(json!(["a", "b"])).header(app_key::HEADER, KEY)).await, 204);
        assert_eq!(shown().await, (json!("merge"), json!("pull"), json!(["a", "b"])));
        assert_eq!(status(post(Value::Null)).await, 403);
        assert_eq!(status(post(Value::Null).header(app_key::HEADER, KEY)).await, 204);
        assert_eq!(shown().await, before);
    }

    #[tokio::test]
    async fn only_the_app_chooses_how_far_new_works_go() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        let post = || send(&fixture, "/api/reach", &json!({ "pulls": [], "first": "dev" }));
        let chosen = async || fixture.list("/api/board").await["first_reach"].clone();
        assert_eq!(status(post()).await, 403);
        assert_eq!(chosen().await, "qa");
        assert_eq!(status(post().header(app_key::HEADER, KEY)).await, 204);
        assert_eq!(chosen().await, "dev");
    }

    #[tokio::test]
    async fn settings_of_the_repository_show_with_the_range() {
        let mut fixture = Fixture::new().await;
        fixture.state.repository_stops = Arc::new(stops("acme/infra", Step::Merge));
        let folder = folder_of("https://github.com/acme/infra");
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let project = ledger.add_project("Exports", "Everyone", &[], Author::User, 1).unwrap();
            let plan = BuildPlan { cwd: folder.path().to_str().unwrap().into() };
            ledger.start_unasked_build(project, &plan, "Decided", 2).unwrap();
        }
        let sent = notices(&fixture, 3);
        assert_eq!(sent[0].title, "実装を始めた（マージまで） Exports");
        assert!(sent[0].body.contains("acme/infra") && sent[0].body.contains("QA 確認まで"), "{}", sent[0].body);
        let Json(board) = show_board(State(fixture.state.clone())).await.unwrap_or_else(|_| panic!("no board"));
        assert_eq!(board.repository_stops, [RepositoryStop { work: 1, repo: "acme/infra".into(), reach: Step::Merge }]);
    }

    #[tokio::test]
    async fn only_the_app_chooses_how_far_a_project_goes() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        let project = {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            ledger.add_project("Exports", "Everyone", &[], Author::User, 1).unwrap()
        };
        let post = |reach: Value| {
            send(&fixture, "/api/reach", &json!({ "pulls": [], "work": { "id": project, "reach": reach } }))
        };
        let shown = async || fixture.list("/api/board").await["works"][0]["about"]["range"]["reach"].clone();
        assert_eq!(status(post(json!("pull"))).await, 403);
        assert_eq!(shown().await, "qa");
        assert_eq!(status(post(json!("pull")).header(app_key::HEADER, KEY)).await, 204);
        assert_eq!(shown().await, "pull");
        assert_eq!(status(post(Value::Null).header(app_key::HEADER, KEY)).await, 422, "no agent made it shorter");
    }

    #[tokio::test]
    async fn reach_changes_all_or_nothing() {
        let fixture = Fixture::new().await;
        add_pulls(&fixture);
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        let post = |step: &str| send(&fixture, "/api/reach", &reach(step)).header(app_key::HEADER, KEY);
        assert_eq!(status(post("qa")).await, 422);
        assert_eq!(reaches(&fixture.list("/api/board").await), ["pull", "pull"]);
        assert_eq!(status(post("merge")).await, 204);
        assert_eq!(reaches(&fixture.list("/api/board").await), ["merge", "merge"]);
    }

    #[tokio::test]
    async fn end_of_a_task_needs_the_key() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let build = ledger.add_build("Filter", "Everyone", &[], Step::Qa, Author::User, 1).unwrap();
            let new = crate::projects::NewTask { title: "Compare".into(), paths: Some(vec![]), ..Default::default() };
            ledger.add_task(build, &new, 1).unwrap();
        }
        let send_task =
            |reach: Value| send(&fixture, "/api/reach", &json!({"pulls": [], "task": {"id": 1, "reach": reach}}));
        let shown = async || fixture.list("/api/board").await["works"][0]["about"]["tasks"][0]["reach"].clone();
        assert_eq!(status(send_task(json!("merge"))).await, 403);
        assert_eq!(shown().await, Value::Null);
        assert_eq!(status(send_task(json!("merge")).header(app_key::HEADER, KEY)).await, 204);
        assert_eq!(shown().await, "merge");
        assert_eq!(status(send_task(Value::Null).header(app_key::HEADER, KEY)).await, 204);
        assert_eq!(shown().await, Value::Null);
    }

    /// Notices that go to an app at `now`.
    fn notices(fixture: &Fixture, now: i64) -> Vec<NoticeBody> {
        fixture.state.app_clients.store(1, Ordering::SeqCst);
        let mut pushes = fixture.state.pushes.subscribe();
        send_notices(&fixture.state, &mut Outages::default(), now).unwrap();
        std::iter::from_fn(|| pushes.try_recv().ok())
            .filter_map(|push| if let Push::Notice(notice) = push { Some(notice) } else { None })
            .collect()
    }

    #[tokio::test]
    async fn question_notifies_once_after_ten_seconds() {
        let fixture = Fixture::new().await;
        let question = ask(&fixture);
        assert_eq!(notices(&fixture, 10_000), []);
        let sent = notices(&fixture, 10_001);
        assert_eq!(
            (sent[0].title.as_str(), sent[0].body.as_str(), sent[0].item_key.as_deref()),
            ("回答待ち Label", "Which order?", Some(format!("question:{question}").as_str()))
        );
        assert_eq!(notices(&fixture, 900_000), []);
    }

    #[tokio::test]
    async fn question_answered_in_time_stays_quiet() {
        let fixture = Fixture::new().await;
        let question = ask(&fixture);
        let answer = serde_json::from_value(json!({"prompts": [{"choices": ["Updated"]}]})).unwrap();
        fixture.state.ledger.lock().unwrap().answer(question, &answer, 2).unwrap().unwrap();
        assert_eq!(notices(&fixture, 20_000), []);
    }

    #[tokio::test]
    async fn several_late_questions_send_one_notice() {
        let fixture = Fixture::new().await;
        let first = ask(&fixture);
        let content = fixture.state.ledger.lock().unwrap().question(first).unwrap().unwrap().content;
        fixture.state.ledger.lock().unwrap().ask(1, &content, None, 1).unwrap();
        let sent = notices(&fixture, 900_000);
        assert_eq!((sent.len(), sent[0].title.as_str()), (1, "回答待ち 2 件"));
        assert_eq!(sent[0].questions, [first, first + 1], "it goes away with the last answer");
        assert_eq!(fixture.list("/api/state").await["open_questions"], json!([first, first + 1]));
        assert_eq!(notices(&fixture, 900_001), []);
    }

    /// Adds an agent, and what it answers to the user at `now`.
    fn reply(fixture: &Fixture, work: i64, text: &str, now: i64) {
        let mut ledger = fixture.state.ledger.lock().unwrap();
        ledger.instruct(work, "Sort", &[], &format!("{work}:{now}"), now).unwrap().unwrap();
        let instruction = ledger.told().unwrap()[0].id;
        let session = ledger.sessions().unwrap().into_iter().find(|session| session.work == work).unwrap().id;
        ledger
            .say(
                session,
                instruction,
                &NewReply { text, panels: &[], documents: &[], question: None, thread_title: None, range_card: None },
                now,
            )
            .unwrap();
    }

    #[tokio::test]
    async fn replies_of_an_agent_notify_together_and_open_the_conversation() {
        let fixture = Fixture::new().await;
        let work = add_work(&fixture, "block:1");
        reply(&fixture, work, "I look at it", 1);
        assert_eq!(notices(&fixture, 10_000), []);
        reply(&fixture, work, "Done", 9_000);
        let sent = notices(&fixture, 10_001);
        let ids = fixture.state.ledger.lock().unwrap().unseen_reply_ids().unwrap();
        let expected = NoticeBody {
            title: "返事 Label".into(),
            body: "Done".into(),
            item_key: Some(format!("work:{work}:replies")),
            replies: ids.clone(),
            page: Some(format!("/projects/{work}#talk")),
            ..NoticeBody::default()
        };
        assert_eq!((sent, ids.len()), (vec![expected], 2));
        assert_eq!(notices(&fixture, 900_000), []);
        assert_eq!(fixture.list("/api/state").await["unseen_replies"], json!(ids));
        for topic in fixture.list(&format!("/api/topics?work={work}")).await.as_array().unwrap() {
            let seen = json!({ "topic": topic["id"], "last": ids[1] });
            assert_eq!(status(send(&fixture, "/api/replies/seen", &seen)).await, 204);
        }
        assert_eq!(fixture.list("/api/state").await["unseen_replies"], json!([]), "the app takes the notice away");
    }

    #[tokio::test]
    async fn reply_seen_in_time_stays_quiet() {
        let fixture = Fixture::new().await;
        let work = add_work(&fixture, "block:1");
        reply(&fixture, work, "Done", 1);
        fixture.state.ledger.lock().unwrap().mark_replies_seen(1, 99, 2).unwrap();
        assert_eq!(notices(&fixture, 20_000), []);
    }

    #[tokio::test]
    async fn late_replies_of_several_agents_send_one_notice() {
        let fixture = Fixture::new().await;
        let first = add_work(&fixture, "block:1");
        let concierge = {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let concierge = ledger.start_concierge(1).unwrap();
            ledger.add_session(concierge, std::path::Path::new("/tmp"), 1).unwrap();
            concierge
        };
        for work in [first, concierge] {
            reply(&fixture, work, "Done", 2);
        }
        let sent = notices(&fixture, 900_000);
        assert_eq!((sent.len(), sent[0].title.as_str(), sent[0].page.as_deref()), (1, "新しい返事 2 件", Some("/")));
        assert_eq!(sent[0].replies.len(), 2);
        reply(&fixture, concierge, "And this", 900_000);
        assert_eq!(notices(&fixture, 910_000)[0].page.as_deref(), Some("/#talk-3"));
    }

    #[tokio::test]
    async fn action_that_blocks_work_notifies_by_itself_and_without_its_steps() {
        let fixture = Fixture::new().await;
        let first = ask(&fixture);
        let content = fixture.state.ledger.lock().unwrap().question(first).unwrap().unwrap().content;
        let action = json!({"kind": "login", "service": "gcloud", "steps": "Run `gcloud auth login`"});
        let login = NewQuestion {
            action: serde_json::from_value(action).unwrap(),
            ..content.clone().blocking("The check of dev")
        };
        for content in [&content, &login] {
            fixture.state.ledger.lock().unwrap().ask(1, content, None, 1).unwrap();
        }
        let sent = notices(&fixture, 900_000);
        assert_eq!(sent.iter().map(|notice| notice.is_urgent).collect::<Vec<_>>(), [true, false]);
        assert_eq!(sent[0].questions, [first + 2]);
        let sent: Vec<_> = sent.iter().map(|notice| (notice.title.as_str(), notice.body.as_str())).collect();
        assert_eq!(
            sent,
            [("先に対応 Label", "The check of dev"), ("回答待ち 2 件", "エージェントが答えを待っています")]
        );
        assert_eq!(notices(&fixture, 900_001), []);
    }

    #[tokio::test]
    async fn login_that_names_nothing_is_urgent_as_well() {
        let fixture = Fixture::new().await;
        add_work(&fixture, "block:1");
        let login = NewQuestion { blocks: None, ..crate::questions::tests::login("me@example.com") };
        fixture.state.ledger.lock().unwrap().ask(1, &login, None, 1).unwrap();
        let sent = notices(&fixture, 20_000).remove(0);
        assert_eq!((sent.title, sent.body, sent.is_urgent), ("先に対応 Label".into(), login.title, true));
        assert_eq!(notices(&fixture, 20_001), []);
    }

    #[tokio::test]
    async fn command_is_not_in_the_notice() {
        let fixture = Fixture::new().await;
        add_work(&fixture, "block:1");
        let input = serde_json::from_str(include_str!("../tests/fixtures/hooks/permission.json")).unwrap();
        let prompt = crate::hold::question(&input).unwrap();
        fixture.state.ledger.lock().unwrap().hold(1, &prompt, 1).unwrap();
        let sent = notices(&fixture, 20_000).remove(0);
        assert_eq!((sent.title.as_str(), sent.body.as_str()), ("許可待ち Label", "Bash を実行してよいですか"));
    }

    #[tokio::test]
    async fn unresponsive_agent_notifies_again_after_recovering() {
        let fixture = Fixture::new().await;
        let work = add_work(&fixture, "block:1");
        for _ in 0..2 {
            fixture.state.ledger.lock().unwrap().mark_unresponsive(1).unwrap();
            assert_eq!(notices(&fixture, 1)[0].item_key, Some(format!("work:{work}")));
            fixture.state.ledger.lock().unwrap().mark_unresponsive(1).unwrap();
            assert_eq!(notices(&fixture, 2), []);
            fixture.state.ledger.lock().unwrap().start_waiting(1, 3).unwrap();
        }
    }

    #[tokio::test]
    async fn notice_says_which_error_stopped_the_agent() {
        let fixture = Fixture::new().await;
        add_work(&fixture, "block:1");
        for (error, part) in
            [("billing_error", "支払い"), ("authentication_failed", "ログイン"), ("<b>new", "続けても直らない")]
        {
            let hear = |input: Value| fixture.state.ledger.lock().unwrap().hear_of_turn(1, &input, 1).unwrap();
            hear(json!({ "hook_event_name": "StopFailure", "error": error }));
            let [notice] = &notices(&fixture, 1)[..] else { panic!("one notice") };
            assert!(notice.title.starts_with("エージェントがエラーで止まった"), "{}", notice.title);
            assert!(notice.body.contains(part) && !notice.body.contains("<b>"), "{}", notice.body);
            hear(json!({ "hook_event_name": "UserPromptSubmit" }));
            hear(json!({ "hook_event_name": "PostToolUse" }));
        }
    }

    /// Stops the agents with these numbers at a window that ends in an hour.
    fn stop_at_limit(fixture: &Fixture, sessions: &[i64], now: i64) {
        let mut ledger = fixture.state.ledger.lock().unwrap();
        for &session in sessions {
            crate::limit_waits::hear(&ledger.connection, session, Some(now + 3_600_000)).unwrap();
            let input = json!({ "hook_event_name": "StopFailure", "error": "rate_limit" });
            ledger.hear_of_turn(session, &input, now).unwrap();
        }
    }

    #[tokio::test]
    async fn agents_that_wait_for_a_limit_notify_once_and_together() {
        let now = now_ms();
        let fixture = Fixture::new().await;
        add_work(&fixture, "block:1");
        stop_at_limit(&fixture, &[1], now);
        assert_eq!(notices(&fixture, now + 1_000), [], "others may stop as well");
        let [notice] = &notices(&fixture, now + 60_000)[..] else { panic!("one notice") };
        assert_eq!(notice.title, "Claude の上限で待っている Label");
        assert!(notice.body.ends_with(" に自動で続けます") && notice.body.contains(':'), "{}", notice.body);
        assert_eq!(notice.item_key.as_deref(), Some("work:1"));
        assert_eq!(notices(&fixture, now + 120_000), []);
        let limit = &fixture.list("/api/board").await["works"][0]["session"]["limit"];
        assert_eq!(limit, &json!({ "goes_on_at": now + 3_900_000, "is_cancelled": false }));

        let fixture = Fixture::new().await;
        for name in ["Exports", "Quotes"] {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let work = ledger.add_work(name, 1).unwrap();
            ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        }
        stop_at_limit(&fixture, &[1, 2], now);
        // The window itself is known to be used up, which the same notice tells.
        fixture
            .state
            .ledger
            .lock()
            .unwrap()
            .connection
            .execute(
                "INSERT INTO limits (name, used, resets_at, at) VALUES ('five_hour', 100, ?1, ?2)",
                [now + 3_600_000, now],
            )
            .unwrap();
        let [notice] = &notices(&fixture, now + 60_000)[..] else { panic!("one notice") };
        assert_eq!(notice.title, "Claude の上限で待っているエージェント 2 体");
        assert!(notice.body.ends_with(" に自動で続けます: Exports、Quotes"), "{}", notice.body);
        assert_eq!(notice.page.as_deref(), Some("/"));
        assert_eq!(notices(&fixture, now + 120_000), []);
    }

    #[tokio::test]
    async fn limit_without_a_time_asks_the_user_to_write() {
        let fixture = Fixture::new().await;
        add_work(&fixture, "block:1");
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let input = json!({ "hook_event_name": "StopFailure", "error": "rate_limit" });
            ledger.hear_of_turn(1, &input, 1).unwrap();
            ledger.mark_unresponsive(1).unwrap();
        }
        let [notice] = &notices(&fixture, 100_000)[..] else { panic!("one notice") };
        assert_eq!(notice.title, "エージェントがエラーで止まった Label");
        assert!(notice.body.contains("続けるように書いてください"), "{}", notice.body);
        assert_eq!(notices(&fixture, 200_000), []);
    }

    #[tokio::test]
    async fn build_that_started_without_a_question_notifies_once() {
        let fixture = Fixture::new().await;
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let project = ledger.add_project("Exports", "Everyone", &[], Author::User, 1).unwrap();
            let plan = BuildPlan { cwd: "/tmp".into() };
            ledger.start_unasked_build(project, &plan, "All is decided.", 2).unwrap();
        }
        let sent = notices(&fixture, 3);
        assert_eq!(
            sent.iter().map(|notice| (notice.title.as_str(), notice.body.as_str())).collect::<Vec<_>>(),
            [("実装を始めた（QA 確認まで） Exports", "自動で進む範囲は、案件の画面で変えられる")]
        );
        assert_eq!(notices(&fixture, 900_000), []);
        assert_eq!(fixture.list("/api/board").await["questions"], json!([]));
    }

    #[tokio::test]
    async fn page_finds_words_and_shows_a_question_that_left_the_lists() {
        let fixture = Fixture::new().await;
        let question = {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let work = ledger.add_work("Label", 1).unwrap();
            let question = ledger.ask(work, &crate::questions::tests::sorting(), None, 1).unwrap().unwrap();
            let answer = crate::questions::PromptAnswer { choices: vec!["Created".into()], text: String::new() };
            ledger.answer(question, &Answer::Prompts(vec![answer]), 2).unwrap().unwrap();
            question
        };
        let found = fixture.list("/api/search?words=which%20CREATED&kind=question&work=1&limit=5").await;
        assert_eq!((&found["count"], &found["hits"][0]["page"]), (&json!(1), &json!(format!("/questions/{question}"))));
        assert_eq!(fixture.list("/api/search?words=which&kind=task&limit=5").await["count"], 0);
        assert_eq!(fixture.list(&format!("/api/questions/{question}")).await["title"], "Which order?");
        assert_eq!(fixture.get("/api/questions/99").send().await.unwrap().status(), StatusCode::NOT_FOUND);
        for page in ["/search?words=x", "/questions/1"] {
            assert!(fixture.get(page).send().await.unwrap().status().is_success());
        }
    }

    #[tokio::test]
    async fn near_release_notifies_once_and_leads_to_what_is_left() {
        let fixture = Fixture::new().await;
        /// 2027-01-18 12:00 UTC, which is that day after 9:00 in every zone from -3 to +11.
        const NOON: i64 = 1_800_273_600_000;
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let work = ledger.add_work("Exports", 1).unwrap();
            ledger.add_release("冬の改修", "2027-01-20", None, Some("20 日に出す"), 1).unwrap();
            let new = json!({"text": "Merge the API", "time": "before", "who": "unknown"});
            ledger.add_item(work, serde_json::from_value(new).unwrap(), 1).unwrap();
        }
        let sent = notices(&fixture, NOON);
        assert_eq!(
            sent.iter().map(|notice| (notice.title.as_str(), notice.page.as_deref())).collect::<Vec<_>>(),
            [("冬の改修まで あと 2 日。残り 1 件", Some("/production"))]
        );
        assert_eq!(notices(&fixture, NOON), []);
    }

    #[tokio::test]
    async fn high_limit_notifies_once_and_leads_to_the_usage() {
        let fixture = Fixture::new().await;
        fixture.state.ledger.lock().unwrap().make_up_limits(now_ms(), 86).unwrap();
        let sent = notices(&fixture, now_ms());
        assert_eq!(
            sent.iter().map(|notice| (notice.title.as_str(), notice.page.as_deref())).collect::<Vec<_>>(),
            [("Claude の7 日の枠を 86% 使った", Some("/usage"))]
        );
        assert_eq!(notices(&fixture, now_ms()), []);
        assert_eq!(fixture.list("/api/board").await["limits"][1]["used"], 86.0);
    }

    #[tokio::test]
    async fn end_of_a_work_notifies_once_and_counts_as_no_question() {
        let fixture = Fixture::new().await;
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let pull = crate::ledger::tests::pull(1);
            ledger.register("Label", &[NewPull::new(pull.clone(), None)], 1).unwrap();
            ledger.set_done(&pull, Step::Merge).unwrap();
            let merged = crate::ledger::tests::status("a", &[]);
            ledger.save_status(&pull, &merged, &[], 2).unwrap();
        }
        let sent = notices(&fixture, 3);
        assert_eq!(
            (sent[0].title.as_str(), sent[0].body.as_str()),
            (
                "マージまでで止まっている Label",
                "PR は、マージまでで止まっています。まだしていないこと: dev の確認、QA の確認"
            )
        );
        assert_eq!(sent[0].page, None, "a click shows the list, where its row has the buttons");
        assert_eq!(notices(&fixture, 900_000), []);
        assert_eq!(fixture.list("/api/board").await["attention"], 0);
        let said = |finish: &Finish| {
            let NoticeBody { title, body, .. } = finish_body(1, "Label", finish, None);
            (title, body)
        };
        let of = |title: &str, body: &str| (title.to_string(), body.to_string());
        let all = Finish { count: 2, stopped: 0, stopped_at: None, left: vec![], unseen: vec![] };
        assert_eq!(said(&all), of("完了 Label", "PR 2 件は、すべて終わりました"));
        let unseen = Finish { unseen: vec![Step::Qa], ..all.clone() };
        let text = "PR 2 件は、範囲の終わりまで進みました。環境では確かめていない段階: QA";
        assert_eq!(said(&unseen), of("完了 Label", text));
        let one =
            Finish { stopped: 1, stopped_at: Some(Step::Dev), left: vec![Left::Qa], unseen: vec![Step::Dev], ..all };
        let text = "PR 2 件のうち 1 件は、dev 確認までで止まっています。環境では確かめていない段階: dev。まだしていないこと: QA の確認";
        assert_eq!(said(&one), of("dev 確認までで止まっている Label", text));
        let differently = Finish { stopped: 2, stopped_at: None, unseen: vec![], ..one };
        assert_eq!(said(&differently).0, "それぞれの範囲で止まっている Label");
    }

    #[tokio::test]
    async fn outage_waits_for_an_app() {
        let fixture = Fixture::new().await;
        fixture.github.send_replace(true);
        let mut outages = Outages::default();
        for second in 0..400 {
            send_notices(&fixture.state, &mut outages, second * 1_000).unwrap();
        }
        fixture.state.app_clients.store(1, Ordering::SeqCst);
        let mut pushes = fixture.state.pushes.subscribe();
        send_notices(&fixture.state, &mut outages, 400_000).unwrap();
        send_notices(&fixture.state, &mut outages, 401_000).unwrap();
        let Ok(Push::Notice(notice)) = pushes.try_recv() else { panic!("no notice") };
        assert_eq!(notice.item_key.as_deref(), Some("service:github"));
        assert!(pushes.try_recv().is_err());
    }

    #[tokio::test]
    async fn slack_that_is_not_used_is_no_outage_but_one_without_tokens_is() {
        for (connection, is_outage) in
            [(ConnectionState::Off, false), (ConnectionState::AuthFailed("no token".into()), true)]
        {
            let fixture = Fixture::new().await;
            fixture.slack.send_replace(connection.clone());
            fixture.state.app_clients.store(1, Ordering::SeqCst);
            let mut pushes = fixture.state.pushes.subscribe();
            let mut outages = Outages::default();
            for second in 0..400 {
                send_notices(&fixture.state, &mut outages, second * 1_000).unwrap();
            }
            let notice = pushes.try_recv().ok();
            let key = match notice {
                Some(Push::Notice(notice)) => notice.item_key,
                _ => None,
            };
            assert_eq!(key.as_deref(), is_outage.then_some("service:slack"), "{connection:?}");
        }
    }

    /// Holds a permission prompt of the main conversation. `script` stands in for `rex`.
    async fn prompt_with(script: &str) -> (Fixture, i64) {
        let mut fixture = Fixture::new().await;
        let rex = fixture.directory.path().join("rex");
        write_program(&rex, &format!("#!/bin/sh\n{script}\n"));
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        fixture.state.terminal = Some(Chosen::Rex(Rex { path: rex }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        fixture.url = format!("http://{}", listener.local_addr().unwrap());
        let app = router(fixture.state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        add_work(&fixture, "block:1");
        let input = serde_json::from_str(include_str!("../tests/fixtures/hooks/permission.json")).unwrap();
        let prompt = crate::hold::question(&input).unwrap();
        let question = fixture.state.ledger.lock().unwrap().hold(1, &prompt, now_ms()).unwrap();
        (fixture, question)
    }

    fn capture(screen: &str) -> String {
        format!("[ $1 = capture ] && cat {}/tests/fixtures/screens/{screen}.vt; true", env!("CARGO_MANIFEST_DIR"))
    }

    fn allow(fixture: &Fixture, question: i64) -> RequestBuilder {
        let body = json!({"question": question, "seen": [question], "answer": "allow"});
        send(fixture, "/api/questions/answer", &body).header(app_key::HEADER, KEY)
    }

    #[tokio::test]
    async fn answer_counts_only_after_the_hook_took_it() {
        let (fixture, question) = prompt_with(&capture("permission")).await;
        assert_eq!(status(allow(&fixture, question)).await, 409);
        assert_eq!(fixture.list("/api/board").await["questions"][0]["state"], "open");
        let hook = async {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let held = fixture.state.ledger.lock().unwrap().held_answer(question, now_ms()).unwrap();
                if held.0 == QuestionState::Answered {
                    return;
                }
            }
        };
        let (answered, ()) = tokio::join!(status(allow(&fixture, question)), hook);
        assert_eq!(answered, 204);
        assert_eq!(fixture.list("/api/board").await["questions"][0]["state"], "answered");
    }

    #[tokio::test]
    async fn pull_moves_only_while_github_can_be_read() {
        let mut fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        let gh = fixture.directory.path().join("gh");
        let config = crate::config::Config { gh_path: gh.clone(), ..crate::config::tests::config() };
        fixture.state.lookout = Arc::new(Lookout::new(config.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        fixture.url = format!("http://{}", listener.local_addr().unwrap());
        let app = router(fixture.state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let work = add_work(&fixture, "block:1");
        let status = crate::ledger::PullStatus { title: "Fix".into(), head: "a".into(), ..Default::default() };
        let ask = |number: u32| {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            let pull: PullKey = format!("acme/app#{number}").parse().unwrap();
            ledger.register("Old list", &[crate::delivery::NewPull::new(pull.clone(), None)], 1).unwrap();
            let look = crate::moving::Look::new(pull, status.clone(), &config);
            ledger.ask_to_move(1, &look, "Because", 2).unwrap()
        };
        let answer = |question: i64, answer: Value| {
            let body = json!({"question": question, "seen": [question], "answer": {"prompts": [answer]}});
            send(&fixture, "/api/questions/answer", &body).header(app_key::HEADER, KEY)
        };
        let owned = || {
            let board = fixture.state.ledger.lock().unwrap().board().unwrap();
            board.iter().find(|card| card.id == work).unwrap().pulls.len()
        };
        let (first, second, third) = (ask(2), ask(3), ask(4));
        write_program(&gh, "#!/bin/sh\nexit 1\n");
        let refused = answer(first, json!({"choices": ["移す"]})).send().await.unwrap();
        assert_eq!(refused.status(), 422);
        assert!(refused.text().await.unwrap().contains("いまは GitHub で"));
        assert_eq!(fixture.state.ledger.lock().unwrap().question(first).unwrap().unwrap().state, QuestionState::Open);
        assert_eq!(super::tests::status(answer(second, json!({"choices": ["今のままにする"]}))).await, 204);
        assert_eq!(super::tests::status(answer(third, json!({"choices": [], "text": "移していいよ"}))).await, 204);
        assert_eq!(owned(), 1);
        let read = r#"#!/bin/sh
echo '{"data":{"p0":{"pullRequest":{"title":"Fix","state":"OPEN","mergeable":"MERGEABLE","headRefOid":"a","viewerDidAuthor":true,"createdAt":"2001-01-01T00:00:00Z","baseRefName":"main","baseRepository":{"nameWithOwner":"acme/app","defaultBranchRef":{"name":"main"}},"files":{"pageInfo":{"hasNextPage":false},"nodes":[]},"commits":{"nodes":[]}}}}}'
"#;
        write_program(&gh, read);
        assert_eq!(super::tests::status(answer(first, json!({"choices": ["移す"]}))).await, 204);
        assert_eq!(owned(), 2);
        let questions = fixture.list("/api/board").await["questions"].take();
        let moved = questions.as_array().unwrap().iter().find(|question| question["id"] == first).unwrap();
        assert_eq!(moved["moving"]["outcome"]["is_moved"], true);
    }

    #[tokio::test]
    async fn prompt_that_left_the_screen_takes_no_answer() {
        let (fixture, question) = prompt_with(&capture("busy")).await;
        let refused = allow(&fixture, question).send().await.unwrap();
        assert_eq!(refused.status(), 409);
        assert!(refused.text().await.unwrap().contains("タブ"));
        assert_eq!(fixture.state.ledger.lock().unwrap().question(question).unwrap().unwrap().answer, None);
    }

    #[test]
    fn notice_about_a_folder_says_how_to_reach_a_tab_out_of_sight() {
        let body = |terminal: &Chosen| trust_body(Some(terminal), 1, "Exports", "/w/app").body;
        let rex = Chosen::Rex(Rex { path: "/usr/bin/false".into() });
        assert_eq!(body(&rex), "/w/app を信頼するかを、エージェントのタブで選んでください");
        let tmux = Chosen::Tmux(crate::tmux::Tmux::new("/usr/bin/false".into()));
        assert_eq!(
            body(&tmux),
            "/w/app を信頼するかを、画面の「tmux で開く」を押し、エージェントのタブで選んでください"
        );
    }

    #[tokio::test]
    async fn item_that_the_concierge_has_waits_for_its_notice() {
        const MINUTE: i64 = 60_000;
        let fixture = Fixture::new().await;
        fixture.state.app_clients.store(1, Ordering::SeqCst);
        let config = crate::config::tests::config();
        {
            let mut ledger = fixture.state.ledger.lock().unwrap();
            ledger.route(&config, 1).unwrap();
            ledger.start_concierge(1).unwrap();
        }
        fixture.record("a", "https://x.test");
        fixture.state.ledger.lock().unwrap().route(&config, 2_000).unwrap();
        let mut notices = fixture.state.pushes.subscribe();
        send_notices(&fixture.state, &mut Outages::default(), 5 * MINUTE).unwrap();
        assert!(notices.try_recv().is_err());
        send_notices(&fixture.state, &mut Outages::default(), 11 * MINUTE).unwrap();
        assert!(matches!(notices.try_recv(), Ok(Push::Notice(NoticeBody { item_key: Some(key), .. })) if key == "a"));
    }

    #[tokio::test]
    async fn only_the_app_ends_a_project_and_lets_it_go_on() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.state.key_file, KEY_HASH).unwrap();
        ask(&fixture);
        for path in ["/api/close", "/api/reopen", "/api/stop", "/api/resume"] {
            let body = json!({ "work": 1, "round": 1 });
            assert_eq!(status(send(&fixture, path, &body)).await, 403);
            assert_eq!(status(send(&fixture, path, &body).header(app_key::HEADER, KEY_HASH)).await, 403);
        }
        assert_eq!(fixture.list("/api/board").await["closed"], json!([]));
        fixture.state.ledger.lock().unwrap().set_block(1, "block:1", "session:1").unwrap();
        let post = |path: &str| send(&fixture, path, &json!({ "work": 1 })).header(app_key::HEADER, KEY);
        // The fixture has no Rex, so the tab stays.
        assert_eq!(status(post("/api/close")).await, 204);
        let board = fixture.list("/api/board").await;
        assert_eq!((&board["works"], &board["closed"][0]["is_tab_left"]), (&json!([]), &json!(true)));
        assert_eq!(fixture.list("/api/times?work=1").await["pulls"], json!([]));
        let records = fixture.list("/api/records?work=1").await;
        assert_eq!((&records["works"][0]["id"], &records["questions"][0]["state"]), (&json!(1), &json!("closed")));
        assert_eq!(status(post("/api/reopen")).await, 422);
        fixture.state.ledger.lock().unwrap().note_closed_tab(1, true).unwrap();
        assert_eq!(status(post("/api/reopen")).await, 204);
        assert_eq!(fixture.list("/api/board").await["works"][0]["id"], 1);
    }
}
