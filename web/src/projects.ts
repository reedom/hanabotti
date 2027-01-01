import type { BoardBody } from "./generated/BoardBody";
import type { Posted } from "./generated/Posted";
import type { TalkCount } from "./generated/TalkCount";
import type { Told } from "./generated/Told";
import type { Phase } from "./generated/Phase";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Role } from "./generated/Role";
import type { Sender } from "./generated/Sender";
import type { Task } from "./generated/Task";
import type { TaskState } from "./generated/TaskState";
import type { Thread } from "./generated/Thread";
import type { Ticket } from "./generated/Ticket";
import type { Turn } from "./generated/Turn";
import type { WorkCard } from "./generated/WorkCard";
import { type Label, unreadNote } from "./labels";

export const PHASE_NAMES: Record<Phase, string> = { spec: "仕様検討", build: "実装", dev: "dev 確認", qa: "QA 確認" };

const STATES: [TaskState, string][] = [
  ["waiting", "回答待ち"],
  ["stopped", "止まっている"],
  ["running", "進んでいる"],
  ["done", "今日終わった"],
];

export const TURNS: Record<Turn, Label> = {
  me: { text: "あなたの番", tone: "bad" },
  them: { text: "相手の番", tone: "running" },
  done: { text: "終わった", tone: "quiet" },
};

/** From top to bottom. */
const TASKS: [TaskState, string][] = [
  ["running", "進んでいる"],
  ["waiting", "回答待ち"],
  ["stopped", "まだ始めていない"],
  ["done", "終わった"],
];

export type TaskGroup = { state: TaskState; name: string; isFolded: boolean; tasks: Task[] };

/** The tasks that no row of a ticket stands for. `listed` has the tickets with a row. */
export function tasksWithoutTicket(tasks: Task[], listed: string[]): TaskGroup[] {
  const left = tasks.filter(({ tickets }) => !tickets.some((ticket) => listed.includes(ticket)));
  return TASKS.map(([state, name]) => ({
    state,
    name,
    isFolded: state === "done",
    tasks: left.filter((task) => task.state === state),
  })).filter((group) => group.tasks.length > 0);
}

/** Those of a project that has ended. Its end stopped the ones that were running. */
export const allByState = (tasks: Task[]): { state: TaskState; name: string; tasks: Task[] }[] =>
  tasksWithoutTicket(tasks, []).map((group) => (group.state === "done" ? group : { ...group, name: "終わっていない" }));

const day = (time: number) => new Date(time).toDateString();

/** `wanted` is one that shows in any case. */
export function byState(tasks: Task[], now: number, wanted: number | null = null): { state: TaskState; name: string; tasks: Task[] }[] {
  const isShown = (task: Task) => task.state !== "done" || day(task.updated_at) === day(now) || task.id === wanted;
  return STATES.map(([state, name]) => ({ state, name, tasks: tasks.filter((task) => task.state === state && isShown(task)) })).filter(
    (group) => group.tasks.length > 0,
  );
}

export function inTurnOrder(threads: Thread[]): Thread[] {
  const turns: Turn[] = ["me", "them", "done"];
  // Dates like 2026-12-25 sort as text. Threads without one come last.
  const due = (thread: Thread) => thread.due ?? "9999";
  return threads.toSorted(
    (left, right) => turns.indexOf(left.turn) - turns.indexOf(right.turn) || due(left).localeCompare(due(right)),
  );
}

/** Why no answer may show up by itself. Null while hanabotti reads the place, or nobody waits. */
export function unheardOf({ turn, heard_by }: Thread): string | null {
  if (turn !== "them" || heard_by === "hanabotti") return null;
  return `返事が来ても hanabotti には分からない${heard_by === "agent" ? "。平日に 1 回、エージェントが見に行く" : ""}`;
}

/** While the others have the turn, it is the day on which the agent looks again, and the user has nothing to do. */
export const dueOf = ({ turn, due }: Thread, now: number): Label | null => {
  if (due === null || turn === "done") return null;
  return turn === "them" ? { text: dueLabel(due, now, "見直す日").text, tone: "quiet" } : dueLabel(due, now);
};

export function dueLabel(due: string, now: number, name = "期限"): Label {
  const [year = 0, month = 1, date = 1] = due.split("-").map(Number);
  if (day(now) === new Date(year, month - 1, date).toDateString()) return { text: `${name} 今日`, tone: "bad" };
  const isOver = new Date(year, month - 1, date).getTime() < now;
  return isOver ? { text: `${name} ${month}/${date} を過ぎた`, tone: "bad" } : { text: `${name} ${month}/${date}`, tone: "quiet" };
}

/** Works with records to show. The others fit in their row. */
export const hasPage = ({ about }: WorkCard) => about.kind === "project" || (about.kind === "build" && about.project === null);

const ROLE_NAMES: Record<Role, string> = {
  concierge: "総合コンシェルジュ",
  project: "案件のエージェント",
  build: "実装のエージェント",
  single: "エージェント",
};

