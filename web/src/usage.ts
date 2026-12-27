import type { Limit } from "./generated/Limit";
import type { Tokens } from "./generated/Tokens";
import type { Used } from "./generated/Used";

export type Kind = keyof Tokens;

/** Their sizes differ too much for a sum to mean anything. */
export const KIND_NAMES: Record<Kind, string> = {
  output: "出力",
  input: "新しい入力",
  cache_write: "キャッシュの書き込み",
  cache_read: "キャッシュの読み取り",
};
export const KINDS = Object.keys(KIND_NAMES) as Kind[];

export type Home = { id: number; name: string; amount: number; /** Of all homes, from 0 to 1. */ share: number; parts: Used[] };

/** The one that used the most of this kind comes first. */
export function homesOf(used: Used[], kind: Kind): Home[] {
  const homes = new Map<number, Home>();
  for (const part of used) {
    const home = homes.get(part.home) ?? { id: part.home, name: part.name, amount: 0, share: 0, parts: [] };
    home.amount += part.tokens[kind];
    home.parts.push(part);
    homes.set(part.home, home);
  }
  const all = [...homes.values()];
  const sum = all.reduce((amount, home) => amount + home.amount, 0);
  return all
    .map((home) => ({ ...home, share: sum === 0 ? 0 : home.amount / sum }))
    .sort((one, other) => other.amount - one.amount || one.id - other.id);
}

export const partName = ({ is_build, is_subagent }: Used) => `${is_build ? "実装" : "エージェント"}${is_subagent ? "のサブエージェント" : ""}`;

/** Like 1,234, 5.6万 and 2.1億. */
export function amountText(amount: number): string {
  const short = (value: number) => (value >= 100 ? Math.floor(value).toLocaleString("ja-JP") : (Math.floor(value * 10) / 10).toString());
  if (amount >= 100_000_000) return `${short(amount / 100_000_000)}億`;
  return amount >= 10_000 ? `${short(amount / 10_000)}万` : amount.toLocaleString("ja-JP");
}

export function shareText(share: number): string {
  const percent = share * 100;
  return percent > 0 && percent < 1 ? "1% 未満" : `${Math.round(percent)}%`;
}

const LIMIT_NAMES: Record<string, string> = { five_hour: "5 時間の枠", seven_day: "7 日の枠", spend_limit: "費用の枠" };

/** Only the windows that still run. The board may be older than the end of one. */
export const running = (limits: Limit[], now: number): (Limit & { title: string })[] =>
  limits.filter(({ resets_at }) => resets_at > now).map((limit) => ({ ...limit, title: LIMIT_NAMES[limit.name] ?? limit.name }));

export const isHigh = ({ used }: Limit) => used > 80;

export function startOfDay(now: number): number {
  const day = new Date(now);
  day.setHours(0, 0, 0, 0);
  return day.getTime();
}
