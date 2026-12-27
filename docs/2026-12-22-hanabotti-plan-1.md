# hanabotti 計画 1（受信・hook・Mac アプリ） Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Slack・GitHub・Linear・Claude Code の「自分が動くべきこと」を 1 つの一覧に集め、macOS の通知とメニューバーの件数で知らせる。

**Architecture:** Rust の実行ファイル 1 つが、常駐サービス（`serve`）と Claude Code の hook（`hook`）を兼ね、SQLite を介してつながる。項目の状態は、未解決のイベントから計算する。Swift アプリは画面を包み、サービスが決めた通知を表示するだけにする。

**Tech Stack:** Rust 2024 edition（tokio, tokio-tungstenite, reqwest, axum, rusqlite, serde, serde_json, toml, anyhow）、素の HTML/JS、Swift 6（AppKit, WebKit, UserNotifications, ServiceManagement）

**Spec:** `docs/2026-12-22-hanabotti-design.md`

**この計画に含めないもの:** 設計の「進める順序」4（progress-board の移行）と 5（CI の失敗）。計画 2 で扱う。

## Global Constraints

- `127.0.0.1:47822` だけで待ち受ける。
- DB は `~/Library/Application Support/hanabotti/hanabotti.db`。WAL、フォルダ 0700、ファイル 0600。
- 設定は `~/.config/hanabotti/config.toml`。
- トークンは Keychain だけに置く（service `hanabotti-app-token`, `hanabotti-user-token`）。ログ・DB・設定・エラー文に出さない。
- 本文は先頭 200 文字（バイトではなく文字）だけ保存する。
- Node、npm、外部 CDN、Slack 用の crate、Swift の外部ライブラリを使わない。
- 時刻は UTC の epoch ミリ秒（`i64`）で持つ。
- コードとスクリプトに絵文字を入れない。コミットは conventional commits、件名は小文字で 50 字以内。
- テストの文面に、実在の人名・社内の URL・顧客名を入れない。
- 各タスクのコミット前に `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` を通す。

## Review Focus

1. 日本語の本文が 200 文字を超える: 文字の途中で切って panic しない（Task 1）。
2. hook と `serve` が同時に書く: `database is locked` で記録を失わない（Task 1）。
3. スリープ後に websocket が切れたことに気づかない: 一定時間受信が無ければつなぎ直す（Task 4）。
4. 再送と履歴からの補完で同じメッセージが届く: 1 件だけになり、済みにしたものが復活しない（Task 1, 5）。
5. GitHub の文面が変わり、URL も動詞も読めない: 捨てずに「未分類」の参考として残す（Task 3）。

## File Structure

| ファイル | 責務 |
| --- | --- |
| `src/main.rs` | サブコマンドの振り分け |
| `src/config.rs` | 設定・パス・Keychain の読み取り |
| `src/store.rs` | SQLite。イベントの記録、解決、一覧 |
| `src/classify.rs` + `src/classify/{github,linear,slack}.rs` | メッセージ → `Action`。副作用なし |
| `src/slack.rs` + `src/slack/{api,socket,catchup}.rs` | Slack との通信 |
| `src/hook.rs` | Claude Code の hook の JSON → `Action` |
| `src/notifier.rs` | いつ何を通知するかの判断 |
| `src/server.rs`, `src/opener.rs`, `web/` | 画面、API、「開く」 |
| `app/` | Swift アプリ |
| `packaging/` | launchd の plist、インストール用スクリプト |

---

### Task 1: 保存層

**Files:** Create `Cargo.toml`, `.gitignore`, `src/main.rs`, `src/config.rs`, `src/store.rs`。Test: `src/store.rs` 内。

**Interfaces — Produces:**

