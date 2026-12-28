---
type: kinds
title: "kusara の種類"
kusara:
  id: kinds
---

# kusara の種類

[kusara](https://github.com/reedom/kusara) が読む文書の種類。kusara は、コードを変えたときに、見直す文書を見つける道具。

対象は、いまの作りを書いた [docs/architecture/](architecture/README.md) と、いま使える機能を書いた [docs/guide/](guide/README.md) の文書だけ。日付の付いた設計、計画、結果の文書は、その時の記録で、コードに合わせて直さないので入れない。リポジトリの一番上の README も入れない。先頭に書いた情報が、GitHub の画面に表として出るため。開発の手順を書いた [docs/development.md](development.md) も、使う人の機能ではないので入れない。

文書を足すときは、先頭の `modules` に、その文書が説明しているファイルだけを書く。`src/` のように広く書くと、関係のない変更でも知らされる。

## Manifest

```yaml
kinds:
  - name: architecture
    path_globs: ["docs/architecture/*.md"]
    id_pattern: "architecture:{slug}"
  - name: guide
    path_globs: ["docs/guide/*.md"]
    id_pattern: "guide:{slug}"
  - name: kinds
    path_globs: ["docs/kinds.md"]
    id_pattern: "kinds"
    singleton: true
```
