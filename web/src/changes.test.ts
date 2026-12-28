import { expect, test } from "vitest";
import { changesUrl, diffUrl, pullOfPath } from "./changes";

test("the address names one pull request", () => {
  const pull = { repo: "acme/app.web", number: 12 };
  expect(pullOfPath(changesUrl(pull))).toEqual(pull);
  expect(["/pulls/acme/1", "/pulls/a/b/c/1", "/pulls/a/b/x"].map(pullOfPath)).toEqual([null, null, null]);
  expect(diffUrl(pull)).toBe("https://github.com/acme/app.web/pull/12/files");
});
