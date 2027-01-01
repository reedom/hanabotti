import { describe, expect, it } from "vitest";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { SessionCard } from "./generated/SessionCard";
import type { Task } from "./generated/Task";
import type { WorkCard } from "./generated/WorkCard";
import { heightsOf, rangeText, routeOf, stopOf, ticketsWithoutTask } from "./route";

const NOW = 1_800_000_000_000;
const DAY = 24 * 60 * 60_000;

const task = (id: number, more: Partial<Task> = {}): Task => ({ id, title: `作業${id}`, note: "", state: "stopped", after: [], tickets: [], pulls: [], question: null, waits: [], is_released: false, reach: null, paths: [], ahead: null, is_called: false, updated_at: NOW, ...more });

const pull = (number: number, more: Partial<PullCard> = {}): PullCard => ({
  repo: "a/b", number, ticket: null, title: `PR ${number}`, state: "open", checks: [{ name: "test", state: "running", url: "" }], is_conflicting: false, review: null, doing: "", doing_at: null,
  needs_user: false, reach: "qa", last: "qa", last_reason: null, allowed_paths: [], done: "pull", results: [], merge_block: null, is_without_ci: false, explained_at: null, reach_by: "work", after: [], wake_at: null, checked_at: 1, left: null, ended_at: null, added: 0, head: null, ...more,
});
const passed = [{ name: "test", state: "passed" as const, url: "" }];
const over: Partial<PullCard> = { state: "merged", checks: passed, done: "qa", left: [] };

const session = (more: Partial<SessionCard> = {}): SessionCard => ({ block: "b", is_unresponsive: false, limit: null, workspace: null, start_trouble: null, trust_folder: null, is_idle: true, subagents: [], version: null, restart: null, ...more });

const build = (tasks: Task[], pulls: PullCard[] = [], more: Partial<WorkCard> = {}, id = 2, project: number | null = 1) =>
  ({ id, name: `仕事${id}`, session: session(), pulls, about: { kind: "build", project, reach: "qa", tasks, tickets: [], ticket_copies: [] }, ...more }) as unknown as WorkCard;

const project = (id: number, name: string) => ({ id, name, session: null, pulls: [], about: { kind: "project", project: null, tasks: [], tickets: [], ticket_copies: [] } }) as unknown as WorkCard;

const route = (own: WorkCard, others: WorkCard[] = [], questions: Question[] = []) => {
  const found = routeOf({ build: own, works: [project(1, "案件"), own, ...others], questions, limit: 4, now: NOW });
  if (!found) throw new Error("no map");
  return found;
};
const marks = (own: WorkCard) => Object.fromEntries(route(own).groups.flatMap(({ rows }) => rows.map((row) => [row.task.id, row.mark])));
const ids = (own: WorkCard) => route(own).groups.map(({ rows, stops }) => [rows.map((row) => row.task.id), stops.map((stop) => stop.pull.number)]);

it("tells what a stopped task waits for, and does not call it the next one", () => {
  const waits = [{ awaited: { kind: "date" as const, date: "2027-01-07" }, is_over: false }];
  const own = build([task(1, { note: "測る", waits }), task(2, { is_released: true }), task(3, { note: "まだ" })], [], {}, 2, null);
  expect(marks(own)).toEqual({ 1: "later", 2: "next", 3: "next" });
  const texts = route(own).groups.flatMap(({ rows }) => rows.map((row) => [row.task.id, row.text]));
  expect(Object.fromEntries(texts)).toEqual({ 1: "1/7 を待っている", 2: "続きを始めるのを待っている", 3: "まだ" });
});

