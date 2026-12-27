import { expect, test } from "vitest";
import type { Used } from "./generated/Used";
import { amountText, homesOf, partName, running, shareText } from "./usage";

const used = (home: number, output: number, more: Partial<Used> = {}): Used => ({
  home, name: `Work ${home}`, is_build: false, is_subagent: false, model: "m", tokens: { output, input: 1, cache_write: 0, cache_read: 100 - output }, ...more,
});

test("the build and the subagents count for their project", () => {
  const all = [used(1, 10), used(2, 60), used(1, 20, { is_build: true }), used(1, 10, { is_build: true, is_subagent: true })];
  expect(homesOf(all, "output").map(({ id, amount, share, parts }) => [id, amount, share, parts.length])).toEqual([[2, 60, 0.6, 1], [1, 40, 0.4, 3]]);
  expect(homesOf(all, "cache_read").map(({ id }) => id)).toEqual([1, 2]);
  expect(homesOf(all, "cache_write").map(({ share }) => share)).toEqual([0, 0]);
  expect(new Set(all.map(partName)).size).toBe(3);
});

test("numbers are short and never look like nothing", () => {
  expect([0, 9_999, 12_345, 7_500_000, 210_000_000].map(amountText)).toEqual(["0", "9,999", "1.2万", "750万", "2.1億"]);
  expect([0, 0.004, 0.126, 1].map(shareText)).toEqual(["0%", "1% 未満", "13%", "100%"]);
});

test("a window that has ended does not show", () => {
  const limit = (name: string, resets_at: number) => ({ name, used: 12, resets_at, at: 1 });
  expect(running([limit("five_hour", 5), limit("seven_day", 50)], 10).map(({ title }) => title)).toEqual(["7 日の枠"]);
});
