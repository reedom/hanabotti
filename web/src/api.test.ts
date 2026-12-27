import { afterEach, expect, test, vi } from "vitest";
import { finishItem, focusAgent, loadWhole, openItem, selectSession } from "./api";

afterEach(() => vi.unstubAllGlobals());

const answer = (body: string | null, status: number) => vi.stubGlobal("fetch", async () => new Response(body, { status }));

test("opening says which session to select unless the app shows it", async () => {
  answer('{"session":null}', 200);
  expect(await focusAgent(1)).toBeNull();
  answer('{"session":"Exports"}', 200);
  expect(await focusAgent(1)).toEqual(selectSession("Exports"));
  expect(await openItem("a")).toEqual(selectSession("Exports"));
  expect(selectSession("Exports").hint).toContain("「Exports」");
});

test("failures are texts", async () => {
  answer("エージェントのタブがありません", 404);
  expect(await focusAgent(1)).toBe("エージェントのタブがありません");
  answer(null, 204);
  expect(await finishItem("a")).toBeNull();
});

test("スレッドは、最初から全部そろったときだけ渡す", async () => {
  const fetched = vi.fn();
  vi.stubGlobal("fetch", fetched);
  fetched.mockResolvedValueOnce(Response.json({ title: "並び順", left: 0 }));
  expect(await loadWhole(3, 5)).toMatchObject({ title: "並び順" });
  expect(fetched).toHaveBeenCalledWith("/api/conversation?work=3&topic=5&older=false&from=0");
  fetched.mockResolvedValueOnce(Response.json({ left: 2 }));
  await expect(loadWhole(3, 5)).rejects.toThrow();
  fetched.mockResolvedValueOnce(new Response("no", { status: 500 }));
  await expect(loadWhole(3, 5)).rejects.toThrow();
});
