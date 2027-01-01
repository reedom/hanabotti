import type { Block } from "./generated/Block";
import type { Left } from "./generated/Left";
import type { LimitWait } from "./generated/LimitWait";
import type { PullCard } from "./generated/PullCard";
import type { PullKey } from "./generated/PullKey";
import type { Question } from "./generated/Question";
import type { Step } from "./generated/Step";
import type { WorkCard } from "./generated/WorkCard";
import type { WorkKind } from "./generated/WorkKind";

export type Tone = "bad" | "good" | "running" | "quiet";
export type Label = { text: string; tone: Tone };

/** Nobody sees a tab of tmux until they attach to it, which the button explains. Empty where the app shows its tabs. */
export const reachTab = (terminal: string) => (terminal === "tmux" ? "「tmux で開く」を押し、" : "");

const REVIEWS: Record<string, Label> = {
  APPROVED: { text: "レビュー承認済み", tone: "good" },
  CHANGES_REQUESTED: { text: "レビューで修正の依頼", tone: "bad" },
  REVIEW_REQUIRED: { text: "レビュー待ち", tone: "quiet" },
};

const count = (pull: PullCard, state: string) => pull.checks.filter((check) => check.state === state).length;

function ciLabel(pull: PullCard): Label | null {
  const failed = count(pull, "failed");
  const running = count(pull, "running");
  if (failed > 0) {
    return { text: `CI 失敗 ${failed}${running > 0 ? `・残り ${running} は実行中` : ""}`, tone: "bad" };
  }
  if (running > 0) return { text: `CI 実行中 ${pull.checks.length - running}/${pull.checks.length}`, tone: "running" };
  if (pull.checks.length > 0) return { text: "CI すべて通過", tone: "good" };
  if (pull.is_without_ci) return { text: "CI なし", tone: "quiet" };
  // GitHub starts no checks for a pull request with conflicts.
  return pull.is_conflicting ? null : { text: "CI の開始待ち", tone: "quiet" };
}

export function pullLabels(pull: PullCard): Label[] {
  if (pull.state === "merged") return [{ text: "マージ済み", tone: "good" }];
  if (pull.state === "closed") return [{ text: "クローズ", tone: "quiet" }];
  if (pull.checked_at === null) return [{ text: "GitHub から取得中", tone: "quiet" }];
  const conflict: Label | null = pull.is_conflicting ? { text: "main と衝突", tone: "bad" } : null;
  const review = pull.review === null ? undefined : REVIEWS[pull.review];
  return [ciLabel(pull), conflict, review].filter((label) => label != null);
}

export const isFailing = (pull: PullCard) => pull.state === "open" && (count(pull, "failed") > 0 || pull.is_conflicting);

/** In order. */
export const STEPS: Step[] = ["pull", "merge", "dev", "qa"];
export const STEP_NAMES: Record<Step, string> = { pull: "PR 作成", merge: "マージ", dev: "dev 確認", qa: "QA 確認" };

export const isWithin = (step: Step, end: Step) => STEPS.indexOf(step) <= STEPS.indexOf(end);

/** A work that belongs to no project. */
export const isSingle = ({ about }: WorkCard) => about.kind === "single" || (about.kind === "build" && about.project === null);

/** A project ends when somebody removes it. A work has no task or pull request yet either when its agent could not begin. */
export const isFinished = (work: WorkCard, questions: Question[]) =>
  isSingle(work) && !work.session?.trust_folder && !work.session?.start_trouble && isAtEnd(work, questions);

/** Every pull request went as far as its range, and no other task is left. */
export const isAtEnd = (work: WorkCard, questions: Question[]) =>
  !work.about.is_unfinished &&
  !questions.some((question) => question.state === "open" && question.work === work.id) &&
  work.pulls.every(
    (pull) =>
      pull.state === "closed" ||
      (pull.state === "merged" && isWithin(pull.reach, pull.done)),
  );

const END_NAMES: Record<Step, string> = { pull: "作成", merge: "マージ", dev: "dev の確認", qa: "QA の確認" };
const LEFT_NAMES: Record<Left, string> = { review: "レビュー", merge: "マージ", dev: "dev の確認", qa: "QA の確認" };

const leftNote = (left: Left[]) => (left.length === 0 ? null : `まだしていないこと: ${left.map((one) => LEFT_NAMES[one]).join("、")}`);

