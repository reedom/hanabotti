import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Step } from "./generated/Step";
import type { Unseen } from "./generated/Unseen";
import type { WorkCard } from "./generated/WorkCard";
import { endOfAll, isFailing, reachTab, silenceOf } from "./labels";
import { PHASE_NAMES } from "./projects";
import { comesFirst } from "./questions";

/** Amber is for the turn of the user, and red for what is broken. */
export type Now = { label: string; text: string; tone: "wait" | "bad" | null };

export type RowTask = { key: string; isFailing: boolean; title: string };

/** One line of the list. A project counts together with its build. */
export type Row = {
  work: WorkCard;
  phase: string;
  /** Threads of others that wait for the user. */
  replies: number;
  /** What its agent answered, and the user has not seen. */
  unseen: number;
  waiting: number;
  failing: number;
  running: number;
  stopped: number;
  now: Now | null;
  /** The failed pull requests, then the running tasks. */
  tasks: RowTask[];
  /** The lower, the further up. */
  rank: number;
};

const SHORT_ENDS: Record<Step, string> = { pull: "PR 作成まで", merge: "マージまで", dev: "dev まで", qa: "QA まで" };

/** How far a work goes by itself, also before its build starts. `isOwn` if that is not what the user chose for new ones. */
export function rangeOf({ about }: WorkCard, first: Step | null): { text: string; isOwn: boolean } | null {
  if (!about.range) return null;
  const { reach } = about.range;
  return { text: SHORT_ENDS[reach], isOwn: first !== null && reach !== first };
}

const nameOf = (pull: PullCard) => pull.title || `${pull.repo.split("/")[1]} #${pull.number}`;

/** A failed pull request stands in the line of a running task that went into it, or else of one of its ticket. */
function tasksOf(parts: WorkCard[]): RowTask[] {
  const running = parts.flatMap(({ about }) => about.tasks).filter(({ state }) => state === "running");
  const failing = new Map<string, RowTask>();
  const taken = new Set<number>();
  for (const pull of parts.flatMap(({ pulls }) => pulls).filter(isFailing)) {
    const ticket = pull.ticket;
    const task =
      running.find(({ pulls }) => pulls.includes(`${pull.repo}#${pull.number}`)) ??
      (ticket === null ? undefined : running.find(({ tickets }) => tickets.includes(ticket)));
    if (task) taken.add(task.id);
    const key = task ? `task ${task.id}` : `${pull.repo}#${pull.number}`;
    failing.set(key, { key, isFailing: true, title: task?.title ?? nameOf(pull) });
  }
  const others = running.filter(({ id }) => !taken.has(id)).map(({ id, title }) => ({ key: `task ${id}`, isFailing: false, title }));
  return [...failing.values(), ...others];
}

/** The one thing that tells most about the work. */
function nowOf(work: WorkCard, parts: WorkCard[], open: Question[], terminal: string): Now | null {
  const asking = parts.find(({ session }) => session?.trust_folder);
  if (asking) return { label: "フォルダの確認", text: `${asking.session?.trust_folder} を信頼するかを、${reachTab(terminal)}${asking === work ? "エージェント" : "実装のエージェント"}のタブで選ぶ`, tone: "wait" };
  const silent = parts.find(({ session }) => session?.is_unresponsive);
  if (silent) return { label: "", text: silenceOf(silent, silent === work ? "エージェント" : "実装のエージェント"), tone: "wait" };
  const oldest = open.toSorted((left, right) => left.id - right.id);
  const first = oldest.find(comesFirst);
  if (first) return { label: "先に対応", text: first.title, tone: "wait" };
  if (oldest[0]) return { label: "回答待ち", text: oldest[0].title, tone: "wait" };
  const threads = parts.flatMap(({ about }) => about.threads);
  const mine = threads.find(({ turn }) => turn === "me");
  if (mine) return { label: "返信", text: mine.title, tone: "wait" };
  const limited = parts.find(({ session }) => session?.limit);
  if (limited) return { label: "", text: silenceOf(limited, limited === work ? "エージェント" : "実装のエージェント"), tone: null };
  const pulls = parts.flatMap(({ pulls }) => pulls).filter(({ state }) => state === "open");
  const failed = pulls.find(isFailing);
  if (failed) return { label: "CI 失敗", text: nameOf(failed), tone: "bad" };
  const running = parts.flatMap(({ about }) => about.tasks).filter(({ state }) => state === "running");
  const latest = running.toSorted((left, right) => right.updated_at - left.updated_at)[0];
  if (latest) return { label: "進行", text: `${latest.title}${running.length > 1 ? `　ほか ${running.length - 1} 件` : ""}`, tone: null };
  const end = endOfAll(parts.flatMap(({ pulls }) => pulls));
  if (end) return { label: "", text: end, tone: null };
  const theirs = threads.find(({ turn }) => turn === "them");
  if (theirs) return { label: "返信を待っている", text: theirs.title, tone: null };
  const going = pulls.filter(({ left }) => left === null);
  return going.length > 0 ? { label: "", text: `PR ${going.length} 件のマージを待っている`, tone: null } : null;
}

export function rowOf(work: WorkCard, works: WorkCard[], questions: Question[], unseen: Unseen[], isFinished = false, terminal = "Rex"): Row {
  const parts = [work, ...works.filter(({ about }) => about.project === work.id)];
  const own = questions.filter((question) => question.state === "open" && parts.some(({ id }) => id === question.work));
  // The project and its build may have asked for the same.
  const open = own.filter(({ shown_with }) => !own.some(({ id }) => id === shown_with));
  const count = (state: "running" | "stopped") => parts.flatMap(({ about }) => about.tasks).filter((task) => task.state === state).length;
  const replies = parts.flatMap(({ about }) => about.threads).filter(({ turn }) => turn === "me").length;
  const failing = parts.flatMap(({ pulls }) => pulls).filter(isFailing).length;
  const isKept = parts.some(({ session }) => session?.is_unresponsive || session?.trust_folder);
  return {
    work,
    phase: isFinished ? "" : PHASE_NAMES[work.about.kind === "project" ? work.about.phase : "build"],
    replies,
    unseen: unseen.find((one) => one.work === work.id)?.count ?? 0,
    waiting: open.length,
    failing,
    running: count("running"),
    stopped: count("stopped"),
    now: nowOf(work, parts, open, terminal),
    tasks: tasksOf(parts),
    rank: open.some(comesFirst) ? 0 : open.length > 0 || replies > 0 || isKept ? 1 : failing > 0 ? 2 : 3,
  };
}

/** The ids of the works in each part of the list, from top to bottom. */
export type Places = { projects: number[]; singles: number[]; finished: number[] };

/** While the user points at the list, a work stays where it was. New ones come last. */
export function keepPlaces(placed: Places, wanted: Places): Places {
  const known = [...wanted.projects, ...wanted.singles, ...wanted.finished];
  const before = [...placed.projects, ...placed.singles, ...placed.finished];
  const keep = (part: keyof Places) => [...placed[part].filter((id) => known.includes(id)), ...wanted[part].filter((id) => !before.includes(id))];
  return { projects: keep("projects"), singles: keep("singles"), finished: keep("finished") };
}
