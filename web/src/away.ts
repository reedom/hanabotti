import type { Away } from "./generated/Away";
import type { Entry } from "./generated/Entry";
import type { Part } from "./generated/Part";
import type { Question } from "./generated/Question";

export const PART_NAMES: Record<Part, string> = {
  waiting: "あなたを待っているもの",
  done: "済んだこと",
  decided: "決まったこと",
  trouble: "うまくいっていないこと",
};

export type Home = { home: number; name: string; entries: Entry[] };
export type Group = { part: Part; homes: Home[] };

/** The service has sorted them by part and then by work. */
export function groupsOf({ entries }: Away): Group[] {
  const groups: Group[] = [];
  for (const entry of entries) {
    let group = groups.at(-1);
    if (group?.part !== entry.part) groups.push((group = { part: entry.part, homes: [] }));
    let home = group.homes.at(-1);
    if (home?.home !== entry.home) group.homes.push((home = { home: entry.home, name: entry.name, entries: [] }));
    home.entries.push(entry);
  }
  return groups;
}

/** The entry stays where it is when the user has answered, and only says so. */
export function isOver({ page }: Entry, questions: Pick<Question, "id" | "state">[]): boolean {
  const id = Number(/^\/#question-(\d+)$/.exec(page)?.[1] ?? Number.NaN);
  return !Number.isNaN(id) && !questions.some((question) => question.id === id && question.state === "open");
}

/** Tells at most once in this time that the user is there. */
const TELL_INTERVAL = 60_000;

export const isDue = (told: number | null, now: number) => told === null || now - told >= TELL_INTERVAL;