const isUnseen = (pull: PullCard, step: Step) => pull.results.some((result) => result.step === step && !result.is_checked);

const ENVIRONMENTS: Partial<Record<Step, string>> = { dev: "dev", qa: "QA" };

/** Nothing moves it until the user lets it go further. While a wider range is on its way, `left` is still the old one. */
export const hasEnded = (pull: PullCard) => pull.left !== null && (isWithin(pull.reach, pull.done) || isWithin(pull.last, pull.done));

/** Whether it has steps left after its range. An open one always has, because somebody has to merge it. */
export const isStopped = (pull: PullCard, done: Step = pull.done) =>
  pull.state === "open" ? hasEnded(pull) : pull.state === "merged" && isWithin(pull.reach, done) && !isWithin(pull.last, done);

/** How far it went. Without a look at the environment, the check itself did not take place. */
export function endText(pull: PullCard, done: Step = pull.done): string {
  if (isStopped(pull, done)) return `${STEP_NAMES[done]}までで止まっている${isUnseen(pull, done) ? "（環境では確かめていない）" : ""}`;
  if (done === "pull") return "PR の作成まで完了";
  return isUnseen(pull, done) ? `${ENVIRONMENTS[done]} まで完了（環境では確かめていない）` : `${END_NAMES[done]}まで完了`;
}

const unseenNote = (pulls: PullCard[]) => {
  const steps = STEPS.filter((step) => pulls.some((pull) => isUnseen(pull, step)));
  return steps.length === 0 ? null : `環境では確かめていない段階: ${steps.map((step) => ENVIRONMENTS[step]).join("、")}`;
};

/** What a pull request at the end of its range shows. A failure or a new commit takes it back. */
export function endOf(pull: PullCard): { text: string; note: string | null } | null {
  if (pull.left === null || !hasEnded(pull)) return null;
  return { text: endText(pull), note: leftNote(pull.left) };
}

/** One line for all of them, once every one is at the end of its range. */
export function endOfAll(pulls: PullCard[]): string | null {
  const going = pulls.filter(({ state }) => state !== "closed");
  if (going.length === 0 || !going.every(hasEnded)) return null;
  const stopped = going.filter((pull) => isStopped(pull));
  const steps = new Set((stopped.length > 0 ? stopped : going).map(({ done }) => done));
  const [step] = steps.size === 1 ? steps : [];
  const notes = [unseenNote(going), leftNote((Object.keys(LEFT_NAMES) as Left[]).filter((one) => going.some(({ left }) => left?.includes(one))))];
  const end = step && !going.some((pull) => isUnseen(pull, step)) ? END_NAMES[step] : "それぞれの範囲";
  const stop = `${step ? `${STEP_NAMES[step]}まで` : "それぞれの範囲"}で止まっている`;
  const some = stopped.length < going.length ? `のうち ${stopped.length} 件` : "";
  const text = stopped.length > 0 ? `PR ${going.length} 件${some}が、${stop}` : `PR ${going.length} 件が、${end}まで完了`;
  return [text, ...notes.filter((note) => note !== null)].join("。");
}

// The labels of the pull request, the question or the range already name the other reasons.
const BLOCKS: Partial<Record<Block, string>> = {
  not_own: "ほかの人の PR なので、自動ではマージしない",
  other_base: "main 向けでないので、自動ではマージしない",
  stacked: "stack の PR なので、自動ではマージしない",
  draft: "draft なので、マージしない",
  project: "案件に届いた連絡をエージェントが確認中か、回答待ちの質問があるので、まだマージしない",
  told: "実装のエージェントに届いた連絡を確認中なので、まだマージしない",
  not_ready: "エージェントがマージ前の手順を確認中",
  git_hub: "GitHub がまだマージを許していない",
  stopped: "すべて止めているので、再開するまでマージしない",
  tried: "このコミットのマージは試したので、繰り返さない",
};

/** Why a pull request that may merge does not. */
export function mergeNote(pull: PullCard): string | null {
  if (pull.state !== "open" || !isWithin("merge", pull.reach) || pull.merge_block === null) return null;
  return BLOCKS[pull.merge_block] ?? null;
}

/** The pull requests that can go further at all, and the last step that all of them have. */
export function changeable(pulls: PullCard[]): { pulls: PullCard[]; last: Step } {
  const open = pulls.filter((pull) => pull.state !== "closed" && pull.last !== pull.done && pull.last !== "pull");
  return { pulls: open, last: STEPS.findLast((step) => open.every((pull) => isWithin(step, pull.last))) ?? "pull" };
}

