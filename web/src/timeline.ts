import type { PullCard } from "./generated/PullCard";
import type { Step } from "./generated/Step";
import type { StepResult } from "./generated/StepResult";
import type { TaskChange } from "./generated/TaskChange";
import type { Times } from "./generated/Times";
import { isWithin } from "./labels";
import { type Group, keyOf } from "./route";

/** The first one shows where several happen at once. */
export const KINDS = ["ask", "work", "pull", "after"] as const;
export type Kind = (typeof KINDS)[number];
export type Band = { kind: Kind; from: number; to: number };

const HOUR = 60 * 60_000;
/** Today and the two days before. */
const DAYS = 3;

const sameRepo = (key: string) => (one: { repo: string; number: number }) => keyOf(one) === key;

function bandsOfTask(changes: TaskChange[], now: number): Band[] {
  return changes.flatMap(({ state, at }, index): Band[] => {
    const to = changes[index + 1]?.at ?? now;
    if (state === "running") return [{ kind: "work", from: at, to }];
    return state === "waiting" ? [{ kind: "ask", from: at, to }] : [];
  });
}

/** Leaves out what nobody recorded, such as the merge of a pull request that had merged before the record began. */
function bandsOfPull(pull: PullCard, times: Times, now: number): Band[] {
  const isIt = sameRepo(keyOf(pull));
  const asks = times.asks.filter(isIt).map(({ from, to }): Band => ({ kind: "ask", from, to: to ?? now }));
  const start = Date.parse(times.starts.find(isIt)?.created_at ?? "");
  // It may be open again after it was closed.
  const end = pull.state === "open" ? undefined : times.pulls.filter(isIt).findLast(({ state }) => state !== "open");
  if (Number.isNaN(start) || (pull.state !== "open" && !end)) return asks;
  const open: Band = { kind: "pull", from: start, to: end?.at ?? now };
  if (pull.state !== "merged" || !end || isWithin(pull.reach, "merge")) return [open, ...asks];
  const isOver = isWithin(pull.reach, pull.done);
  const last = Math.max(...pull.results.filter(({ is_ok }) => is_ok).map(({ at }) => at), end.at);
  return [open, { kind: "after", from: end.at, to: isOver ? last : now }, ...asks];
}

/** One band at each time. */
export function flatten(bands: Band[]): Band[] {
  const cuts = [...new Set(bands.flatMap(({ from, to }) => [from, to]))].sort((left, right) => left - right);
  const flat: Band[] = [];
  cuts.slice(0, -1).forEach((from, index) => {
    const to = cuts[index + 1] as number;
    const kind = KINDS.find((kind) => bands.some((band) => band.kind === kind && band.from <= from && band.to >= to));
    const last = flat.at(-1);
    if (kind === undefined) return;
    if (last?.kind === kind && last.to === from) last.to = to;
    else flat.push({ kind, from, to });
  });
  return flat;
}

const midnight = (time: number, days = 0) => {
  const date = new Date(time);
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + days).getTime();
};
const dateOf = (time: number) => new Date(time).toLocaleDateString("ja-JP", { month: "numeric", day: "numeric" });
// Not a division of the times, because a day may have 23 hours.
const daysBetween = (from: number, to: number) => Math.round((midnight(to) - midnight(from)) / (24 * HOUR));

export const clock = (time: number) => new Date(time).toLocaleString("ja-JP", { month: "numeric", day: "numeric", hour: "numeric", minute: "2-digit" });

export function lengthText(time: number): string {
  if (time < HOUR) return `${Math.max(1, Math.round(time / 60_000))} 分`;
  return `${Math.round(time / HOUR)} 時間`;
}

export const KIND_TEXTS: Record<Kind, string> = { work: "実装", pull: "PR とテスト", after: "マージから QA", ask: "オーナーの答え待ち" };
export const CHART_ORDER: Kind[] = ["work", "pull", "after", "ask"];

const lengthOf = (bands: Band[], kind: Kind) => bands.filter((band) => band.kind === kind).reduce((sum, { from, to }) => sum + to - from, 0);

