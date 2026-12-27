# hanabotti 設計

状態: 実装済み。目的・仕分け・画面・進める順序は [コンシェルジュ 設計](2026-12-22-concierge-design.md) で置き換える予定

## 目的

Claude Code のセッションが止まっている、Slack・GitHub・Linear から自分宛ての連絡が来ている、という「自分が動くべきとき」に気づけるようにする。今は通知が Slack の DM と多数のターミナルに散らばり、見落としている。

使うのはオーナー 1 人、動かすのはオーナーの Mac 1 台。

## やること・やらないこと

やること
- 動くべきことを 1 つの一覧に集め、macOS の通知とメニューバーの件数で知らせる。
- 項目から、該当する Slack・PR・Linear・Rex のタブを開く。
- 今の progress-board を同じ画面に取り込む。

やらないこと
- 画面からの返信・承認・Claude への回答。
- AI による要約・仕分け。受信から表示までトークンを使わない。
- クラウドへの配置、ほかの人との共有、スマートフォンへの通知。
- 朝会の議事録の取り込み、Linear と実態の照合。必要になったら別に設計する。

避けたい結果: 自動コメントで通知が埋もれ、通知を見なくなること。迷う種類は「参考」に置く。

## 選んだ作り方

| 案 | 判断 |
| --- | --- |
| Python の progress-board を拡張し、ブラウザで見る | 不採用。タブに埋もれ、「気づかない」が残る |
| **Rust の常駐サービス + 薄い Swift アプリ** | 採用。受信がアプリから独立し、件数と通知を Mac の標準機能で出せる |
| Tauri / Electron で一体化 | 不採用。依存が多く、更新の手間を減らす目的に反する |

Node は使わない（実行環境の更新を避けたいというオーナーの判断）。

## 構成

```
Slack (Socket Mode) ──────────┐
Claude Code の hook ──────────┼→ SQLite ← hanabotti serve ─→ http://127.0.0.1:47822
hanabotti board ──────────────┘                                 ├ ブラウザ
                                                                └ Hanabotti.app
```

実行ファイルは `hanabotti` 1 つで、サブコマンドで役割を分ける。

| サブコマンド | 役割 |
| --- | --- |
| `serve` | Slack の受信、仕分け、画面と API の配信。launchd の LaunchAgent（KeepAlive）で常駐 |
| `hook` | Claude Code の hook から呼ばれ、標準入力の JSON を SQLite に書いて終わる。`serve` が落ちていても書ける |
| `board` | 今の `board` コマンドと同じ引数で動く |

- DB: `~/Library/Application Support/hanabotti/hanabotti.db`（WAL、フォルダ 0700、ファイル 0600）。
- 設定: `~/.config/hanabotti/config.toml`。自分の Slack ID、GitHub・Linear の DM の ID、除外する送信元、文面のルール。
- トークン: Keychain だけに置く。ログ・DB・設定に書かない。
- 直接使う crate は、非同期処理・websocket・HTTP クライアント・HTTP サーバー・SQLite・JSON・TOML に絞る。Slack 用の crate は使わない。`cargo audit` のタスクを用意する。

## データ

`items`: 一覧の 1 行。同じ対象の連絡は 1 行にまとめる。

| 列 | 内容 |
| --- | --- |
| `key` | 対象。`github:acme/shop#123`、`linear:DEMO-123`、`slack:<channel>:<thread_ts>`、`claude:<session_id>`、`board:<board_id>:<task>` |
| `level` | `attention`（要対応）/ `info`（参考） |
| `status` | `open` / `done` |
| `title`, `summary`, `actor` | 表示用。本文は先頭 200 字だけ残す |
| `target` | 開く先。URL または Rex の block ID |
| `occurred_at`, `notified_at`, `done_at` | 時刻 |

`events`: 受信した 1 件ごとの記録。Slack は `(channel, ts)` を一意にし、再送や履歴からの補完で二重に入らないようにする。書き換え（`message_changed`）は同じ行を更新する。

`cursors`: Slack の会話ごとに、どこまで読んだか。`boards`, `tasks`, `board_log`: progress-board の内容。

- `done` の項目に新しいイベントが来たら、そのイベントのレベルで `open` に戻す。`info` で戻ったときは通知しない。
- `open` かつ `attention` の項目に `info` が来ても、レベルは下げない（下の「自動で済みにする」を除く）。
- 参考の項目は、最後のイベントから 7 日で自動的に済みにする。`done` の項目と `events` は 30 日で消す。
- スレッドの無い DM は、会話ごとに 1 行（`slack:<channel>`）にまとめ、未対応の件数と最新の文面を出す。

## 仕分け

上から順に当て、最初に当たったものを使う。どれにも当たらない自分宛ての連絡は「参考」にし、画面で「未分類」と示す。

### GitHub（GitHub アプリとの DM）

