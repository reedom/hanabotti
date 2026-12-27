import { expect, test } from "vitest";
import { changesUrl, commits, groupsOf, kindOf, linesOf, pullOfPath, withoutText } from "./changes";
import type { FileChange } from "./generated/FileChange";

const file = (path: string, more: Partial<FileChange> = {}): FileChange => ({ path, previous: null, state: "modified", added: 1, removed: 0, patch: "", ...more });

test("a file is shown among those of its kind", () => {
  const kinds = {
    "web/src/App.tsx": "screen", "src/server.rs": "logic", "web/src/stop.test.ts": "test", "api/tests/test_quotes.py": "test",
    "app/Tests/HanabottiCoreTests/CoreTests.swift": "test", "docs/guide/README.md": "words", ".github/workflows/ci.yml": "settings",
    "Cargo.toml": "settings", "Cargo.lock": "made", "web/pnpm-lock.yaml": "made", "web/src/generated/Step.ts": "made", "src/latest.rs": "logic",
  };
  for (const [path, kind] of Object.entries(kinds)) expect([path, kindOf(path)]).toEqual([path, kind]);
  expect(groupsOf(["Cargo.lock", "README.md", "a.rs"].map((path) => file(path))).map(({ kind }) => kind)).toEqual(["logic", "words", "made"]);
});

test("every line knows its number before and after", () => {
  const lines = linesOf("@@ -3,3 +3,3 @@ fn a() {\n same\n-old\n+new\n--- a comment\n\\ No newline at end of file\n@@ -20 +20 @@\n+<script>x</script>");
  expect(lines.map(({ kind, before, after }) => [kind, before, after])).toEqual([
    ["place", null, null], ["same", 3, 3], ["removed", 4, null], ["added", null, 4], ["removed", 5, null], ["note", null, null], ["place", null, null], ["added", null, 20],
  ]);
  expect(lines[4]?.text).toBe("-- a comment");
  expect(lines[7]?.text).toBe("<script>x</script>");
});

test("a change without a text says why", () => {
  expect(withoutText(file("a.rs"))).toBeNull();
  const without = [file("a.rs", { patch: null, added: 9000 }), file("b.rs", { patch: null, added: 0, state: "renamed" }), file("a.png", { patch: null, added: 0 })].map(withoutText);
  expect(new Set(without).size).toBe(3);
});

test("the address names one pull request", () => {
  const pull = { repo: "acme/app.web", number: 12 };
  expect(pullOfPath(changesUrl(pull))).toEqual(pull);
  expect(["/pulls/acme/1", "/pulls/a/b/c/1", "/pulls/a/b/x"].map(pullOfPath)).toEqual([null, null, null]);
});

test("old words and an old page say so", () => {
  const body = (changes: string | null, head: string | null, told: string | null) => ({
    changes: changes === null ? null : { head: changes, files: [], is_cut: false }, head,
    explanation: told === null ? null : { head: told, what: "", points: [], before: [], after: [], at: 0 },
  });
  expect(commits(body("a", "a", "a"), "a")).toEqual({ isOldTold: false, isPushed: false });
  expect(commits(body("b", "b", "a"), "b")).toEqual({ isOldTold: true, isPushed: false });
  // GitHub could not be read.
  expect(commits(body(null, "b", "a"), null)).toEqual({ isOldTold: true, isPushed: false });
  // The page was ahead of the service, which caught up.
  expect(commits(body("b", "a", "b"), "a")).toEqual({ isOldTold: false, isPushed: false });
  expect(commits(body("b", "a", "b"), "b")).toEqual({ isOldTold: false, isPushed: false });
  expect(commits(body("a", "a", "a"), "b")).toEqual({ isOldTold: false, isPushed: true });
  expect(commits(body("a", "a", null), null)).toEqual({ isOldTold: false, isPushed: false });
});
