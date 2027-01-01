import { describe, expect, test } from "vitest";
import type { CheckState } from "./generated/CheckState";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { WorkCard } from "./generated/WorkCard";
import { agentStateOf, ago, changeable, endOf, endOfAll, headline, isFinished, isSingle, isStopped, limitText, linearUrl, mergeNote, pullLabels, pullUrl, silenceOf } from "./labels";

function pull(changes: Partial<PullCard>, ...states: CheckState[]): PullCard {
  return {
    repo: "acme/app",
    number: 1,
    ticket: null,
    title: "Fix",
    state: "open",
    checks: states.map((state, index) => ({ name: `check ${index}`, state, url: "" })),
    is_conflicting: false,
    review: null,
    doing: "",
    doing_at: null,
    needs_user: false,
    checked_at: 1,
    reach: "pull",
    last: "qa", last_reason: null, allowed_paths: [],
    done: "pull",
    results: [],
    merge_block: null,
    is_without_ci: false, explained_at: null, reach_by: "work",
    after: [],
    wake_at: null,
    left: null, ended_at: null, added: 0, head: null,
    ...changes,
  };
}

function work(id: number, ...pulls: PullCard[]): WorkCard {
  return { id, name: `work ${id}`, about: { kind: "single", project: null, reach: null, range: null, is_unasked: false, is_unfinished: false, goal: "", goal_by: "user", phase: "spec", tickets: [], ticket_copies: [], tasks: [], notes: [], threads: [], watches: [] },
  session: null, pulls };
}

const texts = (card: PullCard) => pullLabels(card).map((label) => label.text);

describe("pullLabels", () => {
  test.each<[string, PullCard, string[]]>([
    ["失敗と実行中", pull({}, "failed", "running", "running", "passed"), ["CI 失敗 1・残り 2 は実行中"]],
    ["失敗だけ", pull({}, "failed", "passed"), ["CI 失敗 1"]],
    ["実行中", pull({}, "passed", "running", "running"), ["CI 実行中 1/3"]],
    ["通過", pull({}, "passed", "passed"), ["CI すべて通過"]],
    ["チェックなし", pull({}), ["CI の開始待ち"]],
    ["CI が無いリポジトリ", pull({ is_without_ci: true }), ["CI なし"]],
    ["衝突", pull({ is_conflicting: true }), ["main と衝突"]],
    ["衝突と失敗", pull({ is_conflicting: true }, "failed"), ["CI 失敗 1", "main と衝突"]],
    ["マージ済み", pull({ state: "merged", is_conflicting: true }, "failed"), ["マージ済み"]],
    ["クローズ", pull({ state: "closed" }), ["クローズ"]],
    ["未取得", pull({ checked_at: null }), ["GitHub から取得中"]],
    ["承認", pull({ review: "APPROVED" }, "passed"), ["CI すべて通過", "レビュー承認済み"]],
    ["修正の依頼", pull({ review: "CHANGES_REQUESTED" }, "passed"), ["CI すべて通過", "レビューで修正の依頼"]],
    ["レビュー待ち", pull({ review: "REVIEW_REQUIRED" }, "passed"), ["CI すべて通過", "レビュー待ち"]],
  ])("%s", (_name, card, expected) => {
    expect(texts(card)).toEqual(expected);
  });
});

test("finished works are told apart", () => {
  expect(isFinished(work(4, pull({ state: "merged", done: "merge" }), pull({ state: "closed" })), [])).toBe(true);
  expect(isFinished(work(5, pull({ state: "merged", done: "merge" }), pull({})), [])).toBe(false);
});

test("merged pull stays until its reach ends", () => {
  const merged = (changes: Partial<PullCard>) => work(1, pull({ state: "merged", done: "merge", ...changes }));
  expect(isFinished(merged({ reach: "qa" }), [])).toBe(false);
  expect(isFinished(merged({ reach: "qa", done: "qa" }), [])).toBe(true);
  expect(isFinished(merged({ reach: "merge" }), [])).toBe(true);
  expect(isFinished(work(1, pull({ left: ["merge"] })), [])).toBe(false);
});

const unseen = pull({ state: "merged", done: "qa", left: [], results: [{ step: "qa", is_ok: true, is_checked: false, text: "", unchecked: null, at: 0 }] });

