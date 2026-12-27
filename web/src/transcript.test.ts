import { expect, test } from "vitest";
import type { Quote } from "./generated/Quote";
import type { Said } from "./generated/Said";
import { timeOf } from "./ToldList";
import { transcriptOf } from "./transcript";

const QUOTE: Quote = { text: "更新日の\n順", before: "並びは", after: "にする", is_cut: false, document: null, elements: null, place: null, source: "一覧" };
const instruction = (changes: object): Said => ({ kind: "instruction", id: 1, user_request: "これなに？", quote: null, is_purged: false, pictures: [], created_at: 1000, ...changes }) as unknown as Said;
const reply = (changes: object): Said => ({ kind: "reply", id: 2, text: "並び順です。", panels: [], documents: [], created_at: 61_000, ...changes }) as unknown as Said;
const written = (...said: Said[]) => transcriptOf({ title: "並び順", said }, "総合コンシェルジュ");

test("題に続けて、だれが、いつ、何を書いたかを古い順に出す", () => {
  expect(written(instruction({}), reply({}))).toBe(`並び順\n\nオーナー（${timeOf(1000)}）\n\nこれなに？\n\n総合コンシェルジュ（${timeOf(61_000)}）\n\n並び順です。\n`);
});

test("引用は、オーナーの言葉と見分けられる形にする", () => {
  expect(written(instruction({ quote: QUOTE }))).toContain("> （一覧）\n> 更新日の\n> 順\n\nこれなに？");
  expect(written(instruction({ quote: { ...QUOTE, is_cut: true } }))).toContain("> 順\n> （長いので、途中まで）");
  expect(written(instruction({ quote: { ...QUOTE, text: "", source: null } }))).toContain("> （囲んだ部分）");
});

test("図からの引用には、その図の題を付ける", () => {
  const drawn = reply({ documents: [{ id: 7, title: "流れ", media: "html" }] });
  expect(written(drawn, instruction({ quote: { ...QUOTE, document: 7 } }))).toContain("> （図「流れ」から）");
});

test("消した引用は、消したと書く", () => {
  expect(written(instruction({ is_purged: true }))).toContain("> （選んだ部分は 14 日たったので消した）\n\nこれなに？");
});

test("表は項目と値の行に、図と画像は題だけにする", () => {
  const panels = [{ title: "違い", rows: [["前", "番号順"], ["後", "日付順"]] }];
  const documents = [{ id: 7, title: "流れ", media: "html" }, { id: 8, title: "画面", media: "png" }];
  expect(written(reply({ panels, documents }))).toContain("並び順です。\n\n違い\n前: 番号順\n後: 日付順\n\n図: 流れ\n画像: 画面\n");
  expect(written(instruction({ user_request: null, pictures: [{ id: 9, title: "貼った画像", media: "png" }] }))).toContain("）\n\n画像: 貼った画像\n");
});
