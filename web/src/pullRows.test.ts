import { expect, test } from "vitest";
import type { PullCard } from "./generated/PullCard";
import type { StepResult } from "./generated/StepResult";
import { canReturn, chosenRangeOf, endedAt, furtherOf, type GroupKind, groupsOf, heldByLimit, isAllowed, isDoubtful, isFound, limitOf, marksOf, nearest, notesOf, outsideOf, ownRangeOf, troublesOf } from "./pullRows";

const NOW = new Date(2026, 11, 26, 12, 0).getTime();
const HOUR = 3_600_000;

const pull = (number: number, changes: Partial<PullCard> = {}): PullCard => ({
  repo: "acme/app", number, ticket: null, title: `feat: list ${number}`, state: "open", checks: [], is_conflicting: false, review: null,
  doing: "", doing_at: null, needs_user: false, reach: "qa", last: "qa", last_reason: null, allowed_paths: [], done: "pull", results: [], merge_block: null, is_without_ci: false, explained_at: null, reach_by: "work",
  after: [], wake_at: null, checked_at: 1, left: null, ended_at: null, added: number, head: null, ...changes,
});
const result = (changes: Partial<StepResult> = {}): StepResult => ({ step: "dev", is_ok: true, is_checked: true, text: "", unchecked: null, at: NOW, ...changes });
const ended = (number: number, at: number | null, changes: Partial<PullCard> = {}) => pull(number, { state: "merged", done: "merge", reach: "merge", left: [], ended_at: at, ...changes });
const numbers = (pulls: PullCard[], heldIn: (pull: PullCard) => GroupKind | undefined = () => undefined) =>
  Object.fromEntries(groupsOf(pulls, heldIn, NOW).map((group) => [group.kind, group.pulls.map(({ number }) => number)]));

test("groups put what goes on first and leave out empty ones", () => {
  const pulls = [
    ended(1, null), ended(2, NOW - 72 * HOUR), ended(3, NOW - 24 * HOUR), ended(4, NOW - 2 * HOUR), ended(5, NOW - HOUR),
    pull(6, { reach: "pull", left: ["merge"] }), pull(7, { state: "merged", done: "merge" }), pull(8, { state: "closed", ended_at: NOW }),
  ];
  expect(numbers(pulls)).toEqual({ going: [7, 6], today: [8, 5, 4], yesterday: [3], earlier: [2, 1] });
  expect(numbers([ended(1, NOW)])).toEqual({ today: [1] });
});

test("one that has stopped stays where it is, and can go as far as its steps", () => {
  const merged = ended(1, NOW, { left: ["dev", "qa"] });
  expect(numbers([merged])).toEqual({ today: [1] });
  expect(furtherOf(merged)).toBe("qa");
  expect(furtherOf({ ...merged, last: "dev" })).toBe("dev");
  expect(furtherOf({ ...merged, last: "merge", left: [] })).toBeNull();
  const made = pull(2, { reach: "pull", left: ["merge"] });
  expect([furtherOf(made), furtherOf({ ...made, last: "pull" }), furtherOf({ ...made, reach: "qa" })]).toEqual(["qa", null, null]);
});

test("something broken goes on although it is at the end of its range", () => {
  expect(numbers([ended(1, NOW, { results: [result({ is_ok: false })] })])).toEqual({ going: [1] });
});

test("the last check is the end, and a held row stays", () => {
  expect(endedAt(ended(1, NOW - 48 * HOUR, { results: [result()] }))).toBe(NOW);
  expect(numbers([ended(1, NOW)], () => "going")).toEqual({ going: [1] });
});

test("only defects and open points are doubtful", () => {
  const doubtful = (changes: Partial<StepResult>) => isDoubtful(pull(1, { results: [result(changes)] }));
  expect([doubtful({}), doubtful({ is_checked: false }), doubtful({ unchecked: "Offline" }), doubtful({ is_ok: false })]).toEqual([false, false, true, true]);
});

test("words find the title and the number", () => {
  expect([isFound(pull(12), "#12"), isFound(pull(12), "LIST feat"), isFound(pull(12), "13"), isFound(pull(12), "")]).toEqual([true, true, false, true]);
});

test("each step has a mark, and one that does not exist has none", () => {
  const kinds = (one: PullCard) => marksOf(one, []).map(({ kind }) => kind);
  const merged = pull(1, { state: "merged", done: "merge" });
  expect(kinds(merged)).toEqual(["ok", "ok", "run", "wait"]);
  expect(kinds({ ...merged, last: "dev", results: [result({ is_ok: false })] })).toEqual(["ok", "ok", "bad"]);
  const done = pull(1, { state: "merged", done: "qa", left: [], results: [result({ unchecked: "Offline" }), result({ step: "qa", is_checked: false })] });
  expect(kinds(done)).toEqual(["ok", "ok", "part", "none"]);
  expect(marksOf(done, [])[3]?.name).toBe("QA 確認: 環境では確かめていない");
  expect(kinds(pull(1, { state: "closed" }))).toEqual(["ok", "wait", "wait", "wait"]);
});

test("a wish for all goes as far as each one can", () => {
  expect(nearest(pull(1, { last: "dev" }), "qa")).toBe("dev");
  expect(nearest(pull(1, { state: "merged", done: "dev" }), "pull")).toBe("dev");
  expect(nearest(pull(1), "merge")).toBe("merge");
});

test("what has begun cannot be taken back", () => {
  expect([canReturn(pull(1), "pull"), canReturn(pull(1, { state: "merged", done: "merge" }), "pull")]).toEqual([true, false]);
});

