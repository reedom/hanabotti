import { expect, test } from "vitest";
import type { BoardBody } from "./generated/BoardBody";
import type { Stopped } from "./generated/Stopped";
import { goingOn, stillGoing } from "./stop";

const work = (id: number, name: string, kind: string, project: number | null = null) => ({ id, name, about: { kind, project } });
const board = { works: [work(1, "総合", "concierge"), work(2, "書き出し", "project"), work(3, "書き出し の実装", "build", 2)] } as unknown as BoardBody;
const stopped = (more: object): Stopped =>
  ({ at: 1, round: 1, agents: [], merges: [], sending: [], next: { merges: [], agents: [], news: 0, tasks: 0, comments: 0 }, ...more }) as Stopped;

test("残っているものは、名前で挙げる", () => {
  const lines = stillGoing(stopped({ agents: [1, 3], merges: [{ repo: "acme/app", number: 4 }], sending: ["返信"] }), board);
  expect(lines.map((line) => line.split(":")[0])).toEqual(["総合コンシェルジュ", "「書き出し」の実装のエージェント", "app #4", "「返信」"]);
  expect(stillGoing(stopped({}), board)).toEqual([]);
});

test("再開の前に見せるのは、動き出すものがある組だけ", () => {
  expect(goingOn(stopped({}), board)).toEqual([]);
  const next = { merges: [{ repo: "acme/app", number: 4 }], agents: [2], news: 3, tasks: 0, comments: 1 };
  expect(goingOn(stopped({ next }), board).map(({ items, count }) => [items, count])).toEqual([[["app #4"], 1], [["「書き出し」のエージェント"], 1], [[], 3], [[], 1]]);
});