```rust
pub enum Level { Info, Attention }              // Ord: Info < Attention
pub enum Source { Github, Linear, Slack, Claude }
pub struct NewEvent {
    pub source_id: String,   // 一意。例 "slack:D1:1797926785.830279"
    pub item_key: String, pub source: Source, pub level: Level,
    pub kind: String,        // "review_request", "comment", "permission:Bash" など
    pub actor: String, pub title: String, pub summary: String,
    pub target: String,      // https URL または "block:..."
    pub occurred_at: i64, pub unclassified: bool,
}
pub enum Action {
    Ignore,
    Record(NewEvent),
    ResolveEvent { source_id: String },
    ResolveItem { item_key: String, kind_prefix: Option<String>, until: i64 },
    LowerToInfo { item_key: String, actor: String, since: i64 },
}
pub struct Item { pub key: String, pub source: Source, pub level: Level, pub title: String,
    pub summary: String, pub actor: String, pub target: String, pub open_events: i64,
    pub occurred_at: i64, pub attention_at: Option<i64>, pub notified_at: Option<i64>,
    pub done: bool, pub unclassified: bool }
impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Store>;
    pub fn apply(&mut self, action: &Action, now: i64) -> anyhow::Result<()>;
    pub fn apply_with_cursor(&mut self, action: &Action, channel: &str, ts: &str, now: i64) -> anyhow::Result<()>;
    pub fn items(&self, include_done: bool) -> anyhow::Result<Vec<Item>>;
    pub fn mark_done(&mut self, item_key: &str, now: i64) -> anyhow::Result<()>;
    pub fn mark_notified(&mut self, item_keys: &[String], now: i64) -> anyhow::Result<()>;
    pub fn open_events(&self, kind: &str) -> anyhow::Result<Vec<String>>;   // source_id
    pub fn has_open_events(&self, item_key: &str) -> anyhow::Result<bool>;
    pub fn cursor(&self, channel: &str) -> anyhow::Result<Option<String>>;
    pub fn purge(&mut self, now: i64) -> anyhow::Result<()>;
    pub fn data_version(&self) -> anyhow::Result<i64>;                      // PRAGMA data_version
}
```

テーブルは `events`（`source_id` UNIQUE、`resolved_at` を持つ）、`items`（`key`, `notified_at`）、`cursors`。項目のレベルは未解決イベントの最大値、`done` は未解決イベントが 0 件であること。表示する文面は最新の未解決イベントから取る。

`Record` が既存の `source_id` に当たったら文面とレベルだけ更新し、`resolved_at` は変えない。`busy_timeout` は 5000 ms。

- [ ] **Step 1: 失敗するテストを書く**（`e(id, key, level, at)` は `NewEvent` を作るテスト用関数）

```rust
#[test] fn item_level_is_the_highest_open_event() {
    // attention のあとに info を記録
    assert_eq!(item.level, Level::Attention); assert_eq!(item.open_events, 2);
}
#[test] fn info_reopens_a_done_item_as_info() {
    // attention を記録 → mark_done → info を記録
    assert!(!item.done); assert_eq!(item.level, Level::Info); assert_eq!(item.attention_at, None);
}
#[test] fn redelivery_does_not_reopen_a_done_item() {
    // 同じ source_id を 2 回 Record。間に mark_done
    assert!(item.done); assert_eq!(event_count, 1);
}
#[test] fn resolve_event_leaves_other_events_open() { assert_eq!(item.open_events, 1); }
#[test] fn resolve_item_respects_kind_prefix_and_until() {
    // "permission:Bash"(t=10), "question"(t=10), "permission:Bash"(t=30)
    // ResolveItem { kind_prefix: Some("permission:"), until: 20 }
    assert_eq!(open_kinds, ["question", "permission:Bash"]);
}
#[test] fn lower_to_info_only_touches_the_same_actor_since() { assert_eq!(item.level, Level::Info); }
#[test] fn summary_is_cut_at_200_characters() {
    // "あ" x 300
    assert_eq!(item.summary.chars().count(), 200);
}
#[test] fn two_connections_can_write_concurrently() {
    // 2 スレッドが別の Store から 100 件ずつ記録
    assert_eq!(event_count, 200);
}
#[test] fn purge_closes_old_info_and_deletes_old_done() {
    // info は最後のイベントから 7 日で done、done は 30 日で削除。attention は残る
}
#[test] fn database_files_are_private() { assert_eq!(dir_mode & 0o777, 0o700); assert_eq!(file_mode & 0o777, 0o600); }
```

- [ ] **Step 2:** `cargo test store` → コンパイルエラーで FAIL
- [ ] **Step 3: `Store` を実装する**
- [ ] **Step 4:** `cargo test store` → PASS
- [ ] **Step 5:** `git commit -m "feat: add event store"`

### Task 2: Slack の API と権限

