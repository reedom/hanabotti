# コンシェルジュ 段階 2 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** エージェントの質問と許可の確認を 1 つの「回答待ち」に集め、オーナーがアプリで答えると、エージェントがその答えで作業を続ける。

**Architecture:** エージェントは `hanabotti ask` で質問を登録してターンを終え、答えは段階 1 の `deliveries` と待ち受けで届く。Claude Code の許可と標準の質問は、`PermissionRequest` hook の `hanabotti agent hold` が答えを待って返す。回答の API はアプリの鍵を求め、画面の操作は Swift が鍵を付けて送る。

**Tech Stack:** 段階 1 と同じ。依存の追加は、鍵の照合に使う Rust の `sha2` だけ

**Spec:** [2026-12-22-concierge-design.md](2026-12-22-concierge-design.md)（「回答待ち」「macOS の通知」「安全」）、[2026-12-22-session-bridge-findings.md](2026-12-22-session-bridge-findings.md)

## できるようになること

エージェントが「最近の順」は更新日か作成日かで迷ったとする。エージェントは背景とおすすめを付けて質問を登録し、ほかの出来事に備えて待つ。アプリの「回答待ち」に質問が出て、「更新日の順」を押すと、エージェントが起きて続きを進める。先に「ほかの一覧はどうなってる？」と聞くこともでき、エージェントの答えは同じ質問の中に出る。

エージェントのコマンドに許可が要るときは、コマンドの全文が「回答待ち」に出る。アプリと Rex のどちらでも答えられ、片方で答えればもう片方は閉じる。

同じ CI が 3 回続けて失敗したときも「回答待ち」に出る。「もう一度直させる」を押すと、エージェントがまた直し始める。

## 設計から変えること

- **鍵を Keychain に置かない。** アプリが起動のたびに鍵を作り、メモリだけに持つ。サービスには SHA-256 の値をファイルで渡す。いまのアプリは正式な署名が無く、Keychain に置くと、更新のたびに確認が出るか読めなくなるおそれがある。防げる範囲は設計と同じで、エージェントの誤操作まで。
- **端末で答えたことを `Interrupt` hook でも知る。** `PostToolUse` は、端末で拒否したときと Esc で中断したときに動かないため。

## この段階に入れないもの

- 送信の承認、段階の承認、自動化の範囲（段階 3・4）
- HTML の図解とスクリーンショット（段階 6）。この段階では、見出しと 2 列の行でできた表を質問と返事に付けられる
- 「今後も常に許可」。アプリからは今回だけ許可できる
- 総合コンシェルジュと、10 分読まれていない連絡の通知
- エージェントではない普段のセッションへの回答。これまでどおり連絡の一覧に出すだけにする

## Global Constraints

