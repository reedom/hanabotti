import { expect, test } from "vitest";
import { numberIn } from "./arrival";
import type { Found } from "./generated/Found";
import type { Hit } from "./generated/Hit";
import { backToSearch, kindChoices, pageOf, searchFor, wantedIn, withRequest, workChoices } from "./search";

const found: Found = { hits: [], count: 3, kinds: [{ kind: "decision", count: 2 }, { kind: "talk", count: 1 }], works: [{ work: 4, name: "Exports", count: 3 }] };

test("the address keeps the words and the choices", () => {
  const wanted = { words: "50% & 夜間", kind: "decision", work: 4 } as const;
  expect(wantedIn(`?${searchFor(wanted)}`)).toEqual(wanted);
  expect(wantedIn("")).toEqual({ words: "", kind: null, work: null });
  expect(wantedIn("?words=a&kind=toString&work=x")).toEqual({ words: "a", kind: null, work: null });
});

test("a question leads back to the search and nowhere else", () => {
  const wanted = { words: "a b", kind: null, work: null };
  const page = pageOf({ page: "/questions/7" } as Hit, wanted);
  expect(backToSearch(new URL(page, "http://x").search)).toBe("/search?words=a+b");
  expect(backToSearch("?from=//evil.example")).toBe("/search?words=");
  expect(backToSearch("")).toBeNull();
  expect(pageOf({ page: "/projects/1#note-2" } as Hit, wanted)).toBe("/projects/1#note-2");
});

test("a choice stays when nothing is left in it", () => {
  expect(kindChoices(found, "task").map(({ name, count }) => [name, count])).toEqual([["すべて", 3], ["決めたこと", 2], ["会話", 1], ["作業", 0]]);
  expect(kindChoices(found, "talk")).toHaveLength(3);
  expect(workChoices(found, 9, () => "Import").map(({ name, count }) => [name, count])).toEqual([["すべての案件", 3], ["Exports", 3], ["Import", 0]]);
});

test("a request keeps what the user has begun to write", () => {
  const request = withRequest({ text: "", id: "" }, " 夜間 ");
  expect(request.text).toContain("「夜間」");
  expect(withRequest(request, "夜間")).toBe(request);
  expect(withRequest({ text: "前の文\n", id: "x" }, "夜間")).toEqual({ text: `前の文\n${request.text}`, id: "" });
});

test("a hash names one record of its kind", () => {
  expect(numberIn("#task-1798", "task")).toBe(1798);
  expect(numberIn("#task", "task")).toBeNull();
  expect(numberIn("#task-3", "note")).toBeNull();
});
