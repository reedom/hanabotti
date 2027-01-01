import { type ReactNode, useEffect, useState } from "react";
import { isInApp, send } from "./bridge";
import type { PullCard } from "./generated/PullCard";
import type { ReachBy } from "./generated/ReachBy";
import type { Step } from "./generated/Step";
import type { Task } from "./generated/Task";
import type { WorkCard } from "./generated/WorkCard";
import { changeable, isAtEnd, isWithin, STEP_NAMES, STEPS } from "./labels";
import { nearest } from "./pullRows";

type OnError = (reason: string | null) => void;

/** What the user wants for a pull request. `isSame` leaves it to the service how far the rest goes. */
export type ReachWish = { pull: PullCard; reach: Step; by: ReachBy; isSame?: boolean; /** Part of a change of many, which leaves alone what has a reach of its own. */ isShared?: boolean };
type More = { build?: { id: number; reach: Step }; task?: { id: number; reach: Step | null }; first?: Step; work?: { id: number; reach: Step | null } };

function useReach(onError: OnError) {
  const [isSending, setIsSending] = useState(false);
  const change = async (wishes: ReachWish[]) => {
    setIsSending(true);
    onError(await sendReaches(wishes));
    setIsSending(false);
  };
  return { isSending, change };
}

/** Returns the reason when that fails. Then none of the pull requests has changed. */
export const sendReaches = (wishes: ReachWish[], more: More = {}) => {
  const pulls = wishes.map(({ pull: { repo, number }, reach, by, isSame = false, isShared = false }) => ({ repo, number, reach: isSame ? null : reach, by, is_shared: isShared }));
  return send({ action: "reach", body: { pulls, ...more } });
};

/** What the user has chosen, until the news about it arrives. */
export function useWish<T>(actual: T, sendWish: (to: T) => Promise<string | null>, onError: OnError): [T, (to: T) => void] {
  const [wish, setWish] = useState<{ from: T; to: T } | null>(null);
  useEffect(() => {
    if (wish && wish.from !== actual) setWish(null);
  }, [wish, actual]);
  const pick = async (to: T) => {
    setWish({ from: actual, to });
    const reason = await sendWish(to);
    if (reason !== null) setWish(null);
    onError(reason);
  };
  return [wish?.from === actual ? wish.to : actual, pick];
}

/** Buttons side by side, of which one is chosen. `value` is null when there is no common one. */
export function Segments<T extends string>({ name, options, value, onPick }: { name: string; options: { value: T; text: string }[]; value: T | null; onPick: (value: T) => void }) {
  return (
    <span className="segments" role="group" aria-label={name}>
      {options.map((option) => (
        <button key={option.value} type="button" aria-pressed={option.value === value} onClick={() => option.value !== value && onPick(option.value)}>
          {option.text}
        </button>
      ))}
    </span>
  );
}

export const reachOptions = (steps: Step[]) => steps.map((step) => ({ value: step, text: `${STEP_NAMES[step]}まで` }));

const SAME = { value: "same" as const, text: "全体と同じ" };

/** For one pull request or task among others. */
export const ownOptions = (steps: Step[]) => [SAME, ...reachOptions(steps)];

function place(step: Step, pull: PullCard): "done" | "ahead" | "beyond" {
  if (isWithin(step, pull.done)) return "done";
  return isWithin(step, pull.reach) ? "ahead" : "beyond";
}

const PLACES = { done: "済み", ahead: "自動で進む", beyond: "自動では進まない" };

