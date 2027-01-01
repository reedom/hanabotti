import { expect, test } from "vitest";
import type { ProductionItem } from "./generated/ProductionItem";
import { byWork, dateText, daysUntil, entryOf, groupOf, isOwnersTurn, partsOf, undoOf, waitsFor } from "./production";

const NOW = new Date(2027, 0, 7, 23, 30).getTime();
const item = (id: number, more: Partial<ProductionItem> = {}): ProductionItem => ({
  id, work: 1, work_name: "請求書の控え", text: `項目 ${id}`, reason: "", time: "before", who: "unknown", pull: null, needs: [],
  release: null, state: "open", is_merged: false, ended_at: null, is_ready: true, ...more,
});
const release = (id: number, date: string) => ({ id, name: `リリース ${id}`, date, grounds: "" });

test("an item stands where the user can tell when to do it", () => {
  expect(groupOf(item(1))).toBe("now");
  expect(groupOf(item(1, { is_ready: false }))).toBe("waiting");
  expect(groupOf(item(1, { time: "day" }))).toBe("day");
  expect(groupOf(item(1, { time: "after", is_ready: false }))).toBe("after");
  expect(groupOf(item(1, { time: "day", state: "done" }))).toBe("done");
});

test("only what can be done now and has nobody else is the turn of the user", () => {
  const turns = [item(1), item(1, { who: "owner" }), item(1, { who: "agent" }), item(1, { who: { other: "リリース担当" } }), item(1, { is_ready: false }), item(1, { time: "day" })];
  expect(turns.map(isOwnersTurn)).toEqual([true, true, false, false, false, false]);
});

test("days are those of the calendar", () => {
  expect([daysUntil("2027-01-08", NOW), daysUntil("2027-01-07", NOW), daysUntil("2027-01-06", NOW)]).toEqual([1, 0, -1]);
  expect(dateText("2027-01-20", NOW)).toBe("1/20（水） あと 13 日");
  expect(dateText("2027-01-07", NOW)).toBe("1/7（木） 今日");
  expect(dateText("2027-01-04", NOW)).toBe("1/4（月） 3 日過ぎた");
});

test("a release that is over goes away only once nothing is left", () => {
  const releases = [release(1, "2026-12-01"), release(2, "2026-12-20"), release(3, "2027-01-20")];
  const items = [item(1, { release: 1, state: "done" }), item(2, { release: 2 }), item(3)];
  const { current, over } = partsOf({ releases, items }, NOW);
  expect(current.map((part) => [part.release?.id ?? null, part.left])).toEqual([[2, 1], [3, 0], [null, 1]]);
  expect(over.map((part) => part.release?.id)).toEqual([1]);
});

test("the list leads to the page only when there is something to see", () => {
  expect(entryOf(undefined, NOW)).toBeNull();
  expect(entryOf({ releases: [release(1, "2026-12-01")], items: [item(1, { state: "done" })] }, NOW)).toBeNull();
  expect(entryOf({ releases: [release(1, "2027-01-20")], items: [] }, NOW)).toBe("本番に出すまで 残り 0 件");
  expect(entryOf({ releases: [], items: [item(1), item(2), item(3, { state: "dropped" })] }, NOW)).toBe("本番に出すまで 残り 2 件");
});

test("only what is not over yet is waited for", () => {
  const pull = (number: number, is_over: boolean) => ({ kind: "pull" as const, pull: { repo: "acme/shop", number, state: null }, is_over });
  const other = { kind: "other" as const, text: "経理の返事" };
  const set = { kind: "item" as const, id: 1, text: "設定を足す", is_over: false };
  expect(waitsFor([pull(41, false), pull(42, true), set, other])).toEqual([pull(41, false), set, other]);
});

test("each work lists its items in the order of the groups", () => {
  const items = [item(1, { state: "done" }), item(2, { work: 2, work_name: "一覧" }), item(3, { is_ready: false }), item(4)];
  expect(byWork(items).map(({ work, items }) => [work, items.map(({ id }) => id)])).toEqual([[1, [4, 3, 1]], [2, [2]]]);
});

test("undoing sends only what the change had changed", () => {
  expect(undoOf(item(4, { who: "owner" }), { id: 4, state: "done" })).toEqual({ item: { id: 4, state: "open" } });
  expect(undoOf(item(4, { who: "owner", release: 2 }), { id: 4, who: "agent", release: null })).toEqual({ item: { id: 4, who: "owner", release: 2 } });
});
