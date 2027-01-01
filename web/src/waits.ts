import { daysText } from "./awaited";
import type { Awaited } from "./generated/Awaited";
import type { Step } from "./generated/Step";
import type { Task } from "./generated/Task";
import { pullUrl } from "./labels";

/** The words before "を待っている". `href` belongs to `name`. */
export type Wait = { name: string; href: string | null; rest: string };

const NEXT_NAMES: Record<Step, string> = { pull: "", merge: " のマージ", dev: " のマージ後の確認", qa: " の QA での確認" };

/** Further away, a month and a day could be taken for those that have just passed. */
const HALF_A_YEAR = 183 * 86_400_000;

function dateText(date: string, now: number): string {
  const [year = 0, month = 1, day = 1] = date.split("-").map(Number);
  const isFar = new Date(year, month - 1, day).getTime() - now > HALF_A_YEAR;
  return isFar ? `${year}/${month}/${day}` : `${month}/${day}`;
}

function waitOf(awaited: Awaited, now: number): Wait {
  switch (awaited.kind) {
    case "task": {
      const { id, title, is_in_build } = awaited;
      // The map of the build shows only the task that is picked.
      return { name: `「${title ?? `作業 ${id}`}」`, href: `${is_in_build ? `?pick=task:${id}` : ""}#task-${id}`, rest: "の終わり" };
    }
    case "pull":
      return { name: `PR ${awaited.repo.split("/")[1]}#${awaited.number}`, href: pullUrl(awaited), rest: NEXT_NAMES[awaited.next] };
    case "thread": {
      const days = daysText(awaited.waiting_since, now);
      return { name: `「${awaited.title}」`, href: `?page=talks#thread-${awaited.id}`, rest: `の返事${days ? `（${days}）` : ""}` };
    }
    case "date":
      return { name: dateText(awaited.date, now), href: null, rest: "" };
    case "other":
      return { name: awaited.text, href: null, rest: "" };
  }
}

/** What a stopped task still waits for. Empty when only its agent has to go on, and null when nobody has said it. */
export function waitsOf({ state, waits, is_released, ahead }: Task, now: number): Wait[] | null {
  if (state !== "stopped" || ahead !== null || (waits.length === 0 && !is_released)) return null;
  return waits.filter(({ is_over }) => !is_over).map(({ awaited }) => waitOf(awaited, now));
}

/** A digit or a letter keeps its distance from the words after it. */
export const waitEnd = (waits: Wait[]) => {
  const { name = "", rest = "" } = waits.at(-1) ?? {};
  return `${/[!-~]$/.test(name + rest) ? " " : ""}を待っている`;
};

export const waitText = (waits: Wait[]) =>
  waits.length === 0 ? "続きを始めるのを待っている" : waits.map(({ name, rest }) => name + rest).join("、") + waitEnd(waits);
