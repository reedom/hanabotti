---
type: architecture
title: "全体図"
kusara:
  id: architecture:overview
  modules:
    - src/main.rs
    - src/serve.rs
    - src/github.rs
    - src/logins.rs
    - src/hook.rs
    - web/src/events.ts
    - app/Sources/Hanabotti/PageWindows.swift
    - packaging/com.reedom.hanabotti.plist
    - packaging/claude-hooks.json
    - app/Sources/Hanabotti/ServiceClient.swift
    - web/src/api.ts
---

# hanabotti の作り

いまの作りを図で説明する。計画中のものは載せない。使い方は [hanabotti の使い方](../guide/manual.md)、作り方を決めたときの記録は [コンシェルジュ 設計](../2026-12-22-concierge-design.md) にある。

「オーナー」は hanabotti を使い、許可を出し、最後に決める人。「エージェント」は、仕事を受け持つ Claude Code。

| 文書 | 分かること |
| --- | --- |
| この文書 | 何と何がつながり、何が流れるか |
| [仕事の種類とエージェント](works-and-agents.md) | 仕事の種類と始まり方、Rex の session の分け方 |
| [外からの連絡](incoming-messages.md) | 連絡が、受け持つエージェントに渡るまで |
| [質問と許可](questions-and-permissions.md) | オーナーの答えが、エージェントに戻るまで |
| [下書きの送信](drafts.md) | 承認した文と、承認の要らないコメントが送られるまで |
| [エージェントどうしの連絡](tell.md) | tell が届くまでと、PR を止める動き |
| [PR の登録からマージまで](pull-requests.md) | 自動でマージする条件と、止まる理由 |
| [本番に出すまで](production.md) | 残っていることを集める方法と、できるようになる条件 |
| [エージェントを起こす](waking-agents.md) | 起こす方法と、起動し直す条件 |
| [使用量と上限](usage.md) | 会話の記録から数える方法と、上限を読む方法 |
| [留守中のまとめ](while-away.md) | 離れていた時間の決め方と、案件ごとの 1 枚に載せるもの、エージェントが書く文 |
| [すべての案件から探す](search.md) | 探すものと探さないもの、一致の決め方 |
| [アプリの窓を元に戻す](windows.md) | 起動し直した後に、窓とタブを元に戻す方法 |
| [エージェントのタブを置く端末](terminals.md) | Rex、Orca、cmux、tmux の選び方、タブの番号、文を送る前の確かめ方 |
| [守っていること](safeguards.md) | 断る操作、答えの確かめ方、秘密の値の置き場所 |
| [撮影用の hanabotti](filming.md) | 架空のデータで別に動かすときの、本物との違い |
| [お試し用の hanabotti](trial.md) | 本物のエージェントで別に動かすときに、ふだんのものを守る方法 |

## Mac の中

オーナーの Mac の中で、どのプログラムが何をやり取りするかが分かる図。

```mermaid
flowchart TB
    owner(["オーナー"])
    app["Hanabotti.app<br>WKWebView と通知"]
    browser["ブラウザ<br>答えは送れない"]
    service["サービス<br>hanabotti serve"]
    db[("SQLite")]
    cli["CLI と hook<br>hanabotti"]
    subgraph rex["Rex、Orca、cmux、tmux のどれか"]
        agent["エージェント<br>Claude Code"]
    end

    owner -->|"答え、承認"| app
    owner -->|"見る"| browser
    app -->|"HTTP: 答え、操作"| service
    service -->|"SSE: 変化、通知"| app
    browser <-->|"HTTP と SSE"| service
    owner -->|"仕事の登録と開始"| cli
    service <-->|"記録を読み書き"| db
    cli <-->|"記録を読み書き"| db
    agent -->|"コマンドと hook の実行"| cli
    cli -->|"未読の件数、オーナーの答え"| agent
    service -->|"rex、orca、cmux、tmux: タブを開く、画面を見る、文を送る"| rex
    cli -->|"rex、orca、cmux、tmux: タブを開く"| rex
```

