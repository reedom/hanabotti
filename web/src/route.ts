import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Step } from "./generated/Step";
import type { Subagent } from "./generated/Subagent";
import type { Task } from "./generated/Task";
import type { WorkCard } from "./generated/WorkCard";
import { endText, hasEnded, isFailing, isWithin, STEP_NAMES, STEPS } from "./labels";
import { choicesOf, ownRangeOf } from "./pullRows";
import { type Wait, waitsOf, waitText } from "./waits";

/** Tasks that ended earlier are folded. */
const FRESH_MS = 24 * 60 * 60_000;
const FRESH_SHOWN = 3;

/** The kinds of states in Linear in which nothing is left to do. */
export const ENDED = ["completed", "canceled", "duplicate"];

export const keyOf = ({ repo, number }: { repo: string; number: number }) => `${repo}#${number}`;

export type PullState = "moving" | "failing" | "asking" | "ended";

/** Where a pull request is. */
export type Stop = {
  pull: PullCard;
  /** The step that comes next, or the last one that is done if it is at the end of its range. */
  at: Step;
  state: PullState;
  text: string;
  question: number | null;
};

export type TaskMark = "subagent" | "working" | "asking" | "done" | "next" | "later";

export type Row = {
  task: Task;
  mark: TaskMark;
  subagents: Subagent[];
  /** Null when nobody has said what it waits for. */
  waits: Wait[] | null;
  /** Where the user or another task made it stop, unlike the rest. */
  own: string | null;
  /** What the row says below the title. */
  text: string;
};

/** Tasks and the pull requests that they go into. One without tasks has a line of its own. */
export type Group = { key: string; rows: Row[]; stops: Stop[] };

export type Bay = { kind: "own" | "other" | "called" | "free"; name: string };

export type Route = {
  /** The first ones move, or come next. */
  groups: Group[];
  folded: Group[];
  headline: string;
  bays: Bay[];
  /** More than one task can wait for a place. This is for the first one. */
  line: string | null;
  boss: { state: "busy" | "idle" | "silent" | "asking"; at: string | null } | null;
  /** Subagents that belong to no task here. */
  others: number;
};

const NAMES: Record<Step, string> = { pull: "PR", merge: "マージ", dev: "dev の確認", qa: "QA の確認" };

export function stopOf(pull: PullCard, questions: Question[]): Stop {
  const asked = questions.find(({ state, pull: about }) => state === "open" && about?.repo === pull.repo && about.number === pull.number);
  const merged = isWithin("merge", pull.done) ? pull.done : "merge";
  const done = pull.state === "merged" ? merged : "pull";
  const following = STEPS[STEPS.indexOf(done) + 1];
  const isOver = hasEnded(pull) || pull.state === "closed" || (pull.state === "merged" && (!following || !isWithin(following, pull.reach) || !isWithin(following, pull.last)));
  const isTested = pull.state === "merged" || (pull.checks.length > 0 ? pull.checks.every(({ state }) => state === "passed") : pull.is_without_ci);
  const at = isTested && !isFailing(pull) && following && isWithin(following, pull.reach) ? following : done;
  const stop = (state: PullState, text: string, step = at): Stop => ({ pull, at: step, state, text, question: asked?.id ?? null });
  if (asked) return stop("asking", "回答待ち");
  if (pull.state === "open" && pull.needs_user) return stop("asking", "あなたが確認中");
  if (isFailing(pull)) return stop("failing", pull.checks.some(({ state }) => state === "failed") ? "CI 失敗" : "衝突", "pull");
  const broken = pull.results.find(({ step, is_ok }) => !is_ok && !isWithin(step, pull.done));
  if (broken) return stop("failing", `${broken.step === "qa" ? "QA" : broken.step} で不具合`, broken.step);
  if (isOver) return stop("ended", endText(pull, done), done);
  if (pull.state === "merged") return stop("moving", `${NAMES[at]}待ち`);
  if (pull.checked_at === null) return stop("moving", "GitHub から取得中");
  if (!isTested) return stop("moving", pull.checks.length > 0 ? "テスト中" : "テストの開始待ち");
  return stop("moving", pull.merge_block === "review" ? "レビュー待ち" : at === "merge" ? "マージ待ち" : "テスト済み");
}

/** How far a pull request may go without the user, among the steps that it has. */
export const endOfRange = ({ last, reach }: PullCard): Step => (isWithin(last, reach) ? last : reach);

const RANGES: Record<Step, string> = { pull: " PR の作成", merge: "マージ", dev: " dev の確認", qa: " QA の確認" };

export const rangeText = (pull: PullCard) => `自動で進むのは${RANGES[endOfRange(pull)]}まで`;

/** The pull requests of a task that still count. One that was closed took nothing with it. */
const livePulls = (task: Task, pulls: Map<string, PullCard>) =>
  task.pulls.map((key) => pulls.get(key)).filter((pull) => pull !== undefined && pull.state !== "closed") as PullCard[];