/** The steps of a pull request, and how far it goes without the user. */
export function ReachPicker({ pull, onError }: { pull: PullCard; onError: OnError }) {
  const { isSending, change } = useReach(onError);
  const steps = STEPS.filter((step) => isWithin(step, pull.last));
  return (
    <ol className="steps" aria-label="自動で進む範囲">
      {steps.map((step) => {
        const where = place(step, pull);
        const isEnd = step === pull.reach;
        const text = (
          <>
            {where === "done" && <span aria-hidden="true">✓ </span>}
            {STEP_NAMES[step]}
            {isEnd && "まで"}
            <span className="hidden">（{PLACES[where]}）</span>
          </>
        );
        // A step that is done cannot be taken back. The last one that is done is still a place to stop.
        const canChoose = isInApp() && pull.state !== "closed" && isWithin(pull.done, step);
        return (
          <li key={step} data-place={where}>
            {canChoose ? (
              <button
                type="button"
                aria-pressed={isEnd}
                disabled={isSending}
                title={isEnd ? "ここまで自動で進む" : `${STEP_NAMES[step]}まで自動で進める`}
                onClick={() => !isEnd && change([{ pull, reach: step, by: "user" }])}
              >
                {text}
              </button>
            ) : (
              <span>{text}</span>
            )}
          </li>
        );
      })}
    </ol>
  );
}

/** How far the pull requests go that a build makes from now on. `children` stand beside the buttons, and get the chosen step. */
export function ReachOfLater({ build, onError, children }: { build: WorkCard; onError: OnError; children: (reach: Step) => ReactNode }) {
  const { reach } = build.about;
  const [shown, pick] = useWish(reach, async (to) => (to === null ? null : sendReaches([], { build: { id: build.id, reach: to } })), onError);
  // Finished work makes no more pull requests.
  if (reach === null || shown === null || isAtEnd(build, [])) return null;
  if (!isInApp()) return <p className="muted">これから作る PR は、{STEP_NAMES[reach]}まで自動で進む</p>;
  return (
    <div className="reach-all">
      <span>これから作る PR を自動で進める範囲</span>
      <Segments name="これから作る PR を自動で進める範囲" options={reachOptions(STEPS)} value={shown} onPick={pick} />
      {children(shown)}
    </div>
  );
}

/** How far the works go that begin from now on without a question to the user. */
export function FirstReach({ reach, onError }: { reach: Step; onError: OnError }) {
  const [shown, pick] = useWish(reach, (first) => sendReaches([], { first }), onError);
  const name = "新しく始まる実装を自動で進める範囲";
  if (!isInApp()) return <p className="muted">{name}: {STEP_NAMES[reach]}まで</p>;
  return (
    <div className="reach-all">
      <span>{name}</span>
      <Segments name={name} options={reachOptions(STEPS)} value={shown} onPick={pick} />
    </div>
  );
}

/** How far the pull request goes that a task will go into. */
export function ReachOfTask({ task, all, onError }: { task: Task; all: Step; onError: OnError }) {
  const [shown, pick] = useWish(task.reach, (to) => sendReaches([], { task: { id: task.id, reach: to } }), onError);
  if (!isInApp()) return <p>この作業の PR は、{STEP_NAMES[task.reach ?? all]}まで自動で進む{task.reach === null && "（全体と同じ）"}</p>;
  return (
    <div className="pull-range">
      <span>この作業の PR を自動で進める範囲</span>{" "}
      <Segments name="この作業の PR を自動で進める範囲" options={ownOptions(STEPS)} value={shown ?? "same"} onPick={(to) => pick(to === "same" ? null : to)} />
    </div>
  );
}

/** Changes all pull requests of a work at once. */
export function ReachOfAll({ pulls, onError }: { pulls: PullCard[]; onError: OnError }) {
  const { pulls: targets, last } = changeable(pulls);
  const { isSending, change } = useReach(onError);
  if (!isInApp() || targets.length < 2) return null;
  const reaches = new Set(targets.map((pull) => pull.reach));
  const [reach] = reaches.size === 1 ? reaches : [];
  const pick = (wish: Step) => !isSending && change(targets.map((pull) => ({ pull, reach: nearest(pull, wish), by: "work" })));
  return (
    <div className="reach-all">
      <span>まとめて変える</span>
      <Segments name="自動で進む範囲をまとめて変える" options={reachOptions(STEPS.filter((step) => isWithin(step, last)))} value={reach ?? null} onPick={pick} />
      {reach === undefined && <span>いまは PR ごとに違う</span>}
    </div>
  );
}
