import { type CSSProperties, type KeyboardEvent, type PointerEvent, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { OnReport } from "./api";
import { type Arriving, Conversation } from "./Conversation";
import { conciergeOf, ownerOf, unseenOf } from "./peers";
import type { BoardBody } from "./generated/BoardBody";
import type { ClosedWork } from "./generated/ClosedWork";
import type { Question } from "./generated/Question";
import type { WorkCard } from "./generated/WorkCard";
import { Instructable } from "./Instructable";
import { PARTS, useSteadyPlace } from "./keptPlace";
import { NothingHere } from "./NothingHere";
import { homeOf } from "./lessons";
import { useSearch } from "./ProjectMenu";
import { ASKS, askedWith, cardsOf, comesFirst } from "./questions";
import { QuestionList, useShown } from "./QuestionList";
import { talkIn } from "./topics";
import { hasDraft, keyAction, MIN_WIDTH, type Side, trayFrom, type TrayState, widened } from "./tray";

const STORED = "tray";
const STEP = 24;
/** Below this, the tray covers the page. The style sheet has the same number. */
export const wide = matchMedia("(min-width: 901px)");

const isOpenQuestion = ({ state }: Question) => state === "open";

export function isTyping(target: EventTarget | null): boolean {
  return target instanceof HTMLElement && (target.isContentEditable || target.matches("textarea, select, input:not([type=radio], [type=checkbox])"));
}

/** The page with the conversations and the questions beside it. `project` is the work that the page is about. */
export function WithTray({
  board,
  project: opened,
  part,
  without,
  onError,
  children,
}: {
  board: BoardBody | null;
  project: number | null;
  /** What the page is called. */
  part: string;
  /** A document that shows already. */
  without?: number;
  onError: OnReport;
  children: ReactNode;
}) {
  const asked: Question[] = board?.questions ?? [];
  const works: WorkCard[] = board?.works ?? [];
  const closed: ClosedWork[] = board?.closed ?? [];
  const questions = cardsOf(asked);
  const owner = ownerOf(opened, works, closed);
  const project = owner?.id ?? null;
  const [tray, setTray] = useState<TrayState>(() => trayFrom(localStorage.getItem(STORED), wide.matches));
  const [isAll, setIsAll] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  /** The place in the conversation to which a link leads. */
  const [wanted, setWanted] = useState<Arriving | null>(null);
  const sides = useRef<HTMLDivElement>(null);
  const aside = useRef<HTMLElement>(null);
  const [sidesWidth, setSidesWidth] = useState(0);
  const page = useRef<HTMLDivElement>(null);
  const search = useSearch();
  useSteadyPlace(page, PARTS);
  const { side, isOpen, isLarge } = tray;
  const { current, pending, reveal, tidy, replace } = useShown(questions, !isOpen || side !== "asks");
  useEffect(() => localStorage.setItem(STORED, JSON.stringify(tray)), [tray]);

  // The bar of the page leaves room for them, and what they say changes.
  useLayoutEffect(() => {
    const observer = new ResizeObserver(([entry]) => entry && setSidesWidth(entry.target.getBoundingClientRect().width));
    if (sides.current) observer.observe(sides.current);
    return () => observer.disconnect();
  }, []);

  const show = (side: Side) => setTray((tray) => ({ ...tray, side, isOpen: true }));
  const close = () => {
    setTray((tray) => ({ ...tray, isOpen: false }));
    sides.current?.querySelector<HTMLElement>(`[data-side="${side}"]`)?.focus();
  };
  // A notice of replies leads to their thread, a search to what it found in one, and a summary to the questions.
  useEffect(() => {
    const follow = () => {
      const talk = talkIn(location.hash);
      if (talk === null && location.hash !== ASKS) return;
      // While it stays, the same link does nothing the next time, and every reload opens the conversation again.
      history.replaceState(history.state, "", location.pathname + location.search);
      if (talk === null) return show("asks");
      setWanted(talk);
      setIsAll(false);
      show("talk");
    };
    follow();
    addEventListener("hashchange", follow);
    return () => removeEventListener("hashchange", follow);
  }, []);
  useEffect(() => {
    const press = (event: globalThis.KeyboardEvent) => {
      // A dialog has the keys to itself, also when nothing in it has the focus.
      if (document.querySelector("dialog[open]")) return;
      const { key, keyCode, isComposing, metaKey, ctrlKey, altKey, repeat } = event;
      const action = keyAction({ key, keyCode, isComposing, metaKey, ctrlKey, altKey, repeat, isTyping: isTyping(event.target) });
      if (action === null || (action === "close" && !isOpen)) return;
      event.preventDefault();
      if (action === "search") {
        const field = document.querySelector<HTMLInputElement>(".search-field");
        field?.select();
        // The app opens what the user presses, but not where a script goes.
        if (!field) document.querySelector<HTMLElement>(".bar > .search")?.click();
        return;
      }
      if (action === "close" || (isOpen && action === side)) return close();
      // What is hidden takes no focus.
      flushSync(() => show(action));
      const field = action === "talk" ? aside.current?.querySelector<HTMLElement>(".conversation[data-hidden=false] textarea") : null;
      (field ?? aside.current)?.focus();
    };
    addEventListener("keydown", press);
    return () => removeEventListener("keydown", press);
  }, [isOpen, side]);

  const isHere = (question: Question) => askedWith(question, asked).some(({ work }) => homeOf(work, works, closed) === project);
  const isScoped = project !== null && !isAll;
  const isFirst = (question: Question) => current.some(({ id, lane }) => id === question.id && lane === "first");
  // What keeps work from going on shows everywhere. One that is on the list already waits until the cards may move.
  const isInScope = (question: Question) =>
    !isScoped || isHere(question) || isFirst(question) || (comesFirst(question) && !current.some(({ id }) => id === question.id));
  const listed = questions.filter(isInScope);
  const count = questions.filter(isOpenQuestion).length;
  const isBegun = !(isOpen && side === "asks") && questions.some((question) => isOpenQuestion(question) && hasDraft(question, (key) => localStorage.getItem(key)));
  const urgent = questions.filter(comesFirst);
  const waitingFirst = urgent.filter(({ id }) => pending.includes(id));
  const followUps = listed.filter((question) => pending.includes(question.id) && !comesFirst(question));
  const hasEnded = listed.some((question) => !isOpenQuestion(question) && current.some(({ id }) => id === question.id));

  /** A link to a question may name one of another project. */
  const follow = (id: number) => {
    show("asks");
    const question = questions.find((question) => question.id === id);
    if (question && !isHere(question) && !isFirst(question)) setIsAll(true);
  };
  const setWidth = (width: number) => setTray((tray) => ({ ...tray, width, isLarge: false }));
  const drag = (event: PointerEvent) => {
    if (isDragging) setWidth(widened(innerWidth - event.clientX, 0, innerWidth));
  };
  const nudge = (event: KeyboardEvent) => {
    const by = { ArrowLeft: STEP, ArrowRight: -STEP }[event.key];
    if (by === undefined || !aside.current) return;
    event.preventDefault();
    setWidth(widened(aside.current.offsetWidth, by, innerWidth));
  };

  const concierge = conciergeOf(works);
  const unseen = board?.unseen ?? [];
  const peers = owner ? [owner, concierge] : [concierge];
  const chosen = owner && !isAll ? owner : concierge;
  const isTalking = isOpen && side === "talk";
  const hasNews = peers.some((peer) => unseenOf(peer, unseen) > 0);
  const news = <span className="news"><span className="hidden">新しい返事あり</span></span>;
  return (
    <div
      className="with-tray"
      data-open={isOpen}
      data-dragging={isDragging}
      style={{ "--wanted": isLarge ? "60vw" : `${tray.width}px`, "--sides": `${Math.ceil(sidesWidth)}px` } as CSSProperties}
    >
      <Instructable box={page} resetBy={new URLSearchParams(search).get("page")} className="page-body" work={project} part={part} board={board} canSend={!owner?.isEnded} without={without}>{children}</Instructable>
      {/* The same buttons whether it is open or not, so that they keep the focus. */}
      <div ref={sides} className="sides" role="group" aria-label="右側に出すもの">
        <button type="button" data-side="talk" aria-pressed={isTalking} aria-controls="tray" onClick={() => show("talk")}>
          会話{!isTalking && hasNews && news}
        </button>
        <button type="button" data-side="asks" data-count={count} aria-pressed={isOpen && side === "asks"} aria-controls="tray" onClick={() => show("asks")}>
          {urgent.length > 0 && <span className="urgent">先に対応 {urgent.length}</span>}
          <span className={urgent.length > 0 ? "hidden" : undefined}>{isBegun ? "書きかけあり" : "回答待ち"}</span> <b>{count}</b>
        </button>
      </div>
      <aside ref={aside} id="tray" className="tray" aria-label="会話と回答待ち" tabIndex={-1}>
        <div
          className="grip"
          role="separator"
          aria-orientation="vertical"
          aria-label="右側の幅"
          aria-valuemin={MIN_WIDTH}
          aria-valuenow={tray.width}
          tabIndex={0}
          onKeyDown={nudge}
          onPointerDown={(event) => {
            event.currentTarget.setPointerCapture(event.pointerId);
            setIsDragging(true);
          }}
          onPointerMove={drag}
          onLostPointerCapture={() => setIsDragging(false)}
        />
        <header>
          <button type="button" className="enlarge" onClick={() => setTray((tray) => ({ ...tray, isLarge: !tray.isLarge }))}>
            {isLarge ? "戻す" : "広げる"}
          </button>
          <button type="button" aria-label="会話と回答待ちの欄を閉じる" onClick={close}>
            閉じる
          </button>
        </header>
        {owner && (
          <div className="scopes" role="group" aria-label="範囲">
            {peers.map((peer) => (
              <button key={peer.key} type="button" aria-pressed={peer === chosen} onClick={() => setIsAll(peer === concierge)}>
                {peer.scope}
                {side === "asks" ? <span className="number"> {(peer === owner ? questions.filter(isHere) : questions).filter(isOpenQuestion).length}</span> : peer !== chosen && unseenOf(peer, unseen) > 0 && news}
              </button>
            ))}
          </div>
        )}
        {/* All of them keep their place and size while another one shows, so that nothing that the user has begun or reads moves. */}
        <div className="side-body">
          {/* Before that it is not known who is there. */}
          {board && peers.map((peer) => (
            <Conversation key={peer.key} peer={peer} board={board} questions={asked} unseen={unseenOf(peer, unseen)} isShown={isTalking && peer === chosen} wanted={peer === (owner ?? concierge) ? wanted : null} without={without} onError={onError} />
          ))}
          <section className="questions" data-hidden={side !== "asks"} aria-label="回答待ち">
        {/* Always there, because a line that appears above the cards would move them under the pointer. */}
        <div className="tray-tools" role="status">
          {board?.stopped && <span className="muted">止めている。答えは再開すると届く</span>}
          {waitingFirst.length > 0 && (
            <button type="button" className="first-ones" onClick={() => location.replace(`#question-${waitingFirst[0]?.id}`)}>
              先に対応が {waitingFirst.length} 件あります
            </button>
          )}
          {followUps.length > 0 && (
            <button type="button" className="follow-ups" onClick={() => location.replace(`#question-${followUps[0]?.id}`)}>
              続きが {followUps.length} 件あります
            </button>
          )}
          {hasEnded && (
            <button type="button" onClick={() => tidy(listed)}>
              回答済みを片付ける
            </button>
          )}
        </div>
        <QuestionList board={board} all={questions} asked={asked} isInScope={isInScope} works={works} closed={closed} current={current} pending={pending} reveal={reveal} replace={replace} without={without} onFollow={follow} />
          </section>
        </div>
      </aside>
      <NothingHere />
    </div>
  );
}
