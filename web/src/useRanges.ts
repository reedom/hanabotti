import { useEffect, useRef, useState } from "react";
import type { PullCard } from "./generated/PullCard";
import type { ReachBy } from "./generated/ReachBy";
import type { Step } from "./generated/Step";
import { canReturn, type GroupKind, keyOf } from "./pullRows";
import { type ReachWish, sendReaches } from "./ReachPicker";

/** Only until the pull request itself goes on, because the page can stay open for days. */
type Held = Pick<PullCard, "done" | "state"> & { kind: GroupKind };
type Range = Pick<PullCard, "reach" | "reach_by">;
/** What the page says about the last change, and what takes it back. */
type Said = { from: ReadonlyMap<string, Range>; reach: Step; by: ReachBy; /** Null for the change of many. */ row: string | null };

export type Ranges = {
  /** As they will be, until the news about the change arrives. */
  pulls: PullCard[];
  said: Said | null;
  /** Those that can still go back. */
  returning: ReachWish[];
  /** The group in which a row stays whose range the user has changed, so that nothing moves under the pointer. */
  heldIn: (pull: PullCard) => GroupKind | undefined;
  change: (wishes: ReachWish[], reach: Step, row: string | null) => void;
  goBack: () => void;
};

const isSame = (one: Range, other: Range) => one.reach === other.reach && one.reach_by === other.reach_by;
const rangeOf = ({ reach, by }: ReachWish): Range => ({ reach, reach_by: by });
const isNew = (wish: ReachWish) => !isSame(wish.pull, rangeOf(wish));

export function useRanges(actual: PullCard[], kindOf: (pull: PullCard) => GroupKind | undefined, onError: (reason: string | null) => void): Ranges {
  const [wishes, setWishes] = useState<ReadonlyMap<string, { from: Range; to: Range }>>(new Map());
  const [said, setSaid] = useState<Said | null>(null);
  const [held, setHeld] = useState<ReadonlyMap<string, Held>>(new Map());
  const isSending = useRef(false);
  const pulls = actual.map((pull) => {
    const wish = wishes.get(keyOf(pull));
    return wish && isSame(wish.from, pull) ? { ...pull, ...wish.to } : pull;
  });
  useEffect(() => {
    // Once the news is there, a later change by someone else must show.
    const open = [...wishes].filter(([key, { from }]) => actual.some((pull) => keyOf(pull) === key && isSame(pull, from)));
    if (open.length < wishes.size) setWishes(new Map(open));
  }, [actual, wishes]);
  const run = async (wanted: ReachWish[], next: Said | null) => {
    const real = wanted.filter(isNew);
    // Not by disabling the buttons, which would lose the focus.
    if (real.length === 0 || isSending.current) return;
    isSending.current = true;
    const keys = real.map(({ pull }) => keyOf(pull));
    const actualOf = (key: string) => actual.find((pull) => keyOf(pull) === key);
    setHeld((before) => new Map([...before, ...real.flatMap(({ pull }) => {
      const kind = kindOf(pull);
      return kind ? [[keyOf(pull), { kind, done: pull.done, state: pull.state }] as const] : [];
    })]));
    setWishes((before) => new Map([...before, ...real.map((wish) => {
      const { reach, reach_by } = actualOf(keyOf(wish.pull)) ?? wish.pull;
      return [keyOf(wish.pull), { from: { reach, reach_by }, to: rangeOf(wish) }] as const;
    })]));
    setSaid(next);
    const reason = await sendReaches(real);
    if (reason !== null) {
      setWishes((before) => new Map([...before].filter(([key]) => !keys.includes(key))));
      setSaid(null);
    }
    onError(reason);
    isSending.current = false;
  };
  const returning = said === null ? [] : pulls.flatMap((pull): ReachWish[] => {
    const before = said.from.get(keyOf(pull));
    return before && canReturn(pull, before.reach) ? [{ pull, reach: before.reach, by: before.reach_by }] : [];
  });
  return {
    pulls,
    said,
    returning,
    heldIn: (pull) => {
      const one = held.get(keyOf(pull));
      return one && one.done === pull.done && one.state === pull.state ? one.kind : undefined;
    },
    change: (wanted, reach, row) => {
      const real = wanted.filter(isNew);
      const by = real[0]?.by ?? "work";
      run(real, { from: new Map(real.map(({ pull }) => [keyOf(pull), { reach: pull.reach, reach_by: pull.reach_by }])), reach, by, row });
    },
    goBack: () => run(returning, null),
  };
}
