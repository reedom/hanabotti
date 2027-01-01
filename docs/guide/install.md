---
type: guide
title: "hanabotti を入れる"
kusara:
  id: guide:install
  depends_on:
    - guide:features
  modules:
    - packaging/install.sh
    - packaging/build-app.sh
    - packaging/build-other-app.sh
    - packaging/claude-hooks.json
    - packaging/slack-manifest.json
    - packaging/com.reedom.hanabotti.plist
    - src/config.rs
---

# hanabotti を入れる

hanabotti は、この Mac の中で動くサービスと、その画面を開く Mac アプリでできている。どちらも手元で組み立てる。

いちばん短いのは、GitHub だけで使う入れ方。[要る道具](#要る道具)と[入れる](#入れる)の 2 つで終わる。Slack と Linear は、後からでも足せる。

この文書では、hanabotti を使い、許可を出し、最後に決める人を「オーナー」、仕事を受け持つ AI（端末のタブで動く Claude Code）を「エージェント」と呼ぶ。

## AI に入れてもらう

Claude Code に、次の文を貼る。

```text
https://github.com/reedom/hanabotti を clone して、docs/guide/install.md を読んでください。
そのとおりに、この Mac に hanabotti を入れてください。
最初に、使う端末と、Slack と Linear を使うかを、私に聞いてください。
トークンの登録と、ログインは、私がします。することを 1 つずつ教えてください。
~/.claude/settings.json は、変える内容を見せて、私が認めてから変えてください。いまある設定は消さないでください。
最後に、画面が開くことを確かめてください。
```

この文書を読んで進める AI は、次を守る。

- **「人がする」と書いた所は、代わりに行わない。** することを 1 つずつ伝え、終わったと聞いてから、確かめる命令で次に進む。ほかの所は AI が行う。
- トークンと API キーの値を、会話に貼ってもらわない。読み出さない。登録は、その人が自分のターミナルで行う。
- 道具を入れるときと、`~/.zshrc` のような設定を変えるときは、先に伝えて了解を得る。
- 設定ファイルと hook がもうあるときは、上書きせずに足す。`~/.claude/settings.json` には秘密が入っていることがあるので、全体を会話に出さず、変える所だけを見せる。
- 確かめる命令の結果がこの文書と違い、直し方も書いていなければ、先に進まずに、出たものを伝える。
- 終わったと伝える前に、[登録した PR が自動でマージされること](#8-使い始める)を必ず伝える。

## 要る道具

macOS 15 以降の Mac で動く。Apple シリコンの Mac で確かめている。Intel の Mac では確かめていない。

| 道具 | 使うところ | 調べる命令 | 出るはずの結果 | 無いとき |
| --- | --- | --- | --- | --- |
| Swift 6.0 以降 | アプリの組み立て | `swift --version` | `Apple Swift version 6` を含む行 | `xcode-select --install`。Xcode は無くてよい。出た窓で「インストール」を押すのは**人がする**。終わってから、もう一度調べる |
| Rust | サービスの組み立て | `cargo --version` | 版の番号 | `brew install rust` |
| Node.js | 画面の組み立て | `node --version` | 版の番号 | `brew install node` |
| pnpm | 画面の組み立て | `pnpm --version` | 版の番号 | `brew install pnpm` |
| [GitHub CLI](https://cli.github.com/) | PR の確認とマージ | `command -v gh` | `/opt/homebrew/bin/gh` | `brew install gh` |
| [Claude Code](https://code.claude.com/docs) | エージェント | `command -v claude` | `claude` の場所 | リンク先の手順で入れ、`claude` を一度開いてログインする（**人がする**） |
| Rex、Orca、cmux、tmux のどれか 1 つ | エージェントのタブを開く | アプリがあるか。Orca は `command -v orca` も。tmux は `tmux -V` | Orca は `orca` の場所。tmux は 3.2 以降 | どれも使っていなければ、`brew install tmux` で tmux を使う |

- `brew` が無ければ、[Homebrew](https://brew.sh/) を先に入れる（**人がする**）。
- Orca のアプリはあるのに `orca` が見つからなければ、Orca の設定で命令を使えるようにしてもらう（**人がする**）。
- Rust 1.92、Node.js 26、pnpm 10.14 と 12.10 で組み立てを確かめている。もっと古い版で動くかは確かめていない。
- `gh` が別の場所にあるときは、手順 3 で設定ファイルに `gh_path = "<場所>"` を書く。

## 入れる

### 1. GitHub にログインする

```sh
gh auth status
```

`Logged in to github.com` と出れば済んでいる。出なければ、**人がする**: ターミナルで `gh auth login` を実行し、GitHub.com を選んで、ブラウザでログインする。

### 2. clone する

もう clone してあれば、そのフォルダを使う。

```sh
git clone https://github.com/reedom/hanabotti.git
cd hanabotti
```

この後の命令は、このフォルダの中で実行する。更新するときにも使うので、消さない場所に置く。

### 3. 端末を決める

使う端末に合わせて、[設定ファイル](#設定ファイル)を書く。初めてなら、下の節にある「動いているエージェントがいないことを確かめる」と「起動し直す」は要らない。

| 端末 | すること |
| --- | --- |
| Rex | 無し。設定ファイルが無ければ、Rex を使う |
| tmux | `terminal = "tmux"` を書く。`command -v tmux` が `/opt/homebrew/bin/tmux` でなければ、`tmux_path` も書く |
| Orca | [Orca の節](#rex-の代わりに-orca-を使う)の 1 と 2。フォルダは**人が決め**、作って登録するのは AI でもよい |
| cmux | [cmux の節](#rex-の代わりに-cmux-を使う)の 1 と 2。1 の、cmux の設定とパスワードは**人がする** |

### 4. サービスを入れる

```sh
packaging/install.sh
```

最後の行に `hanabotti is running at http://127.0.0.1:47822` と出る。`~/.local/bin/hanabotti` ができ、ログインするたびに自動で動く。

画面が返ることと、選んだ端末を使っていることを確かめる。

```sh
curl -s --retry 5 --retry-connrefused http://127.0.0.1:47822/api/board | grep -o '"terminal":"[^"]*"'
```

`"terminal":"tmux"` のように、選んだ端末の名前が出る。違う名前なら、設定ファイルの場所と書き方を見直す。何も出なければ、[ログ](#ログとデータ)の `serve.log` に理由がある。

### 5. 命令を使えるようにする

```sh
zsh -ic 'command -v hanabotti'
```

`~/.local/bin/hanabotti` の場所が出る。何も出なければ、`~/.zshrc` の最後に次の行を足して、もう一度確かめる。開いているターミナルには、開き直すと効く。

```sh
export PATH="$HOME/.local/bin:$PATH"
```

### 6. アプリを入れる

```sh
packaging/build-app.sh
```

`~/Applications/Hanabotti.app` ができて、窓が開く。質問に答えられるのは、このアプリだけ。アプリは、ログインしたときに自動で開くように登録される。

**人がする**:

- 窓が開き、上に「会話」と「回答待ち」が出ていることを見る。入れた直後は、仕事が 1 つも無い。
- 通知を許すかを macOS が聞いたら、許可する。許可しないと、質問が届いても通知が出ない。断ってしまったときは、システム設定の「通知」で Hanabotti を許可する。

### 7. Claude Code の hook を足す

`packaging/claude-hooks.json` の中身を、`~/.claude/settings.json` の `hooks` に足す。先に、いまの数を調べる。

```sh
grep -o 'hanabotti hook' ~/.claude/settings.json | wc -l
```

`9` なら、もう足してある。`0` なら足す。ほかの数なら、足りないものだけを足す。

1. ファイルがあれば、写しを取る（`cp ~/.claude/settings.json ~/.claude/settings.json.before-hanabotti`）。無ければ、`{}` だけのファイルを作ってから、写しを取る。
2. ファイルの一番外側に `hooks` が無ければ、`claude-hooks.json` の中身を値にして `"hooks": { … }` を足す。
3. `hooks` があれば、`Stop` のような項目ごとに足す。同じ名前の項目がもうあれば、その配列の最後に足す。項目ごと置き換えると、いまの hook が消える。

AI に任せているときは、**人が**変える内容を見て、認める。

確かめる命令:

```sh
python3 -m json.tool ~/.claude/settings.json > /dev/null && grep -o 'hanabotti hook' ~/.claude/settings.json | wc -l
```

`9` と出る。

次に、足した hook のほかは何も変わっていないことを、写しと比べて確かめる。設定の中身は出さない。

```sh
python3 - <<'CHECK'
import json, os
def others(path):
    settings = json.load(open(os.path.expanduser(path)))
    hooks = settings.pop("hooks", {})
    kept = {}
    for name, groups in hooks.items():
        rest = [group for group in groups if "hanabotti hook" not in json.dumps(group)]
        if rest: kept[name] = rest
    return settings, kept
now = "~/.claude/settings.json"
print("同じ" if others(now + ".before-hanabotti") == others(now) else "違う")
CHECK
```

`同じ` と出る。`違う` なら、写しから戻してやり直す。写しにも秘密が入っているので、確かめたら消す。

### 8. 使い始める

GitHub だけで使うなら、ここまでで終わり。連絡がどう届くかは [GitHub だけで使う](#github-だけで使う)にある。Slack か Linear を使うなら、下の節に進む。

**登録した PR は、条件がそろうと自動でマージされる。** 最初の PR を登録する前に、[マージされる条件](manual.md#pr-を任せる)を読む。マージさせたくなければ、登録するときに `--reach pull` を付ける。聞かれずに始まる実装も、初めは QA 確認まで自動で進む。手前で止めたければ、アプリで[新しく始まる実装の範囲](manual.md#新しく始まる実装の範囲)を先に選ぶ。

最初の仕事の頼み方は [PR を任せる](manual.md#pr-を任せる)と[総合コンシェルジュに任せる](manual.md#総合コンシェルジュに任せる)。tmux では、エージェントは[つなぐまで見えない](#iterm2-などで-tmux-を使う)。

## Slack を使う

1. **人がする**: Slack アプリを作り、ワークスペースに入れる。
   1. <https://api.slack.com/apps> で「Create New App」を押し、manifest から作る方法を選んで、`packaging/slack-manifest.json` の中身を貼る。
   2. 「Basic Information」の「App-Level Tokens」で、権限に `connections:write` を選んでトークンを作る。`xapp-` で始まる。
   3. アプリをワークスペースにインストールする。ユーザーのトークンが「OAuth & Permissions」に出る。`xoxp-` で始まる。ワークスペースによっては、管理者の承認が要る。承認を待つ間は、Slack の設定を書かずに Linear などを先に進め、承認されてから続ける。
2. **人がする**: トークンを、自分のターミナルで Keychain に登録する。値を AI との会話に貼らない。命令はクリップボードの中身を登録するので、**先に命令をターミナルに貼り、次にトークンをコピーしてから、Enter を押す。** 1 つずつ行う。

   `xapp-` のトークン:

   ```sh
   security add-generic-password -U -a "$USER" -s hanabotti-app-token -w "$(pbpaste)"
   ```

   `xoxp-` のトークン:

   ```sh
   security add-generic-password -U -a "$USER" -s hanabotti-user-token -w "$(pbpaste)"
   ```

   入れ違えていないかは、先頭の 5 文字だけを出して確かめる。上から `xapp-`、`xoxp-` と出る。これも**人がする**。

   ```sh
   security find-generic-password -s hanabotti-app-token -w | cut -c1-5
   security find-generic-password -s hanabotti-user-token -w | cut -c1-5
   ```

3. [設定ファイル](#設定ファイル)に `self_user_id` と `workspace_url` を書く。`github_dm` と `linear_dm` は省いてよい。自分の ID は `U` で始まるメンバー ID で、Slack の自分のプロフィールからコピーできる。
4. サービスを[再起動](#停止と再起動)して、つながったかを確かめる。

   ```sh
   curl -s --retry 5 --retry-connrefused http://127.0.0.1:47822/api/state | grep -o '"slack":"[^"]*"'
   ```

   `"slack":"connected"` と出る。`connecting` なら、少し待ってもう一度調べる。`auth_failed` なら、2 からやり直す。`off` なら、設定ファイルを見直す。連絡の一覧（<http://127.0.0.1:47822/inbox>）の上にも「Slack 接続中」と出る。

## Linear を使う

1. **人がする**: Linear の設定の「Security & access」で個人の API キーを作る。Slack のトークンと同じように、先に命令を貼り、キーをコピーしてから、Enter を押す。

   ```sh
   security add-generic-password -U -a "$USER" -s hanabotti-linear-key -w "$(pbpaste)"
   ```

   先頭の 8 文字だけを出して、Linear でコピーしたキーの先頭と同じかを見る。これも**人がする**。

   ```sh
   security find-generic-password -s hanabotti-linear-key -w | cut -c1-8
   ```

2. [設定ファイル](#設定ファイル)に `linear_workspace` を書いて、サービスを[再起動](#停止と再起動)する。省くと、チケットがリンクにならない。

API キーは、登録すると 1 分以内に使い始める。次の命令で `"linear":"ok"` と出れば、キーが見つかっている。`no_key` なら、登録できていない。

```sh
curl -s http://127.0.0.1:47822/api/board | grep -o '"linear":"[^"]*"'
```

入れるときに確かめるのは、ここまででよい。キーで本当に読めるかは、最初にチケットを付けた仕事で分かる。案件の画面のチケットに、題と状態が出る。エージェントがチケットにすることは [Linear のチケット](manual.md#linear-のチケット)にある。

## 設定ファイル

場所は `~/.config/hanabotti/config.toml`。フォルダが無ければ作る。どの項目も省ける（`terminal` を `orca` にしたときの `orca_folder` だけは要る）。ファイルが無ければ、Slack を使わずに起動する。もうファイルがあるときは、要る行だけを足す。`[repositories.…]` より後に書いた行は、そのリポジトリの設定になるので、ほかの項目はその前に書く。

```toml
# Slack を使うときの項目。self_user_id と workspace_url は、両方書くか、両方省く
self_user_id = "U..."                 # 自分の Slack ID
workspace_url = "https://example.slack.com"
github_dm = "D..."                    # GitHub アプリとの DM。省くと、コメントとレビュー依頼を GitHub から直接読む
linear_dm = "D..."                    # Linear アプリとの DM。省くと、このアプリの知らせも、ふつうの Slack の DM として扱う

# Slack を使わなくても書ける項目
ignored_actors = ["github-actions[bot]"]   # 省くと空
ai_reviewers = []                          # 省くと空
linear_workspace = "example"          # linear.app/ の次の名前。省くとチケットがリンクにならない
terminal = "rex"                      # エージェントのタブを開くアプリ: rex, orca, cmux, tmux。省くと rex
# orca_folder = "/Users/you/agents"   # terminal が orca のときだけ要る

# 命令が決まった場所に無いときだけ書く。右の値は、省いたときの場所
# gh_path = "/opt/homebrew/bin/gh"
# tmux_path = "/opt/homebrew/bin/tmux"
# orca_path = "/usr/local/bin/orca"
# cmux_path = "/Applications/cmux.app/Contents/Resources/bin/cmux"

# 省くと、登録した PR は QA 環境での確認まで自動で進む
[repositories."owner/infra"]
reach = "pull"                        # 登録したときの範囲: pull, merge, dev, qa
last = "merge"                        # このリポジトリにある最後の段階
safe_paths = ["services/*/dev"]       # 変更がすべてこの中にある PR だけ、マージ以降に進める
```

`last` で決めた上限は、画面からは越えられない。`safe_paths` で止まった PR は、アプリの画面から、その PR だけ進められるようにできる。止まった PR には、その理由が出る（[PR のページ](manual.md#pr-のページ)）。

書き換えたら、サービスを[再起動](#停止と再起動)する。

## 端末を選ぶ

エージェントのタブは、Rex、Orca、cmux、tmux のどれか 1 つに開く。仕事ごとには選べない。

### Rex の代わりに Orca を使う

1. Orca は、登録したフォルダの中にしかタブを開けない。総合コンシェルジュのためのフォルダを 1 つ決めて、登録する。空のフォルダでよい。

   ```sh
   mkdir -p /Users/you/agents
   orca repo add --path /Users/you/agents --kind folder
   orca repo list
   ```

   最後の命令の一覧に、そのフォルダが出る。

2. 動いているエージェントがいないことを確かめ、設定ファイルに `terminal = "orca"` と `orca_folder = "/Users/you/agents"` を書く。`orca` が `/usr/local/bin/orca` に無ければ、`orca_path` も書く。
3. サービスを起動し直す。

   ```sh
   launchctl kickstart -k gui/$(id -u)/com.reedom.hanabotti
   ```

- フォルダが登録されていないときと、Orca から返事が無いときは、することが画面の上に出る。
- 前の端末にエージェントのタブが残っていると、その数が画面の上に出る。タブを閉じると、次の連絡から新しい端末で開く。
- 案件と実装のエージェントは、仕事の名前が付いた、別々のワークスペースで動く。作業フォルダが git リポジトリなら、仕事ごとの worktree を Orca が作る。要るリポジトリの登録も hanabotti が行う。`--cwd` に、だれも使っていない追加の worktree を渡すと、それをそのまま使う。
- 作った worktree は、仕事を終えても残る。要らなくなったら、変更が残っていないことを確かめて、自分で Orca から消す。
- 前から動いているエージェントは、起動し直しても、いまの場所で続ける。
- `hanabotti project name` で名前を直しても、開いている Orca のタブの名前は変わらない。オーナーが付けた名前かどうかを、Orca から知れないため。
- Orca を起動し直した後にタブが見つからなければ、二重には起動せず、エージェントが反応していないと知らせる。

### Rex の代わりに cmux を使う

選び方の決まりは Orca と同じで、違うのは次の点。

1. cmux の設定で、`automation.socketControlMode` を `password` にし、パスワードを保存する。cmux の外で動く hanabotti から操作するために要る。hanabotti にパスワードを書く所は無い。`cmux` の命令が、保存されたものを自分で読む。
2. 動いているエージェントがいないことを確かめ、設定ファイルに `terminal = "cmux"` を書く。`cmux` の命令が `/Applications/cmux.app/Contents/Resources/bin/cmux` に無ければ、`cmux_path` も書く。
3. サービスを[再起動](#停止と再起動)する。

- 案件ごとに、cmux のワークスペースが 1 つできる。
- hanabotti のエージェントでは、cmux と Claude Code の連携が切れる。cmux のサイドバーに Claude Code の状態は出ない。連携があると、cmux もエージェントを再開するので、2 つ目が動いてしまう。
- cmux を起動し直した後にタブが見つからないときは、前の Claude Code が終わっていれば、次の連絡から新しいタブで開く。cmux が前のタブをシェルだけの状態で戻したときは、エージェントが反応していないと出る。そのタブを閉じると、新しいタブで開く。cmux の再起動の前後は、まだ本物で確かめていない。

### iTerm2 などで tmux を使う

tmux は、iTerm2 やターミナルなどの端末アプリの中で動く。Rex、Orca、cmux を使わない人は、これを選ぶ。

1. tmux 3.2 以降を入れる。

   ```sh
   brew install tmux
   ```

2. 動いているエージェントがいないことを確かめ、設定ファイルに `terminal = "tmux"` を書く。`tmux` が `/opt/homebrew/bin/tmux` に無ければ、`tmux_path` も書く。
3. サービスを[再起動](#停止と再起動)する。
4. エージェントが動き始めたら、画面の「tmux で開く」を押す。エージェントは、つなぐまで見えない。tmux につながった端末アプリが無ければ、つなぐ命令が画面の下に出る。コピーして、iTerm2 で実行する。

- 案件ごとに、`hanabotti-` で始まる名前のセッションが 1 つできる。ふだん使う tmux のサーバーに作り、ほかのセッションと tmux の設定には触れない。
- 一度つなげば、「開く」を押すたびに、最後に使った端末アプリの中でエージェントのタブに切り替わる。アプリの窓は前に出ないので、自分で切り替える。
- copy mode で読み返している間と、`synchronize-panes` を使っている間は、hanabotti はエージェントに連絡を送らずに待つ。
- tmux のサーバーを止めると、中のエージェントも止まる。次の連絡から、新しいタブで続ける。

#### tmux の画面ごと閉じたとき

表示しているセッションを閉じると、ほかのセッションが残っていても、端末アプリが tmux から切り離される。総合コンシェルジュやほかの案件のエージェントは、tmux の中で動き続けている。

戻るには、セッションの名前を調べて、つなぎ直す。名前は `hanabotti-<案件の名前>` で、お試し用は `hanabotti-trial-<案件の名前>`。名前の中の `:` と `.` は `_` に変わり、同じ名前があれば `-2` が付く。

```sh
tmux ls
tmux attach -t 'hanabotti-総合コンシェルジュ'
```

切り離さずに、残っているセッションへ移るようにもできる。`~/.tmux.conf` に次の行を書く。

```tmux
set-option -g detach-on-destroy off
```

動いている tmux には、次の命令で反映する。

```sh
tmux source-file ~/.tmux.conf
```

- この設定は、hanabotti のものに限らず、すべての tmux のセッションに効く。hanabotti は、この設定を変えない。
- 移る先は、最後に使っていたセッション。総合コンシェルジュとは限らない。

閉じずにほかのセッションを見るには、Ctrl+b の後に s を押す。セッションの一覧が出るので、選んで Enter を押す。キーは tmux の初期設定のもの。

どの端末でも守る決まりは [エージェントのタブを置く端末](../architecture/terminals.md) にある。

## GitHub だけで使う

Slack のトークンと Linear の API キーは要らない。端末が Rex なら、設定ファイルも要らない。[入れる](#入れる)の手順だけでよい。`gh` が `/opt/homebrew/bin/gh` に無ければ、設定ファイルに `gh_path = "<場所>"` だけを書く。

- 連絡の画面には「Slack は使っていない」と出る。警告も、障害の通知も、メニューバーの「!」も出ない。
- `hanabotti watch` と、Slack への `hanabotti draft` は、設定が無いと断る。`hanabotti thread set` は、Notion のページなどのリンクに使える。
- エージェントの依頼文は、起動するときの設定と、Keychain の Linear の API キーの有無に合わせる。使わないサービスの手順は入らず、Linear を使わなければ、チケットには GitHub の issue を使う。`--ticket` は Linear の形の番号だけを受け付けるので、issue は目標にリンクを書いて渡す。
- GitHub のコメント、メンション、レビュー依頼は、`gh` で GitHub から直接読む。`github_dm` を省いていれば、Slack を使っていても同じ。

### 直接読むときの決まり

- 登録した PR への人のコメントは、25 秒ごとの確認でエージェントに届く。エージェントが読んで確かめ直すまで、自動ではマージしない。読めなかったときも、その確認ではマージしない。公開のリポジトリでは、書き込める人のものだけが届く（[届くもの](manual.md#案件を任せる)）。
- 登録していない PR と issue のコメントと、自分へのレビュー依頼は、60 秒ごとに確かめて連絡の一覧に出す。
- **自分のアカウントで書いたコメントは届かない。** エージェントもオーナーの名前で書くので、区別できない。自分の PR に自分で指示を書いても、エージェントには渡らない。
- bot のコメントは連絡の一覧に残るだけで、エージェントには渡らず、マージも止めない。渡したいレビューの bot は、`ai_reviewers` に `"coderabbitai[bot]"` のように書く。
- `github_dm` を書くと、Slack の GitHub アプリが送るものだけが届く。このアプリの定期の知らせは組織が対象なので、GitHub を直接読みたいときは `github_dm` を省く。

## 画面を開く

画面は <http://127.0.0.1:47822>（作業の一覧）と <http://127.0.0.1:47822/inbox>（連絡の一覧）。ブラウザでは、見えていないタブは新しくならず、戻ったときに読み直す。上の行が増えたり減ったりしても、読んでいた行は同じ高さに残る。

Mac アプリは、起動し直すと、窓の位置と大きさ、全画面、開いていたタブが元に戻る。

## お試し用を動かす

ふだんの hanabotti を Rex で動かしたまま、Orca、cmux、tmux で動く「お試し用」を別に動かせる。記録、設定、ポート、アプリが別なので、ふだんのものは変わらない。中のエージェントは本物の Claude Code で、使用量は増える。GitHub、Slack、Linear には書き込まない。

Orca で試す手順。

1. お試し用のアプリを作る。最初の 1 回と、アプリのコードを変えたときだけ。

   ```sh
   packaging/build-other-app.sh trial
   ```

   `~/Applications/Hanabotti お試し用.app` ができる。

2. 空のフォルダを作り、Orca に登録する。

   ```sh
   mkdir -p ~/orca-trial
   orca repo add --path ~/orca-trial --kind folder
   ```

3. 始める。Orca に総合コンシェルジュのタブが開き、アプリの窓も開く。仕事は、そのタブで頼む。Claude Code がフォルダを信頼するかを聞くと、アプリに「フォルダの確認待ち」と出る。タブの中で答える。

   ```sh
   hanabotti trial start --terminal orca --folder ~/orca-trial
   ```

4. 終える。サービスとアプリが止まり、お試し用のタブだけが閉じる。

   ```sh
   hanabotti trial stop
   ```

5. もう試さないなら、Orca の登録を外す。番号は `orca project setups` で分かる。Orca が開いた記録を持っていると断られる。そのときは `orca repo hide --repo path:<フォルダ>` でサイドバーから隠す。

   ```sh
   orca project setup-delete --setup <番号>
   ```

   お試し用で頼んだ仕事の worktree とリポジトリの登録も残っている。要らなければ、同じように自分で外す。

- 記録は残り、次の `hanabotti trial start` は続きから始まる。空からやり直すときは `--fresh` を付ける。
- 初めて開いたとき、macOS がお試し用のアプリの通知を許すかを聞く。
- タブを自分で閉じた後の `trial stop` は、終わったと確かめられずに失敗することがある。残りのタブも閉じてから `hanabotti trial stop --closed` を実行する。
- cmux、tmux、Rex でも同じ。`--terminal cmux`、`--terminal tmux`、`--terminal rex` のどれかにし、`--folder` には総合コンシェルジュを動かすフォルダを書く。
- tmux では、つないでから始める。エージェントは tmux の中で動き、つなぐまで見えない。`trial start` が出す `tmux attach -t '$3'` のような命令を、別のターミナルで実行すると、総合コンシェルジュが見える。アプリの「tmux で開く」を押しても、同じ命令が出る。フォルダを信頼するかも、つないだ先で答える。
- 試せないこと: Slack の受信、文面の送信、自動マージ、PR の作成、ふだんの案件や会話の続き。
- エージェントが `curl` やスクリプトで外に書くことは、依頼文で禁じるだけで、止められない。一覧は [お試し用の hanabotti](../architecture/trial.md#外に書かない) にある。

## 更新する

```sh
git pull
packaging/install.sh
packaging/build-app.sh
```

`packaging/build-app.sh` は、動いているアプリを終えて、新しいものを開く。

`ERR_PNPM_ABORTED_REMOVE_MODULES_DIR_NO_TTY` と出て止まったら、前と違う版の pnpm で動いている。`web/node_modules` を消して、もう一度実行する。消えるのは、組み立てるために取ってきた部品だけ。

```sh
rm -r web/node_modules
packaging/install.sh
```

## 停止と再起動

再起動する命令。

```sh
launchctl kickstart -k gui/$(id -u)/com.reedom.hanabotti
```

止める命令。

```sh
launchctl bootout gui/$(id -u)/com.reedom.hanabotti
```

止めたものを、もう一度動かす命令。

```sh
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.reedom.hanabotti.plist
```

トークンを登録し直したら再起動する。

ふだんの hanabotti を止めずに、別の端末などを試す方法は [お試し用を動かす](#お試し用を動かす)。

1 つの機能を試したときの記録は [docs/2026-12-23-concierge-stage-2-result.md](../2026-12-23-concierge-stage-2-result.md)。架空のデータで動かす方法（動画の撮影用）は [docs/guide/video-scenarios.md](video-scenarios.md#撮影の準備)。

## ログとデータ

- サービス: `~/Library/Logs/hanabotti/serve.log`
- hook: `~/Library/Logs/hanabotti/hook.log`
- DB: `~/Library/Application Support/hanabotti/hanabotti.db`