test("the end of the range shows what nobody has done yet", () => {
  expect(endOf(pull({}))).toBeNull();
  expect(endOf(pull({ left: ["review", "merge", "dev", "qa"] }))).toEqual({ text: "PR 作成までで止まっている", note: "まだしていないこと: レビュー、マージ、dev の確認、QA の確認" });
  expect(endOf(pull({ state: "merged", done: "qa", left: [] }))).toEqual({ text: "QA の確認まで完了", note: null });
  expect(endOf(unseen)).toEqual({ text: "QA まで完了（環境では確かめていない）", note: null });
  const merged = pull({ state: "merged", done: "merge", reach: "merge", left: ["dev", "qa"] });
  expect(endOf(merged)?.text).toBe("マージまでで止まっている");
  expect(endOf({ ...merged, last: "merge", left: [] })?.text).toBe("マージまで完了");
  const dev = { ...merged, done: "dev" as const, reach: "dev" as const, left: ["qa" as const] };
  expect(endOf({ ...dev, results: [{ step: "dev", is_ok: true, is_checked: false, text: "", unchecked: null, at: 0 }] })?.text).toBe("dev 確認までで止まっている（環境では確かめていない）");
  expect(endOf(pull({ last: "pull", left: ["merge"] }))?.text).toBe("PR 作成までで止まっている");
});

test("one that the user has just let go further has not stopped", () => {
  expect(endOf(pull({ reach: "qa", left: ["merge"] }))).toBeNull();
  const merged = pull({ state: "merged", done: "merge", reach: "merge", left: ["dev", "qa"] });
  expect([isStopped(merged), isStopped({ ...merged, reach: "qa" }), isStopped(pull({ state: "closed" }))]).toEqual([true, false, false]);
});

test("a work shows its end once every pull request is there", () => {
  const made = pull({ left: ["merge", "dev"] });
  const merged = pull({ state: "merged", done: "merge", left: ["dev"] });
  expect(endOfAll([])).toBeNull();
  expect(endOfAll([pull({ state: "closed" })])).toBeNull();
  expect(endOfAll([made, pull({})])).toBeNull();
  expect(endOfAll([made, pull({ left: ["review", "merge"] }), pull({ state: "closed" })])).toBe("PR 2 件が、PR 作成までで止まっている。まだしていないこと: レビュー、マージ、dev の確認");
  expect(endOfAll([made, merged])).toBe("PR 2 件が、それぞれの範囲で止まっている。まだしていないこと: マージ、dev の確認");
  expect(endOfAll([made, pull({ state: "merged", done: "qa", left: [] })])).toBe("PR 2 件のうち 1 件が、PR 作成までで止まっている。まだしていないこと: マージ、dev の確認");
  expect(endOfAll([pull({ state: "merged", done: "qa", left: [] })])).toBe("PR 1 件が、QA の確認まで完了");
  expect(endOfAll([unseen, pull({ state: "merged", done: "qa", left: [] })])).toBe("PR 2 件が、それぞれの範囲まで完了。環境では確かめていない段階: QA");
});

test("blocked merge names the reason", () => {
  expect(mergeNote(pull({ reach: "qa", merge_block: "not_ready" }))).toBe("エージェントがマージ前の手順を確認中");
  expect(mergeNote(pull({ reach: "qa", merge_block: "stacked" }))).toContain("stack");
  expect(mergeNote(pull({ reach: "qa", merge_block: "checks" }))).toBeNull();
  expect(mergeNote(pull({ reach: "pull", merge_block: "not_ready" }))).toBeNull();
  expect(mergeNote(pull({ reach: "qa", merge_block: "not_ready", state: "merged" }))).toBeNull();
});

test("all pull requests change together up to the last step that they share", () => {
  const short = pull({ last: "merge" });
  const fixed = pull({ last: "pull" });
  expect(changeable([pull({}), short, fixed])).toEqual({ pulls: [pull({}), short], last: "merge" });
  expect(changeable([pull({ state: "closed" }), pull({ done: "qa" })]).pulls).toEqual([]);
});

test("headline counts questions and failures", () => {
  expect(headline([], 0)).toBe("進行中の作業はありません");
  expect(headline([work(1, pull({}, "passed"))], 0)).toBe("単発の作業 1");
  expect(headline([work(1, pull({}, "failed")), work(2, pull({ needs_user: true }, "failed"))], 1)).toBe(
    "単発の作業 2。回答待ち 1 件、CI 失敗 2 件",
  );
});

test("a build counts as a part of its project", () => {
  const build = work(3, pull({ needs_user: true }, "failed"));
  const project = { ...work(2), about: { ...work(2).about, kind: "project" as const } };
  expect(headline([project], 0)).toBe("案件 1");
  expect(headline([], 2)).toBe("回答待ち 2 件");
  const works = [work(1), project, { ...build, about: { ...build.about, kind: "build" as const, project: 2 } }];
  expect(headline(works, 0)).toBe("案件 1、単発の作業 1。CI 失敗 1 件");
});

