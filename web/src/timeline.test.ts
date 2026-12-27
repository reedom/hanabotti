import { describe, expect, it } from "vitest";
import type { PullCard } from "./generated/PullCard";
import type { TaskChange } from "./generated/TaskChange";
import type { Times } from "./generated/Times";
import type { Group } from "./route";
import { type Band, breakdownOf, flatten, happeningsOf, isAtEdge, type Kind, lengthText, scaleOf, spanOf, type TimeRow, timesOf } from "./timeline";

const HOUR = 60 * 60_000;
const NOW = new Date(2026, 11, 25, 18, 0).getTime();
/** Hours before now. */
const ago = (hours: number) => NOW - hours * HOUR;
const change = (state: TaskChange["state"], hours: number, is_start_known = true): TaskChange => ({ task: 1, state, at: ago(hours), is_start_known });
const pull = (more: Partial<PullCard>) => ({ repo: "a/b", number: 1, state: "merged", reach: "qa", done: "merge", results: [], ...more }) as PullCard;
const times = (more: Partial<Times> = {}): Times => ({ tasks: [], pulls: [], starts: [], asks: [], ...more });
const group = (state: string, pulls: PullCard[] = [], stop = "moving", mark = "done") =>
  ({ key: "g", rows: [{ task: { id: 1, state, pulls: pulls.map(({ number }) => `a/b#${number}`) }, mark }], stops: pulls.map((pull) => ({ pull, state: stop })) }) as unknown as Group;
const hours = (bands: Band[]) => bands.map(({ kind, from, to }) => [kind, (NOW - from) / HOUR, (NOW - to) / HOUR]);
const only = (group: Group, all: Times) => timesOf(group, all, NOW)[0]!;

it("shows one kind at each time, the wait for the user first", () => {
  const bands: Band[] = [{ kind: "pull", from: 0, to: 10 }, { kind: "work", from: 4, to: 6 }, { kind: "ask", from: 5, to: 7 }, { kind: "work", from: 12, to: 13 }];
  expect(flatten(bands)).toEqual([{ kind: "pull", from: 0, to: 4 }, { kind: "work", from: 4, to: 5 }, { kind: "ask", from: 5, to: 7 }, { kind: "pull", from: 7, to: 10 }, { kind: "work", from: 12, to: 13 }]);
});

it("says in words what the bands show", () => {
  expect(breakdownOf([{ kind: "ask", from: 0, to: HOUR }, { kind: "work", from: HOUR, to: 2 * HOUR }, { kind: "work", from: 5 * HOUR, to: 7 * HOUR }])).toBe("実装 3 時間、オーナーの答え待ち 1 時間");
  expect(breakdownOf([])).toBe("");
});

