import { expect, test } from "vitest";
import { groupsOf, isDue, isOver } from "./away";
import type { Entry } from "./generated/Entry";

const entry = (part: Entry["part"], home: number, text: string, page = "/"): Entry => ({ part, home, name: `Work ${home}`, text, more: null, page });

test("entries stand below their part and their work", () => {
  const entries = [entry("waiting", 2, "a"), entry("done", 2, "b"), entry("done", 2, "c"), entry("done", 4, "d")];
  const groups = groupsOf({ id: 1, since: 0, until: 1, entries, is_read: false });
  expect(groups.map(({ part, homes }) => [part, homes.map(({ name, entries }) => [name, entries.map(({ text }) => text)])])).toEqual([
    ["waiting", [["Work 2", ["a"]]]],
    ["done", [["Work 2", ["b", "c"]], ["Work 4", ["d"]]]],
  ]);
});

test("only an answered question is over", () => {
  const questions = [{ id: 3, state: "open" as const }, { id: 4, state: "answered" as const }];
  expect([3, 4, 5].map((id) => isOver(entry("waiting", 1, "a", `/#question-${id}`), questions))).toEqual([false, true, true]);
  expect(isOver(entry("done", 1, "a", "/projects/1"), questions)).toBe(false);
});

test("the service hears at most once a minute that the user is there", () => {
  expect([isDue(null, 0), isDue(0, 59_999), isDue(0, 60_000)]).toEqual([true, false, true]);
});