/** The latest talks of a work along with its build, and how many there are. */
export type Talks = { told: Told[]; posted: Posted[]; count: TalkCount };

export function talksOf(body: BoardBody | null, work: WorkCard, build: WorkCard | undefined): Talks {
  const isOwn = (one: { work: number }) => one.work === work.id || one.work === build?.id;
  return {
    told: body?.told.filter(isOwn) ?? [],
    posted: body?.posted.filter(isOwn) ?? [],
    count: body?.talk_counts.find((count) => count.work === work.id) ?? { work: work.id, told: 0, posted: 0 },
  };
}

/** Who told something. The name of the concierge is its role. */
export function senderOf(sender: Sender | null): string {
  if (sender === null) return "送り主の記録なし";
  if (sender.role === "concierge") return ROLE_NAMES.concierge;
  return `「${sender.name}」の${ROLE_NAMES[sender.role]}（仕事 ${sender.work}）`;
}

/** That an agent has read it does not mean that it is done. */
export function readState({ is_read }: Told, work: WorkCard | undefined): string {
  if (is_read) return "エージェントが読んだ";
  const note = unreadNote(work?.session ?? null);
  return note === null ? "まだ読まれていない" : `まだ読まれていない（${note}）`;
}

/** The work that a path like /projects/12 opens. */
export function projectId(path: string): number | null {
  const id = /^\/projects\/(\d+)$/.exec(path)?.[1];
  return id === undefined ? null : Number(id);
}

/** From top to bottom. Linear may not have told about a ticket yet, which has no kind. */
const KINDS = ["started", "unstarted", "backlog", "triage", "", "completed", "canceled", "duplicate"];
const ENDED = ["completed", "canceled", "duplicate"];

export type TicketRow = {
  key: string;
  copy: Ticket | null;
  pulls: PullCard[];
  isRunning: boolean;
  /** How many come before the first of its tasks that waits for a place. Null when none waits. */
  ahead: number | null;
  /** One that waits for the user. */
  question: number | null;
};
export type TicketGroup = { kind: string; name: string; progress: number; isFolded: boolean; rows: TicketRow[] };

/** The tickets of a project by their state in Linear. States of the same name in several teams are one group. */
export function ticketGroups({
  keys,
  copies,
  tasks,
  pulls,
  questions,
}: {
  keys: string[];
  copies: Ticket[];
  tasks: Task[];
  pulls: PullCard[];
  questions: Question[];
}): TicketGroup[] {
  const known = new Map(copies.map((copy) => [copy.key, copy]));
  const groups = new Map<string, TicketGroup>();
  for (const key of new Set([...keys, ...known.keys()])) {
    const copy = known.get(key) ?? null;
    const kind = copy?.state_type ?? "";
    const name = copy?.state ?? "状態を取得していない";
    const own = tasks.filter(({ tickets }) => tickets.includes(key));
    const ownPulls = pulls.filter(({ ticket }) => ticket === key);
    const asked = questions.find(
      ({ state, pull }) => state === "open" && ownPulls.some(({ repo, number }) => pull?.repo === repo && pull.number === number),
    );
    const row: TicketRow = {
      key,
      copy,
      pulls: ownPulls,
      isRunning: own.some(({ state }) => state === "running"),
      ahead: own.reduce<number | null>((least, { ahead }) => (ahead === null ? least : Math.min(ahead, least ?? ahead)), null),
      question: own.find(({ question }) => question !== null)?.question ?? asked?.id ?? null,
    };
    const id = `${kind}:${name}`;
    const group = groups.get(id) ?? { kind, name, progress: 0, isFolded: ENDED.includes(kind), rows: [] };
    group.rows.push(row);
    group.progress = Math.max(group.progress, copy?.state_progress ?? 0);
    groups.set(id, group);
  }
  // A kind that Linear adds later comes first, where the user sees it.
  return [...groups.values()].sort(
    (left, right) =>
      KINDS.indexOf(left.kind) - KINDS.indexOf(right.kind) || right.progress - left.progress || left.name.localeCompare(right.name),
  );
}

/** Labels in brackets at the start of a title, which many titles share, and what is left of it. */
export function splitTitle(title: string): { labels: string; rest: string } {
  const [, labels = "", rest = title] = /^((?:\[[^\]]*\]\s*)+)(\S.*)$/s.exec(title) ?? [];
  return { labels: labels.trimEnd(), rest };
}

/** Null when the parent is a ticket of the project itself, because then most rows would say the same. */
export const parentOf = (copy: Ticket | null, listed: string[]): string | null =>
  copy === null || copy.parent === null || listed.includes(copy.parent) ? null : copy.parent_title;

/** Null if Linear has not told. */
export function changedOn(time: string | number, now: number): string | null {
  const date = new Date(time);
  if (Number.isNaN(date.getTime())) return null;
  const inYear = `${date.getMonth() + 1}/${date.getDate()}`;
  return date.getFullYear() === new Date(now).getFullYear() ? inYear : `${date.getFullYear()}/${inYear}`;
}