test("the second line keeps what is known", () => {
  const clock = () => "12:30";
  const waiting = pull(1, { doing: "Waiting", review: "CHANGES_REQUESTED", merge_block: "stacked", after: ["acme/app#9"], wake_at: 1, checks: [{ name: "a", state: "failed", url: "" }, { name: "b", state: "running", url: "" }] });
  expect(notesOf(waiting, clock)).toEqual(["レビューで修正の依頼", "Waiting", "stack の PR なので、自動ではマージしない", "先に acme/app#9 をマージする", "エージェントが 12:30 にもう一度見る"]);
  expect(troublesOf({ ...waiting, is_conflicting: true, results: [result({ is_ok: false })] })).toEqual(["CI 失敗 1・残り 1 は実行中", "main と衝突", "dev で不具合"]);
});

test("only a range of its own is worth a word", () => {
  expect(ownRangeOf(pull(1, { reach: "merge" }))).toBe(null);
  expect((["task", "user"] as const).map((reach_by) => ownRangeOf(pull(1, { reach: "merge", reach_by })))).toEqual(["この PR だけ マージまで", "この PR だけ マージまで"]);
});

test("a pull request that did not follow the rest is not shown as the same", () => {
  expect(chosenRangeOf(pull(1, { reach: "pull" }), "qa")).toBe(null);
  expect(chosenRangeOf(pull(1, { reach: "qa" }), "pull")).toBe(null);
  expect(chosenRangeOf(pull(1, { reach: "dev" }), "dev")).toBe("same");
  expect(chosenRangeOf(pull(1, { reach: "merge", last: "merge" }), "qa")).toBe("same");
  expect(chosenRangeOf(pull(1, { state: "merged", done: "merge", reach: "merge" }), "pull")).toBe("same");
  expect(chosenRangeOf(pull(1, { reach: "dev", reach_by: "user" }), "dev")).toBe("dev");
  expect(chosenRangeOf(pull(1, { reach: "dev" }), null)).toBe("dev");
});

test("a limit says what caused it and what helps", () => {
  const why = (changes: Partial<PullCard>) => limitOf(pull(1, { reach: "pull", last: "pull", ...changes }));
  const outside = why({ last_reason: { kind: "outside", paths: ["deploy/prd.yaml", "a"], added: [], beyond: "qa" } });
  expect(outside).toMatchObject({ why: "自動でマージしてよいフォルダの外を変えているので、PR 作成までで止まる", paths: ["deploy/prd.yaml", "a"] });
  expect(outside?.next).toBe('進めるには、アプリの画面でこの PR だけ進められるようにするか、GitHub で自分でマージするか、設定ファイルの [repositories."acme/app"] にある safe_paths にフォルダを足して、サービスを起動し直す');
  const settings = why({ last: "merge", last_reason: { kind: "settings" } });
  expect(settings?.why).toBe("このリポジトリは、設定でマージまでと決めてある");
  // It merges by itself.
  expect(settings?.next).not.toContain("GitHub");
  expect(why({ last_reason: { kind: "settings" } })?.next).toContain("GitHub で自分でマージする");
  const unread = why({ last_reason: { kind: "unread" } });
  expect(`${unread?.why}${unread?.next}`).not.toContain("設定");
  expect(why({})?.next).toBeNull();
});

test("files outside of the folders can be allowed, and those that come later show on their own", () => {
  const reason = (paths: string[], added: string[]) => ({ last: "pull", reach: "pull", last_reason: { kind: "outside", paths, added, beyond: "qa" } }) as const;
  const stopped = pull(1, reason(["a"], []));
  expect([outsideOf(stopped)?.paths, isAllowed(stopped)]).toEqual([["a"], false]);
  const allowed = pull(1, { allowed_paths: ["a"] });
  expect([outsideOf(allowed), isAllowed(allowed)]).toEqual([null, true]);
  const grown = pull(1, { ...reason(["a", "b"], ["b"]), allowed_paths: ["a"] });
  expect([outsideOf(grown)?.paths, isAllowed(grown)]).toEqual([["a", "b"], false]);
  expect(limitOf(grown)).toMatchObject({ paths: ["b"], why: expect.stringContaining("増えた") });
  // Nobody knows its files.
  expect(outsideOf(pull(1, { last: "pull", last_reason: { kind: "unread" } }))).toBeNull();
  expect(isAllowed(pull(1, { allowed_paths: ["a"], state: "merged" }))).toBe(false);
});

test("nothing is said without a limit, or once it is too late", () => {
  expect(limitOf(pull(1))).toBeNull();
  const limited = { last: "merge", last_reason: { kind: "settings" } } as const;
  expect(limitOf(pull(1, { ...limited, state: "merged", done: "merge" }))).toBeNull();
  expect(limitOf(pull(1, { ...limited, checked_at: null }))).toBeNull();
});

test("a change of many counts those that a limit keeps where they are", () => {
  const limited = { last_reason: { kind: "settings" } } as const;
  const pulls = [
    pull(1, { reach: "pull" }), pull(2, { ...limited, last: "pull", reach: "pull" }), pull(3, { ...limited, last: "merge", reach: "merge" }),
    pull(4, { ...limited, last: "merge", reach: "pull" }), pull(5, { ...limited, last: "merge", reach: "merge", reach_by: "user" }),
  ];
  const held = (wish: "pull" | "merge" | "qa") => heldByLimit(pulls, wish).map(({ number }) => number);
  expect(held("qa")).toEqual([2, 3]);
  expect(held("merge")).toEqual([2]);
  expect(held("pull")).toEqual([]);
});