describe("timesOf", () => {
  const merged = times({
    tasks: [change("stopped", 9), change("running", 8), change("waiting", 6), change("stopped", 5), change("done", 4)],
    starts: [{ repo: "a/b", number: 1, created_at: new Date(ago(4)).toISOString() }],
    pulls: [{ repo: "a/b", number: 1, state: "open", at: ago(3.9) }, { repo: "a/b", number: 1, state: "merged", at: ago(3) }],
  });

  it("goes from the work over the pull request to the checks after the merge", () => {
    const row = only(group("done", [pull({})]), merged);
    expect(hours(row.bands)).toEqual([["work", 8, 6], ["ask", 6, 5], ["pull", 4, 3], ["after", 3, 0]]);
    expect(row).toMatchObject({ text: "実装 2 時間", until: NOW, isNext: false });
  });

  it("stops where the last step ended", () => {
    const results = [{ step: "dev", is_ok: true, is_checked: true, unchecked: null, text: "", at: ago(2) }, { step: "qa", is_ok: true, is_checked: true, unchecked: null, text: "", at: ago(1) }] as PullCard["results"];
    const row = only(group("done", [pull({ done: "qa", results })], "ended"), merged);
    expect(hours(row.bands).at(-1)).toEqual(["after", 3, 1]);
    expect(row.until).toBe(ago(1));
    expect(hours(only(group("done", [pull({ reach: "merge" })], "ended"), merged).bands).at(-1)).toEqual(["pull", 4, 3]);
  });

  it("does not guess what nobody recorded", () => {
    const starts = [{ repo: "a/b", number: 1, created_at: new Date(ago(400)).toISOString() }];
    const row = only(group("done", [pull({ done: "qa" })], "ended"), times({ starts }));
    expect(row).toMatchObject({ bands: [], text: "時刻の記録が無い" });
    expect(only(group("running"), times({ tasks: [change("running", 5, false)] })).text).toBe("記録は 12/25 から（実装 5 時間以上）");
  });

  it("does not say that something is still to begin when only its times are missing", () => {
    const starts = [{ repo: "a/b", number: 1, created_at: new Date(ago(400)).toISOString() }];
    // It waits for QA, and nobody knows since when.
    expect(only(group("done", [pull({ done: "dev" })]), times({ starts }))).toMatchObject({ bands: [], text: "時刻の記録が無い", isNext: false });
    const alone = { ...group("done", [pull({ done: "dev" })]), rows: [] };
    expect(only(alone, times({ starts }))).toMatchObject({ bands: [], text: "時刻の記録が無い", isNext: false });
    expect(only(group("stopped", [], "moving", "later"), times()).text).toBe("これから");
  });

  it("says that there may be more when the record began in the middle", () => {
    const starts = [{ repo: "a/b", number: 1, created_at: new Date(ago(5)).toISOString() }];
    expect(only(group("done", [pull({ state: "open", done: "pull" })]), times({ starts })).text).toBe("記録は 12/25 から");
    expect(only(group("running"), times({ tasks: [change("stopped", 8, false), change("running", 5)] })).text).toBe("記録は 12/25 から（実装 5 時間以上）");
  });

  it("goes on with a pull request that was opened again", () => {
    const starts = [{ repo: "a/b", number: 1, created_at: new Date(ago(5)).toISOString() }];
    const pulls = [{ repo: "a/b", number: 1, state: "closed" as const, at: ago(4) }, { repo: "a/b", number: 1, state: "open" as const, at: ago(3) }];
    expect(hours(only(group("done", [pull({ state: "open", done: "pull" })]), times({ starts, pulls })).bands)).toEqual([["pull", 5, 0]]);
  });

  it("counts the days apart from the time of work", () => {
    const text = (state: string, ...tasks: TaskChange[]) => only(group(state), times({ tasks })).text;
    expect(text("running", change("running", 44), change("stopped", 34), change("running", 9))).toBe("3 日目（実装 19 時間）");
    expect(text("done", change("running", 44), change("done", 20))).toBe("2 日間（実装 24 時間）");
    expect(text("stopped", change("running", 170), change("stopped", 168))).toBe("12/18 から、8 日目（実装 2 時間）");
    expect(text("waiting", change("waiting", 1))).toBe("1 日目");
    expect([lengthText(1000), lengthText(40 * 60_000), lengthText(1.6 * HOUR)]).toEqual(["1 分", "40 分", "2 時間"]);
  });

  it("knows what has not begun", () => {
    expect(only(group("stopped", [], "moving", "next"), times({ tasks: [change("stopped", 3)] }))).toMatchObject({ bands: [], text: "これから", isNext: true });
  });
});