| 文面 | 扱い |
| --- | --- |
| 送信者が除外リスト（`github-actions[bot]`, `linear-code[bot]`） | 出さない |
| リマインダー（`Reviews assigned to …`、`Manage reminder` を含む） | 出さない |
| `requested your review on` | 要対応 |
| `requested your team's review on` | 参考 |
| 送信者が AI レビュー（設定に書いた名前）または `[bot]` で終わる | 参考 |
| 人の `commented on` / `mentioned you in` / `requested changes` | 要対応 |
| `approved`、マージ | 参考 |
| CI の失敗 | 要対応（取得方法は「未確認のこと」） |

依頼の文面は `your  review` のように空白が 2 つのことがあるので、空白をそろえてから比べる。issue と discussion の文面も同じ表で扱う。同じ PR に自分宛てとチーム宛ての依頼が続けて届いたら、1 行の「要対応」になる。

### Linear（Linear アプリとの DM）

| 文面 | 扱い |
| --- | --- |
| `commented on`、自分への割り当て、`mentioned you` | 要対応 |
| `changed issue status to`、`marked … as blocking`、その他 | 参考 |

### Slack

| 対象 | 扱い |
| --- | --- |
| 人からの DM・グループ DM | 要対応 |
| チャンネルの、自分の ID へのメンション | 要対応 |
| `@here`・`@channel`・グループへのメンション、ほかのアプリの DM | 参考 |
| 自分の投稿、メンションの無いチャンネル投稿 | 保存しない |

### Claude Code

| hook | 扱い |
| --- | --- |
| `PermissionRequest`、`Notification`（`elicitation_dialog`）、`PreToolUse`（`AskUserQuestion`） | 要対応。許可待ちは、ツール名が入る `PermissionRequest` で受ける（`Notification` にはツール名が無く、どの待ちが終わったか判定できない） |
| `Stop` で、`last_assistant_message` の最後の段落に「？」か「?」がある | 要対応（質問して止まっている） |
| `Stop`（それ以外）、`background_tasks` が空 | 参考（作業完了） |
| `Stop` で `background_tasks` が残っている | 出さない（まだ動いている） |
| `StopFailure` | 要対応 |

項目は `session_id` で 1 行にまとめ、`REX_BLOCK` を開く先として持つ。対象は `REX_BLOCK` があるセッションだけにする。cmux と `claude -p` の定期実行は対象外。`agent_id` があるもの（サブエージェント）は、許可待ちだけを扱い、ほかは無視する。

オーケストレーターが任せた作業者のセッション（`tasks.workspace` に block ID があるもの）は、許可待ち（`PermissionRequest`）だけを要対応にする。質問（`AskUserQuestion`、「？」で終わる `Stop`、`elicitation_dialog`）は参考に置き、オーナーの判断が要るものは、オーケストレーターがタスクを `needs-user` にしたとき、または自分で質問したときに要対応になる。

### progress-board

タスクが `needs-user` になったら要対応、別の状態になったら済み。

## 自動で済みにする

| きっかけ | 対象 |
| --- | --- |
| GitHub アプリがレビュー依頼を取り消し線に書き換えた | その依頼だけが理由で要対応の PR |
| Linear のコメントの後 60 秒以内に、同じ人が同じ issue を Done にした | その issue を「参考」に下げる（QA の合格報告が該当）。このため Linear のコメントの通知は 60 秒待ってから出す |
| 自分が同じ DM・スレッドに投稿した | その Slack の項目 |
| `UserPromptSubmit`。ただし `[報告 ` で始まるもの（作業者からの報告）を除く | そのセッションの待ち |
| 待ちの対象と同じ `tool_name` の `PostToolUse` / `PostToolUseFailure` | 許可待ちと `AskUserQuestion` の待ち。別のツールの完了や、バックグラウンド処理による再開では消さない |
| `Stop` | そのセッションの許可待ち（拒否したときに残さないため） |
| `SessionEnd`、または Rex の block が無くなった | そのセッションの項目 |

それ以外は手で「済み」にする。開いただけでは済みにしない。

## 受信と取りこぼし

- Slack には DB に書いてから ack を返す。Slack からの切断予告を受けたら、次の接続を開いてから古い接続を閉じる。
- 起動時・再接続時・スリープからの復帰時と、その後 10 分ごとに（検索に出るまで時間がかかるため）、GitHub・Linear との DM は `conversations.history`、人との DM とチャンネルのメンションは `search.messages` で（会話の数だけ API を呼ばずに済むため）、最後に読んだ位置から補う。初回は 24 時間分。
- 要対応で残っている GitHub のレビュー依頼は、元のメッセージを読み直し、停止中に取り消し線が付いていれば済みにする。
- 補った項目は一覧に入れ、通知は「不在中に n 件」と 1 回にまとめる。
- 補完に失敗したら、画面とメニューバーに示して 1 分ごとに試し直す。
- 認可が失効したら再試行を続けず、画面とメニューバーに「Slack に接続できていない」と出す。気づかないまま止まることを防ぐため。
- hook は `async` で登録し、失敗しても Claude Code を止めない。失敗はログに残す。

