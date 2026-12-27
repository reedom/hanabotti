---
type: architecture
title: "撮影用の hanabotti"
kusara:
  id: architecture:filming
  modules:
    - src/stage/mod.rs
    - src/apart.rs
    - src/stage/play.rs
    - src/stage/story.rs
    - src/stage/outside.rs
    - packaging/build-other-app.sh
    - app/Sources/HanabottiCore/AppKey.swift
    - app/Sources/Hanabotti/ServiceClient.swift
  related:
    - guide:video-scenarios
---

# 撮影用の hanabotti

[hanabotti の作り](README.md) の 1 つ。使い方は [動画のシナリオの素材](../guide/video-scenarios.md#撮影の準備) にある。

`hanabotti stage start` は、架空のデータが入った hanabotti を、ふだんのものとは別に動かす。画面と記録の仕組みは本物で、エージェント、GitHub、Slack だけを筋書きが演じる。

何が本物で、何を筋書きが演じるかが分かる図。

```mermaid
flowchart LR
    person(["撮る人"])
    page["画面<br>本物と同じ"]
    data[("撮影用の SQLite")]
    subgraph story["筋書き"]
        agents["エージェントの役"]
        outside["GitHub と Slack の役"]
    end

    person -->|"答え、操作"| page
    page <--> data
    data -->|"未読"| agents
    agents -->|"返事、作業、確認結果"| data
    outside -->|"PR の状態、レビュー、返信"| data
    person -->|"stage next"| outside
```

- 「すべて止める」を押すと、エージェントの役もターンを終えて止まり、筋書きも進まない。GitHub と Slack の役は動き続ける。
- **筋書きは、本物のエージェントが使うコマンドと同じ関数で記録を書く。** 画面に、本物では起こらない並びは出ない。データの形が変わると、場面ごとのテスト（`src/stage/tests.rs`）が失敗する。
- 自動マージ、CI の結果とレビューの指摘の知らせ、文面の送信は、本物のサービスと同じコードが判断する。つなぐ先だけが、記憶の中の GitHub と Slack になっている。
- 応えるまでの間は、いつも同じ秒数。始まりのデータの時刻は、始めた時から逆に数える。
- 筋書きに無いことを聞かれたり、頼まれたりしたときは、決まった短い返事をする。

## 撮影用のアプリ

`packaging/build-other-app.sh stage` は、ふだんのアプリと同じコードから、識別子（`com.reedom.hanabotti.stage`）と実行ファイルの名前（`HanabottiStage`）の違う別のアプリを作る。別のアプリなので、macOS は窓、件数、通知、通知の許可を分けて扱い、ふだんのアプリの入れ替えにも巻き込まれない。

- **撮影用かどうかは、`Info.plist` の `HanabottiBeside` で決める。** 環境変数で決めると、残った通知を押したときに変数なしで起動し、ふだんのサービスにつながってしまう。
- つなぐ先のポートは、データの場所にある目印から読む。目印が無いときと、ふだんのポートが書いてあるときは、何も出さずに終わる。
- サービスとの接続が切れると終わる。`stage start` のたびに新しく開き、前の撮影の通知を消す。画面が残すもの（書きかけの文など）は、記憶の中だけに置く。
- 外のリンクは開かず、開かないことを伝える。ログイン項目には登録しない。

## ふだんのものを守る

- 設定ファイルと Keychain を読まない。`gh`、Rex、Slack、Linear、`gcloud` も使わない。通信は、自分のポート（ふだんの隣の 47823）で待ち受けることと、`stage next` と `stage stop` がそこに話すことだけ。
- 「Rex で開く」と、連絡を開く操作は断る。
- データは `~/Library/Caches/hanabotti-stage` に置く。始めるときに目印のファイルを作り、**目印のある場所で、自分が作る名前のファイルだけを消す。** 目印が無いのに中身がある場所と、ふだんのデータの場所は、リンクを経由していても断る。ふだんのポートも断る。
- `stage next` と `stage stop` は、目印のファイルにある合い言葉を付けて話す。合い言葉の合わない相手は止めない。

## 関係するファイル

`src/stage/mod.rs`（コマンドと、動かすもの）、`src/apart.rs`（データの場所と、動いているものへの連絡。[お試し用](trial.md) と共通）、`src/stage/story.rs`（題材と場面）、`src/stage/play.rs`（エージェントの役）、`src/stage/outside.rs`（GitHub と Slack の役）、`packaging/build-other-app.sh`（撮影用とお試し用のアプリ）、`app/Sources/HanabottiCore/AppKey.swift` と `app/Sources/Hanabotti/ServiceClient.swift`（アプリがつなぐ先）。
