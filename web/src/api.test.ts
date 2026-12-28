import { afterEach, expect, test, vi } from "vitest";
import { finishItem, focusAgent, hintOf, openItem, selectSession } from "./api";

afterEach(() => vi.unstubAllGlobals());

const answer = (body: string | null, status: number) => vi.stubGlobal("fetch", async () => new Response(body, { status }));

test("opening says which session to select unless the app shows it", async () => {
  answer('{"kind":"front"}', 200);
  expect(await focusAgent(1)).toBeNull();
  answer('{"kind":"select","group":"Exports"}', 200);
  expect(await focusAgent(1)).toEqual(selectSession("Exports"));
  expect(await openItem("a")).toEqual(selectSession("Exports"));
  expect(selectSession("Exports").hint).toContain("「Exports」");
});

test("tmux では、前に出ないことか、つなぐ命令を伝える", () => {
  expect(hintOf({ kind: "behind" })).toEqual({ hint: expect.stringContaining("前に出ない") });
  expect(hintOf({ kind: "attach", command: "tmux attach -t '$1'" })).toMatchObject({ command: "tmux attach -t '$1'" });
});

test("failures are texts", async () => {
  answer("エージェントのタブがありません", 404);
  expect(await focusAgent(1)).toBe("エージェントのタブがありません");
  answer(null, 204);
  expect(await finishItem("a")).toBeNull();
});