**Files:** Create `src/slack.rs`, `src/slack/api.rs`, `packaging/slack-manifest.json`, `tests/fixtures/{github,linear,slack}.json`。Modify `src/config.rs`, `src/main.rs`。

**Interfaces — Produces:**

```rust
pub struct Config { pub self_user_id: String, pub github_dm: String, pub linear_dm: String,
    pub ignored_actors: Vec<String>, pub ai_reviewers: Vec<String>, pub workspace_url: String }
pub fn keychain_token(service: &str) -> anyhow::Result<String>;
pub struct Message { pub channel: String, pub channel_type: String, pub ts: String,
    pub thread_ts: Option<String>, pub user: Option<String>, pub bot_id: Option<String>,
    pub text: String,        // text, blocks, attachments の文字を改行でつないだもの
    pub struck: bool }       // text 全体が ~ で囲まれている
impl Message { pub fn from_json(channel: &str, channel_type: &str, value: &serde_json::Value) -> Option<Message>; }
impl SlackApi {
    pub async fn socket_url(&self) -> anyhow::Result<String>;
    pub async fn history(&self, channel: &str, oldest: &str) -> anyhow::Result<Vec<Message>>;
    pub async fn message(&self, channel: &str, ts: &str) -> anyhow::Result<Option<Message>>;
    pub async fn search(&self, query: &str) -> anyhow::Result<Vec<Message>>;
    pub async fn user_name(&self, user_id: &str) -> anyhow::Result<String>;   // メモリに保持
}
pub enum SlackError { Auth(String), Other(String) }  // invalid_auth, token_revoked, missing_scope は Auth
```

- [ ] **Step 1: 権限を追加する。** hanabotti の Slack アプリに、設計の「必要な Slack の権限」の User Token Scopes と user events を追加する。Bot 側の設定は変えない。再インストールの許可と、2 つのトークンの Keychain への登録はオーナーに頼む。
- [ ] **Step 2: 実物の形を採る。** `hanabotti slack dump <channel> <count>` で GitHub・Linear の DM を読み、設計の表の行ごとに 1 件を選ぶ。人名・URL・本文を架空のものに置き換えて fixture にする。構造は変えない。元の出力はリポジトリに置かない。
- [ ] **Step 3: 失敗するテストを書く**

```rust
#[test] fn text_includes_blocks_and_attachments() { /* Linear の状態変更の fixture */ assert!(m.text.contains("DEMO-1")); }
#[test] fn struck_message_is_detected() { assert!(m.struck); }
#[test] fn partly_struck_message_is_not_struck() { assert!(!m.struck); }
#[test] fn error_text_never_contains_a_token() { assert!(!format!("{error:?}").contains("xoxp-")); }
```

- [ ] **Step 4:** `cargo test slack` → FAIL
- [ ] **Step 5: 実装する。** HTTP 429 は `Retry-After` の秒数だけ待って 1 回再試行する。
- [ ] **Step 6:** `cargo test slack` → PASS
- [ ] **Step 7:** `git commit -m "feat: add slack api client"`

### Task 3: 仕分け

**Files:** Create `src/classify.rs`, `src/classify/{github,linear,slack}.rs`。Test: 各ファイル内。

**Interfaces — Consumes:** `Message`, `Config`（Task 2）、`Action`, `NewEvent`（Task 1）。
**Produces:** `pub fn classify(message: &Message, config: &Config, now: i64) -> Vec<Action>;`

`source_id` は `slack:<channel>:<ts>`。`item_key` は設計の「データ」の形。PR の番号は本文の最初の `https://github.com/<owner>/<repo>/pull/<n>`、issue は `linear.app/.../issue/<ID>/` から取る。GitHub の `target` はアンカー付きの URL、Slack の `target` は `<workspace_url>/archives/<channel>/p<ts から . を除いたもの>`。

- [ ] **Step 1: 失敗するテストを書く。** 設計の「仕分け」の GitHub・Linear・Slack の表の全行を、fixture を使った 1 行 1 ケースの表形式テストにする。加えて次を個別に書く。

