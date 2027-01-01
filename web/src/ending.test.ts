import { expect, test } from "vitest";
import { canEnd, endingOf } from "./ending";
import type { ProductionItem } from "./generated/ProductionItem";
import type { Question } from "./generated/Question";
import type { WorkCard } from "./generated/WorkCard";

const work = (id: number, kind: string, project: number | null, more: object = {}, tasks: object[] = []) =>
  ({ id, about: { kind, project, tasks }, pulls: [], session: null, ...more }) as unknown as WorkCard;
const asked = (id: number, work: number, state = "open", shown_with: number | null = null) => ({ id, work, state, shown_with }) as Question;
const item = (id: number, work: number, state = "open") => ({ id, work, state }) as ProductionItem;

test("the window tells what a project and its build leave behind", () => {
  const session = { subagents: [{}, {}] };
  const project = work(1, "project", null, { session: { subagents: null } }, [{ id: 1, state: "done" }, { id: 2, state: "stopped" }]);
  const build = work(2, "build", 1, { session, pulls: [{ number: 5, state: "open" }, { number: 6, state: "merged" }] }, [{ id: 3, state: "running" }]);
  const ending = endingOf(project, build, [asked(1, 1), asked(2, 2), asked(3, 2, "open", 1), asked(4, 1, "answered"), asked(5, 9), asked(6, 2, "open", 5)], [item(1, 1), item(2, 2), item(3, 9), item(4, 1, "done")]);
  expect(ending.items.map(({ id }) => id)).toEqual([1, 2]);
  expect(ending.tasks.map(({ id }) => id)).toEqual([2, 3]);
  expect(ending.pulls.map(({ number }) => number)).toEqual([5]);
  expect(ending.questions.map(({ id }) => id)).toEqual([1, 2, 6]);
  expect(ending.agents).toEqual(["案件のエージェント", "実装のエージェント（サブエージェント 2 体）"]);
});

test("a work of its own is its own build and counts once", () => {
  const alone = work(1, "build", null, { session: { subagents: [] } }, [{ id: 1, state: "running" }]);
  expect(endingOf(alone, alone, [], [])).toMatchObject({ tasks: [{ id: 1 }], agents: ["エージェント"] });
});

test("a build and the concierge do not end by themselves", () => {
  expect([work(1, "project", null), work(1, "build", null), work(1, "single", null), work(1, "build", 1), work(1, "concierge", null)].map(canEnd)).toEqual([true, true, true, false, false]);
});
