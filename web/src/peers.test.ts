import { describe, expect, test } from "vitest";
import { conciergeOf, latestReply, ownerOf, progressOf, refusalOf, restartOf, stateOf, unseenOf, versionOf } from "./peers";
import { shortTime } from "./labels";
import type { ClosedWork } from "./generated/ClosedWork";
import type { Reply } from "./generated/Reply";
import type { Restart } from "./generated/Restart";
import type { Said } from "./generated/Said";
import type { Told } from "./generated/Told";
import type { WorkCard } from "./generated/WorkCard";

const IDLE = { block: "a", is_unresponsive: false, is_idle: true, subagents: null } as WorkCard["session"];
const work = (id: number, kind: WorkCard["about"]["kind"], session: WorkCard["session"] = IDLE) => ({ id, name: `work ${id}`, about: { kind }, session }) as WorkCard;
const instruction = (id: number, is_read = false): Said => ({ kind: "instruction", id, is_read, created_at: id } as { kind: "instruction" } & Told);
const reply = (id: number, instruction: number): Said => ({ kind: "reply", id, instruction, created_at: id } as { kind: "reply" } & Reply);

const works = [work(1, "project"), work(3, "single"), work(4, "build"), work(9, "concierge")];
const ended = (id: number, kind: ClosedWork["kind"]): ClosedWork => ({ id, name: "ended", kind, build: null, closed_at: 1, is_tab_left: false });
const closed = [ended(8, "project"), ended(7, "build")];

describe("相手", () => {
  test("案件のページでは案件のエージェント、ほかの仕事のページではその作業のエージェント", () => {
    const names = [1, 3, 4].map((id) => ownerOf(id, works, closed)).map((peer) => [peer?.scope, peer?.name, peer?.id]);
    expect(names).toEqual([
      ["この案件", "この案件のエージェント", 1],
      ["この作業", "この作業のエージェント", 3],
      ["この作業", "この作業のエージェント", 4],
    ]);
  });

  test("案件でないページと、総合コンシェルジュのページには、全体だけがある", () => {
    expect([null, 9, 77].map((id) => ownerOf(id, works, closed))).toEqual([null, null, null]);
    expect(conciergeOf(works)).toMatchObject({ key: "concierge", id: 9, scope: "全体" });
    expect(conciergeOf([])).toMatchObject({ key: "concierge", id: null });
  });

  test("終えた案件は、読めるだけ", () => {
    const peer = ownerOf(8, works, closed);
    expect(peer).toMatchObject({ id: 8, scope: "この案件", isEnded: true });
    expect(ownerOf(7, works, closed)?.scope).toBe("この作業");
    expect(refusalOf(peer!)).toContain("読めるだけ");
  });

  test("エージェントがいなければ、書けない理由を出す", () => {
    expect(refusalOf(conciergeOf(works))).toBeNull();
    expect(refusalOf(conciergeOf([]))).toContain("始めていない");
    expect(refusalOf(ownerOf(1, [work(1, "project", null)], [])!)).toContain("エージェントがいない");
  });

  test("版が違うときだけ、起動し直した後の版も出す", () => {
    const versionShown = (version: string | null, installed: string | null) => versionOf(ownerOf(1, [work(1, "project", { ...IDLE, version } as WorkCard["session"])], [])!, installed);
    expect(versionShown("2.1.357", "2.1.358")).toBe("Claude Code 2.1.357（起動し直すと 2.1.358）");
    expect([versionShown("2.1.358", "2.1.358"), versionShown("2.1.358", null)]).toEqual(["Claude Code 2.1.358", "Claude Code 2.1.358"]);
    expect([versionShown(null, "2.1.358"), versionOf(conciergeOf([]), "2.1.358")]).toEqual([null, null]);
  });

  test("起動し直すのを待つ間は、何を待っているかを出す", () => {
    const shown = (restart: Omit<Restart, "reasons"> & Partial<Restart> | null) => restartOf(ownerOf(1, [work(1, "project", { ...IDLE, restart: restart && { reasons: [], ...restart } } as WorkCard["session"])], [])!);
    expect(shown({ stage: "asked", waits_for: "subagents" })).toBe("サブエージェントが終わるのを待って起動し直す");
    expect(shown({ stage: "asked", waits_for: null })).toBe("順番が来たら起動し直す");
    expect(shown({ stage: "asked", waits_for: "turn", reasons: ["settings"] })).toBe("設定の変更を反映するため、いまの作業が終わるのを待って起動し直す");
    expect(shown({ stage: "opening", waits_for: null, reasons: ["claude", "rules"] })).toBe("Claude Code の更新と決まりの変更を反映するため、起動し直している");
    expect((["opening", "moving", "started"] as const).map((stage) => shown({ stage, waits_for: null }))).toEqual(Array(3).fill("起動し直している"));
    expect(shown({ stage: "started_over", waits_for: null })).toBe("会話を引き継げず、記録から新しく始めた");
    expect([shown(null), restartOf(conciergeOf([]))]).toEqual([null, null]);
  });

  test("状態を言葉で出す", () => {
    const states = [IDLE, { ...IDLE, is_idle: false }, { ...IDLE, is_unresponsive: true }, null].map((session) => stateOf(ownerOf(1, [work(1, "project", session as WorkCard["session"])], [])!));
    expect(states).toEqual(["待機中", "対応中", "反応していない", "いない"]);
    expect([stateOf(conciergeOf([])), stateOf(ownerOf(8, [], closed)!)]).toEqual(["始めていない", "終えた"]);
  });
});

