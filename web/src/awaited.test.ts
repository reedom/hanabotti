import { expect, test } from "vitest";
import { awaitedOf, daysText, weekdaysSince } from "./awaited";
import type { Task } from "./generated/Task";
import type { Thread } from "./generated/Thread";
import type { WorkCard } from "./generated/WorkCard";

/** 2027-01-08 is a Friday. */
const at = (date: number, hour = 12) => new Date(2027, 0, date, hour).getTime();

test("土曜と日曜は、待った日数に数えない", () => {
  expect(weekdaysSince(at(8, 23), at(8, 24 - 1))).toBe(0);
  expect([9, 10, 11, 12, 18].map((date) => weekdaysSince(at(8, 23), at(date, 0)))).toEqual([0, 0, 1, 2, 6]);
  expect([10, 11].map((date) => weekdaysSince(at(9), at(date)))).toEqual([0, 1]);
});

test("始まった日と、返事が届いた後には、日数を出さない", () => {
  expect(daysText(at(8), at(8, 20))).toBeNull();
  expect(daysText(null, at(8))).toBeNull();
  expect(daysText(at(8), at(13))).toBe("3 日");
});

test("すべての仕事の返事待ちを、長く待っている順に、止まっている作業と並べる", () => {
  const thread = (id: number, waiting_since: number | null) => ({ id, title: `thread ${id}`, turn: "them", waiting_since }) as Thread;
  const task = (id: number, thread: number, more: Partial<Task> = {}) =>
    ({ id, state: "stopped", waits: [{ awaited: { kind: "thread", id: thread, title: "", waiting_since: 1 }, is_over: false }], ...more }) as Task;
  const work = (id: number, threads: Thread[], tasks: Task[], project: number | null = null) => ({ id, about: { project, threads, tasks } }) as WorkCard;
  const found = awaitedOf([
    work(1, [thread(1, 30), thread(2, null)], [task(1, 1), task(2, 2), task(3, 1, { state: "running" })]),
    work(2, [thread(3, 20)], []),
    work(4, [thread(5, 40)], [], 2),
  ]);
  expect(found.map((one) => [one.work.id, one.thread.id, one.tasks.map(({ id }) => id)])).toEqual([[2, 3, []], [1, 1, [1]], [2, 5, []]]);
});
