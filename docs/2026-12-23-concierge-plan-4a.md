# コンシェルジュ 段階 4a 実装計画: 送信案と承認

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** エージェントが Slack への返信の文面を登録し、オーナーがアプリで確かめて承認すると、サービスが 1 回だけ送る。

**Architecture:** 送信案は質問の 1 種類（`send`）として「回答待ち」に出す。宛先は CLI が Slack に問い合わせて確かめ、案に書き込む。承認すると `outbox` に入り、サービスの送信ループが 1 件ずつ送る。

**Spec:** [2026-12-22-concierge-design.md](2026-12-22-concierge-design.md)（「送信」「安全」）

## 段階 4 の分け方

| 部分 | 内容 |
| --- | --- |
| **4a（この計画）** | 送信案と承認、Slack への送信 |
| 4b | 案件（目標、段階、作業、やり取り、見る Slack の範囲）、出来事の宛先の決定、案件の画面 |
| 4c | 総合コンシェルジュ、未読の連絡だけを通知する変更 |
| 4d | Linear の写し、Linear のコメントとチケットの作成、GitHub で人に返信すること |

## 確かめたこと（2026-12-23）

- `chat:write` は付いている。投稿には、ほかの権限は要らない。
- チャンネル名は `search.messages` の `in:<#ID>` で分かる。`conversations.info` の権限は要らない。
- `chat.postMessage` の公式文書に、二重送信を防ぐ引数の説明は無い。`fatal_error` と `internal_error` は、一部が成功していることがある。
- 4,000 文字を超える文は分割されることがある。

## Global Constraints

- 作業は `feature/outbox` で行う。remote は無い。push しない。
- 確認のために、本物の Slack に投稿しない。本物での確認は、オーナーが自分で承認を押したものだけ。
- 試運転（`HANABOTTI_DB` がある）では Keychain のトークンを読まず、`HANABOTTI_SLACK_URL` の `http://127.0.0.1` だけに送る。指定が無ければ送らない。
- 送信を自動で繰り返さない。429 でも繰り返さない。
- 承認は鍵の付いた API だけ。CLI には作らない。
- 新しい版は DB の `user_version` 0、2、3 から移行できる。
- テストの例に実在の人名、社内 URL、顧客名を入れない。
- 完了の条件: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`、`pnpm --dir web test && pnpm --dir web build`、`swift test --package-path app`

## Review Focus

- 送信中にサービスが落ち、再起動で同じ文がもう一度送られる（Task 2）
- 見た文面と違うものが送られる。エージェントは案を書き換えられず、取り下げて新しく出す（Task 1）
- `<!channel>` に気づかずに承認する（Task 4）
- 承認待ちの送信案が、PR の自動マージを止める。または、返した文をエージェントが読む前にマージされる（Task 1）
- 送信の失敗で、Slack の受信まで止まる（Task 2）

---

### Task 1: 送信案の保存と承認

**Files:** Modify `src/ledger.rs`（移行）, `src/questions.rs`, `src/delivery.rs` / Create `src/outbox.rs`

```rust
QuestionKind::Send;  DeliveryKind::Sent;  Answer::{Send { text: String }, Arrived}
pub struct Draft { pub channel: String, pub thread_ts: Option<String>, pub place: String, pub link: String,
                   pub parent: Option<Parent>, pub names: Vec<(String, String)>, pub text: String }
pub struct Parent { pub author: String, pub text: String }
NewQuestion.draft: Option<Draft>        // #[serde(default)]
Question.sending: Option<Sending>       // Sending { state: SendState, error: String, link: String }
enum SendState { Approved, Sending, Sent, Refused, Unknown }
```

- 移行は版ごとの手順に分け、版 4 で `outbox`（question ごとに 1 行）を足す。
- 「この文面で送る」は、質問を回答済みにし、`outbox` に `approved` で入れる。エージェントへの配達は、送れた後の `Sent` だけ。
- 「送らない」は、理由を付けてエージェントに配達する。理由があるときは、PR の「マージしてよい」の記録を消す。「エージェントに聞く」に書いたときも消す。
- 「届いていた」は、結果が分からない送信案だけで選べる。送ったものとしてエージェントに配達する。
- 送信案は、自動マージを止める質問に数えない。

- [ ] 失敗するテスト → 実装 → 成功 → コミット `feat: keep drafts until the user approves them`

### Task 2: 送信

**Files:** Modify `src/slack/api.rs`, `src/config.rs`, `src/serve.rs`, `src/outbox.rs`

- `SlackApi::post(channel, thread_ts, text) -> Result<String, PostError>`。`PostError::NotSent` は、Slack が断ったとき、429、接続できなかったとき。それ以外の失敗は `Unknown`。
- 送信ループは `approved` を 1 件ずつ `sending` にしてから送る。起動時に `sending` が残っていたら `Unknown` にする。
- 失敗したら質問を開き直し、理由を付けて、もう一度知らせる。
- 送る直前に、`<@…>`・`<!…>`・`<#…>`・リンク以外の `<`、`>`、`&` をエスケープする。

- [ ] 失敗するテスト → 実装 → 成功 → コミット `feat: send approved drafts once`

### Task 3: エージェントの命令

**Files:** Modify `src/cli.rs`, `src/agent.rs`, `src/slack/api.rs`

`hanabotti draft [--pull OWNER/NAME#N]` は `{"to", "text", "title", "background", "effect", "advice"}` を読む。`to` はメッセージのリンク（そのスレッドに返信する）か、チャンネルの ID（新しく投稿する）。リンクのワークスペースが設定と違う、元のメッセージが無い、4,000 文字を超える、のときは登録しない。文を直すときは `withdraw` してから出し直す。

- [ ] 失敗するテスト → 実装 → 成功 → コミット `feat: let agents draft slack replies`

### Task 4: 画面

**Files:** Modify `web/src/QuestionCard.tsx`, `web/src/questions.ts`, `web/src/style.css`

宛先、元のメッセージ、直せる文面、知らせが届く人を出す。`<!channel>` などが入っていたら警告する。ボタンは「この文面で送る」と「送らない」。結果が分からないときは「届いていた」を足し、先に Slack で確かめるよう書く。

- [ ] 失敗するテスト → 実装 → 成功 → 明るい配色・暗い配色・狭い幅を見る → コミット `feat: approve drafts in the app`

### Task 5: 通しの確認、レビュー、入れ替え

- [ ] 代わりの Slack と本物の Claude で通す（承認、文面の修正、送らない、断られる、時間切れ、再起動）
- [ ] 別の Claude のレビューを受け、重大と重要の指摘を直す
- [ ] 控えを取って入れ替え、手元の `main` にマージする
