import type { PullCard } from "./generated/PullCard";
import type { Task } from "./generated/Task";
import type { WorkCard } from "./generated/WorkCard";
import { ENDED, keyOf } from "./route";

/** What the user has chosen in the list or in the map. */
export type Pick = { kind: "task"; id: number } | { kind: "ticket" | "pull"; key: string };

const PICK = "pick";

export const textOf = (pick: Pick) => `${pick.kind}:${pick.kind === "task" ? pick.id : pick.key}`;

export const isSame = (left: Pick | null, right: Pick | null) => left === right || (left !== null && right !== null && textOf(left) === textOf(right));

export function pickIn(search: string): Pick | null {
  const [, kind, key] = /^(task|ticket|pull):(.+)$/.exec(new URLSearchParams(search).get(PICK) ?? "") ?? [];
  if (!key) return null;
  if (kind === "task") return /^\d+$/.test(key) ? { kind, id: Number(key) } : null;
  return { kind: kind as "ticket" | "pull", key };
}

/** The same page of the project, with another choice. */
export function searchWith(search: string, pick: Pick | null): string {
  const params = new URLSearchParams(search);
  params.delete(PICK);
  if (pick) params.set(PICK, textOf(pick));
  return params.size > 0 ? `?${params}` : "";
}

/** What belongs to a choice. */
export type Picked = {
  pick: Pick;
  /** Of the build, which the map shows. */
  tasks: Task[];
  /** Pull requests that no task has. */
  pulls: PullCard[];
  /** Tasks of the project itself. The map does not have them. */
  own: Task[];
  tickets: string[];
  /** Why there is no task and no pull request to show. */
  missing: "own" | "ended" | "none" | null;
};

/** Looks in all that the project has, also in what the map folds or leaves out. Null when it is not there any more. */
export function pickedIn(pick: Pick | null, work: WorkCard, build: WorkCard): Picked | null {
  if (!pick) return null;
  const { tasks } = build.about;
  const all = build === work ? work.pulls : [...build.pulls, ...work.pulls];
  const ticketsOf = (task: Task) => [...new Set([...task.tickets, ...all.filter((pull) => task.pulls.includes(keyOf(pull))).flatMap(({ ticket }) => ticket ?? [])])];
  if (pick.kind === "task") {
    const task = tasks.find(({ id }) => id === pick.id);
    return task ? { pick, tasks: [task], pulls: [], own: [], tickets: ticketsOf(task), missing: null } : null;
  }
  if (pick.kind === "pull") {
    const pull = all.find((pull) => keyOf(pull) === pick.key);
    return pull ? { pick, tasks: [], pulls: [pull], own: [], tickets: pull.ticket ? [pull.ticket] : [], missing: null } : null;
  }
  const { key } = pick;
  if (![...work.about.tickets, ...work.about.ticket_copies.map((copy) => copy.key)].includes(key)) return null;
  const hasTask = (pull: PullCard) => tasks.some((task) => task.pulls.includes(keyOf(pull)));
  const found = {
    tasks: tasks.filter((task) => ticketsOf(task).includes(key)),
    pulls: all.filter((pull) => pull.ticket === key && !hasTask(pull)),
    own: build === work ? [] : work.about.tasks.filter((task) => task.tickets.includes(key)),
  };
  const isEnded = work.about.ticket_copies.some((copy) => copy.key === key && ENDED.includes(copy.state_type));
  const missing = found.tasks.length + found.pulls.length > 0 ? null : found.own.length > 0 ? "own" : isEnded ? "ended" : "none";
  return { pick, ...found, tickets: [key], missing };
}