/** Once there is a pull request, that one says where it stops. */
function ownEndOf(task: Task, pulls: PullCard[]): string | null {
  if (pulls.length === 0) return task.reach === null || task.state === "done" ? null : `この作業だけ ${STEP_NAMES[task.reach]}まで`;
  const own = pulls.filter((pull) => choicesOf(pull).length > 0 && ownRangeOf(pull) !== null);
  if (pulls.length === 1) return own[0] ? ownRangeOf(own[0]) : null;
  return own.map(({ number, reach }) => `#${number} だけ ${STEP_NAMES[reach]}まで`).join("、") || null;
}

function rowOf(task: Task, tasks: Task[], pulls: Map<string, PullCard>, running: Subagent[], now: number): Row {
  const waits = waitsOf(task, now);
  const subagents = running.filter((one) => one.task === task.id);
  const hasStarted = (one: Task) => one.state === "done" || one.state === "running" || livePulls(one, pulls).length > 0;
  const needed = tasks.filter(({ id, state }) => task.after.includes(id) && state !== "done");
  const mark = (): TaskMark => {
    if (subagents.length > 0) return "subagent";
    if (task.state === "running") return "working";
    if (task.state === "waiting") return "asking";
    if (hasStarted(task)) return "done";
    return needed.every(hasStarted) && !waits?.length ? "next" : "later";
  };
  const text = () => {
    if (task.state === "done") return task.tickets.join("、");
    if (task.is_called) return "番が来た。まもなく始まる";
    if (task.state === "stopped" && task.ahead !== null) return `枠を待っている（前に ${task.ahead} 件）`;
    if (task.state === "stopped" && needed.length > 0) return needed.length === 1 ? `「${needed[0]?.title}」が終わると始まる` : `ほかの作業 ${needed.length} 件が終わると始まる`;
    if (waits) return waitText(waits);
    return task.note || task.tickets.join("、");
  };
  return { task, mark: mark(), subagents, waits, own: ownEndOf(task, livePulls(task, pulls)), text: text() };
}

/** Tasks that share a pull request are together, also if they share it only through another task. */
function groupsOf(rows: Row[], pulls: Map<string, PullCard>, questions: Question[]): Group[] {
  const groups: { rows: Row[]; keys: Set<string> }[] = [];
  for (const row of rows) {
    const keys = new Set(livePulls(row.task, pulls).map(keyOf));
    const joined = groups.filter((group) => [...keys].some((key) => group.keys.has(key)));
    const merged = { rows: [...joined.flatMap((group) => group.rows), row], keys: new Set([...joined.flatMap((group) => [...group.keys]), ...keys]) };
    groups.splice(0, groups.length, ...groups.filter((group) => !joined.includes(group)), merged);
  }
  const linked = new Set(groups.flatMap(({ keys }) => [...keys]));
  const stopsOf = (keys: Iterable<string>) => [...keys].map((key) => stopOf(pulls.get(key) as PullCard, questions));
  // Older pull requests have no tasks, and their page lists them. Here they count while they move.
  const alone = stopsOf([...pulls.keys()].filter((key) => !linked.has(key))).filter(({ state }) => state !== "ended");
  return [
    // The first task stays the first one when others join, so the key does not change on each update.
    ...groups.map(({ rows, keys }) => ({ key: `task:${rows[0]?.task.id}`, rows, stops: stopsOf(keys) })),
    ...alone.map((stop) => ({ key: keyOf(stop.pull), rows: [], stops: [stop] })),
  ];
}

const isSettled = ({ rows, stops }: Group) => rows.every(({ task, mark }) => task.state === "done" && mark === "done") && stops.every(({ state }) => state === "ended");

function rank(group: Group): number {
  if (isSettled(group)) return 3;
  if (group.stops.some(({ state }) => state !== "ended") || group.rows.some(({ mark }) => ["subagent", "working", "asking"].includes(mark))) return 0;
  return group.rows.some(({ mark }) => mark === "next") ? 1 : 2;
}

const settledAt = ({ rows, stops }: Group) => Math.max(...rows.map(({ task }) => task.updated_at), ...stops.map(({ pull }) => pull.doing_at ?? 0));

/** The places that all builds share. `name` tells whose they are. */
function baysOf(works: WorkCard[], build: WorkCard, limit: number): Bay[] {
  const builds = works.filter(({ about }) => about.kind === "build");
  const nameOf = ({ name, about }: WorkCard) => works.find(({ id }) => id === about.project)?.name ?? name;
  const taken = builds.flatMap((work) =>
    work.about.tasks
      .filter((task) => task.state === "running" || task.is_called)
      .map((task): Bay => ({ kind: work.id !== build.id ? "other" : task.is_called ? "called" : "own", name: nameOf(work) })),
  );
  const free = Array.from({ length: Math.max(0, limit - taken.length) }, (): Bay => ({ kind: "free", name: "" }));
  const order = (bay: Bay) => ["own", "called", "other", "free"].indexOf(bay.kind);
  return [...taken, ...free].sort((left, right) => order(left) - order(right));
}