/** How long each kind took. */
export function sumsOf(bands: Band[]): { kind: Kind; sum: number }[] {
  return CHART_ORDER.map((kind) => ({ kind, sum: lengthOf(bands, kind) })).filter(({ sum }) => sum > 0);
}

/** The same as the bands show, in words. */
export const breakdownOf = (bands: Band[]) => sumsOf(bands).map(({ kind, sum }) => `${KIND_TEXTS[kind]} ${lengthText(sum)}`).join("、");

export type TimeRow = {
  key: string;
  bands: Band[];
  /** All the work, also where the bands show a wait instead. */
  works: Band[];
  /** Until when the thin line goes, where nothing happens. */
  until: number;
  /** How many days it takes, and how long the implementation took. */
  text: string;
  isNext: boolean;
  /** Otherwise the record began in the middle, and it may have taken longer. */
  isStartKnown: boolean;
  isOver: boolean;
};

function textOf(bands: Band[], isStartKnown: boolean, isOver: boolean, isNext: boolean, now: number): string {
  const first = bands[0];
  if (!first) return isNext ? "これから" : "時刻の記録が無い";
  // A pull request that waited for a night was no work.
  const worked = lengthOf(bands, "work");
  const work = worked > 0 ? `実装 ${lengthText(worked)}` : "";
  if (!isStartKnown) return `記録は ${dateOf(first.from)} から${work && `（${work}以上）`}`;
  const days = daysBetween(first.from, isOver ? (bands.at(-1)?.to ?? now) : now) + 1;
  const since = first.from < midnight(now, 1 - DAYS) ? `${dateOf(first.from)} から、` : "";
  if (days === 1 && work) return since + work;
  return `${since}${days} ${isOver ? "日間" : "日目"}${work && `（${work}）`}`;
}

/** One for each task, and one for a pull request without any. */
export function timesOf(group: Group, times: Times, now: number): TimeRow[] {
  const pullBands = (keys: string[]) => group.stops.filter(({ pull }) => keys.includes(keyOf(pull))).flatMap(({ pull }) => bandsOfPull(pull, times, now));
  const isEnded = (keys: string[]) => group.stops.every(({ pull, state }) => !keys.includes(keyOf(pull)) || state === "ended");
  const rowOf = (key: string, bands: Band[], isStartKnown: boolean, isOver: boolean, isNext: boolean): TimeRow => {
    const flat = flatten(bands);
    return { key, bands: flat, works: bands.filter(({ kind }) => kind === "work"), until: isOver ? (flat.at(-1)?.to ?? now) : now, text: textOf(flat, isStartKnown, isOver, isNext, now), isNext, isStartKnown, isOver };
  };
  if (group.rows.length === 0) {
    const keys = group.stops.map(({ pull }) => keyOf(pull));
    return [rowOf(group.key, pullBands(keys), true, isEnded(keys), false)];
  }
  return group.rows.map(({ task, mark }) => {
    const changes = times.tasks.filter((change) => change.task === task.id);
    const bands = [...bandsOfTask(changes, now), ...pullBands(task.pulls)];
    const isOver = task.state === "done" && isEnded(task.pulls);
    // One that was done when the record began has no change at all.
    return rowOf(String(task.id), bands, changes[0]?.is_start_known ?? false, isOver, bands.length === 0 && (mark === "next" || mark === "later"));
  });
}

/** Something happens in it, or it is quiet and drawn shorter than it was. */
type Part = { from: number; to: number; left: number; right: number; isQuiet: boolean };
export type Scale = {
  /** Without a hole, from the first shown time until now. */
  parts: Part[];
  /** Where each day begins, and again after each quiet part. */
  days: { x: number; name: string }[];
  /** Without a name where it would touch the next one. */
  ticks: { x: number; name: string | null }[];
  now: number;
  width: number;
  at: (time: number) => number;
  /** The opposite of `at`. */
  timeAt: (x: number) => number;
};