```rust
#[test] fn double_space_in_your_review_is_normalized() { /* "requested your  review on" */ assert_eq!(level, Attention); }
#[test] fn personal_and_team_request_share_one_item() { assert_eq!(a.item_key, b.item_key); }
#[test] fn struck_review_request_resolves_that_event() { assert_eq!(actions, [Action::ResolveEvent { source_id }]); }
#[test] fn unknown_github_text_is_kept_as_unclassified() {
    // "something new happened"（URL なし）
    assert_eq!(event.level, Info); assert!(event.unclassified); assert_eq!(event.item_key, "slack:D_GITHUB:1.1");
}
#[test] fn linear_done_lowers_recent_comments_by_the_same_person() {
    assert!(actions.contains(&Action::LowerToInfo { item_key: "linear:DEMO-1".into(), actor, since: at - 60_000 }));
}
#[test] fn own_dm_resolves_the_conversation() { /* ResolveItem { item_key: "slack:D1", kind_prefix: None, until: at } */ }
#[test] fn channel_message_without_mention_is_ignored() { assert_eq!(actions, [Action::Ignore]); }
#[test] fn here_mention_is_info() { /* "<!here>" */ }
```

- [ ] **Step 2:** `cargo test classify` → FAIL
- [ ] **Step 3: 実装する**
- [ ] **Step 4:** `cargo test classify` → PASS
- [ ] **Step 5:** `git commit -m "feat: classify slack messages"`

### Task 4: websocket の受信

**Files:** Create `src/slack/socket.rs`。Test: 同ファイル内（ローカルの websocket サーバーを立てる）。

**Interfaces — Produces:**

```rust
pub enum ConnectionState { Connecting, Connected, AuthFailed(String) }
pub enum SocketEvent { Connected, Message(Message) }
pub trait SocketUrls { async fn next(&self) -> Result<String, SlackError>; }   // SlackApi が実装
/// handler が Ok を返してから ack を送る。
pub async fn run<U: SocketUrls, H: FnMut(SocketEvent) -> anyhow::Result<()>>(
    urls: U, handler: H, state: tokio::sync::watch::Sender<ConnectionState>, idle_limit: Duration);
```

`message_changed` は中の `message` を `Message` に直し、元の `ts` を使う。`message_deleted` などほかの `subtype` は ack だけ返す。`idle_limit` は本番で 60 秒とし、この間に ping を含めて何も届かなければつなぎ直す。再接続は 1, 2, 4 … 最大 60 秒の間隔。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[tokio::test] async fn acks_after_the_handler_succeeds() { assert_eq!(ack["envelope_id"], "e1"); }
#[tokio::test] async fn does_not_ack_when_the_handler_fails() {}
#[tokio::test] async fn opens_the_next_connection_before_closing_on_warning() {
    // {"type":"disconnect","reason":"warning"} を送る。2 本目の接続が、1 本目の切断より先に来る
}
#[tokio::test] async fn reconnects_when_nothing_arrives_within_idle_limit() { /* idle_limit = 200ms */ assert_eq!(connections, 2); }
#[tokio::test] async fn stops_retrying_on_auth_error() { assert!(matches!(state, ConnectionState::AuthFailed(_))); assert_eq!(url_requests, 1); }
#[tokio::test] async fn edited_message_keeps_the_original_ts() {}
```

- [ ] **Step 2:** `cargo test socket` → FAIL
- [ ] **Step 3: 実装する**
- [ ] **Step 4:** `cargo test socket` → PASS
- [ ] **Step 5:** `git commit -m "feat: receive slack events over socket mode"`

### Task 5: 取りこぼしの補完と `serve` の受信部分

**Files:** Create `src/slack/catchup.rs`, `src/serve.rs`。Modify `src/main.rs`。

**Interfaces — Consumes:** Task 1〜4。
**Produces:** `pub async fn catch_up<S: History>(api: &S, store: &Mutex<Store>, config: &Config, now: i64) -> anyhow::Result<()>;`（`History` は `history`, `message`, `search` を持つ trait。`SlackApi` が実装）、`hanabotti serve`

接続のたびに `catch_up` を呼ぶ。GitHub・Linear の DM は cursor から（無ければ 24 時間前から）`history`。人との DM は `is:dm after:<日付>`、メンションは `<@自分のID> after:<日付>` で `search`。`open_events("review_request")` は `message` で読み直して仕分けに通す。

- [ ] **Step 1: 失敗するテストを書く**（`History` の偽物を使う）

```rust
#[tokio::test] async fn first_run_reads_24_hours() { assert_eq!(requested_oldest, now_ts - 86_400); }
#[tokio::test] async fn later_run_starts_from_the_cursor() {}
#[tokio::test] async fn message_seen_live_and_in_history_is_stored_once() { assert_eq!(event_count, 1); }
#[tokio::test] async fn review_request_struck_while_offline_is_resolved() { assert!(item.done); }
#[tokio::test] async fn cursor_does_not_move_when_storing_fails() {}
```

- [ ] **Step 2:** `cargo test catchup` → FAIL
- [ ] **Step 3: 実装する**
- [ ] **Step 4:** `cargo test catchup` → PASS
- [ ] **Step 5: 実機で確かめる。** `hanabotti serve` を動かして GitHub の DM が DB に入ることを見る。止めて、次の DM が届いてから起動し、1 件だけ増えることを見る。
- [ ] **Step 6:** `git commit -m "feat: catch up on missed slack messages"`

### Task 6: 通知の判断

**Files:** Create `src/notifier.rs`。

**Interfaces — Produces:**

```rust
pub enum Notice { One(Item), Digest { count: usize, keys: Vec<String> } }
/// アプリが接続していないときは呼ばない。
pub fn due(items: &[Item], now: i64, app_connected_at: i64) -> Vec<Notice>;
```

待ち時間は Claude 10 秒、Linear 60 秒、ほか 0 秒。`attention_at` は、その項目の最新の未解決の要対応イベントの時刻。`attention_at > notified_at`（または未通知）で、前の通知から 5 分たったものを対象にする。`attention_at` がアプリの接続より前のものが 2 件以上あれば、1 件の `Digest` にまとめる。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test] fn claude_waits_ten_seconds() { assert!(due_at(9_999).is_empty()); assert_eq!(due_at(10_000).len(), 1); }
#[test] fn linear_waits_sixty_seconds() {}
#[test] fn github_is_immediate() {}
#[test] fn info_and_done_never_notify() {}
#[test] fn same_item_notifies_at_most_every_five_minutes() {}
#[test] fn older_items_become_one_digest() { assert!(matches!(&notices[..], [Notice::Digest { count: 3, .. }])); }
```

