import { expect, test } from "vitest";
import type { Note } from "./generated/Note";
import { matches, menuOf, pageIn } from "./pages";

const counts = { tickets: 70, pulls: 3, asked: 0, talks: 4, mine: 0, decision: 2, rejected: 0, memory: 1 };

test("中身の無いページは出さない。「実装」はいつも出す", () => {
  expect(menuOf(counts).map(({ page, count }) => [page, count])).toEqual([
    ["build", 70],
    ["pulls", 3],
    ["talks", 4],
    ["decision", 2],
    ["memory", 1],
  ]);
  const empty = { tickets: 0, pulls: 0, asked: 0, talks: 0, mine: 0, decision: 0, rejected: 0, memory: 0 };
  expect(menuOf(empty).map(({ page }) => page)).toEqual(["build"]);
});

test("オーナーが返信する番のものがあれば、件数の代わりに出す", () => {
  const talks = (mine: number) => menuOf({ ...counts, mine }).find(({ page }) => page === "talks");
  expect([talks(0)?.mine, talks(2)?.mine]).toEqual([0, 2]);
});

test("URL のページを開く。無いページなら「実装」", () => {
  const menu = menuOf(counts);
  expect(["?page=talks", "?x=1&page=memory", "", "?page=rejected", "?page=x"].map((search) => pageIn(search, menu))).toEqual([
    "talks",
    "memory",
    "build",
    "build",
    "build",
  ]);
});

test("絞り込みは、本文と理由の両方を、大文字と全角の違いを無視して探す", () => {
  const note = { text: "一覧は CSV で書き出す", reason: "問い合わせが多い" } as Note;
  expect(["", "csv", "ＣＳＶ", "問い合わせ", "csv　多い"].map((words) => matches(note, words))).toEqual([true, true, true, true, true]);
  expect(matches(note, "csv 期限")).toBe(false);
});
