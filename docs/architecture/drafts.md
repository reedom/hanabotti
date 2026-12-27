---
type: architecture
title: "下書きの送信"
kusara:
  id: architecture:drafts
  modules:
    - src/outbox.rs
    - src/unapproved.rs
    - src/github_reply.rs
    - src/slack/api.rs
    - src/linear.rs
    - src/follow.rs
---

# 下書きの送信

[hanabotti の作り](README.md) の 1 つ。エージェントが `hanabotti draft` で出した文を、オーナーの承認の後に、オーナーの名前で送る。Slack への投稿と Linear のコメントは、必ずここを通る。Linear のコメントには、[承認なしで送るもの](#承認なしで送るコメント)がある。Linear のチケットとドキュメントの作成と書き直しは、承認を待たない。GitHub のコメントと返信はここを通らず、エージェントが承認を待たずに `gh` で書く（[守っていること](safeguards.md)）。`hanabotti draft` は GitHub 宛てを断り、`gh` での書き方を伝える。断るようにする前に出された GitHub 宛ての下書きは、承認すれば今も送る。 Slack の設定が無ければ、Slack への下書きは、設定が無いと伝えて断る。Linear への下書きに、Slack の設定は要らない。

## 承認から送信まで

下書きが送られるまでに、だれが何を確かめるかが分かる図。

```mermaid
%%{init: {"sequence": {"width": 110, "actorMargin": 20}}}%%
sequenceDiagram
    participant A as エージェント
    participant C as CLI
    participant D as SQLite
    participant V as サービス
    participant X as Slack、Linear
    actor O as オーナー

    A->>C: hanabotti draft<br>（送り先のリンクと文）
    C->>X: 送り先の名前と、<br>返信する元の文を聞く
    C->>D: 下書きを質問として書く
    O->>V: アプリで確かめ、<br>必要なら直して承認する
    V->>D: 承認した文を書く
    V->>D: 送信中にする
    V->>X: 1 回だけ送る
    alt 送れた
        V->>D: 送信済みにし、<br>送った文の配達を書く
    else そのほか
        V->>D: 理由を付けて、<br>質問を開き直す
    end
```

- 画面に出る送り先は、エージェントの言葉ではなく、送り先のサービスに聞いたもの。
- 送る前に「送信中」と書く。途中で止まっても、送っていないとは扱わないため。
- Slack に送れると、そのスレッドか DM を、その仕事が見る場所に足す。

## 送信の状態

送れたか分からないときに、どこへ進むかが分かる図。

```mermaid
stateDiagram-v2
    state "承認済み" as approved
    state "送信中" as sending
    state "送信済み" as sent
    state "送れなかった" as not_sent
    state "届いたか分からない" as unknown

    [*] --> approved: オーナーが承認
    approved --> sending: サービスが取り出す
    sending --> sent: 送り先が受け取った
    sending --> not_sent: 確かに送っていない
    sending --> unknown: 送れたか分からない
    not_sent --> approved: オーナーがもう一度承認
    unknown --> approved: オーナーがもう一度承認
    unknown --> sent: オーナーが、届いていたと答える
    sent --> [*]
```

- 「分からない」になるのは、送り先の返事がはっきりしないときと、送信中にサービスが止まったとき。
- **自動では送り直さない。** 同じ文が 2 回届くのを防ぐため。
- 「送れなかった」と「分からない」では、質問が「回答待ち」に戻る。オーナーは、送らずに終えることもできる。
- 「分からない」の間、エージェントは下書きを取り下げられない。

## 承認なしで送るコメント

オーナーが担当のチケットへの、だれも呼ばないコメントだけは、承認を待たない。いつ、どこで条件を確かめるかが分かる図。

```mermaid
flowchart TD
    draft["hanabotti draft"] --> first{"CLI が確かめる<br>条件をすべて満たすか"}
    first -->|"はい"| going["承認済みと同じ列に入れる<br>（is_unapproved のフラグ）"]
    first -->|"いいえ、分からない"| card["回答待ちに出す"]
    going --> second{"サービスが送る直前に<br>もう一度確かめる"}
    second -->|"はい"| post["1 回だけ送る"]
    second -->|"いいえ、分からない"| card
    post -->|"断られた、<br>送れたか分からない"| card
```

条件は `src/unapproved.rs` にまとめてある。

- チケットの担当者の ID が、API キーの持ち主の ID と同じ。名前は同じ人がいるので比べない。
- 仕事のチケットか、その子。エージェントは `hanabotti project ticket` で仕事にチケットを足せるので、これだけでは守りにならない。関係の無い人のチケットに書かないことは、担当者の条件が守る。
- チケットそのものへの新しいコメント。
- 人へのメンションになりうるものが無い。`@`、文字参照、Linear のタグ、読み切れないアドレスは、メンションでなくても承認に回す。
- 同じチケットに同じ文を出していない。オーナーが直して送った文面の元の文、承認待ちのもの、オーナーが「送らない」と答えたものも含む。
- そのチケットへの文面に、オーナーが「送らない」と答えたり、何か書いたりしていない。直した文も、オーナーが見てから送る。オーナーがそのチケットへの文面を承認すると、次の文からはまた承認なしになる。承認の後に、前の文面を断るか、前の文面（送り終えたものも含む）へ何か書くと、次の承認まではまた見てもらう。`follows` が指す文面に答えていれば、その後の承認があっても見てもらう。

条件は hanabotti が確かめ、エージェントが申告する欄は無い。2 回目に確かめるのは、待つ間に担当者や仕事のチケットが変わることがあるため。送信中にサービスが止まったときは、「[送信の状態](#送信の状態)」の「届いたか分からない」になり、自動では送り直さない。

オーナーの承認と区別するため、質問の `answered_by` は `rule` にする。オーナーが後から承認した下書きは `user` になる。文が事実の報告かどうかは hanabotti には分からないので、約束や依頼を書かないことは、エージェントへの指示で守らせる。

オーナーが[すべて止めている](safeguards.md#すべて止める)間は、承認なしのコメントを送らずに待たせる。オーナーが承認した文面は送る。

この仕組みができる前に出された下書きと、承認待ちになった下書きは、条件を満たしていても自動では送らない。

## 関係するファイル

`src/outbox.rs`（承認と送信の状態）、`src/unapproved.rs`（承認なしで送る条件）、`src/slack/api.rs`、`src/linear.rs`（送り先ごとの送信と、送れたかの判断）、`src/github_reply.rs`（GitHub 宛てを断る文と、前からある下書きの送信）、`src/follow.rs`（送った場所を見る場所に足す）、`src/cli.rs`（下書きを作る）