- [ ] **Step 2:** `cargo test notifier` → FAIL
- [ ] **Step 3: 実装する**
- [ ] **Step 4:** `cargo test notifier` → PASS
- [ ] **Step 5:** `git commit -m "feat: decide when to notify"`

### Task 7: 画面と API

**Files:** Create `src/server.rs`, `src/opener.rs`, `web/index.html`, `web/app.js`, `web/style.css`。Modify `src/serve.rs`。

**Interfaces — Produces:**

| API | 内容 |
| --- | --- |
| `GET /`, `/app.js`, `/style.css` | 埋め込んだファイル。CSP は `default-src 'self'` |
| `GET /api/state?done=0\|1` | `{"slack":"connected\|connecting\|auth_failed","attention":n,"items":[Item]}` |
| `GET /api/events?client=web\|app` | SSE。`changed`（データなし）と、`app` にだけ `notice` `{"title","body","item_key":string\|null}` |
| `POST /api/open` `{"key"}` | `target` を開く。204 |
| `POST /api/done` `{"key"}` | 済みにする。204 |

```rust
pub enum OpenCommand { Url(String), RexBlock(String) }
pub fn parse_target(target: &str) -> Option<OpenCommand>;   // https:// と block:<英数字と -> だけ
pub fn router(state: AppState) -> axum::Router;
```