function headlineOf(build: WorkCard, rows: Row[]): string {
  const { session } = build;
  const next = rows.filter(({ mark }) => mark === "next").length;
  const running = session?.subagents ?? null;
  const now = () => {
    if (running !== null && running.length > 0) return `${running.length} 体が作業中`;
    if (session && running === null && (rows.some(({ mark }) => mark === "working") || !session.is_idle)) return "作業中（数は分からない）";
    if (session && !session.is_idle && !session.is_unresponsive && !session.limit && !session.trust_folder) return "まとめ役が対応中";
    return "いま動いているエージェントはいない";
  };
  return next > 0 ? `${now()}、次に ${next} 件` : now();
}

/** What the map shows. Null without tasks. */
export function routeOf({ build, works, questions, limit, now }: { build: WorkCard; works: WorkCard[]; questions: Question[]; limit: number; now: number }): Route | null {
  const { tasks } = build.about;
  if (tasks.length === 0) return null;
  const pulls = new Map(build.pulls.map((pull) => [keyOf(pull), pull]));
  const running = build.session?.subagents ?? [];
  const rows = tasks.map((task) => rowOf(task, tasks, pulls, running, now));
  const groups = groupsOf(rows, pulls, questions).sort((left, right) => rank(left) - rank(right));
  const settled = groups.filter(isSettled).sort((left, right) => settledAt(right) - settledAt(left));
  // On a busy day, those that ended would bury the ones that move.
  const fresh = settled.filter((group) => now - settledAt(group) < FRESH_MS).slice(0, FRESH_SHOWN);
  const waiting = tasks.filter(({ ahead, is_called }) => ahead !== null && !is_called).map(({ ahead }) => ahead ?? 0);
  const ahead = waiting.length > 0 ? Math.min(...waiting) : null;
  const moving = groups.flatMap(({ stops }) => stops).filter(({ state }) => state !== "ended");
  const watched = moving.length === 1 && moving[0]?.state === "moving" ? moving[0] : null;
  const { session } = build;
  const state = session?.trust_folder ? "asking" : session?.is_unresponsive ? "silent" : session?.is_idle || session?.limit ? "idle" : "busy";
  return {
    groups: [...groups.filter((group) => !isSettled(group)), ...fresh],
    folded: settled.slice(fresh.length),
    headline: headlineOf(build, rows),
    bays: baysOf(works, build, limit),
    line: ahead === null ? null : ahead === 0 ? "先頭で待っている" : `前に ${ahead} 件`,
    // While it answers, nobody knows what about.
    boss: session && { state, at: state === "idle" && watched && !session.limit ? keyOf(watched.pull) : null },
    others: running.filter((one) => !tasks.some(({ id }) => id === one.task)).length,
  };
}

/** The tickets of a project that no task and no pull request has, and that are not done. */
export function ticketsWithoutTask(work: WorkCard, build: WorkCard): string[] {
  const { tickets, ticket_copies } = work.about;
  const ended = ticket_copies.filter(({ state_type }) => ENDED.includes(state_type)).map(({ key }) => key);
  const taken = [work, build].flatMap(({ about, pulls }) => [...about.tasks.flatMap((task) => task.tickets), ...pulls.map(({ ticket }) => ticket)]);
  return [...new Set([...tickets, ...ticket_copies.map(({ key }) => key)])].filter((key) => !ended.includes(key) && !taken.includes(key));
}

/** The places of the steps from left to right, and the start of each line. */
export const placesIn = (width: number) => ({ start: 10, sleep: Math.max(14, width * 0.05), task: width * 0.17, pull: width * 0.42, merge: width * 0.6, dev: width * 0.76, qa: width * 0.92 });

/** A title of one line, and one line below it. */
const ROW_HEIGHT = 42;
/** Leaves room between the words below a line and the face on the next line. */
const LABELED_HEIGHT = 46;
/** Above and below the text of a row, together. */
const ROW_PADDING = 4;

export type Heights = { height: number; rows: { height: number; middle: number }[]; stops: number[] };

/** `texts` has the heights of the titles with what is below them. Spreads the pull requests over the height of the rows. */
export function heightsOf({ rows, stops }: Group, texts: number[]): Heights {
  const needed = (rows.length > 0 ? rows : [null]).map((row, index) => {
    const isLabeled = row?.mark === "working" || row?.mark === "asking";
    return Math.max(isLabeled ? LABELED_HEIGHT : ROW_HEIGHT, (texts[index] ?? 0) + ROW_PADDING);
  });
  const own = needed.reduce((sum, height) => sum + height, 0);
  // The number of a single one goes into the gap below the group.
  const height = Math.max(own, stops.length > 1 ? stops.length * LABELED_HEIGHT : 0);
  const more = (height - own) / needed.length;
  let top = 0;
  const placed = needed.map((one) => {
    const row = { height: one + more, middle: top + (one + more) / 2 };
    top += row.height;
    return row;
  });
  return { height, rows: placed, stops: stops.map((_, index) => ((index + 0.5) * height) / stops.length) };
}