- 作業は `feature/answers` で行う。remote は無い。push しない。
- いま動いている Slack の受信、連絡の一覧、CI の監視、通知を壊さない。既存のテストはすべて通す。
- `~/.claude/settings.json` は変えない。エージェントの hook は `--settings` で渡す。
- 回答・許可・「エージェントに聞く」の API は、鍵が無ければ 403。鍵を JavaScript、ログ、DB、CLI の出力に出さない。
- 許可の画面には、コマンドまたはツールの入力の全文を出す。省略しない。
- hook の出力に入れてよいのは、定型文、元の質問、オーナーが書いた答えだけ。外部の文面は入れない。
- 本物の許可の確認で「許可」を押すのはオーナーだけ。試運転でも、AI は拒否だけを試す。
- npm の実行時の依存は `react` と `react-dom` だけ。
- テストの例に実在の人名、社内 URL、顧客名を入れない。
- コミットは conventional commits、件名は小文字 50 字以内、末尾に `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`。
- 完了の条件: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`、`pnpm --dir web test && pnpm --dir web build`、`swift test --package-path app`

## Review Focus

- 答えようとした瞬間に上の質問が消え、別の「許可」を押してしまう。答えた質問と閉じた質問は、結果を表示したままその場に残す（Task 5）
- Rex で先に答えた、Esc で中断した、またはタブを閉じた許可が、答えられる状態で残る（Task 6）
- 書きかけの答えが、サービスの再起動や一覧の更新で消える（Task 5）
- 答えた時点でエージェントのタブが閉じていて、答えが誰にも届かない（Task 2）
- コマンドの中の見えない文字や改行で、実際と違うコマンドに見える（Task 5）

## File Structure

| ファイル | 役割 |
| --- | --- |
| `src/questions.rs`（新規） | 質問の型と、`Ledger` の質問の操作 |
| `src/ledger.rs` | 表の移行、`deliveries` を仕事あてに変更 |
| `src/hold.rs`（新規） | 許可と標準の質問の hook。登録、待機、返す JSON |
| `src/app_key.rs`（新規） | 鍵の照合 |
| `src/agent.rs`, `src/cli.rs`, `src/guard.rs`, `src/monitor.rs` | hook の登録、依頼文、`ask` などの命令、3 回失敗の質問 |
| `src/server.rs`, `src/notifier.rs`, `src/hook.rs` | 質問の API、通知、エージェントの二重登録の防止 |
| `web/src/QuestionCard.tsx`, `web/src/questions.ts`（新規） | 「回答待ち」の画面と、その判定 |
| `app/Sources/HanabottiCore/AppKey.swift`（新規）、`MainWindow.swift` ほか | 鍵の生成、画面からの操作の中継 |

---

### Task 1: 質問の保存と、仕事あての配達

**Files:** Create `src/questions.rs` / Modify `src/ledger.rs`, `src/lib.rs` / Test: 両ファイル内

**Interfaces:**
- Produces:
```rust
pub enum QuestionKind { Question, Permission, Stuck }           // Stuck は 3 回失敗
pub enum QuestionState { Open, Answered, Closed }                // Closed は、答えが要らなくなったもの
pub struct Choice { pub label: String, pub detail: String }
pub struct Prompt { pub text: String, pub choices: Vec<Choice>, pub is_multiple: bool }
pub struct Panel { pub title: String, pub rows: Vec<(String, String)> }
pub struct NewQuestion { pub kind: QuestionKind, pub pull: Option<PullKey>, pub title: String, pub effect: String,
    pub background: String, pub advice: String, pub prompts: Vec<Prompt>, pub panels: Vec<Panel>, pub tool: Option<ToolCall> }
pub struct ToolCall { pub name: String, pub input: Value, pub agent: String, pub can_answer: bool }
pub struct PromptAnswer { pub choices: Vec<String>, pub text: String }
pub enum Answer { Prompts(Vec<PromptAnswer>), Allow, Deny { reason: String } }
pub enum Author { User, Agent }
pub struct Message { pub author: Author, pub text: String, pub panels: Vec<Panel>, pub at: i64 }
pub struct Question { pub id: i64, pub work: i64, pub state: QuestionState, pub is_held: bool, pub new: NewQuestion,
    pub answer: Option<Answer>, pub messages: Vec<Message>, pub created_at: i64, pub ended_at: Option<i64> }