describe("stopOf", () => {
  const at = (more: Partial<PullCard>) => {
    const { at, state, text } = stopOf(pull(1, more), []);
    return [at, state, text];
  };

  it("follows a pull request to the end of its range", () => {
    expect(at({})).toEqual(["pull", "moving", "テスト中"]);
    expect(at({ checks: [] })).toEqual(["pull", "moving", "テストの開始待ち"]);
    expect(at({ checks: passed })).toEqual(["merge", "moving", "マージ待ち"]);
    expect(at({ checks: [], is_without_ci: true })).toEqual(["merge", "moving", "マージ待ち"]);
    expect(at({ checks: passed, merge_block: "review" })).toEqual(["merge", "moving", "レビュー待ち"]);
    expect(at({ checks: passed, reach: "pull", left: ["merge"] })).toEqual(["pull", "ended", "PR 作成までで止まっている"]);
    expect(at({ state: "merged", checks: passed })).toEqual(["dev", "moving", "dev の確認待ち"]);
    expect(at({ state: "merged", done: "dev" })).toEqual(["qa", "moving", "QA の確認待ち"]);
    expect(at({ state: "merged", reach: "merge" })).toEqual(["merge", "ended", "マージまでで止まっている"]);
    expect(at({ state: "merged", last: "merge" })).toEqual(["merge", "ended", "マージまで完了"]);
    expect(at(over)).toEqual(["qa", "ended", "QA の確認まで完了"]);
  });

  it("says how far it goes without the user", () => {
    const said = (more: Partial<PullCard>) => rangeText(pull(1, more));
    expect(said({ reach: "pull" })).toBe("自動で進むのは PR の作成まで");
    expect(said({ reach: "qa", last: "merge" })).toBe("自動で進むのはマージまで");
    expect(said({ reach: "dev" })).toBe("自動で進むのは dev の確認まで");
  });

  it("stops where something is wrong", () => {
    expect(at({ checks: [{ name: "test", state: "failed", url: "" }] })).toEqual(["pull", "failing", "CI 失敗"]);
    expect(at({ checks: passed, is_conflicting: true })).toEqual(["pull", "failing", "衝突"]);
    expect(at({ state: "merged", done: "merge", results: [{ step: "dev", is_ok: false, text: "x" }] as PullCard["results"] })).toEqual(["dev", "failing", "dev で不具合"]);
    const question = { id: 7, state: "open", pull: { repo: "a/b", number: 1 } } as Question;
    expect(stopOf(pull(1), [question])).toMatchObject({ state: "asking", question: 7 });
    expect(stopOf(pull(2), [question])).toMatchObject({ state: "moving", question: null });
  });
});

