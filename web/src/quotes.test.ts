import { describe, expect, test } from "vitest";
import { boxBetween, cut, cutHtml, isDragged, isSmall, newsOf, placeIn, readNews } from "./quotes";

describe("cut", () => {
  test("短い文は、空白だけを整えて渡す", () => {
    expect(cut(" 更新日の\n順 ", "並びは\n  ", " に  する")).toEqual({ text: "更新日の\n順", before: "並びは ", after: " に する", is_cut: false, elements: null });
  });
  test("長い文は 2,000 文字で切り、切ったことを伝える", () => {
    const { text, is_cut } = cut("あ".repeat(2001), "", "");
    expect([text.length, is_cut]).toEqual([2000, true]);
    expect(cut("あ".repeat(2000), "", "").is_cut).toBe(false);
  });
  test("前後の文は、選んだ所に近い側を合わせて 1,000 文字まで残す", () => {
    const { before, after } = cut("x", `${"a".repeat(900)}b`, `c${"d".repeat(900)}`);
    expect([before.length + after.length, before.at(0), before.at(-1), after.at(0), after.at(-1)]).toEqual([1000, "…", "b", "c", "…"]);
  });
  test("2 つで 1 文字になる符号を分けず、壊れた符号を残さない", () => {
    const face = "\u{1F600}";
    expect(cut(face.repeat(2001), face.repeat(600), "")).toEqual({ text: face.repeat(2000), before: `…${face.repeat(499)}`, after: "", is_cut: true, elements: null });
    expect(cut("a\uD83D", "", "").text).toBe("a\uFFFD");
  });
});

describe("readNews", () => {
  const picked = { text: "矢印", before: "この", after: "", is_cut: false, elements: null, left: 1, bottom: 3 };
  const news = (value: unknown) => ({ hanabotti: "selection", picked: value });
  test("選んだ文と場所を読む", () => {
    const found = { picked: { text: "矢印", before: "この", after: "", is_cut: false, elements: null }, edges: { left: 1, bottom: 3 } };
    expect(readNews(news(picked))).toEqual(found);
    expect(readNews(newsOf(found))).toEqual(found);
  });
  test.each([
    undefined,
    null,
    "selection",
    { hanabotti: "answer", picked },
    { picked },
    news(undefined),
    news(null),
    news("矢印"),
    news({ ...picked, text: 1 }),
    news({ ...picked, text: " " }),
    news({ ...picked, text: "a".repeat(2001) }),
    news({ ...picked, before: "a".repeat(501), after: "a".repeat(500) }),
    news({ ...picked, after: null }),
    news({ ...picked, is_cut: "no" }),
    news({ ...picked, left: Number.NaN }),
    news({ ...picked, bottom: Number.POSITIVE_INFINITY }),
    news({ ...picked, elements: undefined }),
    news({ ...picked, elements: { html: "<b>", is_cut: "no" } }),
    news({ ...picked, elements: { html: "x".repeat(4001), is_cut: true } }),
  ])("形の違う知らせは使わない %#", (data) => {
    expect(readNews(data)).toBeUndefined();
  });
  test("ほかの項目は受け取らない", () => {
    expect(readNews(news({ ...picked, document: 9, question: 1 }))?.picked).not.toHaveProperty("document");
  });
});

test("文字を選んだドラッグだけを、選択肢を押したことにしない", () => {
  const from = { x: 10, y: 10 };
  expect(isDragged(from, { x: 60, y: 12 }, true)).toBe(true);
  expect(isDragged(from, { x: 60, y: 12 }, false)).toBe(false);
  expect(isDragged(from, { x: 11, y: 10 }, true)).toBe(false);
  expect(isDragged(null, { x: 60, y: 12 }, true)).toBe(false);
});

test("図形だけを囲んだ知らせは、文が無くても読む", () => {
  const picked = { text: "", before: "", after: "", is_cut: false, elements: { html: "<rect/>", is_cut: false }, left: 1, bottom: 3 };
  expect(readNews({ hanabotti: "selection", picked })?.picked.elements).toEqual({ html: "<rect/>", is_cut: false });
});

test("長い HTML は 4,000 文字で切り、切ったことを伝える", () => {
  expect(cutHtml(["<a>", "<b>"])).toEqual({ html: "<a>\n<b>", is_cut: false });
  expect(cutHtml(["図".repeat(4001)])).toEqual({ html: "図".repeat(4000), is_cut: true });
});

test("矩形はどちら向きに引いても同じで、小さいものは使わない", () => {
  const box = { left: 10, top: 20, right: 30, bottom: 28 };
  expect(boxBetween({ x: 30, y: 20 }, { x: 10, y: 28 })).toEqual(box);
  expect(isSmall(box)).toBe(false);
  expect(isSmall({ ...box, bottom: 27 })).toBe(true);
});

test("囲んだ所は、元の画像の画素の数で表す", () => {
  const shown = { left: 100, top: 50, right: 500, bottom: 250 };
  const size = { width: 1600, height: 800 };
  expect(placeIn({ left: 200, top: 100, right: 300, bottom: 150 }, shown, size)).toEqual({ left: 400, top: 200, width: 400, height: 200 });
  expect(placeIn({ left: 0, top: 0, right: 900, bottom: 900 }, shown, size)).toEqual({ left: 0, top: 0, width: 1600, height: 800 });
  expect(placeIn({ left: 499.9, top: 249.9, right: 900, bottom: 900 }, shown, size)).toEqual({ left: 1599, top: 799, width: 1, height: 1 });
});
