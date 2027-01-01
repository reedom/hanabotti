import type { ItemState } from "./generated/ItemState";
import type { Needed } from "./generated/Needed";
import type { Production } from "./generated/Production";
import type { ProductionItem } from "./generated/ProductionItem";
import type { Release } from "./generated/Release";
import type { Who } from "./generated/Who";

export type Group = "now" | "waiting" | "day" | "after" | "done";

export const GROUPS: { group: Group; name: string; about: string }[] = [
  { group: "now", name: "いまできる", about: "先に済ませるものが無い" },
  { group: "waiting", name: "前のものを待っている", about: "待っているものが済むと「いまできる」に移る" },
  { group: "day", name: "リリースの日にする", about: "" },
  { group: "after", name: "出した後に確かめる", about: "" },
  { group: "done", name: "済んだもの", about: "" },
];

export const isLeft = ({ state }: { state: ItemState }) => state === "open";

export function groupOf({ state, time, is_ready }: ProductionItem): Group {
  if (state !== "open") return "done";
  if (time !== "before") return time;
  return is_ready ? "now" : "waiting";
}

export const nameOfGroup = (item: ProductionItem) =>
  item.state === "dropped" ? "外したもの" : (GROUPS.find(({ group }) => group === groupOf(item))?.name ?? "");

/** Nobody else will do it, or nobody has thought about who does. */
export const isOwnersTurn = (item: ProductionItem) => groupOf(item) === "now" && (item.who === "owner" || item.who === "unknown");

const NAMES = { owner: "自分", agent: "エージェント", unknown: "だれがするか未定" };

export const nameOfWho = (who: Who): string => (typeof who === "string" ? NAMES[who] : who.other);

/** What still has to happen first. */
export const waitsFor = (needs: Needed[]): Needed[] => needs.filter((need) => need.kind === "other" || !need.is_over);

const dayOf = (date: string) => {
  const [year = 0, month = 1, day = 1] = date.split("-").map(Number);
  return new Date(year, month - 1, day);
};

/** Less than 0 once the day is over. */
export function daysUntil(date: string, now: number): number {
  const today = new Date(now);
  today.setHours(0, 0, 0, 0);
  // A day may have 23 or 25 hours.
  return Math.round((dayOf(date).getTime() - today.getTime()) / 86_400_000);
}

export function dateText(date: string, now: number): string {
  const day = dayOf(date);
  const days = daysUntil(date, now);
  const left = days > 0 ? `あと ${days} 日` : days === 0 ? "今日" : `${-days} 日過ぎた`;
  return `${day.getMonth() + 1}/${day.getDate()}（${"日月火水木金土"[day.getDay()]}） ${left}`;
}

/** `release` is null for what has no date yet. */
export type Part = { release: Release | null; items: ProductionItem[]; left: number };

/** What is over shows apart from the rest, so that the user can still take something back there. */
export function partsOf({ releases, items }: Production, now: number): { current: Part[]; over: Part[] } {
  const parts = [...releases, null].map((release): Part => {
    const own = items.filter((item) => item.release === (release?.id ?? null));
    return { release, items: own, left: own.filter(isLeft).length };
  });
  const isOver = ({ release, left }: Part) => release !== null && left === 0 && daysUntil(release.date, now) < 0;
  return {
    current: parts.filter((part) => !isOver(part) && (part.release !== null || part.items.length > 0)),
    over: parts.filter((part) => isOver(part) && part.items.length > 0),
  };
}

/** Null when there is nothing to look at. */
export function entryOf(production: Production | undefined, now: number): string | null {
  if (!production) return null;
  const left = production.items.filter(isLeft).length;
  const isPlanned = production.releases.some(({ date }) => daysUntil(date, now) >= 0);
  return left > 0 || isPlanned ? `本番に出すまで 残り ${left} 件` : null;
}

const RANK = new Map(GROUPS.map(({ group }, index) => [group, index]));

/** In the order of the groups. */
export function byWork(items: ProductionItem[]): { work: number; name: string; items: ProductionItem[] }[] {
  const sorted = items.toSorted((left, right) => (RANK.get(groupOf(left)) ?? 0) - (RANK.get(groupOf(right)) ?? 0));
  return [...new Set(items.map(({ work }) => work))].map((work) => {
    const own = sorted.filter((item) => item.work === work);
    return { work, name: own[0]?.work_name ?? "", items: own };
  });
}

/** What the page sends. What it leaves out stays as it was. */
export type ProductionBody =
  | { item: { id: number; state?: ItemState; who?: Who; release?: number | null } }
  | { release: { id: number; name: string; date: string } };

type ItemChange = Extract<ProductionBody, { item: unknown }>["item"];

/** What brings back how it was before the change. */
export function undoOf(item: ProductionItem, change: ItemChange): ProductionBody {
  return {
    item: {
      id: item.id,
      ...("state" in change && { state: item.state }),
      ...("who" in change && { who: item.who }),
      ...("release" in change && { release: item.release }),
    },
  };
}
