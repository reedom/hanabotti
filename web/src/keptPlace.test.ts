import { expect, test } from "vitest";
import { type Moved, moveOf } from "./keptPlace";

/** The rows are 40 high. The first `above` of them are over the top of the screen. */
const rows = (moves: number[], above = 0): Moved[] =>
  moves.map((move, index) => ({ from: (index - above) * 40, to: (index - above) * 40 + move, isAbove: index < above }));

test("the first row in sight decides, also when more rows came between those below it", () => {
  expect(moveOf(rows([45, 90, 90, 90, 90]))).toBe(45);
  expect(moveOf(rows([68, 68, 20]))).toBe(68);
  expect([moveOf(rows([12, 30])), moveOf([])]).toEqual([12, 0]);
});

test("what opens below the first row moves nothing above it", () => {
  expect(moveOf(rows([0.4, 200, 200, 200]))).toBe(0.4);
});

test("a row that went to another place in the list does not take the page along", () => {
  // To the top, over the three rows above it.
  expect(moveOf(rows([40, 40, 40, -120, 0, 0, 0], 3))).toBe(0);
  // To the end.
  expect(moveOf(rows([0, 0, 120, -40, -40, -40], 2))).toBe(-40);
});

test("between two rows that changed places, the one that the user reads stays", () => {
  expect(moveOf(rows([40, -40], 1))).toBe(-40);
});

test("without a row that kept its order, the first one in sight decides", () => {
  expect(moveOf(rows([0, 0, 0, -200], 3))).toBe(-200);
});