/** A longer time in which nobody works says no more than its length. */
const LONG = 3 * HOUR;
export const QUIET_WIDTH = 54;
/** The chart scrolls sideways before an hour gets narrower. */
const MIN_HOUR = 42;
/** Below this, two times would touch. */
const TICK_WIDTH = 46;
const DAY_WIDTH = 40;
/** Between the names of two times. */
const NAME_GAP = 4;
/** Half of the name of a time. */
const TICK_HALF = 18;
/** The name of a time begins at its line there, because the half of it would be cut off. */
export const isAtEdge = (x: number) => x < TICK_HALF;
const nameEnd = (x: number) => x + TICK_HALF * (isAtEdge(x) ? 2 : 1);

/** What a chart shows, and how narrow an hour may get before it scrolls. */
export type Span = { from: number; to: number; minHour: number };

/** Until now, from the first thing that happened on the last days. */
function lastDays(rows: TimeRow[], now: number): Span {
  const limit = midnight(now, 1 - DAYS);
  const bands = rows.flatMap(({ bands }) => bands).filter(({ to }) => to > limit);
  const first = Math.min(now - HOUR, ...bands.map(({ from }) => from));
  return { from: Math.max(limit, Math.floor(first / HOUR) * HOUR), to: now, minHour: MIN_HOUR };
}

/** One row from its beginning to its end, which are what counts there. */
export function spanOf({ bands, until }: TimeRow): Span | null {
  const from = bands[0]?.from;
  return from === undefined ? null : { from, to: Math.max(until, from + 60_000), minHour: 6 };
}

/** Cuts the time where something begins or ends in any row. */
function partsOf(rows: TimeRow[], start: number, end: number): Omit<Part, "left" | "right">[] {
  const works = rows.flatMap(({ works }) => works);
  const inside = rows.flatMap(({ bands }) => bands).flatMap(({ from, to }) => [from, to]).filter((time) => time > start && time < end);
  const cuts = [start, ...new Set(inside.sort((left, right) => left - right)), end];
  const parts: Omit<Part, "left" | "right">[] = [];
  cuts.slice(0, -1).forEach((from, index) => {
    const to = cuts[index + 1] as number;
    const isQuiet = to - from > LONG && !works.some((work) => work.from < to && work.to > from);
    const last = parts.at(-1);
    if (last && !last.isQuiet && !isQuiet) last.to = to;
    else parts.push({ from, to, isQuiet });
  });
  return parts;
}

/** Every hour is as wide as the others, except in a quiet part. After now there is room for what comes next. */
export function scaleOf(rows: TimeRow[], place: number, now: number, span = lastDays(rows, now)): Scale {
  const cut = partsOf(rows, span.from, span.to);
  const room = span.to < now ? 0 : Math.max(34, place * 0.1);
  const quiet = cut.filter(({ isQuiet }) => isQuiet).length;
  const hours = cut.filter(({ isQuiet }) => !isQuiet).reduce((sum, { from, to }) => sum + (to - from) / HOUR, 0);
  const hour = Math.max(span.minHour, (place - room - quiet * QUIET_WIDTH) / Math.max(hours, 1 / 60));
  let left = 0;
  const parts = cut.map((part): Part => {
    const right = left + (part.isQuiet ? QUIET_WIDTH : ((part.to - part.from) / HOUR) * hour);
    const placed = { ...part, left, right };
    left = right;
    return placed;
  });
  const end = left;
  const at = (time: number) => {
    if (time >= span.to) return end;
    const part = parts.find(({ to }) => time < to) as Part;
    return part.left + (Math.max(0, time - part.from) / (part.to - part.from)) * (part.right - part.left);
  };
  const timeAt = (x: number) => {
    const part = parts.find(({ right }) => x < right);
    return part ? part.from + ((x - part.left) / (part.right - part.left)) * (part.to - part.from) : span.to;
  };

  const shown = parts.filter(({ isQuiet }) => !isQuiet);
  const today = midnight(now);
  const midnights: number[] = [];
  for (let day = midnight(span.from, 1); day < span.to; day = midnight(day, 1)) midnights.push(day);
  const begins = parts.flatMap(({ from, to, isQuiet }, index) => (isQuiet ? (index === 0 ? [from] : []) : [from, ...midnights.filter((time) => time > from && time < to)]));
  const days = begins
    .sort((left, right) => left - right)
    .map((time) => ({ x: at(time), name: time >= today ? "今日" : dateOf(time) }))
    // The one that ends right away gives way to the day that begins.
    .filter(({ x }, index, all) => (all[index + 1]?.x ?? Infinity) - x >= DAY_WIDTH);
  const step = [1, 2, 3, 6, 12].find((hours) => hours * hour >= TICK_WIDTH) ?? 24;
  const ticks = shown.flatMap(({ from, to, left, right }) => {
    const isFirst = left === 0;
    const names: Scale["ticks"] = [];
    for (let day = midnight(from); day < to; day = midnight(day, 1)) {
      for (let clock = 0; clock < 24; clock += step) {
        const time = new Date(day).setHours(clock);
        if (time < from || time >= to) continue;
        const x = at(time);
        const isFree = (isFirst || x - TICK_HALF >= left) && x + TICK_HALF * (to === span.to ? 2 : 1) < right;
        if (!isFree) continue;
        const next = x + step * hour;
        const end = next + TICK_HALF < right ? next - TICK_HALF : right - (to === span.to ? TICK_HALF : 0);
        names.push({ x, name: isAtEdge(x) && nameEnd(x) + NAME_GAP > end ? null : `${clock}:00` });
      }
    }
    return names;
  });
  return { parts, days, ticks, now: end, width: Math.max(place, end + room), at, timeAt };
}