describe("scaleOf", () => {
  const row = (...bands: [number, number, Kind?][]): TimeRow => {
    const all = bands.map(([from, to, kind = "work"]): Band => ({ kind, from: ago(from), to: ago(to) }));
    return { key: "", until: NOW, text: "", isNext: false, isStartKnown: true, isOver: false, bands: all, works: all.filter(({ kind }) => kind === "work") };
  };
  const quiet = (...rows: TimeRow[]) => scaleOf(rows, 500, NOW).parts.filter(({ isQuiet }) => isQuiet).map(({ from, to }) => [(NOW - from) / HOUR, (NOW - to) / HOUR]);

  it("shrinks a time over three hours in which nobody works, and nothing begins or ends", () => {
    expect(quiet(row([30, 28], [10, 0]))).toEqual([[28, 10]]);
    // Exactly three hours are not long.
    expect(quiet(row([8, 6], [3, 0]))).toEqual([]);
    // Another task works in a part of it.
    expect(quiet(row([30, 28], [10, 0]), row([20, 19]))).toEqual([[28, 20], [19, 10]]);
  });

  it("shrinks a long wait too, up to now", () => {
    expect(quiet(row([20, 18], [18, 0, "pull"]))).toEqual([[18, 0]]);
    expect(quiet(row([20, 18], [18, 9, "pull"], [9, 0, "ask"]))).toEqual([[18, 9], [9, 0]]);
  });

  it("does not shrink work that a wait hides", () => {
    const hidden = { ...row([9, 0, "ask"]), works: [{ kind: "work" as const, from: ago(9), to: ago(0) }] };
    expect(quiet(hidden)).toEqual([]);
  });

  it("gives every other hour the same width, and gets wider than its place if it must", () => {
    const { parts, at, width } = scaleOf([row([44, 34], [9, 0])], 500, NOW);
    expect(parts.map(({ left, right }) => Math.round(right - left))).toEqual([420, 54, 378]);
    expect(width).toBeGreaterThan(500);
    expect(at(ago(8)) - at(ago(9))).toBeCloseTo(at(ago(40)) - at(ago(41)));
    const short = scaleOf([row([4, 0])], 500, NOW);
    expect([short.width, short.now]).toEqual([500, 450]);
  });

  it("goes back two days, and begins with the first band", () => {
    expect(new Date(scaleOf([row([400, 0])], 500, NOW).parts[0]!.from)).toEqual(new Date(2026, 11, 23));
    expect(new Date(scaleOf([row([8.5, 0], [400, 300])], 500, NOW).parts[0]!.from).getHours()).toBe(9);
    expect(scaleOf([], 500, NOW).parts).toHaveLength(1);
    const { at, now } = scaleOf([row([9, 0])], 500, NOW);
    expect([at(ago(1000)), at(NOW), at(NOW + HOUR)]).toEqual([0, now, now]);
  });

  it("finds the time at a place again", () => {
    const { at, timeAt } = scaleOf([row([44, 34], [9, 0])], 500, NOW);
    for (const hours of [43, 36, 20, 5]) expect(timeAt(at(ago(hours)))).toBeCloseTo(ago(hours), -1);
  });

  it("names the day where it begins, and after each shrunk time", () => {
    const { days, at } = scaleOf([row([44, 34], [9, 0])], 500, NOW);
    expect(days).toEqual([{ x: 0, name: "12/23" }, { x: at(new Date(2026, 11, 24).getTime()), name: "12/24" }, { x: at(ago(9)), name: "今日" }]);
    const names = (...rows: TimeRow[]) => scaleOf(rows, 500, NOW).days.map(({ name }) => name);
    expect(names(row([20, 18], [18, 0, "pull"]))).toEqual(["12/24"]);
    expect(names(row([15, 13], [5, 0]))).toEqual(["今日", "今日"]);
    // A quarter before midnight has no room for its name.
    expect(names(row([40, 38], [18.25, 0]))).toEqual(["12/24", "今日"]);
    // The chart begins with a time that is shrunk.
    expect(names(row([400, 9, "pull"], [9, 0]))).toEqual(["12/23", "今日"]);
  });

  it("leaves out an hour whose name would touch another", () => {
    const { ticks, now, parts } = scaleOf([row([44, 34], [9, 0])], 500, NOW);
    expect(ticks.length).toBeGreaterThan(4);
    expect(ticks.every(({ x }, index) => index === 0 || x - ticks[index - 1]!.x >= 46)).toBe(true);
    expect(now - ticks.at(-1)!.x).toBeGreaterThan(36);
    const gap = parts.find(({ isQuiet }) => isQuiet)!;
    expect(ticks.every(({ x }) => x + 18 <= gap.left || x - 18 >= gap.right)).toBe(true);
  });

  it("keeps the names apart where the chart begins, and all the lines", () => {
    /** Where a name is drawn. One at the edge begins at its line. */
    const placeOf = (x: number) => (isAtEdge(x) ? [x, x + 36] : [x - 18, x + 18]) as [number, number];
    for (let place = 150; place <= 700; place += 5) {
      // Begins on the hour, right before one, and right after one.
      for (const begin of [8, 7.98, 7.75, 7.5, 4, 1.5]) {
        const { ticks, now } = scaleOf([row([begin, 0])], place, NOW, { from: ago(begin), to: NOW, minHour: 42 });
        const named = ticks.filter(({ name }) => name !== null).map(({ x }) => placeOf(x));
        named.forEach(([, right], index) => expect((named[index + 1]?.[0] ?? now - 12) - right).toBeGreaterThanOrEqual(4));
      }
    }
    const { ticks } = scaleOf([row([8, 0])], 420, NOW);
    expect(ticks.map(({ name }) => name)).toEqual([null, "11:00", "12:00", "13:00", "14:00", "15:00", "16:00", "17:00"]);
    expect(ticks[0]!.x).toBe(0);
  });
});