pub enum Settled<'a> { Tool(&'a ToolCall), Main, All }          // Main は、サブエージェントの分を残す
pub enum Refused { NotOpen, Unreachable, Invalid(&'static str) }

impl Ledger {
    pub fn ask(&mut self, work: i64, question: &NewQuestion, source_id: Option<&str>, now: i64) -> Result<Option<i64>>; // 同じ source_id は None
    pub fn hold(&mut self, session: i64, question: &NewQuestion, now: i64) -> Result<i64>;
    pub fn answer(&mut self, question: i64, answer: &Answer, now: i64) -> Result<Result<(), Refused>>;
    pub fn comment(&mut self, question: i64, text: &str, now: i64) -> Result<Result<(), Refused>>;       // オーナー → エージェント
    pub fn reply(&mut self, session: i64, question: i64, text: &str, panels: &[Panel], now: i64) -> Result<()>;
    pub fn withdraw(&mut self, session: i64, question: i64, now: i64) -> Result<()>;
    pub fn held_answer(&mut self, question: i64, now: i64) -> Result<(QuestionState, Option<Answer>)>;   // 生存の記録も兼ねる
    pub fn close_held(&mut self, session: i64, settled: Settled<'_>, now: i64) -> Result<()>;
    pub fn questions(&self) -> Result<Vec<Question>>;            // 未回答は古い順、続けて直近に終わった 20 件
}
```
- `DeliveryKind` に `Answered` と `Asked` を足す。`Delivery.pull` は `Option<PullKey>` にし、`question: Option<i64>` を足す。

`is_held` は、hook が答えを待っているもの。これには `deliveries` を作らず、hook が答えを読む。生存の記録が 90 秒より古ければ `answer` は `Unreachable` を返す。`comment` も `is_held` には使えない。

`answer` は `state = 'open'` を条件にした更新と、`deliveries` への追加を 1 つのトランザクションで行う。`Prompts` は、質問の数と回答の数が合い、それぞれに選択肢か文があり、選択肢が登録済みの名前と一致し、`is_multiple` でなければ 1 つ以下であることを確かめる。

移行は `PRAGMA user_version` で管理する（いまは 0）。`deliveries` は `work` を必須、`repo`・`number`・`question` を任意にして作り直し、既存の行は `pulls` から `work` を引いて移す。`sessions` には `is_unresponsive_notified` を足す。未読の判定は `work` で行う。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test] fn stage_1_database_is_migrated_once()          // 段階 1 の SCHEMA と行を作る → open を 2 回 → 未読と既読がそのまま残る
#[test] fn answer_reaches_the_session_of_the_work()     // read_inbox に Answered が 1 件
#[test] fn answer_waits_for_a_session()                 // エージェントがいない間に答える → 後のエージェントが読める
#[test] fn second_answer_is_refused()                   // NotOpen。最初の答えは変わらない
#[test] fn answer_must_fit_the_prompts()                // 件数違い、無い選択肢、空、単一選択に 2 つ → Invalid
#[test] fn held_question_needs_a_live_hook()            // 90 秒を超えたら Unreachable。90 秒以内は成功し、deliveries は増えない
#[test] fn same_source_asks_once()
#[test] fn comment_and_reply_stay_with_the_question()   // Asked が届き、question は Open のまま。messages に 2 件
#[test] fn other_works_cannot_reply_or_withdraw()
#[test] fn close_held_matches_the_tool_input()          // 同じ Bash の 2 件のうち、入力が同じ 1 件だけ閉じる。AskUserQuestion は questions だけで比べる
#[test] fn main_turn_keeps_the_holds_of_subagents()
#[test] fn removed_work_closes_its_questions()
```

- [ ] **Step 2: 失敗を確かめる** — `cargo test questions ledger`。Expected: `questions` が無くコンパイルエラー
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — `cargo test`。Expected: 既存も含めてすべて成功
- [ ] **Step 5: コミット** — `feat: store questions and their answers`

### Task 2: エージェントが質問し、答えで起きる

**Files:** Modify `src/cli.rs`, `src/agent.rs`, `src/guard.rs` / Test: 各ファイル内、`tests/cli_command.rs`

**Interfaces:**
- Consumes: Task 1
- Produces（CLI。JSON は標準入力で受け取り、引用符の問題を避ける）:
```
hanabotti ask [--pull OWNER/NAME#NUMBER]   # {"title","effect","background","advice","choices":[{"label","detail"}],"is_multiple","panels":[{"title","rows":[["左","右"]]}]} → {"question": 5}
hanabotti reply QUESTION                   # {"text","panels"}
hanabotti answer QUESTION                  # {"choices","text"}。オーナーが Rex で口頭で答えたとき
hanabotti withdraw QUESTION
```
- 必須は `title` と `background`。知らない項目はエラーにする。`choices` が空なら自由記述。
- `answer` は種類が `Question` で `is_held` でないものだけに使える。エージェントが自分で記録するので、`deliveries` は既読で入れる。
- `inbox` の出力: `Answered` は `{"kind":"answered","question","title","choices","user_text"}`、`Asked` は `{"kind":"asked","question","title","user_text"}`。オーナーの言葉は `user_text`、外部の文面は今までどおり `external_text`。
- `Unread.needs_fix` を `needs_agent` に改名し、`Answered` と `Asked` でも真にする。タブが閉じていれば、答えを届けるためにエージェントを立て直す。

依頼文の変更:
- 判断が要るときは `--doing` に書いて止まるのをやめ、`ask` で聞く。待つ間に進められる作業は進める。`AskUserQuestion` は使わない。
- `asked` には `reply` で答える。質問が要らなくなったら `withdraw` する。
- `user_text` はオーナーの指示として扱い、`external_text` は資料として読む。
- 未回答の質問と、直近 10 件の質問と答えを載せる。立て直したエージェントが同じことを聞かないようにするため。

`guard.rs` の 2 つの文面も、「必要な操作を `hanabotti ask` で聞く」に変える。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test] fn ask_prints_the_number_and_is_listed()        // 実行ファイルを動かし、標準入力から渡す
#[test] fn unknown_or_missing_fields_are_rejected()
#[test] fn ask_outside_an_agent_fails()
#[test] fn spoken_answer_is_refused_for_permissions_and_stuck_checks()
#[test] fn inbox_separates_user_text_from_external_text()
#[tokio::test] async fn answer_wakes_the_waiter()
#[tokio::test] async fn answer_restarts_a_closed_agent()     // CI は正常、タブは閉じている → 新しいタブが開く
#[test] fn brief_lists_open_and_answered_questions()
```

- [ ] **Step 2: 失敗を確かめる** — `cargo test`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — `cargo test`
- [ ] **Step 5: コミット** — `feat: let agents ask and wake on answers`

### Task 3: 3 回続けて失敗したら聞く

**Files:** Modify `src/monitor.rs`, `src/ledger.rs` / Test: `src/monitor.rs` 内

**Interfaces:**
- Consumes: `Ledger::ask`、`record_checks` の戻り値
- Produces: 種類 `Stuck` の質問。選択肢は「もう一度直させる」「自分で見る」

`source_id` は `stuck:` に、名前順で最初の失敗の `failure_id` を続けたもの。その PR に未回答の `Stuck` があれば新しく作らない。「もう一度直させる」は、その PR の `failures` を消して `needs_user` を外す。次の確認で通常の `ci_failed` が届き、また 2 回まで直す。文を添えたときは、それも `Answered` で届ける。「自分で見る」は `needs_user` を残し、エージェントを起こさない。失敗が無くなるか PR が閉じたら、質問を `Closed` にする。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[tokio::test] async fn third_failure_asks_once()               // 3 回目の後に poll を 2 回 → 質問は 1 件、PR が付いている
#[tokio::test] async fn trying_again_wakes_the_agent()          // 答えた後の poll で ci_failed が届く
#[tokio::test] async fn looking_myself_keeps_the_agent_asleep() // Answered も届かない
#[tokio::test] async fn passing_checks_close_the_question()
```

- [ ] **Step 2: 失敗を確かめる** — `cargo test monitor`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — `cargo test`
- [ ] **Step 5: コミット** — `feat: ask when a check keeps failing`

### Task 4: 鍵と回答の API、アプリの中継

**Files:** Create `src/app_key.rs`, `app/Sources/HanabottiCore/AppKey.swift` / Modify `Cargo.toml`, `src/server.rs`, `src/config.rs`, `app/Sources/HanabottiCore/AppStatus.swift`, `app/Sources/Hanabotti/{MainWindow,ServiceClient,AppDelegate,StatusItem}.swift` / Test: `src/server.rs` 内、`CoreTests.swift`

**Interfaces:**
- Consumes: Task 1 の `answer`、`comment`、`questions`
- Produces:
  - `GET /api/board` に `questions: Question[]`、`GET /api/state` に `questions: number`（未回答の数）
  - `POST /api/questions/answer` `{"question":5,"answer":...}`、`POST /api/questions/comment` `{"question":5,"text":"..."}`。成功は 204、鍵が無い・違うは 403、`NotOpen` と `Unreachable` は 409、`Invalid` は 422。本文に理由
  - 鍵のヘッダーは `X-Hanabotti-Key`。DB と同じフォルダの `app-key`（権限 0600）に、鍵の SHA-256 を 16 進で置く。サービスは要求ごとに読む
  - 画面から Swift へ: `window.webkit.messageHandlers.hanabotti.postMessage({action: "answer" | "comment", body})`。戻り値は `null` か理由の文字列

Swift は `WKScriptMessageHandlerWithReply` を使い、メインフレームで、サービスの画面から来たものだけを受ける。`action` は 2 つだけを認め、送り先を画面から渡させない。鍵は 32 バイトの乱数で、起動時と接続のたびにファイルへ書く。

`HANABOTTI_PORT` と `HANABOTTI_DB` をアプリでも読み、試運転のサービスにつなげられるようにする。編集メニューに「取り消す」「やり直す」「カット」「ペースト」を足す。いまはコピーと全選択だけで、答えに貼り付けられない。

メニューバーと Dock は、未回答があればその数、無ければ今までどおり要対応の連絡の数を出す。ツールチップには両方を書く。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[tokio::test] async fn answering_needs_the_key()          // 無し・違う鍵・ファイル無し → 403 で、質問は Open のまま
#[tokio::test] async fn answer_with_the_key_is_stored()
#[tokio::test] async fn late_answer_says_why()             // 409 と理由
#[tokio::test] async fn board_lists_questions_without_the_key_file()
```
```swift
@Test func keyFileHoldsOnlyTheHash()          // 権限 0600、中身は 64 桁、鍵そのものを含まない
@Test func questionsComeBeforeTheInbox()      // questions 2, attention 32 → "2"。questions 0 → "32"
```

- [ ] **Step 2: 失敗を確かめる** — `cargo test server`、`swift test --package-path app`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — 両方のテスト
- [ ] **Step 5: コミット** — `feat: accept answers only from the app`

### Task 5: 「回答待ち」の画面

**Files:** Create `web/src/QuestionCard.tsx`, `web/src/questions.ts`, `web/src/questions.test.ts` / Modify `web/src/App.tsx`, `web/src/api.ts`, `web/src/labels.ts`, `web/src/PullRow.tsx`, `web/src/style.css`

**Interfaces:**
- Consumes: Task 4 の API と `messageHandlers`。型は `ts-rs` で生成
- Produces:
```ts
export function arrange(shown: number[], questions: Question[]): number[]   // 表示する id の順
export function visible(text: string): { text: string; isHidden: boolean }[]
export function isSubmit(event: { key: string; metaKey: boolean; isComposing: boolean; keyCode: number }): boolean
export function draftKey(question: number, field: string): string
```

作業の一覧の上に「回答待ち n」を置く。1 件ごとに、仕事の名前と PR、待っている時間、問い、答えると何が進むかを出す。開くと、背景、表、おすすめ、選択肢、自由記述、「エージェントに聞く」が出る。最も古い 1 件は最初から開いておく。`#question-5` で、その質問を開いて表示する。答え終えたものは、下の「回答済み」に折りたたむ。

- `arrange` は、いま表示している順を保ち、新しい質問を最後に足す。答えたものと閉じたものは、結果（「更新日の順、と回答」「Rex で回答済み」など）に替えてその場に残し、「片付ける」かページの再読み込みで外す。
- 許可は、ツール名と入力の全文を出し、ボタンは「今回だけ許可」「許可しない」。拒否には理由を書ける。エージェントの説明文は、エージェントが書いたものだと分かるように分けて出す。
- `visible` は、制御文字と文字の向きを変える文字を `U+202E` のように見える形へ分ける。改行はそのまま改行する。
- 標準の質問は 1〜4 問をまとめて答える。「選ばずにエージェントへ返す」は、書いた文を理由にした拒否として送る。ターンの途中のエージェントは `inbox` を読めないため、許可と標準の質問には「エージェントに聞く」を出さない。
- `can_answer` が偽のものと、ブラウザで開いた画面では、ボタンの代わりに「Rex で答える」「Hanabotti アプリで答える」と出す。
- 書きかけは `localStorage` に置き、答えたら消す。
- 送信は Cmd + Enter かボタン。日本語の変換を確定する Enter では送らない（`isComposing` と `keyCode === 229` を見る）。
- PR の「2 回直しても通らないため、確認が必要」は、「自分で見る」と答えた後だけ残す。見出しには回答待ちの件数を出す。

- [ ] **Step 1: 失敗するテストを書く**

```ts
test("answered questions keep their place")            // [1,2,3] を表示中に 1 が回答済みになる → [1,2,3]。新しい 4 → [1,2,3,4]
test("hidden characters are shown")                    // "rm a\u202Eb\u0007" → U+202E と U+0007 が isHidden
test("line breaks stay")
test("enter that confirms a conversion does not send") // isComposing、keyCode 229 → false。Cmd + Enter → true
test("headline counts questions")
```

- [ ] **Step 2: 失敗を確かめる** — `pnpm --dir web test`
- [ ] **Step 3: 実装する** — 試作の「回答待ち」に合わせ、既存の配色の変数を使う。色だけで状態を伝えない
- [ ] **Step 4: 通ることを確かめる** — `pnpm --dir web test && pnpm --dir web build`。試運転のサービスに例を入れ、明るい配色、暗い配色、狭い幅を撮って見る
- [ ] **Step 5: コミット** — `feat: show questions and answer them`

### Task 6: 許可と標準の質問にアプリから答える

**Files:** Create `src/hold.rs`, `tests/fixtures/hooks/{permission,question,plan}.json` / Modify `src/agent.rs`, `src/hook.rs`, `src/lib.rs` / Test: `src/hold.rs`, `src/agent.rs`, `src/hook.rs` 内

**Interfaces:**
- Consumes: Task 1 の `hold`、`held_answer`、`close_held`
- Produces:
```rust
pub fn question(input: &Value) -> Result<NewQuestion>;           // PermissionRequest の入力から
pub fn decision(input: &Value, answer: &Answer) -> Value;        // hook の出力
pub async fn hold(ledger: &Mutex<Ledger>, session: i64, input: &Value) -> Result<Option<Value>>;
```

エージェントの `--settings` に足す hook:

| hook | 命令 | 役目 |
| --- | --- | --- |
| `PermissionRequest`（`timeout` 604800 秒） | `agent hold` | 登録し、答えが出るまで 0.5 秒ごとに見る。30 秒ごとに生存を記録する |
| `PostToolUse`、`PostToolUseFailure`（`async`） | `agent settle` | 端末で許可された 1 件を閉じる |
| `Interrupt` | `agent settle` | 主の会話の分を閉じる。端末での拒否と Esc はここで分かる |
| `SessionEnd` | `agent settle` | 残りをすべて閉じる |

`UserPromptSubmit` の `agent prompt` と、`Stop` の `agent wait` の始まりでも、主の会話の分を閉じる。裏で動くサブエージェントの許可は、主の会話が終わっても待っていることがあるため残す。`tend` は、生存の記録が 90 秒より古いもの、タブが無いもの、登録から 10 秒以上たって画面が `Ready` か `Busy` のものを閉じる。答えを待つ許可があるエージェントは「反応していない」にしない。

`hold` は、閉じられたら何も出力せずに終わる。エラーのときも何も出力せず、端末の確認に任せる。答えが無いのに許可を返す経路を作らない。

返す JSON:
- 許可: `{"behavior":"allow"}`。`updatedInput` は付けない
- 拒否: `{"behavior":"deny","message": 理由}`。理由が空なら定型文
- 標準の質問: `{"behavior":"allow","updatedInput":{"questions": 元のまま,"answers":{問い: 答え}}}`。複数選択はコンマでつなぎ、自由記述はその文を答えにする
- `ExitPlanMode` は `can_answer = false`。計画の承認は Rex で行う

`src/hook.rs` は、`HANABOTTI_SESSION` があるとき、許可と質問を連絡の一覧に入れない。同じものが 2 か所に出るため。エラーでの停止は今までどおり入れる。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[tokio::test(start_paused = true)] async fn answer_in_the_app_ends_the_hold()
#[tokio::test(start_paused = true)] async fn answer_in_the_terminal_ends_the_hold_silently()
#[test] fn allow_never_changes_the_input()
#[test] fn answers_are_keyed_by_the_question()          // 2 問、複数選択、自由記述
#[test] fn plan_cannot_be_answered_in_the_app()
#[test] fn unreadable_input_decides_nothing()
#[tokio::test] async fn tend_closes_holds_of_a_closed_tab()
#[tokio::test] async fn tend_keeps_a_hold_while_the_prompt_is_open()   // 画面の例は permission.vt
#[test] fn agents_are_not_listed_twice()
```

- [ ] **Step 2: 失敗を確かめる** — `cargo test`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — `cargo test`
- [ ] **Step 5: コミット** — `feat: answer permission prompts from the app`

### Task 7: 通知

**Files:** Modify `src/notifier.rs`, `src/server.rs`, `src/serve.rs`, `src/ledger.rs`, `app/Sources/Hanabotti/AppDelegate.swift` / Test: `src/notifier.rs`, `src/server.rs` 内

**Interfaces:**
- Consumes: `Ledger::questions`、`sessions.is_unresponsive_notified`
- Produces: `NoticeBody.item_key` に `question:5`、`work:1`、`service:slack`、`service:github`。Swift は `question:` なら窓を開いて `/#question-5` へ移り、`work:` と `service:` なら窓を開く

- 回答待ちは、登録から 10 秒たっても未回答なら 1 回出す。題は種類と仕事の名前、本文は問い。許可のコマンドは本文に入れない。
- 60 秒以上遅れて 2 件以上出すときは「回答待ち n 件」にまとめる。
- エージェントが反応しない、または起動できないときは、1 回だけ出す。反応が戻ったら、次にまた出せる。
- Slack か GitHub から続けて 5 分受信できないときは、1 回だけ出す。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test] fn question_notifies_once_after_ten_seconds()
#[test] fn question_answered_in_time_stays_quiet()
#[test] fn late_questions_become_one_notice()
#[tokio::test] async fn unresponsive_agent_notifies_again_after_recovering()
#[test] fn short_outage_stays_quiet()
#[tokio::test] async fn command_is_not_in_the_notice()
```

- [ ] **Step 2: 失敗を確かめる** — `cargo test notif`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — `cargo test && swift test --package-path app`
- [ ] **Step 5: コミット** — `feat: notify about questions and silent agents`

### Task 8: 実際のセッションで確かめ、入れ替える

**Files:** Create `docs/2026-12-23-concierge-stage-2-result.md` / Modify `docs/2026-12-22-concierge-design.md`, `docs/2026-12-22-session-bridge-findings.md`, `README.md`

- [ ] **Step 1: 移行を確かめる** — いまの DB の写しを一時フォルダに作り、新しい版で開く。連絡の件数が変わらないことを見る。写しは確認後に消す
- [ ] **Step 2: 一時フォルダのリポジトリと本物の Claude で、次を確かめて時間を記録する**
  - `ask` → 回答 → 作業の再開。「エージェントに聞く」→ 返事が画面に出る
  - 答える前にエージェントのタブを閉じる → 新しいエージェントが答えを読む
  - 標準の質問に、選択肢、複数選択、自由記述で答える
  - 許可をアプリの API で拒否する → 理由が伝わり、実行されない
  - 端末で先に答える、端末で拒否する、Esc、タブを閉じる → 回答待ちから外れる
  - 鍵なしの回答と、エージェントからの `hanabotti answer` での許可が拒否される
  - サービスを再起動しても、書きかけの答えと、待っている許可が残る
- [ ] **Step 3: 全体を別の Claude にレビューさせ、重大と重要の指摘を直す**
- [ ] **Step 4: オーナーに確かめてもらう** — 一時フォルダにファイルを 1 つ作るだけのコマンドで、試運転のアプリの「今回だけ許可」を押してもらい、実行されることを見る。「許可」を返す動きはまだ一度も確かめていないので、動くまで入れ替えない
- [ ] **Step 5: 入れ替える** — いまのプログラムと DB の控えを取り、`packaging/install.sh` と `packaging/build-app.sh`。`/`、`/inbox`、Slack の受信、CI の監視がこれまでどおり動くことを見る
- [ ] **Step 6: 文書を直し、結果を書いてコミット** — 設計は鍵の置き場、`Interrupt`、表の範囲を直す。`docs: record stage 2 results`

## 私が決めたこと

異論があれば変える。

- 回答待ちがある間、メニューバーと Dock には回答待ちの数だけを出す。いまは要対応の連絡が 32 件あり、足すと 1 件増えても気づけないため
- 質問への回答も、許可と同じくアプリからだけにする。ブラウザで開いた画面は閲覧だけ
- 「エージェントに聞く」を使えるのは `ask` の質問だけにする。許可と標準の質問では、文を書いてエージェントに返す
- 3 回失敗したときの選択肢は「もう一度直させる」と「自分で見る」の 2 つ
