import { expect, it } from "vitest";
import { columnsIn } from "./columnWidths";

it("puts them beside each other when both have room", () => {
  expect(columnsIn(1063, false)).toEqual({ isWide: false, map: 1063 });
  expect(columnsIn(1064, false)).toEqual({ isWide: true, map: 560 });
  expect(columnsIn(1600, false).map).toBe(640);
});

it("does not go back and forth at the limit", () => {
  expect(columnsIn(1045, true).isWide).toBe(true);
  expect(columnsIn(1045, false).isWide).toBe(false);
  expect(columnsIn(1040, true).map).toBe(536);
  expect(columnsIn(1039, true).isWide).toBe(false);
});
