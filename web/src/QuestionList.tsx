import { type KeyboardEvent, type MouseEvent, useEffect, useLayoutEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { BoardBody } from "./generated/BoardBody";
import type { ClosedWork } from "./generated/ClosedWork";
import type { Question } from "./generated/Question";
import type { WorkCard } from "./generated/WorkCard";
import { forgetDrafts, hasJustMoved, holdAnswers, isAnsweredHere, QuestionCard } from "./QuestionCard";
import { arrange, askedWith, blockedText, comesFirst, type Lane, type Placed, remaining, tidiedFrom, without as withoutOne, withTidied } from "./questions";
import { Instructable } from "./Instructable";
import { PARTS, useSteadyPlace } from "./keptPlace";
import { nameOf as nameOfWork } from "./lessons";
import { hasDraft } from "./tray";

const fromHash = () => Number(/^#question-(\d+)$/.exec(location.hash)?.[1] ?? Number.NaN);

const TIDIED = "tidied";
const readTidied = () => tidiedFrom(localStorage.getItem(TIDIED));

/** Tells the other pages, which may show the same cards. */
function rememberTidied(some: Question[], all: Question[]) {
  localStorage.setItem(TIDIED, JSON.stringify(withTidied(readTidied(), some, all)));
}

/** When the user came back to the page last. The page also renders again when another one tidies up. */
function useReturn(): number {
  const [returnedAt, setReturnedAt] = useState(0);
  const [, setRound] = useState(0);
  useEffect(() => {
    const come = () => document.visibilityState === "visible" && setReturnedAt(Date.now());
    const show = ({ persisted }: PageTransitionEvent) => persisted && come();
    const follow = ({ key }: StorageEvent) => key === TIDIED && setRound((round) => round + 1);
    document.addEventListener("visibilitychange", come);
    addEventListener("pageshow", show);
    addEventListener("storage", follow);
    return () => {
      document.removeEventListener("visibilitychange", come);
      removeEventListener("pageshow", show);
      removeEventListener("storage", follow);
    };
  }, []);
  return returnedAt;
}

export type Shown = {
  current: Placed[];
  /** Questions whose place waits for the user, because it would move a card. */
  pending: number[];
  reveal: () => void;
  tidy: (some: Question[]) => void;
  /** Puts these on the list instead of what it has now. */
  replace: (cards: Placed[]) => void;
};

const keyOf = (cards: Placed[]) => cards.map(({ id, lane }) => `${id} ${lane}`).join();

/** The questions that wait, and the answered ones that keep their place until the user tidies up. */
export function useShown(questions: Question[], isHidden: boolean): Shown {
  const [shown, setShown] = useState<Placed[]>([]);
  const returnedAt = useReturn();
  const isKept = (question: Question) => isAnsweredHere(question.id) || hasDraft(question, (key) => localStorage.getItem(key));
  const kept = remaining(shown, questions, { tidied: readTidied(), returnedAt, isKept });
  const { current, pending } = arrange(kept, questions, isHidden);
  if (keyOf(current) !== keyOf(shown)) setShown(current);
  return {
    current,
    pending,
    reveal: () => setShown(arrange(kept, questions, true).current),
    tidy: (some) => {
      const answered = some.filter(({ state }) => state !== "open");
      const ended = answered.map(({ id }) => id);
      rememberTidied(answered, questions);
      for (const id of ended) forgetDrafts(id);
      setShown(current.filter(({ id }) => !ended.includes(id)));
    },
    replace: setShown,
  };
}

/** `all`, `current` and `pending` have the questions of all works. `asked` also has those that share the card of another. `isInScope` tells which of them to show. `onFollow` runs before a link to a question scrolls to it. */
export function QuestionList({
  board,
  all,
  asked,
  isInScope,
  works,
  closed,
  current,
  pending,
  reveal,
  replace,
  without,
  onFollow,
}: {
  board: BoardBody | null;
  all: Question[];
  asked: Question[];
  isInScope: (question: Question) => boolean;
  works: WorkCard[];
  /** A message of theirs that could not be sent still waits for the user. */
  closed: ClosedWork[];
  current: Placed[];
  pending: number[];
  reveal: () => void;
  replace: (cards: Placed[]) => void;
  /** A document that shows already. */
  without?: number;
  onFollow: (question: number) => void;
}) {
  // Opening a card closes no other one, because that would move buttons under the pointer. Undefined at the start.
  const [opened, setOpened] = useState<number[] | undefined>(undefined);
  const [linked, setRequested] = useState(fromHash);
  const [arriving, setArriving] = useState<number | null>(null);
  const [showsEnded, setShowsEnded] = useState(false);
  const requested = asked.find(({ id }) => id === linked)?.shown_with ?? linked;

  useEffect(() => {
    const follow = () => setRequested(fromHash());
    addEventListener("hashchange", follow);
    return () => removeEventListener("hashchange", follow);
  }, []);
  useEffect(() => {
    if (pending.includes(requested)) return reveal();
    if (!all.some(({ id }) => id === requested)) return;
    if (!current.some(({ id }) => id === requested)) setShowsEnded(true);
    onFollow(requested);
    setOpened((ids = []) => [...ids.filter((id) => id !== requested), requested]);
    setRequested(Number.NaN);
    // The same notification may be clicked again.
    history.replaceState(history.state, "", location.pathname + location.search);
    setArriving(requested);
  }, [current, requested, all.some(({ id }) => id === requested)]);

  const list = useRef<HTMLDivElement>(null);
  const cards = useRef<HTMLDivElement>(null);
  const noteScroll = useSteadyPlace(cards, PARTS, list);
  // Once it is open and in scope. Before, it may be missing, and the last one is too short to come to the top.
  useEffect(() => {
    const card = arriving === null ? null : document.querySelector(`.tray #question-${arriving}[data-open=true]`);
    if (!card) return;
    card.scrollIntoView({ block: "start" });
    noteScroll();
    setArriving(null);
  });

  const questions = all.filter(isInScope);
  const listed = current.flatMap(({ id, lane }) => {
    const question = questions.find((question) => question.id === id);
    return question ? [{ question, lane }] : [];
  });
  const ended = questions.filter((question) => question.state !== "open" && !current.some(({ id }) => id === question.id));
  const first = listed[0]?.question.id ?? null;
  // Stays on the first card after its answer, because opening the next one would move buttons.
  useEffect(() => {
    // A link may have opened another one just now.
    if (opened === undefined && first !== null) setOpened((ids) => ids ?? [first]);
  }, [opened, first]);
  const toggle = (id: number) =>
    setOpened((ids = []) => (ids.includes(id) ? ids.filter((other) => other !== id) : [...ids, id]));
  const focused = useRef<Element | null>(null);
  const before = useRef<Placed[]>([]);
  // Another page may take cards away while the user is about to click or type here.
  useLayoutEffect(() => {
    const isLess = before.current.some(({ id }) => !current.some((card) => card.id === id));
    before.current = current;
    if (!isLess) return;
    holdAnswers();
    if (focused.current?.isConnected === false && document.activeElement === document.body) list.current?.focus({ preventScroll: true });
  }, [keyOf(current)]);
  const goWithout = (id: number, isElsewhere: boolean) => {
    const { shown, next } = isElsewhere ? { shown: current.filter((card) => card.id !== id), next: null } : leaving(id);
    // The heights are right only when the old card is gone and the next one is open.
    flushSync(() => {
      replace(shown);
      setOpened((ids = []) => [...ids.filter((other) => other !== id && other !== next), ...(next === null ? [] : [next])]);
    });
    rememberTidied(all.filter((question) => question.id === id), all);
    forgetDrafts(id);
    holdAnswers();
    if (isElsewhere) return;
    const card = next === null ? null : list.current?.querySelector(`#question-${next}`);
    if (card) {
      card.scrollIntoView({ block: "start", behavior: "instant" });
      card.querySelector<HTMLElement>("h3 button")?.focus({ preventScroll: true });
    } else {
      list.current?.scrollTo({ top: 0, behavior: "instant" });
      list.current?.focus({ preventScroll: true });
    }
    noteScroll();
  };
  const leaving = (id: number) => withoutOne(id, current, all, (question) => isInScope(question) || comesFirst(question));
  const nameOf = (id: number) => nameOfWork(id, works, closed) ?? "終わった作業";
  const show = (question: Question, lane?: Lane) => (
    <QuestionCard
      key={question.id}
      question={question}
      work={nameOf(question.work)}
      canAsk={works.some(({ id }) => id === question.work)}
      waiting={askedWith(question, asked).map(({ id, work, blocks, action }) => ({ id, name: nameOf(work), text: blocks?.text ?? null, steps: action?.steps ?? "" }))}
      isOpen={opened?.includes(question.id) ?? false}
      without={without}
      blocked={lane && blockedText(question, lane)}
      onToggle={() => toggle(question.id)}
      tidying={lane ? { hasNext: leaving(question.id).next !== null, tidy: (isElsewhere) => goWithout(question.id, isElsewhere) } : undefined}
    />
  );
  // The second click of a double click is meant for the card that is gone.
  const dropLateClick = (event: MouseEvent) => {
    if (!hasJustMoved()) return;
    event.preventDefault();
    event.stopPropagation();
  };
  // The keys that sent an answer may still be down, and the focus is on the next card by now.
  const dropRepeat = (event: KeyboardEvent) => {
    if (event.repeat && (event.target as Element).closest("button")) event.preventDefault();
  };
  const firsts = listed.filter(({ lane }) => lane === "first");
  return (
    <div ref={list} className="asks" tabIndex={-1} onClickCapture={dropLateClick} onKeyDownCapture={dropRepeat} onFocusCapture={(event) => (focused.current = event.target)}>
      <Instructable box={cards} work={null} part="回答待ちの一覧" board={board} without={without}>
        {listed.length === 0 && <p className="empty">答えるものはありません</p>}
        {firsts.length > 0 && (
          <section className="act-first" aria-labelledby="act-first">
            <h2 id="act-first">先に対応</h2>
            {firsts.map(({ question, lane }) => show(question, lane))}
          </section>
        )}
        {listed.filter(({ lane }) => lane !== "first").map(({ question, lane }) => show(question, lane))}
        {ended.length > 0 && (
          <details open={showsEnded} onToggle={({ currentTarget }) => setShowsEnded(currentTarget.open)}>
            <summary>最近の回答 {ended.length} 件</summary>
            {ended.map((question) => show(question))}
          </details>
        )}
      </Instructable>
    </div>
  );
}