test("links lead only to GitHub and Linear", () => {
  expect(pullUrl(pull({}))).toBe("https://github.com/acme/app/pull/1");
  expect(linearUrl("DEMO-1", "acme")).toBe("https://linear.app/acme/issue/DEMO-1");
  expect(linearUrl("DEMO-1", null)).toBeNull();
});

test("ago is short", () => {
  expect(ago(0, 30_000)).toBe("たった今");
  expect(ago(0, 5 * 60_000)).toBe("5分前");
  expect(ago(0, 3 * 3_600_000)).toBe("3時間前");
  expect(ago(0, 50 * 3_600_000)).toBe("2日前");
});

test("a work from a ticket ends when nothing is left to do", () => {
  const start = work(1);
  const alone = (is_unfinished: boolean, ...pulls: PullCard[]) => ({ ...start, pulls, about: { ...start.about, kind: "build" as const, is_unfinished } });
  expect(isFinished(alone(true), [])).toBe(false);
  expect(isFinished(alone(false), [])).toBe(true);
  expect(isFinished(alone(false, pull({})), [])).toBe(false);
  const question = { state: "open", kind: "question", work: 1, pull: null } as Question;
  expect(isFinished(alone(false), [question])).toBe(false);
  expect(isFinished(alone(false), [{ ...question, work: 2 }])).toBe(true);
  expect(isSingle(alone(true))).toBe(true);
  expect(isSingle({ ...start, about: { ...start.about, kind: "build", project: 2 } })).toBe(false);
  expect(headline([alone(true)], 0)).toBe("単発の作業 1");
});

test.each<Partial<WorkCard["session"]>>([{ trust_folder: "/w/app" }, { start_trouble: "no workspace" }])("a work whose agent could not begin is not finished: %o", (session) => {
  expect(isFinished({ ...work(1), session: session as WorkCard["session"] }, [])).toBe(false);
});

test("a project without pull requests is not finished", () => {
  const single = work(1);
  expect(isFinished({ ...single, about: { ...single.about, kind: "project" } }, [])).toBe(false);
});

test.each([
  [null, "none", "案件のエージェント: いない"],
  [{ is_unresponsive: false, is_idle: false }, "busy", "案件のエージェント: 対応中"],
  [{ is_unresponsive: false, is_idle: true }, "idle", "案件のエージェント: 待機中"],
  [{ is_unresponsive: false, is_idle: false, trust_folder: "/w/app" }, "asking", "案件のエージェント: フォルダの確認待ち"],
  [{ is_unresponsive: true, is_idle: true }, "silent", "案件のエージェント: 反応していない"],
  [{ is_unresponsive: false, is_idle: true, limit: { goes_on_at: null, is_cancelled: true } }, "idle", "案件のエージェント: Claude の上限で止まっている（待つのを取り消した）"],
  [{ is_unresponsive: true, is_idle: true, limit: { goes_on_at: null, is_cancelled: false } }, "silent", "案件のエージェント: Claude の上限で止まっている"],
])("agent of a project %#", (session, look, text) => {
  expect(agentStateOf({ about: { kind: "project" }, session } as unknown as WorkCard)).toEqual({ look, text });
});

describe("上限で止まったエージェント", () => {
  const now = new Date(2026, 11, 26, 14, 0).getTime();
  const at = (day: number, hour: number) => limitText({ goes_on_at: new Date(2026, 11, day, hour, 50).getTime(), is_cancelled: false }, now);
  test("続ける予定の時刻を出し、日が違えば日付も出す", () => {
    expect([at(26, 15), at(28, 9)]).toEqual(["Claude の上限で待っている（15:50 に続ける予定）", "Claude の上限で待っている（12/28 09:50 に続ける予定）"]);
  });

  test("反応していないとは言わない。起動できない理由は先に出す", () => {
    const said = (session: object) => silenceOf({ session: { is_unresponsive: true, ...session } } as unknown as WorkCard, "エージェント");
    const limit = { goes_on_at: null, is_cancelled: false };
    expect(said({ limit })).toBe("エージェントが Claude の上限で止まっている");
    expect(said({ limit, start_trouble: "no workspace" })).toBe("エージェントを起動できない: no workspace");
    expect(said({ limit: null })).toBe("エージェントが反応していない");
  });
});
