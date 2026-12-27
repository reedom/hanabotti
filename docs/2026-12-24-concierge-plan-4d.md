# 段階 4d の計画: Linear と、GitHub での返信

**Goal:** エージェントが GitHub と Linear の人のコメントに返信の文面を出し、オーナーが承認すると送られる。案件の画面で、チケットの題名と状態が分かる。

**Architecture:** 送信案（`Draft`）に宛先のサービスを足し、承認と送信の記録は Slack と同じ `outbox` を使う。Linear は GraphQL API を直接呼び、チケットの写しを DB に持つ。

## 前提

- 作業は `feature/linear-and-replies` で行う。push しない。本物の GitHub・Linear・Slack に書き込まない。
- Linear のキーは Keychain の `hanabotti-linear-key`。まだ無いので、代わりのサーバーで確かめる。無い間も、ほかの機能は今までどおり動く。
- 自動の再送はしない。結果が分からなければ「届いたか分からない」とする。

## 決めたこと

- 宛先は、エージェントが渡すリンクから決める。送り先の名前と元のコメントは、エージェントの文ではなく GitHub と Linear から読む。
- 承認が要るのは、GitHub の返信、Linear のコメント、人に答えを求めるチケットの作成。実装チケットの作成と状態の変更には要らない。
- AI レビューのコメントへの返信も、いまは承認を通す。人か AI かの判定を間違えると、人に無断で送ることになるため。
- 試運転（`HANABOTTI_DB` があるとき）は GitHub に書き込まない。Linear は `HANABOTTI_LINEAR_URL` の手元のサーバーだけに接続する。
- チケットの写しは画面から書き換えない。

### Task 1: GitHub での返信

**Files:** `src/outbox.rs`, `src/github.rs`, `src/cli.rs`, `src/serve.rs`, `src/follow.rs`, `src/questions.rs`, `src/agent.rs`, `web/src/QuestionCard.tsx`

- `Draft.service`（`slack`・`github`・`linear`。以前の記録は `slack`）。
- 受け付けるリンクは、PR と issue、そのコメント、レビューの行コメント。行コメントには同じスレッドで、ほかは PR か issue のコメントとして返信する。
- 4xx は「届いていない」、それ以外の失敗は「届いたか分からない」。
- テスト: リンクの読み取り／返信先の決定／失敗の区別／試運転では送らない／Slack だけの検査と監視が GitHub に及ばない。

- [x] コミット `feat: reply on github after approval`

### Task 2: Linear の読み取りとチケットの写し

**Files:** Create `src/linear.rs`; Modify `src/projects.rs`, `src/ledger.rs`, `src/serve.rs`, `web/src/Project.tsx`

- 版 7: `tickets`（番号、題名、状態、状態の種類、担当者、親、URL）。
- 進行中の仕事のチケットと、その子を 1 分ごとにまとめて読む。
- 案件の画面に、題名と状態を親子で並べる。読めない間は最後に読んだ内容を出し、そう示す。

### Task 3: Linear のコメントとチケットの作成

- チケットかコメントのリンクを宛先にした `draft` で、コメントを送る。
- `hanabotti ticket add` で実装チケットを作り、仕事に結び付ける。人に答えを求めるチケットは、`draft` に宛先の代わりに `ticket` を渡して送信案にし、承認後に作る。
- `hanabotti ticket state` で状態を変える。

- [x] コミット `feat: show and change tickets on linear`（Task 2 と合わせて）

### Task 4: 通しの確認と入れ替え

- [x] 代わりのサーバーと本物の Claude で通す
- [x] 別の Claude のレビューを受け、重大と重要の指摘を直す
- [x] 控えを取って入れ替え、手元の `main` にマージする
- [ ] キーが登録された後、本物の Linear で読み取りを確かめる
