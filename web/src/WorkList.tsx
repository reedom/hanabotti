import { type FocusEvent, type MouseEvent, type PointerEvent, type ReactNode, useState } from "react";
import { flushSync } from "react-dom";
import { AgentButton } from "./AgentButton";
import type { OnReport } from "./api";
import { CloseButton } from "./CloseButton";
import { AgentFace } from "./Face";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Unseen } from "./generated/Unseen";
import type { WorkCard } from "./generated/WorkCard";
import { isFinished, isSingle } from "./labels";
import { LinksOf, useTerminalName } from "./Linked";
import { useIsAsking } from "./Markable";
import type { Step } from "./generated/Step";
import type { TalkCount } from "./generated/TalkCount";
import { hasPage } from "./projects";
import { PullRow } from "./PullRow";
import { ReachOfAll } from "./ReachPicker";
import { keepPlaces, type Places, rangeOf, type Row, rowOf } from "./rows";
import { TaskMark } from "./TicketList";

const SHOWN_TASKS = 5;

/** The order that the user sees. It waits while they point at the list, so that no row changes under the pointer. */
function usePlaces(wanted: Places, isHeld: boolean): Places {
  const [placed, setPlaced] = useState(wanted);
  const places = isHeld ? keepPlaces(placed, wanted) : wanted;
  if (JSON.stringify(places) !== JSON.stringify(placed)) setPlaced(places);
  return places;
}

const COUNTS = { running: "進行", stopped: "停止" } as const;

/** Keeps its place without a count, so that the columns stay in line. */
function Count({ state, count }: { state: keyof typeof COUNTS; count: number }) {
  return (
    <span className="n" title={count > 0 ? COUNTS[state] : undefined}>
      {count > 0 && (
        <>
          <TaskMark state={state} />
          <span className="hidden">{COUNTS[state]} </span>
          <b>{count}</b>
        </>
      )}
    </span>
  );
}

/** Says above the columns what the marks mean. Each row has the words for a screen reader. */
function Heading({ id, name, hasKey }: { id: string; name: string; hasKey: boolean }) {
  return (
    <div className="rows-head">
      <h2 id={id} className="group">{name}</h2>
      {hasKey &&
        (["running", "stopped"] as const).map((state) => (
          <span key={state} className="n" aria-hidden="true">
            <TaskMark state={state} />
            {COUNTS[state]}
          </span>
        ))}
    </div>
  );
}

function Tasks({ row }: { row: Row }) {
  const shown = row.tasks.slice(0, SHOWN_TASKS);
  const rest = row.tasks.length - shown.length + row.stopped;
  return (
    <>
      {shown.length > 0 ? (
        <ul>
          {shown.map(({ key, isFailing, title }) => (
            <li key={key} data-part={title}>
              <small data-tone={isFailing ? "bad" : undefined}>{isFailing ? "CI 失敗" : "作業中"}</small>
              <span title={title}>{title}</span>
            </li>
          ))}
        </ul>
      ) : (
        <p className="muted">進んでいるタスクは無い</p>
      )}
      <a href={`/projects/${row.work.id}`}>{rest > 0 ? `${shown.length > 0 ? "ほか" : "止まっている"} ${rest} 件を案件のページで見る` : "案件のページを開く"}</a>
    </>
  );
}

/** A work without a page has nowhere else to change how far its pull requests go. */
function OwnPulls({ work, workspace, questions, onError }: { work: WorkCard; workspace: string | null; questions: Question[]; onError: OnReport }) {
  const isAsking = ({ repo, number }: PullCard) =>
    questions.some(({ state, kind, pull }) => state === "open" && kind === "stuck" && pull?.repo === repo && pull.number === number);
  return (
    <>
      <ReachOfAll pulls={work.pulls} onError={onError} />
      <ul className="own-pulls">
        {work.pulls.map((pull) => (
          <PullRow key={`${pull.repo}#${pull.number}`} pull={pull} workspace={workspace} isAsking={isAsking(pull)} onError={onError} />
        ))}
      </ul>
    </>
  );
}

function WorkRow({ row, first, isOpen, onToggle, onError, children }: { row: Row; first: Step | null; isOpen: boolean; onToggle: (row: HTMLElement) => void; onError: OnReport; children: ReactNode }) {
  const { work, now } = row;
  // Finished work goes nowhere.
  const range = row.phase === "" ? null : rangeOf(work, first);
  const press = (event: MouseEvent<HTMLElement>) => {
    // Links and the button for the agent do something of their own.
    if (!(event.target as Element).closest("a, .rex")) onToggle(event.currentTarget);
  };
  return (
    <li className="item" data-about={work.id} data-part={`仕事 ${work.id}「${work.name}」`} data-open={isOpen}>
      <div className="row" onClick={press}>
        <AgentFace work={work} />
        <h3 title={work.name}>{hasPage(work) ? <a href={`/projects/${work.id}`}>{work.name}</a> : work.name}</h3>
        <span className="phase">
          <span>{row.phase}</span>{" "}
          {range && <span className={range.isOwn ? "own-range" : undefined} title="自動で進む範囲"><span className="hidden">自動で進む範囲: </span>{range.text}</span>}
        </span>
        <span className="need">
          {row.replies > 0 && <b data-tone="wait">返信 {row.replies}</b>}
          {row.waiting > 0 && <b data-tone="wait">回答待ち {row.waiting}</b>}
          {row.unseen > 0 && <b data-tone="new">新しい返事 {row.unseen}</b>}
          {row.failing > 0 && <b data-tone="bad">CI 失敗 {row.failing}</b>}
        </span>
        <Count state="running" count={row.running} />
        <Count state="stopped" count={row.stopped} />
        <button type="button" className="arrow" aria-expanded={isOpen} aria-label={`${work.name} の${hasPage(work) ? "タスク" : "PR"}`}>
          ▼
        </button>
        {/* Always there, so that the rows below stay where they are when it changes. */}
        <p className="now">
          {now && (
            <>
              {now.label && <b data-tone={now.tone ?? undefined}>{now.label}: </b>}
              <span data-tone={now.label ? undefined : (now.tone ?? undefined)}>{now.text}</span>
            </>
          )}
        </p>
        {work.session?.block && (
          <span className="rex">
            <AgentButton work={work} onError={onError} />
          </span>
        )}
      </div>
      {isOpen && (
        <div className="row-body" data-has-agent={work.session?.block != null}>
          {children}
          <span className="rex-inside">
            <AgentButton work={work} onError={onError} />
          </span>
        </div>
      )}
    </li>
  );
}