/** `works` are the unfinished ones. */
export function headline(works: WorkCard[], waiting: number): string {
  if (works.length === 0 && waiting === 0) return "進行中の作業はありません";
  const failing = works.flatMap((work) => work.pulls).filter((pull) => pull.state === "open" && count(pull, "failed") > 0);
  const projects = works.filter(({ about }) => about.kind === "project").length;
  const singles = works.filter(isSingle).length;
  const counts = [projects > 0 && `案件 ${projects}`, singles > 0 && `単発の作業 ${singles}`].filter(Boolean);
  const details = [
    waiting > 0 && `回答待ち ${waiting} 件`,
    failing.length > 0 && `CI 失敗 ${failing.length} 件`,
  ].filter(Boolean);
  return [counts.join("、"), details.join("、")].filter(Boolean).join("。");
}

export const pullUrl = (pull: PullKey) => `https://github.com/${pull.repo}/pull/${pull.number}`;

export const linearUrl = (ticket: string, workspace: string | null) =>
  workspace === null ? null : `https://linear.app/${encodeURIComponent(workspace)}/issue/${ticket}`;

export function ago(then: number, now: number): string {
  const minutes = Math.floor((now - then) / 60_000);
  if (minutes < 1) return "たった今";
  if (minutes < 60) return `${minutes}分前`;
  if (minutes < 24 * 60) return `${Math.floor(minutes / 60)}時間前`;
  return `${Math.floor(minutes / (24 * 60))}日前`;
}

/** Leaves out what is the same today. */
export function shortTime(at: number, now: number): string {
  const [date, today] = [new Date(at), new Date(now)];
  const time = date.toLocaleTimeString("ja-JP", { hour: "2-digit", minute: "2-digit" });
  if (date.toDateString() === today.toDateString()) return time;
  const day = `${date.getMonth() + 1}/${date.getDate()}`;
  return `${date.getFullYear() === today.getFullYear() ? day : `${date.getFullYear()}/${day}`} ${time}`;
}

const AGENT_NAMES: Record<WorkKind, string> = { project: "案件のエージェント", build: "実装のエージェント", single: "エージェント", concierge: "総合コンシェルジュ" };
const AGENT_STATES = { busy: "対応中", idle: "待機中", silent: "反応していない", asking: "フォルダの確認待ち", none: "いない" };

/** How the main agent of a work looks, and the words for that. */
export function agentStateOf({ about, session }: Pick<WorkCard, "about" | "session">): { look: keyof typeof AGENT_STATES; text: string } {
  return { look: lookOf(session), text: `${AGENT_NAMES[about.kind]}: ${stateNameOf(session)}` };
}

const lookOf = (session: WorkCard["session"]): keyof typeof AGENT_STATES =>
  !session ? "none" : session.trust_folder ? "asking" : session.is_unresponsive ? "silent" : session.is_idle || session.limit ? "idle" : "busy";

/** Follows the name of an agent. */
export function limitText({ goes_on_at, is_cancelled }: LimitWait, now = Date.now()): string {
  if (goes_on_at !== null) return `Claude の上限で待っている（${shortTime(goes_on_at, now)} に続ける予定）`;
  return `Claude の上限で止まっている${is_cancelled ? "（待つのを取り消した）" : ""}`;
}

/** What the page says about an agent that stands still. `agent` names it. */
export function silenceOf({ session }: Pick<WorkCard, "session">, agent: string): string {
  if (session?.start_trouble) return `${agent}を起動できない: ${session.start_trouble}`;
  return session?.limit ? `${agent}が ${limitText(session.limit)}` : `${agent}が反応していない`;
}

export const stateNameOf = (session: WorkCard["session"]): string =>
  session?.limit && !session.trust_folder ? limitText(session.limit) : AGENT_STATES[lookOf(session)];

/** Why something is not read yet, in words that follow what became of it. Null when nothing keeps it. */
export function unreadNote(session: WorkCard["session"]): string | null {
  if (session?.trust_folder) return "フォルダの確認に答えると読む";
  if (session?.is_unresponsive) return session.limit ? `エージェントが ${limitText(session.limit)}` : "エージェントが反応していない";
  return session?.limit && (session.limit.goes_on_at !== null || session.limit.is_cancelled) ? "Claude の上限が戻ると読む" : null;
}