describe("routeOf", () => {
  it("shows no map without tasks", () => {
    expect(routeOf({ build: build([], [pull(1)]), works: [], questions: [], limit: 4, now: NOW })).toBeNull();
  });

  it("joins only tasks that are known to share a pull request", () => {
    const tasks = [task(1, { pulls: ["a/b#1"] }), task(2), task(3, { pulls: ["a/b#2"] }), task(4, { pulls: ["a/b#1", "a/b#2"] }), task(5, { pulls: ["a/b#3", "a/b#9"] })];
    expect(ids(build(tasks, [pull(1), pull(2), pull(3, { state: "closed" })]))).toEqual([[[1, 3, 4], [1, 2]], [[2], []], [[5], []]]);
  });

  it("gives a pull request without tasks a line while it moves", () => {
    expect(ids(build([task(1)], [pull(1), pull(2, over)]))).toEqual([[[], [1]], [[1], []]]);
  });

  it("puts what moves first, and folds what ended a day ago", () => {
    const old = { state: "done" as const, updated_at: NOW - DAY };
    const own = build(
      [task(1, { state: "done" }), task(2, old), task(3, { after: [4] }), task(4), task(5, { state: "running" }), task(6, { ...old, pulls: ["a/b#1"] })],
      [pull(1)],
    );
    expect(ids(own)).toEqual([[[5], []], [[6], [1]], [[4], []], [[3], []], [[1], []]]);
    expect(route(own).folded.map(({ key }) => key)).toEqual(["task:2"]);
  });

  it("shows only the latest of those that ended", () => {
    const ended = [1, 2, 3, 4, 5].map((id) => task(id, { state: "done", updated_at: NOW - (id === 1 ? 0 : 10 - id) }));
    const own = build([...ended, task(6, { state: "running" })]);
    expect(ids(own).map(([rows]) => rows)).toEqual([[6], [1], [5], [4]]);
    expect(route(own).folded.map(({ key }) => key)).toEqual(["task:3", "task:2"]);
  });

  it("tells what comes next from what has to wait longer", () => {
    const tasks = [task(1, { state: "running" }), task(2, { after: [1] }), task(3, { after: [2] }), task(4, { state: "waiting" }), task(5, { after: [4] }), task(6, { pulls: ["a/b#1"] }), task(7, { after: [6] })];
    const own = build(tasks, [pull(1)]);
    expect(marks(own)).toEqual({ 1: "working", 2: "next", 3: "later", 4: "asking", 5: "later", 6: "done", 7: "next" });
    expect(route(own).headline).toBe("いま動いているエージェントはいない、次に 2 件");
  });

  it("counts subagents of no task as well", () => {
    const one = (id: number | null) => ({ task: id, label: null, started_at: 1 });
    const own = build([task(1, { state: "running" }), task(2, { state: "running" })], [], { session: session({ subagents: [one(1), one(1), one(null), one(99)] }) });
    expect(marks(own)).toEqual({ 1: "subagent", 2: "working" });
    expect(route(own)).toMatchObject({ headline: "4 体が作業中", others: 2 });
  });

  it("does not take unknown for none", () => {
    const said = (tasks: Task[], more: Partial<SessionCard>) => route(build(tasks, [], { session: session(more) })).headline;
    const running = [task(1, { state: "running" })];
    const ended = [task(1, { state: "done" })];
    expect(said(running, { subagents: null })).toBe("作業中（数は分からない）");
    expect(said(ended, { subagents: null, is_idle: false })).toBe("作業中（数は分からない）");
    expect(said(ended, { subagents: null })).toBe("いま動いているエージェントはいない");
    expect(said(running, { is_idle: false })).toBe("まとめ役が対応中");
    expect(route(build(ended, [], { session: null }))).toMatchObject({ headline: "いま動いているエージェントはいない", boss: null });
  });

  it("puts the main agent at a pull request only if it must wait for that one", () => {
    const boss = (pulls: PullCard[], more: Partial<SessionCard> = {}) => route(build([task(1)], pulls, { session: session(more) })).boss;
    expect(boss([pull(1), pull(2, over)])).toEqual({ state: "idle", at: "a/b#1" });
    expect(boss([pull(1), pull(3)])).toEqual({ state: "idle", at: null });
    expect(boss([pull(1, { is_conflicting: true })])).toEqual({ state: "idle", at: null });
    expect(boss([pull(1)], { is_idle: false })).toEqual({ state: "busy", at: null });
    expect(boss([pull(1)], { is_unresponsive: true })).toEqual({ state: "silent", at: null });
    expect(boss([pull(1)], { limit: { goes_on_at: 1, is_cancelled: false } })).toEqual({ state: "idle", at: null });
    expect(boss([pull(1)], { is_idle: false, trust_folder: "/w/app" })).toEqual({ state: "asking", at: null });
  });

  it("shares the places with other projects", () => {
    const other = build([task(9, { state: "running" }), task(10, { is_called: true, ahead: 0 })], [], {}, 4, 3);
    const own = build([task(1, { state: "running" }), task(2, { ahead: 2 }), task(3, { ahead: 1 })]);
    const { bays, line, groups } = route(own, [project(3, "別の案件"), other]);
    expect(bays.map(({ kind }) => kind)).toEqual(["own", "other", "other", "free"]);
    expect(bays[1]?.name).toBe("別の案件");
    expect(line).toBe("前に 1 件");
    expect(groups[1]?.rows[0]?.text).toBe("枠を待っている（前に 2 件）");
    expect(route(build([task(1, { ahead: 0 })])).line).toBe("先頭で待っている");
    expect(route(build([task(1, { ahead: 0, is_called: true })]))).toMatchObject({ line: null, bays: [{ kind: "called" }, {}, {}, {}] });
  });
});

