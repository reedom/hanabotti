import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Step } from "./generated/Step";
import type { StepResult } from "./generated/StepResult";
import { endOf, isStopped, isWithin, mergeNote, pullLabels, STEP_NAMES, STEPS } from "./labels";
import { stopOf } from "./route";

export const keyOf = ({ repo, number }: Pick<PullCard, "repo" | "number">) => `${repo}#${number}`;

export type GroupKind = "going" | "today" | "yesterday" | "earlier";

/** Merged, but not at the end of its range, or something is broken. One that is open always goes on. */
export function isGoing(pull: PullCard): boolean {
  if (pull.state === "closed") return false;
  return pull.state === "open" || pull.left === null || pull.results.some(({ is_ok }) => !is_ok);
}

/** When it came to its end. Null if nobody wrote that down. */
export function endedAt(pull: PullCard): number | null {
  const times = [pull.ended_at, ...pull.results.map(({ at }) => at)].filter((at) => at !== null);
  return times.length === 0 ? null : Math.max(...times);
}

function groupOf(pull: PullCard, now: number): GroupKind {
  if (isGoing(pull)) return "going";
  const at = endedAt(pull);
  if (at === null) return "earlier";
  const yesterday = new Date(now);
  yesterday.setDate(yesterday.getDate() - 1);
  const day = new Date(at).toDateString();
  if (day === new Date(now).toDateString()) return "today";
  return day === yesterday.toDateString() ? "yesterday" : "earlier";
}

/**
 * The newest first. The going ones are in the order of their registration, because a row that moves with each piece of
 * news would be pressed by mistake. `heldIn` says where a row stays although its range has changed.
 */
export function groupsOf(pulls: PullCard[], heldIn: (pull: PullCard) => GroupKind | undefined, now: number): { kind: GroupKind; pulls: PullCard[] }[] {
  const kinds = new Map(pulls.map((pull) => [pull, heldIn(pull) ?? groupOf(pull, now)]));
  const newest = pulls.toSorted((left, right) => right.added - left.added);
  const ended = newest.toSorted((left, right) => (endedAt(right) ?? 0) - (endedAt(left) ?? 0));
  return (["going", "today", "yesterday", "earlier"] as const)
    .map((kind) => ({ kind, pulls: (kind === "going" ? newest : ended).filter((pull) => kinds.get(pull) === kind) }))
    .filter((group) => group.pulls.length > 0);
}

/** Broken, or something was left unchecked. */
export const isDoubtful = ({ results }: PullCard) => results.some(({ is_ok, unchecked }) => !is_ok || unchecked !== null);

/** Every word has to be in the title or the number. */
export function isFound({ title, number }: PullCard, words: string): boolean {
  const text = `#${number} ${title}`.toLowerCase();
  return words.toLowerCase().split(/\s+/).every((word) => text.includes(word));
}

export type MarkKind = "ok" | "part" | "none" | "bad" | "run" | "wait";
export type Mark = { step: Step; kind: MarkKind; result: StepResult | null; /** For a screen reader. */ name: string };

const RESULT_WORDS = { ok: "問題なし", part: "問題なし。確かめていない点がある", none: "環境では確かめていない", bad: "不具合" };

const kindOf = ({ is_ok, is_checked, unchecked }: StepResult) => (!is_ok ? "bad" : !is_checked ? "none" : unchecked !== null ? "part" : "ok");

export function wordsOf(result: StepResult): string {
  return RESULT_WORDS[kindOf(result)];
}

/** One for each step that the pull request has. */
export function marksOf(pull: PullCard, questions: Question[]): Mark[] {
  const stop = stopOf(pull, questions);
  return STEPS.filter((step) => isWithin(step, pull.last) || isWithin(step, pull.done)).map((step) => {
    const result = pull.results.find((one) => one.step === step) ?? null;
    if (result) return { step, kind: kindOf(result), result, name: `${STEP_NAMES[step]}: ${wordsOf(result)}` };
    if (isWithin(step, pull.done)) return { step, kind: "ok", result, name: `${STEP_NAMES[step]}: 済み` };
    if (stop.state === "moving" && stop.at === step) return { step, kind: "run", result, name: `${STEP_NAMES[step]}: いま進んでいる` };
    return { step, kind: "wait", result, name: `${STEP_NAMES[step]}: まだ` };
  });
}

/** Where the user can make it stop. A step that is done cannot be taken back, but the last one is still a place to stop. */
export const choicesOf = (pull: PullCard): Step[] =>
  pull.state === "closed" || pull.done === pull.last ? [] : STEPS.filter((step) => isWithin(pull.done, step) && isWithin(step, pull.last));

/** The step that is as near to the wish as this pull request can go. */
export function nearest(pull: PullCard, wish: Step): Step {
  const choices = choicesOf(pull);
  if (choices.length === 0) return pull.reach;
  return choices.findLast((step) => isWithin(step, wish)) ?? (choices[0] as Step);
}

export type RangeLimit = { why: string; /** The files that cause it. */ paths: string[]; next: string | null };

/** The files that the user can allow for this pull request alone, or null. `added` came after others were allowed. */
export function outsideOf(pull: PullCard): { paths: string[]; added: string[] } | null {
  return pull.state === "open" && pull.checked_at !== null && pull.last_reason?.kind === "outside" ? pull.last_reason : null;
}

