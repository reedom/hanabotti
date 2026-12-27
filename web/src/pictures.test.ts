import { describe, expect, test, vi } from "vitest";
import { sendWith } from "./bridge";
import { countKey, countOf, fitting, isPicture, MAX_BYTES, MAX_COUNT, numbered, picturesOn } from "./pictures";

const bytes = (...values: number[]) => new Uint8Array(values).buffer;
const png = (size = 8) => {
  const all = new Uint8Array(size);
  all.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  return all.buffer;
};
const jpeg = bytes(0xff, 0xd8, 0xff, 0xe0);

test("中身で PNG と JPEG を見分ける", () => {
  expect([png(), jpeg, bytes(0x47, 0x49, 0x46, 0x38), bytes(0x89, 0x50), bytes()].map(isPicture)).toEqual([true, true, false, false, false]);
});

describe("fitting", () => {
  test("枚数と大きさの上限までは付く", () => {
    expect(fitting([png(MAX_BYTES), jpeg], MAX_COUNT - 2)).toEqual({ taken: [png(MAX_BYTES), jpeg], reason: null });
  });
  test("入る分だけ付けて、残りの理由を返す", () => {
    const { taken, reason } = fitting([jpeg, png(), jpeg], MAX_COUNT - 2);
    expect([taken.length, reason]).toEqual([2, "画像は一度に 5 枚まで"]);
    expect(fitting([png()], MAX_COUNT).taken).toEqual([]);
  });
  test("大きすぎるものと、ほかの形式は付けない", () => {
    expect(fitting([png(MAX_BYTES + 1), jpeg], 0)).toEqual({ taken: [jpeg], reason: "5 MB を超える画像は付けられない" });
    expect(fitting([bytes(0x47, 0x49, 0x46)], 0)).toEqual({ taken: [], reason: "付けられる画像は PNG と JPEG だけ" });
  });
});

test("文字もあるクリップボードからは、画像を取らない", () => {
  const picture = new File([jpeg], "a.jpg", { type: "image/jpeg" });
  const page = new File(["x"], "a.txt", { type: "text/plain" });
  const clipboard = (text: string, files: File[]) => ({ getData: (kind: string) => (kind === "text/plain" ? text : "<img>"), files: files as unknown as FileList });
  expect(picturesOn(clipboard("", [picture, page]))).toEqual([picture]);
  expect(picturesOn(clipboard("表", [picture]))).toEqual([]);
  expect(picturesOn(clipboard("", []))).toEqual([]);
});

test("覚えた枚数を読む", () => {
  expect(countOf("draft:3:answers", (key) => (key === countKey("draft:3:answers") ? "2" : null))).toBe(2);
  expect(countOf("draft:3:answers", () => null)).toBe(0);
});

describe("numbered", () => {
  test("同じ文と画像の送り直しは、同じ番号", () => {
    const first = numbered({ text: "直して", id: "" }, ["a"]);
    expect(first.id).not.toBe("");
    expect(numbered(first, ["a"])).toBe(first);
    const words = { text: "直して", id: "one" };
    expect(numbered(words, [])).toBe(words);
    const about = numbered(first, ["a"], "PR 1");
    expect(about.id).not.toBe(first.id);
    expect(numbered(about, ["a"], "PR 1")).toBe(about);
    expect(numbered(about, ["a"], "PR 2").id).not.toBe(about.id);
  });
  test("画像を足すか外すかしたら、新しい番号", () => {
    const first = numbered({ text: "", id: "" }, ["a"]);
    const more = numbered(first, ["a", "b"]);
    expect(more.id).not.toBe(first.id);
    expect(numbered(more, []).id).not.toBe(more.id);
  });
});

test("読めない画像があれば、送らずに理由を返す", async () => {
  const picture = { id: "a", draft: "x", at: 1, bytes: new ArrayBuffer(1) };
  vi.stubGlobal("FileReader", class { constructor() { throw new Error("gone"); } });
  const message = vi.fn();
  expect(await sendWith([picture], message)).toContain("送っていない");
  expect(message).not.toHaveBeenCalled();
  vi.unstubAllGlobals();
});