export type Happening = { at: number; text: string; length: number | null; isAtLeast: boolean };

const outcomeOf = ({ is_ok, is_checked, unchecked }: StepResult) =>
  !is_ok ? "で不具合が見つかった" : !is_checked ? "は、環境ではしないことにした" : unchecked === null ? "が済んだ" : "が済んだ。確かめていない点がある";

const CHECK_TEXTS: Partial<Record<Step, string>> = { dev: "dev の確認", qa: "QA の確認" };

/** What happened in a task and its pull requests, the first one first. Leaves out what nobody recorded. */
export function happeningsOf(task: number | null, pulls: PullCard[], times: Times, now: number): Happening[] {
  const changes = times.tasks.filter((change) => change.task === task);
  const begun = changes.findIndex(({ state }) => state === "running");
  const own = changes.flatMap(({ state, at, is_start_known }, index): Happening[] => {
    const length = (changes[index + 1]?.at ?? now) - at;
    const isAtLeast = index === 0 && !is_start_known;
    if (state === "running") return [{ at, text: isAtLeast ? "記録の始まり。実装は始まっていた" : index === begun ? "実装を始めた" : "実装を再開した", length, isAtLeast }];
    if (state === "waiting") return [{ at, text: isAtLeast ? "記録の始まり。オーナーの答えを待っていた" : "オーナーに聞いた", length, isAtLeast }];
    return state === "done" && !isAtLeast ? [{ at, text: "実装を終えた", length: null, isAtLeast }] : [];
  });
  const onPulls = pulls.flatMap((pull): Happening[] => {
    const isIt = sameRepo(keyOf(pull));
    const one = (at: number, text: string, length: number | null = null): Happening => ({ at, text, length, isAtLeast: false });
    const start = Date.parse(times.starts.find(isIt)?.created_at ?? "");
    const moves = times.pulls.filter(isIt);
    const ends = moves.filter(({ state }) => state !== "open");
    const until = ends[0]?.at ?? (pull.state === "open" ? now : null);
    return [
      ...(Number.isNaN(start) ? [] : [one(start, `PR #${pull.number} を作った`, until === null ? null : until - start)]),
      ...moves.flatMap(({ state, at }, index) => {
        if (state === "merged") return [one(at, `PR #${pull.number} をマージした`)];
        if (state === "closed") return [one(at, `PR #${pull.number} を閉じた`)];
        return moves[index - 1]?.state === "closed" ? [one(at, `PR #${pull.number} を開き直した`)] : [];
      }),
      ...times.asks.filter(isIt).map(({ from, to }) => one(from, `PR #${pull.number} についてオーナーに聞いた`, (to ?? now) - from)),
      ...pull.results.flatMap((result) => (CHECK_TEXTS[result.step] ? [one(result.at, `${CHECK_TEXTS[result.step]}${outcomeOf(result)}`)] : [])),
    ];
  });
  return [...own, ...onPulls].sort((left, right) => left.at - right.at);
}