/** All works, one line each. One of them can be open. */
export function WorkList({
  works,
  questions,
  workspace,
  unreadOf,
  unseen,
  countOf,
  first,
  onError,
}: {
  /** Without the concierge. */
  works: WorkCard[];
  questions: Question[];
  workspace: string | null;
  unreadOf: (work: WorkCard) => string | null;
  unseen: Unseen[];
  /** How many talks a project has, along with its build. */
  countOf: (work: WorkCard) => TalkCount;
  /** How far new works go. Null until the board is there. */
  first: Step | null;
  onError: OnReport;
}) {
  const [opened, setOpened] = useState<number | null>(null);
  const [isPointed, setIsPointed] = useState(false);
  const [hasFocus, setHasFocus] = useState(false);
  // Room that keeps the pressed row in place where the page cannot scroll any further.
  const [room, setRoom] = useState({ above: 0, below: 0 });
  const isAsking = useIsAsking();
  const isHeld = isPointed || hasFocus || isAsking;
  if (!isHeld && (room.above > 0 || room.below > 0)) setRoom({ above: 0, below: 0 });

  const terminal = useTerminalName();
  const top = works.filter((work) => work.about.kind === "project" || isSingle(work));
  const rows = new Map(top.map((work) => [work.id, rowOf(work, works, questions, unseen, isFinished(work, questions), terminal)]));
  const idsOf = (some: WorkCard[]) => some.toSorted((left, right) => (rows.get(left.id)?.rank ?? 0) - (rows.get(right.id)?.rank ?? 0)).map(({ id }) => id);
  const going = top.filter((work) => !isFinished(work, questions));
  const places = usePlaces(
    {
      projects: idsOf(going.filter(({ about }) => about.kind === "project")),
      singles: idsOf(going.filter(isSingle)),
      finished: top.filter((work) => isFinished(work, questions)).toReversed().map(({ id }) => id),
    },
    isHeld,
  );

  const toggle = (id: number, row: HTMLElement) => {
    const before = row.getBoundingClientRect().top;
    const moved = () => row.getBoundingClientRect().top - before;
    flushSync(() => setOpened(opened === id ? null : id));
    scrollBy({ top: moved(), behavior: "instant" });
    const left = moved();
    if (Math.abs(left) < 1) return;
    flushSync(() => setRoom(left < 0 ? { ...room, above: room.above - left } : { ...room, below: room.below + left }));
    scrollBy({ top: moved(), behavior: "instant" });
  };
  const point = (event: PointerEvent) => setIsPointed(event.type === "pointerenter");
  // A press of the mouse leaves the focus behind as well, but nobody works with the keyboard then.
  const focus = (event: FocusEvent) => setHasFocus(event.target.matches(":focus-visible"));
  const blur = (event: FocusEvent) => {
    if (!event.currentTarget.contains(event.relatedTarget)) setHasFocus(false);
  };

  const show = (ids: number[]) => (
    <ul className="rows">
      {ids.map((id) => {
        const row = rows.get(id);
        if (!row) return null;
        const { work } = row;
        const unread = unreadOf(work);
        const { told, posted } = countOf(work);
        return (
          <LinksOf key={id} work={id}>
            <WorkRow row={row} first={first} isOpen={opened === id} onToggle={(element) => toggle(id, element)} onError={onError}>
              {hasPage(work) ? <Tasks row={row} /> : <OwnPulls work={work} workspace={workspace} questions={questions} onError={onError} />}
              {unread && <a href={`/lessons#work-${id}`}>{unread}</a>}
              {told > 0 && <a href={`/projects/${id}${hasPage(work) ? "?page=talks" : ""}`}>エージェントに届いた連絡 {told}</a>}
              {posted > 0 && <a href={`/projects/${id}${hasPage(work) ? "?page=talks" : ""}`}>承認なしで送ったコメント {posted}</a>}
              {/* The others have it on their page. */}
              {!hasPage(work) && <CloseButton work={work} build={undefined} questions={questions} onError={onError} />}
            </WorkRow>
          </LinksOf>
        );
      })}
    </ul>
  );
  return (
    <div
      className="work-list"
      style={{ paddingTop: room.above, paddingBottom: room.below }}
      onPointerEnter={point}
      onPointerLeave={point}
      onFocus={focus}
      onBlur={blur}
    >
      {places.projects.length > 0 && (
        <section aria-labelledby="projects">
          <Heading id="projects" name="案件" hasKey />
          {show(places.projects)}
        </section>
      )}
      {places.singles.length > 0 && (
        <section aria-labelledby="singles">
          <Heading id="singles" name="単発の作業" hasKey={places.projects.length === 0} />
          {show(places.singles)}
        </section>
      )}
      {places.finished.length > 0 && (
        <details>
          <summary>終わった作業 {places.finished.length}</summary>
          {show(places.finished)}
        </details>
      )}
    </div>
  );
}