/** Whether the user let it go on in spite of its files, and nothing has come since. */
export const isAllowed = (pull: PullCard) => pull.state === "open" && pull.allowed_paths.length > 0 && !outsideOf(pull);

/** Why the buttons do not reach every step, or are not there at all, and what the user can do. Null when nothing is in the way. */
export function limitOf(pull: PullCard): RangeLimit | null {
  if (pull.state !== "open" || pull.checked_at === null || pull.last === "qa") return null;
  const reason = pull.last_reason;
  const settings = (name: string) => `設定ファイルの [repositories."${pull.repo}"] にある ${name}`;
  const byHand = "GitHub で自分でマージする";
  const limit = (why: string, next: string | null, paths: string[] = []) => ({ why, paths, next });
  switch (reason?.kind) {
    case "outside":
      return limit(
        reason.added.length > 0 ? "進められるようにした後に、自動でマージしてよいフォルダの外のファイルが増えたので、PR 作成までに戻した" : "自動でマージしてよいフォルダの外を変えているので、PR 作成までで止まる",
        `進めるには、アプリの画面でこの PR だけ進められるようにするか、${byHand}か、${settings("safe_paths")} にフォルダを足して、サービスを起動し直す`,
        reason.added.length > 0 ? reason.added : reason.paths,
      );
    case "settings":
      return limit(`このリポジトリは、設定で${STEP_NAMES[pull.last]}までと決めてある`, `進めるには、${pull.last === "pull" ? `${byHand}か、` : ""}${settings("last")} を直して、サービスを起動し直す`);
    case "renamed":
      return limit("名前を変えたファイルの元の場所が分からず、自動でマージしてよいフォルダの中だけの変更か確かめられないので、PR 作成までで止まる", `進めるには、${byHand}`);
    case "too_many":
      return limit("変更したファイルが多く、自動でマージしてよいフォルダの中だけの変更か確かめられないので、PR 作成までで止まる", `進めるには、${byHand}`);
    case "unread":
      return limit("変更したファイルをまだ読めていないので、範囲を選べない", `読めると選べるようになる。待たずに進めるなら、${byHand}`);
    // Until the next look at GitHub after an update of hanabotti.
    case undefined:
      return limit(`自動では${STEP_NAMES[pull.last]}までしか進まない`, null);
  }
}

/** Those that a change of many leaves where they are, because they cannot go on. */
export const heldByLimit = (pulls: PullCard[], wish: Step) =>
  pulls.filter((pull) => pull.reach_by === "work" && limitOf(pull) !== null && !isWithin(wish, pull.last) && nearest(pull, wish) === pull.reach);

/** What the row says about a range that a change of many leaves alone. */
export const ownRangeOf = (pull: PullCard) => (pull.reach_by === "work" ? null : `この PR だけ ${STEP_NAMES[pull.reach]}まで`);

/** What the buttons for it show as chosen. A pull request does not follow a later change for all, so it can go another way
 * than the rest although nobody chose that for it. Then none is chosen, and each of them can be pressed. */
export function chosenRangeOf(pull: PullCard, all: Step | null): Step | "same" | null {
  if (all === null || pull.reach_by !== "work") return pull.reach;
  return pull.reach === nearest(pull, all) ? "same" : null;
}

/** How far one that has stopped can go from here, or null when nothing lets it. */
export function furtherOf(pull: PullCard): Step | null {
  const furthest = nearest(pull, "qa");
  return isStopped(pull) && !isWithin(furthest, pull.done) ? furthest : null;
}

/** Whether it has not gone further than where it was to stop before. */
export const canReturn = (pull: PullCard, before: Step) => choicesOf(pull).some((step) => step === before);

/** What the second line says after what waits for the user or is broken. The most urgent comes first. */
export function notesOf(pull: PullCard, clock: (at: number) => string): string[] {
  const isOpen = pull.state === "open";
  const states = isOpen ? pullLabels(pull).filter(({ tone }) => tone !== "bad").map(({ text }) => text) : [];
  // The page shows it like any other state, because nothing is broken.
  if (isOpen && pull.review === "CHANGES_REQUESTED") states.push("レビューで修正の依頼");
  return [
    ...states,
    isOpen && endOf(pull)?.text,
    pull.doing,
    mergeNote(pull),
    isOpen && pull.after.length > 0 && `先に ${pull.after.join("、")} をマージする`,
    pull.wake_at !== null && `${pull.state === "merged" ? "環境への反映待ち。" : ""}エージェントが ${clock(pull.wake_at)} にもう一度見る`,
  ].filter((note) => typeof note === "string" && note !== "") as string[];
}

/** What is broken, in the order of the steps. */
export function troublesOf(pull: PullCard): string[] {
  const labels = pull.state === "open" ? pullLabels(pull).filter(({ text, tone }) => tone === "bad" && text !== "レビューで修正の依頼") : [];
  const broken = pull.results.filter(({ is_ok }) => !is_ok).map(({ step }) => `${step === "qa" ? "QA" : step} で不具合`);
  return [...labels.map(({ text }) => text), ...broken];
}
