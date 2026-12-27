# コンシェルジュ 段階 3 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** PR ごとに決めた自動化の範囲まで、マージ、dev 確認、QA 確認をエージェントとサービスが進め、範囲の終わりでオーナーに聞く。

**Architecture:** 範囲と進み具合は `pulls` が持つ。マージはサービスだけが `gh` で行い、条件を毎回読み直す。環境への反映の判定と動作の確認はエージェントが行い、結果を CLI で記録する。反映を待つ間、エージェントは起こしてほしい時刻を登録してターンを終える。

**Tech Stack:** 段階 2 と同じ。依存は増やさない

**Spec:** [2026-12-22-concierge-design.md](2026-12-22-concierge-design.md)（「自動化の範囲」「エージェントに使わせない操作」「安全」）

## できるようになること

エージェントが PR の CI を通し、「このコミットはマージしてよい」と記録する。サービスは条件がそろっていることを確かめてマージし、エージェントを起こす。エージェントは dev に入ったかを調べ、まだなら 20 分後に起こすよう登録する。入っていたら動作を確かめて結果を記録し、QA 環境でも同じことをする。

画面では PR ごとに「PR 作成まで・マージまで・dev 確認まで・QA 確認まで」を選べる。範囲の終わりまで進むと、「次へ進めますか」が回答待ちに出る。

## 確かめたこと（2026-12-23）

- 対象のリポジトリには、squash だけを許すものがある。PR の head は main の祖先にならないため、反映の判定には `mergeCommit.oid` を使う。
- dev は動いているイメージに付いたコミットの番号から、QA 環境は版のタグから、動いている版が分かる。どちらも git のコミットに直し、`git merge-base --is-ancestor` で PR ごとに判定できた。
- GraphQL の `mergeStateStatus` は、しばらく見ていない PR では `UNKNOWN` を返す。待って読み直す。
- `gh stack merge` には、リポジトリと head の指定が無い。

## この段階に入れないもの

- stack に入った PR の自動マージ。下の PR もまとめてマージされ、head も指定できないため。画面に理由を出し、マージはオーナーが行う
- Linear と Slack への結果の送信（段階 4）。結果は hanabotti に記録する
- 本番向けの PR のマージと、その確認の依頼。リリース担当が行う

## Global Constraints

