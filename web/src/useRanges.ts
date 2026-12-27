import { useEffect, useRef, useState } from "react";
import type { PullCard } from "./generated/PullCard";
import type { Step } from "./generated/Step";
import { canReturn, type GroupKind, keyOf } from "./pullRows";
import { sendReaches } from "./ReachPicker";

/** Only until the pull request itself goes on, because the page can stay open for days. */
type Held = Pick<PullCard, "done" | "state"> & { kind: GroupKind };
type Change = { pull: PullCard; reach: Step };
/** What the page says about the last change, and what takes it back. */
type Said = { from: ReadonlyMap<string, Step>; reach: Step; /** Null for the change of many. */ row: string | null };

export type Ranges = {
  /** As they will be, until the news about the change arrives. */
  pulls: PullCard[];
  said: Said | null;
  /** Those that can still go back. */
  returning: Change[];
  /** The group in which a row stays whose range the user has changed, so that nothing moves under the pointer. */
  heldIn: (pull: PullCard) => GroupKind | undefined;
  change: (changes: Change[], reach: Step, row: string | null) => void;
  goBack: () => void;
};

export function useRanges(actual: PullCard[], kindOf: (pull: PullCard) => GroupKind | undefined, onError: (reason: string | null) => void): Ranges {
  const [wishes, setWishes] = useState<ReadonlyMap<string, { from: Step; to: Step }>>(new Map());
  const [said, setSaid] = useState<Said | null>(null);
  const [held, setHeld] = useState<ReadonlyMap<string, Held>>(new Map());
  const isSending = useRef(false);
  const pulls = actual.map((pull) => {
    const wish = wishes.get(keyOf(pull));
    return wish && wish.from === pull.reach ? { ...pull, reach: wish.to } : pull;
  });
  useEffect(() => {
    // Once the news is there, a later change by someone else must show.
    const open = [...wishes].filter(([key, { from }]) => actual.some((pull) => keyOf(pull) === key && pull.reach === from));
    if (open.length < wishes.size) setWishes(new Map(open));
  }, [actual, wishes]);
  const run = async (changes: Change[], next: Said | null) => {
    const real = changes.filter(({ pull, reach }) => pull.reach !== reach);
    // Not by disabling the buttons, which would lose the focus.
    if (real.length === 0 || isSending.current) return;
    isSending.current = true;
    const keys = real.map(({ pull }) => keyOf(pull));
    const actualOf = (key: string) => actual.find((pull) => keyOf(pull) === key)?.reach;
    setHeld((before) => new Map([...before, ...real.flatMap(({ pull }) => {
      const kind = kindOf(pull);
      return kind ? [[keyOf(pull), { kind, done: pull.done, state: pull.state }] as const] : [];
    })]));
    setWishes((before) => new Map([...before, ...real.map(({ pull, reach }) => [keyOf(pull), { from: actualOf(keyOf(pull)) ?? pull.reach, to: reach }] as const)]));
    setSaid(next);
    const reason = await sendReaches(real);
    if (reason !== null) {
      setWishes((before) => new Map([...before].filter(([key]) => !keys.includes(key))));
      setSaid(null);
    }
    onError(reason);
    isSending.current = false;
  };
  const returning = said === null ? [] : pulls.flatMap((pull) => {
    const reach = said.from.get(keyOf(pull));
    return reach !== undefined && canReturn(pull, reach) ? [{ pull, reach }] : [];
  });
  return {
    pulls,
    said,
    returning,
    heldIn: (pull) => {
      const one = held.get(keyOf(pull));
      return one && one.done === pull.done && one.state === pull.state ? one.kind : undefined;
    },
    change: (changes, reach, row) => {
      const real = changes.filter(({ pull, reach }) => pull.reach !== reach);
      run(real, { from: new Map(real.map(({ pull }) => [keyOf(pull), pull.reach])), reach, row });
    },
    goBack: () => run(returning, null),
  };
}
