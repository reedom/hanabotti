---
type: architecture
title: "外からの連絡"
kusara:
  id: architecture:incoming-messages
  modules:
    - src/slack.rs
    - src/slack/catchup.rs
    - src/slack/socket.rs
    - src/classify.rs
    - src/classify/
    - src/store.rs
    - src/follow.rs
    - src/routing.rs
    - src/feedback.rs
    - src/feedback/
---

# 外からの連絡

[hanabotti の作り](README.md) の 1 つ。Slack のメッセージ、Slack に届く GitHub と Linear の通知、Slack を使わずに GitHub から直接読むコメントとレビュー依頼を扱う。CI の結果とマージは [PR の登録からマージまで](pull-requests.md) にある。

設定ファイルに `self_user_id` と `workspace_url` が無ければ、Slack の受信は動かず、連絡の画面には「Slack は使っていない」と出る。警告も障害の通知も出ない。設定があるのにトークンが無いときは、接続できていないと知らせる。Linear の通知も Slack を通るので届かない。GitHub は [直接読む](#github-を直接読む)。`github_dm` と `linear_dm` は 1 つずつ省け、省いたアプリの DM は、そのアプリの通知としては仕分けず、ほかのアプリの DM と同じに扱う。

## Slack から届いてから渡るまで

メッセージ 1 つが、受け持つエージェントに渡るまでの順番が分かる図。

```mermaid
%%{init: {"sequence": {"width": 110, "actorMargin": 20}}}%%
sequenceDiagram
    participant S as Slack
    participant V as サービス
    participant D as SQLite
    participant W as 待ち受けの hook
    participant A as エージェント

    S->>V: 新しいメッセージ
    opt 見ている場所
        V->>D: 配達を書く<br>（返信、投稿）
    end
    opt 一覧に出すもの
        V->>D: 決まった規則で<br>仕分けた出来事を書く
    end
    V->>S: 受信済みを返す
    loop 1 秒ごと
        V->>D: 新しい出来事を読み、<br>宛先の仕事を決める
        V->>D: 配達を書く（連絡）
    end
    W->>D: 自分の仕事の未読を<br>調べる（0.5 秒ごと）
    W->>A: 未読の件数だけを<br>伝えて起こす
    A->>D: hanabotti inbox<br>で読む
```

- 書けてから受信済みを返す。書けなければ返さず、Slack がもう一度送る。
- 同じ配達は 2 回書かれない。見ている場所の配達が先にあれば、同じ仕事に連絡としては渡さない。
- 起こすときに渡すのは件数だけ。外から来た文は、`inbox` の結果の中で、外の文と分かる形で渡す。
- 見ている場所でも、連絡の一覧に出すものでもないメッセージは、どこにも残さない。
- 受信できなかった分は、つながったときと 10 分ごとに Slack から読み直す。
- 終えた仕事は宛先にならず、見ている場所の投稿も受け取らない。終えたときに対応の終わっていなかった連絡は、同じ連絡を持つ仕事がほかに無ければ、総合コンシェルジュに渡す。総合コンシェルジュがいなければ、オーナーへの通知に戻る。連絡の一覧に無いスレッドの返信は、ほかに受け取る先が無いので、再開したときのエージェントが読む。

## GitHub を直接読む

`github_dm` が無いとき（Slack を使わないときを含む）は、サービスが `gh` で GitHub を直接読む。`github_dm` があるときは読まず、Slack の GitHub アプリが送るものだけが届く。このアプリの定期の知らせは組織が対象なので、個人のリポジトリも見たいときは `github_dm` を省く。

何を、いつ読むかが分かる図。

```mermaid
flowchart TB
    monitor["25 秒ごと:<br>登録した PR の状態を読む"] --> changed{"最後の変更の時刻が<br>前と違うか"}
    changed -->|"はい"| read["その PR のコメント、<br>レビュー、行のコメントを読む"]
    read --> deliver["出来事を記録し、<br>同じ確認の中で配達する"]
    deliver --> merge["マージしてよいかを決める"]
    changed -->|"いいえ"| merge
    other["60 秒ごと:<br>GitHub の通知とレビュー依頼を見る"] --> subject["登録した PR 以外の<br>コメントと依頼を記録する"]
```

- 読むのは、ほかの人が公開したものだけ。`gh` のユーザーが書いたものは読み飛ばす。エージェントもオーナーの名前で書くので、区別できないため。書きかけのレビューと、本文の無い「コメントだけ」のレビューも読み飛ばす。後者の行のコメントは読む。
- 種類、重要度、bot と `ignored_actors` と `ai_reviewers` の扱いは、Slack の GitHub アプリの通知と同じ決まり（`src/classify/github.rs`）を使う。本文に `@自分の名前` があればメンションになる。本文のある承認はコメントとして渡し、本文の無い承認だけを承認にする。
- 登録した PR は、PR の `updatedAt` が前に読んだ値と違うときだけ読む。前の値より後に公開されたものを読み、初めては 24 時間さかのぼる。`updatedAt` は 1 秒単位なので、5 秒たつまでは読んだ値を残さず、次の確認でもう一度読む。同じものは `source_id` が同じなので、2 回は届かない。
- 読めないか記録できなかった PR は、その確認ではマージしない。CI の結果は届き、GitHub の障害として扱う。
- それ以外は、参加している理由の通知（コメント、メンション、担当、作者、レビュー依頼、チームへのメンション、手動の購読）が指す PR と issue を読む。前に読めた時刻の 5 分前からを対象にする。読めないものがあると次も同じ範囲を読み直し、GitHub がほかには答えているのに 5 回続けて読めないものは飛ばす。
- レビュー依頼は、自分あての依頼がある開いた PR を検索する。依頼した時刻が `source_id` に入るので、もう一度頼まれると再び出る。検索にすべて答えが返ったときだけ、無くなった依頼を済みにする。
- 試しの実行（`HANABOTTI_DB`）で本物の `gh` を使うときは、通知とレビュー依頼を読まない。

## 宛先の決め方

連絡の一覧に入った出来事を、どの仕事に渡すかの決め方が分かる図。

```mermaid
flowchart TB
    event["新しい出来事"] --> kind{"どこから<br>来たか"}
    kind -->|"GitHub"| pull{"登録した<br>PR か"}
    kind -->|"Linear"| ticket{"チケットを持つ<br>仕事があるか"}
    kind -->|"Slack"| text{"仕事が 1 つに<br>決まるか"}
    kind -->|"Claude Code"| list
    pull -->|"はい"| one["PR を持つ<br>仕事に渡す"]
    ticket -->|"はい"| all["持つ仕事<br>すべてに渡す"]
    text -->|"はい"| only["その仕事に<br>渡す"]
    pull -->|"いいえ"| rest{"オーナーの対応が要り、<br>総合コンシェルジュがいるか"}
    ticket -->|"いいえ"| rest
    text -->|"いいえ"| rest
    rest -->|"はい"| concierge["総合コンシェルジュに渡す"]
    rest -->|"いいえ"| list["連絡の一覧だけに残す"]
```

- 仕事に渡すのは、GitHub のコメント、メンション、修正の依頼、Linear のコメントとメンション、Slack の DM とメンション。ほかの出来事は、図の「いいえ」と同じに扱う。
- チケットを持つ仕事が無ければ、親のチケットを持つ仕事を探す。Slack では、文にあるチケットの番号と PR の URL から探す。
- 総合コンシェルジュは、読んだ連絡を `hanabotti pass` で別の仕事に渡せる。
- 案件の実装が持つチケットへのコメントは、案件に渡す。意味を決めるのは案件のエージェントのため。
- 見ているスレッドや DM の返信として、もう仕事に渡っているものは、総合コンシェルジュには渡さない。
- AI のレビュー以外の bot のコメントは、仕事に渡さない。
- PR が[別の仕事へ移る](pull-requests.md#別の仕事へ移す)と、対応の済んでいないコメントとレビューは移した先に届き直す（`routing::move_comments`）。済んだものには移した先でも済みの印を残すので、同じものを読み直しても 2 回は届かない。
- 返信か連絡を渡すと、受け取った仕事が持つ PR の「マージしてよい」を取り消す。PR が分かっていれば、その PR だけを取り消す。案件が受け取ったときは取り消さず、案件のエージェントが対応を終えるまで、実装の PR のマージを止める。

起こす仕組みは [エージェントを起こす](waking-agents.md) にある。

## 関係するファイル

`src/slack/socket.rs`（受信）、`src/slack/catchup.rs`（読み直し）、`src/classify.rs` と `src/classify/`（仕分け）、`src/store.rs`（出来事の記録）、`src/follow.rs`（見ている場所）、`src/routing.rs`（宛先）、`src/feedback.rs`（GitHub のコメントとレビューを直接読む）、`src/feedback/inbox.rs`（通知とレビュー依頼）