`Host` は `127.0.0.1:47822` か `localhost:47822`、POST は `Origin` が同じ 2 つのどちらかで `X-Hanabotti: 1` があること。外れたら 403。hook の書き込みは、`data_version` を 500 ms ごとに見て検知する。`notice` を送れたら `mark_notified` を呼ぶ。Rex は `rex focus <block>` のあと `open -a Rex`。実行ファイルの場所は設定 `rex_path` で変えられるようにする（launchd の PATH に無いため）。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test] fn only_https_and_blocks_can_be_opened() {
    for bad in ["http://x", "file:///etc/passwd", "javascript:1", "block:a;rm", "-a Calculator"] { assert!(parse_target(bad).is_none()); }
}
#[tokio::test] async fn foreign_host_is_rejected() { assert_eq!(status, 403); }
#[tokio::test] async fn post_without_origin_or_header_is_rejected() { assert_eq!(status, 403); }
#[tokio::test] async fn done_removes_the_item_from_the_default_list() {}
#[tokio::test] async fn write_from_another_connection_emits_changed() {}
#[tokio::test] async fn notice_goes_only_to_the_app_client() {}
```

- [ ] **Step 2:** `cargo test server opener` は 1 つずつ実行する（`cargo test server`、`cargo test opener`）→ FAIL
- [ ] **Step 3: サーバーと「開く」を実装する**
- [ ] **Step 4: 画面を作る。** 設計の「画面」の上半分。文面は `textContent` で入れ、`innerHTML` を使わない。未分類には「未分類」と出す。接続が切れたら上部に示す。進捗ボードの欄は作らず、今の画面（`http://127.0.0.1:47821`）へのリンクを置く。
- [ ] **Step 5:** `cargo test` → PASS
- [ ] **Step 6: ブラウザで確かめる。** 件名に `<img src=x onerror=alert(1)>` を入れた項目が文字のまま出ること、「開く」「済み」が動くことを見る。
- [ ] **Step 7:** `git commit -m "feat: add local web ui"`

### Task 8: Claude Code の hook

**Files:** Create `src/hook.rs`, `packaging/claude-hooks.json`。Modify `src/main.rs`。

**Interfaces — Produces:**

```rust
pub struct HookContext { pub rex_block: Option<String>, pub is_worker: bool }
pub fn actions(input: &serde_json::Value, context: &HookContext, now: i64) -> Vec<Action>;
pub fn is_worker(block: &str, boards_dir: &Path) -> bool;
```

`is_worker` は `~/.claude/progress-board/boards/*/board.json` の `tasks.*.workspace` に一致する block があるかを見る（計画 2 で DB に替える）。`hanabotti hook` は標準出力に何も出さず、常に終了コード 0 で終わる。失敗は `~/Library/Logs/hanabotti/hook.log` に書く。`PostToolUse` は、そのセッションに未解決のイベントが無ければすぐ終わる。

`kind` は `permission:<tool>`、`question:AskUserQuestion`、`question:stop`、`elicitation`、`failure`、`finished`。`title` は `cwd` の最後のフォルダ名。`PermissionRequest` の `tool_name` が `AskUserQuestion` なら質問として扱う。

- [ ] **Step 1: 失敗するテストを書く。** 設計の「Claude Code」の表と「自動で済みにする」の hook の行を 1 行 1 ケースにする。加えて次を書く。

```rust
#[test] fn session_without_rex_block_is_ignored() {}
#[test] fn subagent_is_ignored() { /* agent_id あり */ }
#[test] fn stop_with_a_question_mark_in_the_last_paragraph_is_attention() { /* "済みました。\n\nマージしてよいですか？" */ }
#[test] fn question_mark_only_in_an_earlier_paragraph_is_info() {}
#[test] fn stop_with_background_tasks_records_nothing() {}
#[test] fn worker_question_is_info_and_worker_permission_is_attention() {}
#[test] fn worker_report_prompt_does_not_clear_waits() { /* prompt: "[報告 DEMO-1] 完了" */ }
#[test] fn other_tool_finishing_keeps_the_permission_wait() { /* 待ち permission:Bash, PostToolUse Read */ }
#[test] fn invalid_json_exits_zero_with_empty_stdout() {}
```

- [ ] **Step 2:** `cargo test hook` → FAIL
- [ ] **Step 3: 実装する**
- [ ] **Step 4:** `cargo test hook` → PASS
- [ ] **Step 5: hook を登録する。** `~/.claude/settings.json` を控えてから、`packaging/claude-hooks.json` の hook を `"async": true` で足す。対象は `PermissionRequest`, `PreToolUse`（`AskUserQuestion`）, `PostToolUse`, `PostToolUseFailure`, `Stop`, `StopFailure`, `UserPromptSubmit`, `Notification`（`elicitation_dialog`）, `SessionEnd`。今ある hook は消さない。
- [ ] **Step 6: 新しいセッションで確かめる。** 許可待ち → 許可、許可待ち → 拒否、`AskUserQuestion` → 回答、質問で終わるターン → 返信、の 4 つで、項目が出て消えることを見る。
- [ ] **Step 7:** `git commit -m "feat: record claude code sessions"`

