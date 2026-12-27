import { type ReactNode, useEffect, useState } from "react";
import { isInApp, send } from "./bridge";
import type { PullCard } from "./generated/PullCard";
import type { Step } from "./generated/Step";
import type { WorkCard } from "./generated/WorkCard";
import { changeable, isAtEnd, isWithin, STEP_NAMES, STEPS } from "./labels";
import { nearest } from "./pullRows";

type OnError = (reason: string | null) => void;

function useReach(onError: OnError) {
  const [isSending, setIsSending] = useState(false);
  const change = async (reaches: { pull: PullCard; reach: Step }[], build?: { id: number; reach: Step }) => {
    setIsSending(true);
    onError(await sendReaches(reaches, build));
    setIsSending(false);
  };
  return { isSending, change };
}

/** Returns the reason when that fails. Then none of them has changed. */
export const sendReaches = (reaches: { pull: PullCard; reach: Step }[], build?: { id: number; reach: Step }) =>
  send({ action: "reach", body: { pulls: reaches.map(({ pull: { repo, number }, reach }) => ({ repo, number, reach })), ...(build && { build }) } });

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
                onClick={() => !isEnd && change([{ pull, reach: step }])}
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
  const [wish, setWish] = useState<{ from: Step | null; to: Step } | null>(null);
  useEffect(() => {
    if (wish && wish.from !== reach) setWish(null);
  }, [wish, reach]);
  // Finished work makes no more pull requests.
  if (reach === null || isAtEnd(build, [])) return null;
  if (!isInApp()) return <p className="muted">これから作る PR は、{STEP_NAMES[reach]}まで自動で進む</p>;
  const pick = async (to: Step) => {
    setWish({ from: reach, to });
    const reason = await sendReaches([], { id: build.id, reach: to });
    if (reason !== null) setWish(null);
    onError(reason);
  };
  return (
    <div className="reach-all">
      <span>これから作る PR を自動で進める範囲</span>
      {/* Until the news about the change arrives. */}
      <Segments name="これから作る PR を自動で進める範囲" options={reachOptions(STEPS)} value={wish?.from === reach ? wish.to : reach} onPick={pick} />
      {children(wish?.from === reach ? wish.to : reach)}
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
  const pick = (wish: Step) => !isSending && change(targets.map((pull) => ({ pull, reach: nearest(pull, wish) })));
  return (
    <div className="reach-all">
      <span>まとめて変える</span>
      <Segments name="自動で進む範囲をまとめて変える" options={reachOptions(STEPS.filter((step) => isWithin(step, last)))} value={reach ?? null} onPick={pick} />
      {reach === undefined && <span>いまは PR ごとに違う</span>}
    </div>
  );
}