必要な Slack の権限（User Token Scopes。今あるのは `im:history` だけで、残りは順序 1 の最初にまとめて追加し、再インストールする）: `im:history`, `mpim:history`, `channels:history`, `groups:history`, `users:read`, `search:read`。イベント: `message.im`, `message.mpim`, `message.channels`, `message.groups`。チャンネルの投稿はメモリ上で判定し、メンションが無ければ捨てる。

## 画面

HTML と JavaScript を実行ファイルに埋め込む。外部の CDN を読まない。サーバーからの更新は Server-Sent Events で受ける。

```
┌ hanabotti ────────────────────────── Slack 接続中 ┐
│ 要対応 4                                           │
│  Claude  DEMO-1  許可待ち: git push         2分前  │ [開く] [済み]
│  GitHub  acme/shop#12 レビュー依頼         10分前  │ [開く] [済み]
│  Linear  DEMO-2  hanako: Aで良いです       1時間前 │ [開く] [済み]
│ 参考 12                                    ▸ 開く │
├────────────────────────────────────────────────────┤
│ 進捗ボード（今の表示と同じ列）                     │
└────────────────────────────────────────────────────┘
```

- 要対応は新しい順。参考は畳んでおく。済みは切り替えで見る。
- 進捗ボードの依存関係の図は、CDN の Mermaid をやめ、タスクに「待ち: DEMO-xxxx」と文字で出す。

「開く」: URL は `https` だけを `/usr/bin/open` で開く。Rex は `rex focus <block>` のあと Rex.app を前面に出し、接続しているアプリが 1 つなら `session.select` でそのタブの session に切り替える。Rex の Remote Control が無効か、アプリを 1 つに決められなければ、開く session の名前を画面に出す。失敗とは扱わない。`rex open` は使わない（許可の確認で固まったことがある）。

安全: `127.0.0.1` だけで待ち受ける。`Host` を検査し、変更を伴う API は `Origin` と専用ヘッダーを必須にする。受け取った文面は HTML として解釈しない。API は項目の ID だけを受け取り、開く先は DB の値を使う。

## Mac アプリ

- メニューバーに要対応の件数。クリックで画面（WKWebView）を開く。Dock のバッジも同じ件数。
- 要対応が `open` になったら macOS の通知を出す。通知のクリックで対象を開く。
- Claude Code の待ちは 10 秒待ち、まだ残っていれば通知する。目の前で答えたものを鳴らさないため。
- 同じ項目の通知は 5 分に 1 回まで。
- ウィンドウを閉じても残り、ログイン時に起動する。外部ライブラリは使わない。
- サービスに届かないときは、メニューバーにそれを示す。

## 今の progress-board からの移行

- 今ある `boards/*/board.json` と `log.jsonl` を 1 度だけ取り込む。元のファイルは消さない。
- `~/.claude/skills/progress-board/scripts/board` を `hanabotti board` を呼ぶ 1 行に置き換える。`orchestration` skill は変更しない。
- `serve.py` と `viewer.html` は、新しい画面で同じ内容が見えることを確かめてから消す。

## 進める順序

1. サービス、Slack の受信と仕分け、画面
2. Claude Code の hook
3. Mac アプリ
4. progress-board の移行
5. CI の失敗

3 が終わるまで通知は出ず、画面だけで見る。

## 確かめ方

- 仕分け: 実際の文面を匿名にした例を使い、表の行ごとに単体テストを書く。
- 重複・書き換え・再オープン: 同じイベントの再送、`message_changed`、済みの後の新着をテストする。
- 取りこぼし: サービスを止めている間に届いた DM が、再起動後に 1 件だけ入ることを実機で確かめる。
- hook: 許可待ち、質問、完了、許可の拒否を実際のセッションで起こし、出て消えることを確かめる。

## 確認済みのこと

- オーナーの権限で認可した hanabotti に、GitHub アプリとの DM が Socket Mode で届く（2026-12-22）。`user` に GitHub アプリの ID が入り、書き換えも `message_changed` で届く。
- 同じ方法で、Linear アプリとの DM も届く（2026-12-22）。
- GitHub の本文は `text` に入っていた（183 字）。Linear は `text` と `blocks` のもの（184 字）と、短い `text`（46 字）に `attachments` が 1 つ付くものがあった。

## 未確認のこと

- CI の失敗。直近の GitHub の DM 60 件には無かった。GitHub の個人の通知設定で DM に流せるかを先に確かめ、だめなら `gh` で自分の open な PR を 1 分ごとに見る。
- Linear の状態変更のメッセージで、issue 番号が `text` と `attachments` のどちらに入るか。`attachments` の見込み。実装の最初に実物で確かめる。
- 許可を拒否したときにどの hook が来るか。来なくても、次の `Stop` か `UserPromptSubmit` で消える。

## 作る人に任せること

crate の選択、テーブルの細部、API の形、画面の見た目、ログの形式。