- サービスと CLI は、同じ実行ファイル `hanabotti`。launchd がサービスを動かし、止まれば起動し直す。
- サービスは `127.0.0.1` だけで待ち受ける。ほかの機械からはつながらない。
- **CLI はサービスを通さず、SQLite を直接読み書きする。** サービスは 0.5 秒ごとに SQLite の変化を調べ、変わっていれば画面に知らせる。
- 画面のファイルは実行ファイルに埋め込んである。アプリとブラウザは同じ画面を開くが、答え、質問への書き込み、エージェントへの指示、自動で進む範囲の変更、「本番に出すまで」の変更、すべてを止めることと再開を送れるのはアプリだけ（[守っていること](safeguards.md)）。連絡を済みにする、タブを開くなどの操作は、ブラウザでもできる。
- **アプリは、変化の知らせ（SSE）を全体で 1 本だけ受け取り、開いているすべてのページに渡す。** WebKit はサービスへの接続を全ページ合わせて 6 本までしか開かないので、ページごとに 1 本ずつ使うと、6 枚目から読み込みが止まる。ブラウザで開いたページは、見えている間だけ、自分で 1 本ずつ受け取る。見えなくなると接続を閉じ、また見えたときにつなぎ直して 1 回読み直す。見えないまま開いたページは、最初の 1 回だけ読む。同時に見えているページが 6 つ以上あると、ブラウザでも読み込みが止まる。
- オーナーが自分で Rex の中で開いた Claude Code も、`packaging/claude-hooks.json` の hook から、許可待ちや質問を SQLite に書く。連絡の一覧に出る。

## 外とのつながり

サービスが、外と何をやり取りするかが分かる図。

```mermaid
flowchart LR
    stores[("Keychain と<br>設定ファイル")]
    service["サービス"]
    slack["Slack"]
    linear["Linear"]
    gh["gh"]
    github["GitHub"]
    gcloud["gcloud"]

    stores -->|"トークン、設定"| service
    slack -->|"新しいメッセージ<br>（Socket Mode）"| service
    service -->|"取りこぼしの確認、<br>承認済みの文"| slack
    service -->|"チケットの読み取り、<br>コメント"| linear
    service -->|"PR の状態、コメント、<br>レビュー依頼の読み取り、<br>マージ、承認済みの文"| gh
    gh <-->|"API"| github
    service -->|"ログインの確認"| gcloud
```

エージェントが使う CLI が、外と何をやり取りするかが分かる図。

```mermaid
flowchart LR
    stores[("Keychain と<br>設定ファイル")]
    cli["CLI"]
    slack["Slack"]
    linear["Linear"]
    gh["gh"]
    github["GitHub"]
    gcloud["gcloud"]

    stores -->|"トークン、設定"| cli
    cli -->|"下書きの送り先と、<br>見る場所の確認"| slack
    cli -->|"チケットとドキュメントの<br>作成と変更、<br>下書きの送り先の確認"| linear
    cli -->|"PR の読み取り、<br>下書きの送り先の確認"| gh
    gh <-->|"API"| github
    cli -->|"ログインの確認"| gcloud
```

- GitHub には `gh` を通してつなぐ。hanabotti は GitHub のトークンを持たない。
- GitHub と Linear の通知は、それぞれの Slack アプリからの DM として届く。GitHub アプリの DM を使わないときは、コメントとレビュー依頼を GitHub から直接読む（[外からの連絡](incoming-messages.md#github-を直接読む)）。PR の状態は 25 秒ごとに GitHub へ、チケットは 1 分ごとに Linear へ聞きに行く。
- Slack と Linear は省ける。設定ファイルに Slack の項目が無ければ Slack につながず、Linear の通知は届かない。Keychain に Linear の API キーが無ければ、Linear には聞きに行かない。
- エージェントは、これらの図のほかに、自分で `gh` や MCP のツールも使う。使えない操作は guard が断る（[守っていること](safeguards.md)）。

## 関係するファイル

`src/main.rs`（入り口）、`src/serve.rs`（サービスが並行で動かすもの）、`src/github.rs`（`gh`）、`src/logins.rs`（`gcloud`）、`src/hook.rs`（オーナーが開いた Claude Code の hook）、`app/Sources/Hanabotti/ServiceClient.swift`（アプリとサービスの通信）、`app/Sources/Hanabotti/PageWindows.swift`（開いているページ）、`web/src/api.ts` と `web/src/events.ts`（画面の読み込みと変化の知らせ）、`web/src/route.ts`（案件の画面の路線図の中身）、`packaging/`（launchd と hook の設定）