describe("最後の文がどうなったか", () => {
  const busy = work(1, "project", { ...IDLE, is_idle: false } as WorkCard["session"]);
  test("届いた、読んだ、対応中を分ける", () => {
    const words = (is_read: boolean, one: WorkCard) => progressOf([instruction(1, is_read)], one)?.text;
    expect(words(false, busy)).toBe("届いた");
    expect(words(true, works[0]!)).toBe("読んだ");
    expect(words(true, busy)).toBe("読んだ。対応中");
    const working = [false, true].flatMap((is_read) => [works[0]!, busy].map((one) => progressOf([instruction(1, is_read)], one)?.isWorking));
    expect(working).toEqual([false, false, false, true]);
    expect(words(false, work(1, "project", { ...IDLE, is_unresponsive: true } as WorkCard["session"]))).toBe("届いた（エージェントが反応していない）");
    const limited = (is_unresponsive: boolean, goes_on_at: number | null) => work(1, "project", { ...IDLE, is_unresponsive, limit: { goes_on_at, is_cancelled: false } } as WorkCard["session"]);
    expect(words(false, limited(false, 1))).toBe("届いた（Claude の上限が戻ると読む）");
    expect(words(false, limited(true, null))).toBe("届いた（エージェントが Claude の上限で止まっている）");
    expect(words(false, limited(false, null))).toBe("届いた");
    expect(words(false, work(1, "project", { ...IDLE, is_idle: false, trust_folder: "/w/app" } as WorkCard["session"]))).toBe("届いた（フォルダの確認に答えると読む）");
  });

  test("その文への返事が来たら消える。前の文への遅い返事では消えない", () => {
    expect(progressOf([instruction(1), reply(2, 1)], busy)).toBeNull();
    expect(progressOf([instruction(1), instruction(2), reply(3, 1)], busy)).toMatchObject({ instruction: 2 });
    expect(progressOf([], busy)).toBeNull();
    expect(progressOf([instruction(1, false)], busy, true)?.text).toBe("預かった。再開すると届く");
  });

  test("終えた案件では出さない", () => {
    expect(progressOf([instruction(1)], undefined)).toBeNull();
  });
});

test("読んだことにするのは、画面にある最後の返事まで", () => {
  expect(latestReply([reply(5, 1), instruction(9), reply(4, 1)])).toBe(5);
  expect(latestReply([instruction(9)])).toBeNull();
});

test("印は、その相手の返事だけを数える", () => {
  const unseen = [{ work: 1, count: 2 }, { work: 9, count: 1 }];
  expect([ownerOf(1, works, closed)!, conciergeOf(works), ownerOf(3, works, closed)!, conciergeOf([])].map((peer) => unseenOf(peer, unseen))).toEqual([2, 1, 0, 0]);
});

test("今日の分は時刻だけ、前の日は日付、前の年は年も付ける", () => {
  const now = new Date(2026, 11, 26, 10, 0).getTime();
  const times = [new Date(2026, 11, 26, 9, 5), new Date(2026, 11, 25, 23, 0), new Date(2025, 11, 26, 9, 5)];
  expect(times.map((time) => shortTime(time.getTime(), now))).toEqual(["09:05", "12/25 23:00", "2025/12/26 09:05"]);
});
