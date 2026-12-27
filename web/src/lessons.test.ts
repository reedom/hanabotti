import { expect, test } from "vitest";
import type { ClosedWork } from "./generated/ClosedWork";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { WorkCard } from "./generated/WorkCard";
import { countLabel, countUnread, documentId, groupLessons, homeOf, nameOf, overdue } from "./lessons";

const lesson = (id: number, work: number, changes: Partial<Question> = {}) => ({ id, work, state: "unread", depth: "must", ...changes }) as Question;

const work = (id: number, kind: WorkCard["about"]["kind"], project: number | null = null, ...pulls: PullCard[]) =>
  ({ id, name: `work ${id}`, about: { kind, project, is_unfinished: kind === "build" && pulls.length === 0 }, pulls }) as WorkCard;

const works = [work(1, "project"), work(2, "build", 1), work(3, "single")];

test("lessons of a build show with its project, those that must be understood first", () => {
  const lessons = [lesson(1, 2, { depth: "skim" }), lesson(2, 1), lesson(3, 3), lesson(4, 9), lesson(5, 1, { state: "read" })];
  const groups = groupLessons(lessons, works, [], []).map(({ name, lessons }) => [name, lessons.map(({ id }) => id)]);
  expect(groups).toEqual([
    ["work 1", [2, 1]],
    ["work 3", [3]],
    ["片付けた仕事", [4]],
  ]);
});

test("a lesson keeps its place after the user has read it", () => {
  const lessons = [lesson(1, 3, { state: "read" }), lesson(2, 3)];
  const ids = (shown: number[]) => groupLessons(lessons, works, [], shown).flatMap(({ lessons }) => lessons.map(({ id }) => id));
  expect(ids([1])).toEqual([1, 2]);
  expect(ids([])).toEqual([2]);
});

test("counts cover the build of a project", () => {
  const lessons = [lesson(1, 2), lesson(2, 1, { depth: "skim" }), lesson(3, 3), lesson(4, 1, { state: "read" })];
  expect(countUnread(lessons, works, [], 1)).toEqual({ must: 1, skim: 1 });
  expect(countLabel(countUnread(lessons, works, []))).toBe("必ず理解する 2、目を通す 1");
  expect(countLabel({ must: 0, skim: 0 })).toBeNull();
});

test("a work that has ended keeps its name and its home", () => {
  const closed: ClosedWork[] = [{ id: 8, name: "ended", kind: "project", build: 9, closed_at: 1, is_tab_left: false }];
  expect([8, 9, 2, 7].map((id) => nameOf(id, works, closed))).toEqual(["ended", "ended", "work 2", undefined]);
  expect([8, 9, 2, 7].map((id) => homeOf(id, works, closed))).toEqual([8, 8, 1, 7]);
  expect(groupLessons([lesson(1, 9)], works, closed, []).map(({ work, name }) => [work, name])).toEqual([[8, "ended"]]);
});

test("research that ended asks for its result to be read", () => {
  const running = work(5, "build");
  const research = { ...running, about: { ...running.about, is_unfinished: false } };
  expect(overdue([lesson(1, 5)], [research], []).map(({ must }) => must)).toEqual([1]);
  expect(overdue([lesson(1, 5)], [running], [])).toEqual([]);
});

test("a work at its end asks for what is still not understood", () => {
  const pull = (state: PullCard["state"]) => ({ repo: "acme/app", number: 1, state, reach: "pull", done: "pull" }) as PullCard;
  const lessons = [lesson(1, 2), lesson(2, 3), lesson(3, 3, { depth: "skim" })];
  const found = (...all: WorkCard[]) => overdue(lessons, all, []).map(({ work, must }) => [work.id, must]);
  expect(found(works[0]!, work(2, "build", 1, pull("merged")), work(3, "single", null, pull("open")))).toEqual([[1, 1]]);
  expect(found(works[0]!, work(2, "build", 1, pull("open")), work(3, "single", null, pull("merged")))).toEqual([[3, 1]]);
  expect(found(...works)).toEqual([]);
});

test("only the page of a document has its number", () => {
  expect(documentId("/documents/12")).toBe(12);
  expect(documentId("/documents/12/body")).toBeNull();
  expect(documentId("/lessons")).toBeNull();
});