describe("one row", () => {
  it("goes from its beginning to its end, also when that is long ago", () => {
    const changes = [change("running", 200), change("stopped", 196), change("running", 150), change("done", 148)];
    const row = only(group("done"), times({ tasks: changes }));
    const { parts, width, days, now, at } = scaleOf([row], 600, NOW, spanOf(row)!);
    expect(parts.map(({ isQuiet }) => isQuiet)).toEqual([false, true, false]);
    expect([parts[0]!.from, parts.at(-1)!.to]).toEqual([ago(200), ago(148)]);
    expect([width, Math.round(now), Math.round(at(ago(148)))]).toEqual([600, 600, 600]);
    expect(days.map(({ name }) => name)).toEqual(["12/17", "12/19"]);
    expect(spanOf(only(group("stopped", [], "moving", "later"), times()))).toBeNull();
  });

  it("scrolls only when an hour gets very narrow", () => {
    const row = only(group("running"), times({ tasks: [change("running", 200)] }));
    expect(scaleOf([row], 600, NOW, spanOf(row)!).now).toBe(1200);
  });
});

describe("happeningsOf", () => {
  const texts = (...parameters: Parameters<typeof happeningsOf>) => happeningsOf(...parameters).map(({ at, text, length }) => [(NOW - at) / HOUR, text, length === null ? null : length / HOUR]);

  it("lists what happened, with how long it took", () => {
    const results = [{ step: "dev", is_ok: false, is_checked: true, unchecked: null, text: "", at: ago(2) }, { step: "qa", is_ok: true, is_checked: true, unchecked: null, text: "", at: ago(1) }] as PullCard["results"];
    const all = times({
      tasks: [change("stopped", 10), change("running", 9), change("waiting", 8), change("running", 7), change("done", 6), { ...change("running", 5), task: 2 }],
      starts: [{ repo: "a/b", number: 1, created_at: new Date(ago(6.5)).toISOString() }],
      pulls: [{ repo: "a/b", number: 1, state: "open", at: ago(6.4) }, { repo: "a/b", number: 1, state: "merged", at: ago(3) }],
      asks: [{ repo: "a/b", number: 1, from: ago(5), to: ago(4) }],
    });
    expect(texts(1, [pull({ results })], all, NOW)).toEqual([
      [9, "実装を始めた", 1], [8, "オーナーに聞いた", 1], [7, "実装を再開した", 1], [6.5, "PR #1 を作った", 3.5], [6, "実装を終えた", null],
      [5, "PR #1 についてオーナーに聞いた", 1], [3, "PR #1 をマージした", null], [2, "dev の確認で不具合が見つかった", null], [1, "QA の確認が済んだ", null],
    ]);
  });

  it("does not take the beginning of the record for the beginning of the work", () => {
    expect(happeningsOf(1, [], times({ tasks: [change("running", 5, false)] }), NOW)).toEqual([{ at: ago(5), text: "記録の始まり。実装は始まっていた", length: 5 * HOUR, isAtLeast: true }]);
    expect(texts(1, [], times({ tasks: [change("done", 5, false)] }), NOW)).toEqual([]);
    // Nobody recorded when it was merged.
    const starts = [{ repo: "a/b", number: 1, created_at: new Date(ago(400)).toISOString() }];
    expect(texts(null, [pull({})], times({ starts }), NOW)).toEqual([[400, "PR #1 を作った", null]]);
  });
});
