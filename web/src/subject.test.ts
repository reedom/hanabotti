import { describe, expect, test } from "vitest";
import type { BoardBody } from "./generated/BoardBody";
import type { Said } from "./generated/Said";
import { exchangesOf, peerAbout, peerNow, receiverName, seenIn, sourceOf } from "./subject";

const instruction = (id: number, pageId: string) => ({ kind: "instruction", id, page_id: pageId }) as Said;
const reply = (id: number, to: number) => ({ kind: "reply", id, instruction: to }) as Said;

describe("sourceOf", () => {
  test("画面の全体から、選んだ部分の順に並べる", () => {
    expect(sourceOf(["一覧", "仕事 7"])).toBe("一覧 > 仕事 7");
  });
  test("長いときは、選んだ部分に近い側を 300 文字まで残す", () => {
    const source = sourceOf(["あ".repeat(400), "PR 12"]);
    expect([[...source].length, source.at(0), source.endsWith(" > PR 12")]).toEqual([300, "…", true]);
  });
});

describe("peerAbout", () => {
  const work = (id: number, name: string, kind: string, project: number | null = null) => ({ id, name, session: {}, about: { kind, project } });
  const board = { works: [work(1, "全体", "concierge"), work(2, "見積", "project"), work(3, "見積の実装", "build", 2)], closed: [] } as unknown as BoardBody;
  test.each([
    [2, 2, "「見積」のエージェント"],
    [3, 2, "「見積」のエージェント"],
    [1, 1, "総合コンシェルジュ"],
    [null, 1, "総合コンシェルジュ"],
    [9, 1, "総合コンシェルジュ"],
  ])("仕事 %s の部分は、仕事 %s に届く", (about, id, name) => {
    const peer = peerAbout(about, board);
    expect([peer.id, receiverName(peer)]).toEqual([id, name]);
  });
});

test("欄を開いた後で仕事が無くなっても、ほかの相手には回さない", () => {
  const work = (id: number, kind: string) => ({ id, name: `${id}`, session: {}, about: { kind, project: null } });
  const board = (...works: object[]) => ({ works, closed: [] }) as unknown as BoardBody;
  const all = board(work(1, "concierge"), work(2, "project"));
  expect([peerNow(peerAbout(2, all), all)?.id, peerNow(peerAbout(null, all), all)?.id]).toEqual([2, 1]);
  expect(peerNow(peerAbout(2, all), board(work(1, "concierge")))).toBeNull();
});

describe("その場の返事", () => {
  const said = [reply(1, 90), instruction(10, "a"), instruction(11, "b"), reply(2, 10), reply(3, 11), reply(4, 10)];
  test("自分が送ったものと、その返事だけを出す", () => {
    expect(exchangesOf(said, ["a"]).map(({ instruction, replies }) => [instruction.id, replies.map(({ id }) => id)])).toEqual([[10, [2, 4]]]);
    expect(exchangesOf(said, [])).toEqual([]);
  });
  test("ほかの未読があるうちは、読んだことにしない", () => {
    const own = exchangesOf(said, ["a"]);
    expect(seenIn(said, own, 1)).toBe(4);
    expect(seenIn(said, own, 2)).toBeNull();
    expect(seenIn(said, exchangesOf(said, ["a", "b"]), 3)).toBe(4);
    expect(seenIn(said, own, 0)).toBeNull();
    expect(seenIn(said, exchangesOf(said, ["a", "b"]), 9)).toBeNull();
  });
});
