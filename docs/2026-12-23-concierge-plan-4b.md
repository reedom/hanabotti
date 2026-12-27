# コンシェルジュ 段階 4b 実装計画: 案件と、出来事の宛先

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 仕様を検討する案件を登録すると、関係する Slack・GitHub・Linear の出来事が案件のエージェントに届き、オーナーは案件の画面で、進み具合、だれの返事待ちか、決めたことを見られる。

**Architecture:** 仕事に「案件」の種類を足す。受信した投稿と `events` の宛先を、登録済みの PR・チケット・Slack の場所から決めて `deliveries` に入れる。画面に出す内容は、エージェントが CLI で記録する。

**Spec:** [2026-12-22-concierge-design.md](2026-12-22-concierge-design.md)（「記録」「出来事が届いてからエージェントが動くまで」「Slack で拾う範囲」）

## 決めたこと

- 宛先が 1 つに決まらない出来事は、4b では今までどおり「連絡」と通知に残す。総合コンシェルジュに渡すのは 4c。通知の出し方も 4c まで変えない。
- 宛先を決めるのは、4b を入れた後に届いた出来事だけ。たまっている古い連絡は渡さない。
- チケットの写し（題名、状態、仕様の項目）は 4d。4b では番号とリンクだけを出す。
- 並行作業の図は段階 5、図解は段階 6。
- 案件を閉じるのはオーナーかエージェントの `work remove` だけ。PR が無い案件を「終わった」と扱わない。

## Global Constraints

- 作業は `feature/projects` で行う。push しない。本物の Slack・GitHub・Linear に書き込まない。
- DB は `user_version` 5。0、2、3、4 から移行できる。本番の DB に新しい版の CLI を先に実行しない。
- 外部の文面は `external_text` に入れ、hook の出力と `rex send` には混ぜない。
- 登録していないチャンネルの普通の投稿は、DB にもログにも残さない。
- テストの例に実在の人名、社内 URL、顧客名を入れない。
- 完了の条件は 4a と同じ。

## Review Focus

- 監視中のスレッドで、取りこぼしの補完と通常の受信が同じ投稿を 2 回届ける
- hanabotti が送った投稿で、エージェントが自分の文に反応して起きる
- PR に人のコメントが届いた後、エージェントが読む前に自動でマージされる
- 監視していないチャンネルの投稿が保存される
- 同じスレッドを 2 つの案件が見ているとき、片方にしか届かない

---

### Task 1: 案件の記録

**Files:** Create `src/projects.rs` / Modify `src/ledger.rs`, `src/cli.rs`

```rust
enum WorkKind { Single, Project }
enum Phase { Spec, Build, Dev, Qa }       // 仕様検討・実装・dev 確認・QA 確認
enum TaskState { Waiting, Stopped, Running, Done }      // 回答待ち・止まっている・進んでいる・終わった
enum NoteKind { Decision, Rejected, Memory }
enum Turn { Me, Them, Done }
struct Task { id, title, note, state, updated_at }
struct Note { id, kind, text, reason, created_at }
struct Thread { id, channel, thread_ts, title, turn, next, due_at, link, updated_at }
struct Watch { channel, thread_ts: Option<String>, place }
WorkCard に kind, goal, phase, tickets, tasks, notes, threads, watches を足す
```

CLI（エージェントは自分の仕事だけ。エージェントでなければ `--work N`）:
`work add NAME --project --goal TEXT [--ticket KEY]…`、`work set [--goal] [--phase]`、`task add|set`、`note add --decision|--rejected|--memory`、`thread set LINK --title --turn me|them|done [--next] [--due]`、`watch add|remove LINK|CHANNEL`、`ticket link KEY`

- [x] 失敗するテスト → 実装 → 成功 → コミット `feat: keep projects with tasks notes and threads`

### Task 2: 監視する Slack の投稿を届ける

**Files:** Modify `src/serve.rs`, `src/slack/api.rs`, `src/slack/catchup.rs`, `src/projects.rs`

- 受信した投稿が `watches` に当たれば、その案件すべてに `DeliveryKind::Message` を入れる。一意の ID は `message:<channel>:<ts>:<work>`。
- 自分の投稿も届ける（オーナーが直接返信したことが分かるように）。`outbox` が送った投稿だけは届けない。
- 送信案を送れたら、そのスレッドを自動で `watches` と `threads`（相手の番）に入れる。
- 補完は、登録した場所ごとに `conversations.history` / `conversations.replies` を、最後に読んだ `ts` から読む。

- [x] 失敗するテスト → 実装 → 成功 → コミット `feat: deliver watched slack posts to projects`

### Task 3: 出来事の宛先

**Files:** Modify `src/projects.rs`, `src/serve.rs`, `src/delivery.rs`, `src/store.rs`

- `events` を読むカーソルを持つ。初期値は移行時の最大の ID。
- PR の URL、チケット番号、Slack のスレッドのどれかで仕事が 1 つに決まれば `DeliveryKind::Event` を入れる。`message:` で届けた投稿は入れない。
- 登録した PR に人のコメントかレビューが届いたら、`ready_head` を消す。未読の間は `set_ready` を断る。
- 自分の操作による出来事と CI の通知は渡さない。CI は監視が別に見ている。

- [x] 失敗するテスト → 実装 → 成功 → コミット `feat: route events to the agent that owns them`

### Task 4: 案件のエージェント

**Files:** Modify `src/agent.rs`, `src/guard.rs`

案件の依頼文を分ける。仕様を調べて論点を `ask` に出し、人への質問は `draft`、だれの番かを `thread set`、決めたことを `note add` に書く。コードは書かず、PR も作らない。引き継ぎの記録（目標、段階、決めたこと、見送った案、開いているやり取り）を依頼文に入れる。

- [x] 失敗するテスト → 実装 → 成功 → コミット `feat: brief agents for projects`

### Task 5: 案件の画面

**Files:** Create `web/src/Project.tsx`, `web/src/projects.ts` / Modify `web/src/App.tsx`, `web/src/labels.ts`, `src/server.rs`

一覧に案件のカード（名前、目標、段階、作業を状態別に）を出し、押すと `/projects/N` を開く。中身は、この案件のあなたの番、やり取り（だれの番か、期限、次の一手）、作業、決めたことと理由、見送った案、覚えていること、チケット、見ている Slack の場所。

- [x] 失敗するテスト → 実装 → 成功 → 明るい配色・暗い配色・狭い幅を見る → コミット `feat: show projects`

### Task 6: 通しの確認、レビュー、入れ替え

- [x] 代わりの Slack と本物の Claude で、質問の送信 → 返信の受信 → 記録 → 画面まで通す
- [x] 別の Claude のレビューを受け、重大と重要の指摘を直す
- [x] 控えを取って入れ替え、手元の `main` にマージする
