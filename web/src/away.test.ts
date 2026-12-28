import { expect, test } from "vitest";
import { isDue, shortened } from "./away";

test("the service hears at most once a minute that the user is there", () => {
  expect([isDue(null, 0), isDue(0, 59_999), isDue(0, 60_000)]).toEqual([true, false, true]);
});

test("a card names a few troubles and counts the others", () => {
  expect(shortened(["a", "b", "c"])).toEqual({ shown: ["a", "b", "c"], rest: 0 });
  expect(shortened(["a", "b", "c", "d"])).toEqual({ shown: ["a", "b"], rest: 2 });
});
