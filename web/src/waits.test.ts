import { expect, test } from "vitest";
import type { Awaited } from "./generated/Awaited";
import type { Task } from "./generated/Task";
import { waitsOf } from "./waits";

const NOW = new Date(2026, 11, 28, 15, 0).getTime();

const task = (more: Partial<Task>): Task => ({ id: 1, title: "task", note: "", state: "stopped", after: [], tickets: [], pulls: [], question: null, waits: [], is_released: false, reach: null, paths: [], ahead: null, is_called: false, updated_at: NOW, ...more });

const waiting = (...all: Awaited[]) => waitsOf(task({ waits: all.map((awaited) => ({ awaited, is_over: false })) }), NOW);
const said = (...all: Awaited[]) => waiting(...all)?.map(({ name, rest }) => `${name}${rest}`);

test("待っているものを、種類ごとの言葉で出す", () => {
  const pull = { kind: "pull", repo: "acme/shop", number: 12 } as const;
  expect(said({ ...pull, next: "merge" }, { ...pull, next: "dev" }, { ...pull, next: "qa" }, { ...pull, next: "pull" })).toEqual([
    "PR shop#12 のマージ",
    "PR shop#12 のマージ後の確認",
    "PR shop#12 の QA での確認",
    "PR shop#12",
  ]);
  const thread = { kind: "thread", id: 4, title: "経理への確認", waiting_since: null } as const;
  expect(said({ kind: "task", id: 3, title: "値段を決める", is_in_build: false }, thread, { kind: "other", text: "経理の締め" })).toEqual([
    "「値段を決める」の終わり",
    "「経理への確認」の返事",
    "経理の締め",
  ]);
  expect(said({ ...thread, waiting_since: new Date(2026, 11, 23).getTime() })).toEqual(["「経理への確認」の返事（3 日）"]);
  expect(said({ kind: "date", date: "2027-01-07" }, { kind: "date", date: "2027-12-01" })).toEqual(["1/7", "2027/12/1"]);
});

test("リンクは、ページの中か GitHub を開く", () => {
  const waits = waiting(
    { kind: "task", id: 3, title: null, is_in_build: false },
    { kind: "task", id: 5, title: null, is_in_build: true },
    { kind: "thread", id: 4, title: "経理への確認", waiting_since: null },
    { kind: "pull", repo: "acme/shop", number: 12, next: "merge" },
    { kind: "date", date: "2027-01-07" },
  );
  expect(waits?.map(({ href }) => href)).toEqual(["#task-3", "?pick=task:5#task-5", "?page=talks#thread-4", "https://github.com/acme/shop/pull/12", null]);
});

test("済んだものは出さず、待つものが無くなれば空になる", () => {
  const date = { awaited: { kind: "date", date: "2026-12-28" }, is_over: true } as const;
  const other = { awaited: { kind: "other", text: "経理の締め" }, is_over: false } as const;
  expect(waitsOf(task({ waits: [date, other] }), NOW)).toHaveLength(1);
  expect(waitsOf(task({ waits: [date] }), NOW)).toEqual([]);
  expect(waitsOf(task({ is_released: true }), NOW)).toEqual([]);
});

test("何を待つかを書いていない作業と、止まっていない作業には出さない", () => {
  expect(waitsOf(task({}), NOW)).toBeNull();
  expect(waitsOf(task({ is_released: true, ahead: 2 }), NOW)).toBeNull();
  expect(waitsOf(task({ state: "done", is_released: true }), NOW)).toBeNull();
});