it("leaves the room below the title of a finished task to the title", () => {
  const { groups } = route(build([task(1, { state: "done", note: "PR を出した", updated_at: NOW - 1 }), task(2, { state: "done", note: "PR を出した", tickets: ["A-1"] }), task(3, { state: "running", note: "書いている" })]));
  expect(groups.map(({ rows }) => rows[0]?.text)).toEqual(["書いている", "A-1", ""]);
});

it("lists the open tickets that nobody has taken", () => {
  const copies = [{ key: "A-3", state_type: "completed" }, { key: "A-4", state_type: "unstarted" }];
  const work = { ...project(1, "案件"), about: { ...project(1, "案件").about, tickets: ["A-1", "A-2", "A-3", "A-5"], ticket_copies: copies } } as unknown as WorkCard;
  expect(ticketsWithoutTask(work, build([task(1, { tickets: ["A-1"] })], [pull(1, { ticket: "A-5" })]))).toEqual(["A-2", "A-4"]);
});

describe("the heights of the rows", () => {
  const groupOf = (marks: string[], stops: number) => ({ key: "", rows: marks.map((mark) => ({ mark })), stops: Array(stops).fill({}) }) as unknown as Parameters<typeof heightsOf>[0];

  it("keeps a short title low, and gives a long one with a ticket the room that it needs", () => {
    const { height, rows, stops } = heightsOf(groupOf(["next", "next", "next"], 1), [18, 52, 34]);
    expect(rows).toEqual([{ height: 42, middle: 21 }, { height: 56, middle: 70 }, { height: 42, middle: 119 }]);
    expect([height, stops]).toEqual([140, [70]]);
  });

  it("keeps the words below a node away from the next face", () => {
    expect(heightsOf(groupOf(["working", "asking", "subagent"], 1), []).rows.map(({ height }) => height)).toEqual([46, 46, 42]);
  });

  it("grows with the pull requests of one task", () => {
    expect(heightsOf(groupOf(["done"], 3), [18])).toEqual({ height: 138, rows: [{ height: 138, middle: 69 }], stops: [23, 69, 115] });
  });

  it("has one row for a pull request without a task", () => {
    expect(heightsOf(groupOf([], 1), [18])).toEqual({ height: 42, rows: [{ height: 42, middle: 21 }], stops: [21] });
  });
});

describe("the end of a task", () => {
  const own = (tasks: Task[], pulls: PullCard[] = []) => route(build(tasks, pulls)).groups.flatMap(({ rows }) => rows.map((row) => row.own));

  it("shows until the task is done or has a pull request", () => {
    expect(own([task(1), task(2, { reach: "pull" }), task(3, { reach: "pull", state: "done" })])).toEqual([null, "この作業だけ PR 作成まで", null]);
    expect(own([task(1, { reach: "pull", pulls: ["a/b#1"] })], [pull(1)])).toEqual([null]);
    expect(own([task(1, { reach: "pull", pulls: ["a/b#1"] })], [pull(1, { state: "closed" })])).toEqual(["この作業だけ PR 作成まで"]);
  });

  it("is that of its pull requests from then on", () => {
    const mine = { reach: "merge", reach_by: "user" } as const;
    expect(own([task(1, { pulls: ["a/b#1"] })], [pull(1, mine)])).toEqual(["この PR だけ マージまで"]);
    expect(own([task(1, { pulls: ["a/b#1", "a/b#2"] })], [pull(1, mine), pull(2)])).toEqual(["#1 だけ マージまで"]);
    expect(own([task(1, { pulls: ["a/b#1"] })], [pull(1, { ...over, reach_by: "user" })])).toEqual([null]);
  });
});