- 作業は `feature/delivery` で行う。remote は無い。push しない。
- 確認のために本物の PR をマージしない。試運転（`HANABOTTI_DB` がある）では、設定で `gh` を代わりのスクリプトに変えない限りマージしない。
- 範囲を変えられるのは、鍵の付いた API だけ。CLI には作らない。
- マージに `--admin` と `--auto` を使わない。失敗したマージを自動で繰り返さない。
- いまの DB（`user_version` 2）と設定ファイルのままで起動できる。既存の PR の範囲は「PR 作成まで」にする。
- エージェントが渡したコマンドをサービスは実行しない。
- テストの例に実在の人名、社内 URL、顧客名を入れない。
- コミットは conventional commits、件名は小文字 50 字以内、末尾に `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`。
- 完了の条件: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`、`pnpm --dir web test && pnpm --dir web build`、`swift test --package-path app`

## Review Focus

- エージェントがまだ直している PR や、直前に push された PR がマージされる（Task 2）
- `gh` が時間切れになったが、実際にはマージされていた。二度目を実行せず、マージ済みとして進む（Task 3）
- 番号の打ち間違いで、他人の PR が登録されてマージされる（Task 4）
- 反映を待つ間にエージェントのタブが閉じ、だれも確認を続けない（Task 5）
- 範囲を狭めた直後に、古い範囲でマージされる（Task 3）

## File Structure

| ファイル | 役割 |
| --- | --- |
| `src/delivery.rs`（新規） | 段階と範囲の型、マージできるかの判定、`Ledger` の範囲・段階・再開時刻の操作 |
| `src/merger.rs`（新規） | マージの実行と、結果の扱い |
| `src/ledger.rs`, `src/github.rs`, `src/config.rs` | 移行、読み取る項目、リポジトリごとの決まり |
| `src/monitor.rs`, `src/questions.rs` | 段階を進める、「次へ進めますか」 |
| `src/cli.rs`, `src/agent.rs`, `src/guard.rs` | 登録、エージェントの命令、依頼文、ブラウザの許可 |
| `src/server.rs`, `app/`, `web/src/ReachPicker.tsx`（新規）, `web/src/PullRow.tsx`, `web/src/labels.ts` | 範囲の変更と表示 |

---

### Task 1: 範囲と段階の保存

**Files:** Create `src/delivery.rs` / Modify `src/ledger.rs`, `src/github.rs`, `src/config.rs`, `src/lib.rs`

**Interfaces — Produces:**
```rust
#[derive(PartialOrd, Ord)] pub enum Step { Pull, Merge, Dev, Qa }          // "pull" | "merge" | "dev" | "qa"
pub struct Policy { pub reach: Step, pub last: Step, pub safe_paths: Option<Vec<String>> }   // 設定 [repositories."owner/name"]
impl Config { pub fn policy(&self, repo: &str) -> Policy }                  // 記載が無ければ reach = last = Qa
// PullStatus に追加。すべて #[serde(default)]
pub is_draft: bool, pub merge_state: String, pub is_default_base: bool, pub is_stacked: bool,
pub is_own: bool, pub merge_commit: Option<String>, pub paths: Option<Vec<String>>   // 100 件を超えたら None
// PullCard に追加: reach, last, done: Step, block_reason: Option<String>, results: Vec<StepResult>
pub struct StepResult { pub step: Step, pub is_ok: bool, pub text: String, pub at: i64 }
impl Ledger {
    pub fn set_reach(&mut self, pull: &PullKey, reach: Step, now: i64) -> Result<Result<(), Refused>>;  // last を超えたら Invalid
    pub fn set_ready(&mut self, session: i64, pull: &PullKey, head: &str) -> Result<()>;               // いまの head と違えばエラー
    pub fn finish_step(&mut self, session: i64, pull: &PullKey, result: &StepResult) -> Result<()>;    // Dev と Qa だけ。順番を飛ばせない
}
```
`safe_paths` は先頭からのフォルダー名で比べ、`*` は 1 つの名前に合う。指定があり、変更したファイルが 1 つでも外れるか、`paths` が `None` なら、その PR の `last` は `Pull` になる。環境の設定を持つリポジトリ（例 `acme/infra`）は `reach = "pull"` と、dev と qa のフォルダーの `safe_paths` を設定する。

移行 3 は `pulls` に `reach`（既定 `'pull'`）、`last`（既定 `'qa'`）、`done`（既定 `'pull'`。マージ済みの行は `'merge'`）、`ready_head`、`merge_head`、`merge_tried_at`、`wake_at` を足し、`step_results` を作る。0→1→2→3 と 2→3 の両方を通す。

- [ ] **Step 1: 失敗するテスト** — `stage_2_database_is_migrated_once`（reach が pull、既読と未読が残る）、`status_of_stage_2_can_be_read`（新しい項目の無い JSON）、`reach_cannot_pass_the_last_step`、`unsafe_or_unknown_paths_stop_at_the_pull`、`ready_needs_the_current_head`、`steps_finish_in_order`、`old_config_can_be_read`、`fields_for_merging_are_read`（fixture）
- [ ] **Step 2: 失敗を確かめる** — `cargo test delivery ledger github config`
- [ ] **Step 3: 実装** / **Step 4:** `cargo test` がすべて成功
- [ ] **Step 5: 本番 DB の写しで移行を確かめ、写しを消す**
- [ ] **Step 6: コミット** — `feat: store how far a pull request may go`

### Task 2: マージできるかの判定

**Files:** Modify `src/delivery.rs`

**Interfaces — Produces:** `pub fn merge_block(before: Option<&PullStatus>, now: &PullStatus, plan: &Plan) -> Option<Block>`、`pub struct Plan { pub reach: Step, pub last: Step, pub ready_head: Option<String>, pub tried_head: Option<String>, pub needs_user: bool, pub has_open_question: bool }`、`pub enum Block { OutOfReach, NotOwn, Draft, OtherBase, Stacked, Checks, Review, NotReady, Question, Tried, GitHub }`

マージするのは、範囲が Merge 以上、自分の PR、Open、draft でない、既定ブランチ向け、stack でない、同じ head で 2 回続けて全チェック成功、`merge_state == "CLEAN"`、レビューが `CHANGES_REQUESTED` でも `REVIEW_REQUIRED` でもない、`ready_head == head`、`needs_user` でない、その PR の未回答の質問が無い、同じ head で試していない、のすべてを満たすとき。

- [ ] **Step 1: 失敗するテスト** — `everything_in_order_merges`、`each_missing_condition_blocks`（条件を 1 つずつ外した表）、`new_push_needs_a_new_word_of_the_agent`、`missing_fields_never_merge`（古い JSON）
- [ ] **Step 2〜4: 失敗、実装、成功** / **Step 5: コミット** — `feat: decide when a pull request may merge`

### Task 3: マージの実行と、段階を進めること

**Files:** Create `src/merger.rs` / Modify `src/github.rs`, `src/monitor.rs`, `src/questions.rs`, `src/serve.rs`

**Interfaces — Produces:** `pub trait Merging { fn merge(&self, pull: &PullKey, head: &str) -> impl Future<Output = Result<()>> + Send; }`、`Ledger::begin_merge(&mut self, pull, now) -> Result<Option<String>>`、`QuestionKind::Advance`、`DeliveryKind::{MergeFailed, Resume}`

- `begin_merge` はトランザクションの中で範囲と条件を読み直し、`merge_head` を記録して head を返す。実行はロックの外で行う。
- 命令は `gh pr merge N -R REPO --match-head-commit HEAD` に、リポジトリが許す方法を付ける。merge commit が可能なら `--merge`、不可なら `--squash`。
- 失敗と時間切れでは何も繰り返さない。3 回後の監視でもマージされていなければ、`Stuck` と同じ形で回答待ちに出す。選択肢は「もう一度マージする」（`merge_head` を消す）と「自分で見る」。
- マージを見つけたら、だれがマージしたかに関わらず `done = Merge` にし、`Merged` の配達に `mergeCommit.oid` を入れる。
- `done == reach < last` で、次へ進む用意ができたら `Advance` を出す。マージの前は、範囲以外の条件がすべてそろったとき。「進める」を選ぶと、回答と同じトランザクションで `reach` を 1 つ広げ、`Resume` を配達する。「ここで終える」なら `last` を `done` にする。`last == Pull` の PR では聞かない。

- [ ] **Step 1: 失敗するテスト** — `merges_once_with_the_head`、`timeout_that_merged_counts_as_merged`、`failure_asks_and_never_repeats`、`narrowed_reach_stops_a_merge`、`merge_by_the_user_moves_on`、`end_of_reach_asks_once`、`advancing_widens_by_one_step`、`agents_cannot_record_an_advance`、`trial_does_not_merge_with_the_real_gh`、`method_follows_the_repository`
- [ ] **Step 2〜4: 失敗、実装、成功** / **Step 5: コミット** — `feat: merge pull requests within their reach`

### Task 4: 登録と、エージェントの命令

**Files:** Modify `src/cli.rs`, `src/guard.rs`, `tests/cli_command.rs`

```
hanabotti work add NAME --pull ...          HANABOTTI_SESSION があれば拒否。GitHub で読めない PR と、自分の PR でないものを拒否
hanabotti pr add OWNER/NAME#N --like OWNER/NAME#M    エージェント用。同じリポジトリの自分の PR だけ。範囲は元の PR と同じ
hanabotti pr ready OWNER/NAME#N --head SHA
hanabotti pr done OWNER/NAME#N --step dev|qa --result TEXT [--failed]
hanabotti pr later OWNER/NAME#N --minutes 5..720     その時刻に Resume を配達する
```
guard は、名前に `chrome` を含む MCP を許可する。ただし URL が `github.com`、`slack.com`、`linear.app` とその下位のホストなら拒否する。ページの中で動かすスクリプトは、この 3 つのホストの名前を含むときに拒否する。

- [ ] **Step 1: 失敗するテスト** — `agents_cannot_register_works`、`foreign_or_missing_pulls_are_rejected`、`added_pull_keeps_the_reach`、`later_has_limits`、`browser_is_allowed_outside_of_services`
- [ ] **Step 2〜4: 失敗、実装、成功** / **Step 5: コミット** — `feat: let agents report each step`

### Task 5: マージ後もエージェントが続ける

**Files:** Modify `src/agent.rs`, `src/ledger.rs`, `src/serve.rs`

- `wake_at` を過ぎた PR に `Resume` を 1 回配達し、`wake_at` を消す。
- `Merged`、`MergeFailed`、`Resume` と、マージの用意ができていない `CiPassed` は `needs_agent` に含める。
- `tell_again` は、`Merge <= done < reach` の PR について、いまの段階を `Resume` で伝える。`wake_at` が先なら待つ。
- 依頼文に、PR ごとの範囲と段階、`pr ready` を記録する条件（リポジトリの決まりにあるマージ前の手順がすべて済んだこと）、反映の調べ方（リポジトリの skill に従い、`merge_commit` を含むかで判定する）、`pr later` で待つこと、不具合は新しい PR で直し `pr add` で足すことを書く。DB への書き込み、環境の設定の変更、手動の反映はしないことも書く。

- [ ] **Step 1: 失敗するテスト** — `resume_arrives_once_when_it_is_time`、`merged_pull_restarts_a_closed_agent`、`new_agent_learns_the_current_step`、`waiting_pull_does_not_wake_a_new_agent`、`brief_names_reach_and_step`
- [ ] **Step 2〜4: 失敗、実装、成功** / **Step 5: コミット** — `feat: keep agents on merged pull requests`

### Task 6: 画面

**Files:** Create `web/src/ReachPicker.tsx` / Modify `web/src/PullRow.tsx`, `web/src/App.tsx`, `web/src/labels.ts`, `web/src/bridge.ts`, `web/src/style.css`, `src/server.rs`, `app/Sources/`

- `POST /api/reach`（鍵が要る）は `{ "pulls": [PullKey], "reach": Step }` を受け、1 件でも変えられなければ何も変えない。`bridge.ts` と Swift の操作に `reach` を足す。
- PR ごとに 4 段階を並べ、済んだ段階、いまの段階、自動で進む範囲が分かるようにする。押すと範囲が変わる。`last` を超える段階は押せず、理由を出す。仕事の見出しから、まとめて変えられる。ブラウザでは表示だけにする。
- 自動マージを止めている理由と、dev と QA の確認結果を出す。
- `isFinished` は、閉じた PR か、`done >= min(reach, last)` かつマージ済みで `Advance` が無い PR だけになったとき。

- [ ] **Step 1: 失敗するテスト** — Rust `reach_needs_the_key`・`reach_changes_all_or_nothing`、vitest `merged pull stays until its reach ends`・`blocked merge names the reason`、Swift `reachMessageIsForwarded`
- [ ] **Step 2〜4: 失敗、実装、成功。Chrome で明るい配色・暗い配色・狭い幅を見る** / **Step 5: コミット** — `feat: show and change how far a pull goes`

### Task 7: 通しの確認、レビュー、入れ替え

- [ ] **Step 1: 代わりの `gh` と本物の Claude で通す** — マージ、反映待ち、再開、dev と QA の記録、範囲の終わりの質問、マージの失敗、エージェントのタブを閉じた後の再開
- [ ] **Step 2: 数時間待ったエージェントが起きることを確かめる** — Task 1 の間に試運転で待たせ始める
- [ ] **Step 3: 別の Claude に全体をレビューさせ、重大と重要の指摘を直す**
- [ ] **Step 4: 入れ替える** — プログラム、DB、設定ファイルの控えを取り、設定に、環境の設定を持つリポジトリを足してから入れ替える。前の版は新しい設定を読めないため、戻すときは設定も戻す
- [ ] **Step 5: 文書を直し、結果を書いて、手元の `main` に `--no-ff` でマージする**

## 私が決めたこと

異論があれば変える。

- エージェントが「このコミットはマージしてよい」と記録するまでマージしない。CI が通っても、マージ前の手順が残っていることがあるため
- 登録できるのは、オーナーが作成した PR だけにする
- すでに登録されている PR の範囲は「PR 作成まで」のままにする
- stack の PR は自動でマージしない
- マージに失敗したら、繰り返さずに聞く
