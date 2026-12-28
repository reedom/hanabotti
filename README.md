<p align="center">
  <img src="docs/images/icon.png" width="128" alt="hanabotti のアイコン">
</p>

<h1 align="center">hanabotti</h1>

<p align="center">
  <strong>AI に任せた仕事を、あなたの判断が要るところだけに絞って届ける Mac アプリ。</strong><br>
  Claude Code を何体も並べて動かしても、タブを見て回らなくてよくなります。
</p>

![案件の画面。左の路線図で、4 本の作業の線に作業中のエージェントの顔が並ぶ。右の欄に、Slack へ送る文面の確認が 1 件、回答待ちで出ている](docs/images/overview.png)

エージェントは、実装し、PR を作り、CI の失敗を直し、マージ後の動作確認まで進めます。あなたは、届いた質問に答えます。

## AI に入れてもらう

Claude Code に、次の文を貼ってください。

```text
https://github.com/reedom/hanabotti を clone して、docs/guide/install.md を読んでください。
そのとおりに、この Mac に hanabotti を入れてください。
最初に、使う端末と、Slack と Linear を使うかを、私に聞いてください。
トークンの登録と、ログインは、私がします。することを 1 つずつ教えてください。
~/.claude/settings.json は、変える内容を見せて、私が認めてから変えてください。いまある設定は消さないでください。
最後に、画面が開くことを確かめてください。
```

自分で入れるときは [hanabotti を入れる](docs/guide/install.md) へ。

## 何が変わるか

### <img src="docs/images/face-asking.svg" width="28" alt=""> 答えるだけで、仕事が進む

何体動かしていても、質問と許可の確認は 1 つの欄に集まります。背景とおすすめを読んで選ぶと、止まっていた作業が動き出します。

<img src="docs/images/question.png" width="401" alt="回答待ちの質問のカード。止まっている作業、背景、おすすめ、2 つの選択肢が並び、「答えて次へ」のボタンがある">

### <img src="docs/images/face-work.svg" width="28" alt=""> だれが何をしているかが、顔と線で分かる

作業ごとの線が、実装、PR、マージ、dev と QA の確認へ伸びていきます。動いているエージェントの顔が、いまいる所に出ます。

<img src="docs/images/route.png" width="634" alt="路線図。4 つの作業が、上から QA の確認待ち、dev の確認待ち、PR のテスト中、実装中の所にいる。実装中の作業には、エージェントの顔が出ている">

### <img src="docs/images/face-idle.svg" width="28" alt=""> 分からない所を、指して聞ける

エージェントが作った図の一部を囲むか、文を選んで、「これなに？」と書くだけです。返事は、その場に出ます。

<img src="docs/images/ask.png" width="460" alt="図の中のページを移るボタンを囲んで「これなに？」と聞き、エージェントの返事がすぐ下に出ている">

### <img src="docs/images/face-busy.svg" width="28" alt=""> どこまで任せるかを、段階で選べる

PR の作成、マージ、dev 確認、QA 確認のうち、選んだ所までは聞かずに進み、そこで止まります。**自分で登録した PR は、初めは QA 確認までなので、CI やレビューなどの[条件](docs/guide/manual.md#pr-を任せる)がそろうと自動でマージされます。**

<img src="docs/images/reach.png" width="633" alt="PR の行。「自動で進む範囲」に、全体と同じ、PR 作成まで、マージまで、dev 確認まで、QA 確認までが並び、QA 確認までが選ばれている">

## ほかにできること

- エージェントが聞かずに決めたことを、後から読んで追いつける
- 返信や CI の失敗が届くと、待っているエージェントを起こす
- Claude の利用の上限で止まったエージェントを、上限が戻った後に続けさせる
- Slack への文面は、あなたが承認するまで送らない
- GitHub、Slack、Linear の「自分が動くべきこと」を 1 つの一覧に集め、macOS の通知とメニューバーの件数で知らせる
- すべての案件から、前に決めたことや答えを探す
- 案件ごとの使用量と、Claude の上限までの残りを見る
- エージェントと自動マージを、ボタン 1 つですべて止める

詳しくは [hanabotti でできること](docs/guide/README.md) へ。

## 要るもの

- macOS 15 以降の Mac
- [Claude Code](https://code.claude.com/docs)。エージェントは本物の Claude Code なので、動かした分の使用量がかかります
- [GitHub CLI](https://cli.github.com/)
- エージェントのタブを開く端末: Rex、Orca、cmux、tmux のどれか 1 つ
- 組み立てるための Command Line Tools（Swift）、Rust、Node.js、pnpm

Slack と Linear は、無くても使えます。

## 文書

| 知りたいこと | 文書 |
| --- | --- |
| 何ができるか | [hanabotti でできること](docs/guide/README.md) |
| 入れ方、設定、端末の選び方、止め方 | [hanabotti を入れる](docs/guide/install.md) |
| 使い方と、細かい決まり | [hanabotti の使い方](docs/guide/manual.md) |
| 仕組み | [hanabotti の作り](docs/architecture/README.md) |
| 直し方、テスト | [開発](docs/development.md) |
| 弱点の知らせ方 | [弱点の知らせ方](SECURITY.md) |

## ライセンス

MIT。[LICENSE](LICENSE) を見てください。
