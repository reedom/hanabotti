import { describe, expect, test } from "vitest";
import type { Question } from "./generated/Question";
import { draftKey } from "./questions";
import { hasDraft, keyAction, MIN_WIDTH, trayFrom, widened } from "./tray";

describe("trayFrom", () => {
  test("覚えた開閉と幅を読む", () => {
    expect(trayFrom('{"side":"talk","isOpen":false,"width":500,"isLarge":true}', true)).toEqual({ side: "talk", isOpen: false, width: 500, isLarge: true });
  });
  test("会話が無かったころに覚えた開閉と幅も引き継ぐ", () => {
    expect(trayFrom('{"isOpen":false,"width":500,"isLarge":true}', true)).toEqual({ side: "asks", isOpen: false, width: 500, isLarge: true });
  });
  test.each([null, "", "{", "null", '{"isOpen":1}', '{"isOpen":true,"width":"9","isLarge":false}'])("読めない値 %s なら、広い画面でだけ開く", (stored) => {
    expect(trayFrom(stored, true)).toEqual({ side: "asks", isOpen: true, width: 420, isLarge: false });
    expect(trayFrom(stored, false).isOpen).toBe(false);
  });
});

test("矢印キーの幅は、狭すぎず、本文の場所を残す", () => {
  expect(widened(420, 24, 1440)).toBe(444);
  expect(widened(MIN_WIDTH, -24, 1440)).toBe(MIN_WIDTH);
  expect(widened(930, 24, 1440)).toBe(932);
});

describe("keyAction", () => {
  const press = { key: "a", keyCode: 65, isComposing: false, metaKey: false, ctrlKey: false, altKey: false, repeat: false, isTyping: false };
  test("入力欄の外の a で回答待ち、t で会話、Esc で閉じる", () => {
    expect(keyAction(press)).toBe("asks");
    expect(keyAction({ ...press, key: "t", keyCode: 84 })).toBe("talk");
    expect(keyAction({ ...press, key: "Escape", keyCode: 27 })).toBe("close");
    expect(keyAction({ ...press, key: "/", keyCode: 191 })).toBe("search");
    expect(keyAction({ ...press, key: "/", keyCode: 191, isTyping: true })).toBeNull();
    expect(keyAction({ ...press, key: "Escape", keyCode: 27, isTyping: true })).toBeNull();
  });
  test("入力中の a、変換中のキー、ショートカットでは動かない", () => {
    expect(keyAction({ ...press, isTyping: true })).toBeNull();
    expect(keyAction({ ...press, key: "t", keyCode: 84, isTyping: true })).toBeNull();
    for (const changes of [{ isComposing: true }, { keyCode: 229 }]) {
      expect(keyAction({ ...press, ...changes })).toBeNull();
      expect(keyAction({ ...press, key: "Escape", ...changes })).toBeNull();
    }
    for (const changes of [{ metaKey: true }, { ctrlKey: true }, { altKey: true }, { repeat: true }]) expect(keyAction({ ...press, ...changes })).toBeNull();
  });
});

describe("hasDraft", () => {
  const question = { id: 3, sending: null, draft: null } as unknown as Question;
  const with_ = (field: string, value: unknown) => (key: string) => (key === draftKey(3, field) ? JSON.stringify(value) : null);
  test("書いた文か選んだ答えがあれば、書きかけ", () => {
    expect(hasDraft(question, with_("comment", "いつまで?"))).toBe(true);
    expect(hasDraft(question, with_("quoted", "これなに？"))).toBe(true);
    expect(hasDraft(question, with_("reason", "先に調べて"))).toBe(true);
    expect(hasDraft(question, with_("answers", [{ choices: ["7 日"], text: "" }]))).toBe(true);
  });
  test("貼った画像だけでも、書きかけ", () => {
    for (const field of ["answers", "comment", "quoted"]) expect(hasDraft(question, with_(`${field}:pictures`, 1))).toBe(true);
  });
  test("消した後の空の文は、書きかけではない", () => {
    expect(hasDraft(question, () => null)).toBe(false);
    expect(hasDraft(question, with_("comment", " "))).toBe(false);
    expect(hasDraft(question, with_("answers", [{ choices: [], text: "" }]))).toBe(false);
  });
  test("文面案は、元の文から変えたときだけ書きかけ", () => {
    const send = { ...question, draft: { text: "72 時間です" } } as Question;
    expect(hasDraft(send, with_("text", "72 時間です"))).toBe(false);
    expect(hasDraft(send, with_("text", "3 日です"))).toBe(true);
    expect(hasDraft(send, with_("text", ""))).toBe(true);
  });
});