### Task 9: 常駐

**Files:** Create `packaging/com.reedom.hanabotti.plist`, `packaging/install.sh`, `README.md`。Modify `src/serve.rs`。

`install.sh` は `cargo build --release`、`~/.local/bin/hanabotti` への配置、plist の配置、`launchctl bootstrap` を行い、何度実行しても同じ結果になる。plist は `RunAtLoad`、`KeepAlive`、`ThrottleInterval` 10。`serve` は 1 分ごとに、閉じた Rex の block のセッションを済みにし、1 日 1 回 `purge` を呼ぶ。Rex に問い合わせできないときは何も変えない（今の `serve.py` の `ask_live` と同じ: 終了コード 0 は生存、3 は無し、ほかは不明）。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test] fn exit_code_3_means_gone_and_others_are_unknown() {}
#[test] fn unknown_liveness_keeps_the_item() {}
```

- [ ] **Step 2:** `cargo test serve` → FAIL、実装後 PASS
- [ ] **Step 3: 実機で確かめる。** `packaging/install.sh` を 2 回実行する。`kill` したプロセスが起動し直すこと、`lsof -nP -iTCP:47822 -sTCP:LISTEN` が `127.0.0.1` だけであることを見る。
- [ ] **Step 4:** README に、インストール・停止・ログの場所・トークンの登録・`cargo audit` の実行方法を書く。
- [ ] **Step 5:** `git commit -m "feat: run as a launch agent"`

### Task 10: Mac アプリ

**Files:** Create `app/Package.swift`, `app/Sources/HanabottiCore/{EventStream,AppStatus}.swift`, `app/Sources/Hanabotti/{main,AppDelegate,StatusItem,MainWindow,Notifications}.swift`, `app/Tests/HanabottiCoreTests/`, `app/Info.plist`, `packaging/build-app.sh`。

**Interfaces — Consumes:** Task 7 の API。
**Produces:**

```swift
public struct ServerEvent: Equatable { public let name: String; public let data: String }
public struct EventStreamParser { public mutating func feed(_ line: String) -> ServerEvent? }
public struct Notice: Decodable, Equatable { public let title: String; public let body: String; public let itemKey: String? }
public enum AppStatus: Equatable { case unreachable, slackDisconnected(attention: Int), ready(attention: Int) }
public func menuBarTitle(_ status: AppStatus) -> String   // "!", "3 !", "3", 0 件は ""
```

- [ ] **Step 1: 失敗するテストを書く**

```swift
@Test func parsesEventWithMultipleDataLines() {}
@Test func ignoresCommentLines() {}
@Test func menuBarTitles() {
    #expect(menuBarTitle(.unreachable) == "!")
    #expect(menuBarTitle(.slackDisconnected(attention: 3)) == "3 !")
    #expect(menuBarTitle(.ready(attention: 0)) == "")
}
```

- [ ] **Step 2:** `swift test --package-path app` → FAIL
- [ ] **Step 3: Core を実装する** → `swift test --package-path app` が PASS
- [ ] **Step 4: アプリを実装する。** メニューバーの件数と Dock のバッジ、`WKWebView` の画面、`UNUserNotificationCenter` の通知（クリックで `POST /api/open`、`itemKey` が無ければ画面を開く）、ウィンドウを閉じても終了しない、`SMAppService.mainApp` でログイン時に起動。SSE が切れたら 5 秒後につなぎ直す。`127.0.0.1:47822` 以外への移動は `WKNavigationDelegate` で止める。
- [ ] **Step 5: 組み立てる。** `packaging/build-app.sh` が `~/Applications/Hanabotti.app` を作り、ad hoc 署名する。
- [ ] **Step 6: 実機で確かめる。** 通知が出てクリックで対象が開くこと、10 秒以内に答えた許可待ちは鳴らないこと、サービスを止めると `!` になること、アプリを終了している間に届いた 2 件以上が「不在中に n 件」の 1 回になることを見る。
- [ ] **Step 7:** `git commit -m "feat: add mac app"`
