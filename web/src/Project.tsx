import { type ReactNode, useState } from "react";
import { AgentButton } from "./AgentButton";
import type { OnReport } from "./api";
import { numberIn, useArrival, useHash } from "./arrival";
import { daysText } from "./awaited";
import { Bar, Extra } from "./Bar";
import { Columns } from "./Columns";
import { WorkMenu } from "./CloseButton";
import { AgentFace } from "./Face";
import type { LinearState } from "./generated/LinearState";
import type { Note } from "./generated/Note";
import type { NoteKind } from "./generated/NoteKind";
import type { Question } from "./generated/Question";
import type { BoardBody } from "./generated/BoardBody";
import type { Thread } from "./generated/Thread";
import type { WorkCard } from "./generated/WorkCard";
import { ago, endOfAll, STEP_NAMES } from "./labels";
import { Linked } from "./Linked";
import { matches, menuOf, pageIn } from "./pages";
import { textOf } from "./pick";
import { ProjectMenu, useSearch } from "./ProjectMenu";
import { EarlierStops, Narrowed, WorkRange } from "./RangeCard";
import { Pulls, ReachOfStart } from "./Pulls";
import {
  allByState,
  byState,
  changedOn,
  dueLabel,
  inTurnOrder,
  PHASE_NAMES,
  TURNS,
  type Talks,
} from "./projects";
import { ticketsWithoutTask } from "./route";
import { RouteMap } from "./RouteMap";
import { Standstill } from "./Standstill";
import { POSTED_TITLE, PostedList, ToldList } from "./ToldList";
import { TaskList } from "./TaskList";
import { TrustRequest } from "./TrustRequest";
import { countRows, TicketList } from "./TicketList";
import { usePick } from "./usePick";

/** While it is closed, a press anywhere opens it, so its links wait until then. */
function NoteRow({ note, isHidden, now }: { note: Note; isHidden: boolean; now: number }) {
  const [isOpen, setIsOpen] = useState(false);
  return (
    <details id={`note-${note.id}`} data-part={`記録 ${note.id}`} hidden={isHidden} onToggle={(event) => setIsOpen(event.currentTarget.open)}>
      <summary>
        <span className="note-text"><Linked text={note.text} isPlain={!isOpen} /></span>
        <time className="muted" dateTime={new Date(note.created_at).toISOString()}>{changedOn(note.created_at, now)}</time>
      </summary>
      <p className="muted">{note.reason ? <>理由: <Linked text={note.reason} /></> : "理由は書かれていない"}</p>
    </details>
  );
}

/** In one line until a press shows the rest, so its links wait until then. */
function Goal({ text }: { text: string }) {
  const [isOpen, setIsOpen] = useState(false);
  if (text === "") return null;
  return (
    <details className="goal" onToggle={(event) => setIsOpen(event.currentTarget.open)}>
      <summary><Linked text={text} isPlain={!isOpen} /></summary>
    </details>
  );
}

/** One line each. The latest comes first. */
function Notes({ notes, now }: { notes: Note[]; now: number }) {
  const [words, setWords] = useState("");
  const found = notes.filter((note) => matches(note, words.trim()));
  return (
    <>
      <input className="find" type="search" aria-label="言葉で絞り込む" placeholder="言葉で絞り込む" value={words} onChange={(event) => setWords(event.target.value)} />
      {found.length === 0 && <p className="muted">見つからない</p>}
      <div className="notes">
        {notes.toReversed().map((note) => (
          // One that is hidden stays open or closed.
          <NoteRow key={note.id} note={note} isHidden={!found.includes(note)} now={now} />
        ))}
      </div>
    </>
  );
}

function ThreadRow({ thread, now }: { thread: Thread; now: number }) {
  const turn = TURNS[thread.turn];
  const due = thread.due === null || thread.turn === "done" ? null : dueLabel(thread.due, now);
  const days = daysText(thread.waiting_since, now);
  return (
    <li id={`thread-${thread.id}`} data-part={`やり取り「${thread.title}」`}>
      <p className="labels">
        <span className={thread.turn === "me" ? "waiting" : undefined} data-tone={thread.turn === "me" ? undefined : turn.tone}>
          {turn.text}
        </span>
        {days && <span>{days}待っている</span>}
        {/* While the others have the turn, the user has nothing to do. */}
        {due && <span data-tone={thread.turn === "them" ? "quiet" : due.tone}>{due.text}</span>}
      </p>
      <p>
        <b><Linked text={thread.title} /></b>
      </p>
      {thread.next && <p><Linked text={thread.next} /></p>}
      <p className="muted">
        <a href={thread.link} target="_blank" rel="noreferrer">
          {thread.place || "Slack"}
        </a>{" "}
        {ago(thread.updated_at, now)}に更新
      </p>
    </li>
  );
}

/** What only the page of a project that has ended shows. It can be read, and nothing else. */
type Ended = { head: ReactNode; asked: ReactNode; count: number };

/** The project on a page of its own. */
export function Project({
  work,
  build,
  workspace,
  questions,
  talks,
  board,
  linear,
  unread,
  now,
  onError,
  ended,
}: {
  work: WorkCard;
  build: WorkCard | undefined;
  workspace: string | null;
  questions: Question[];
  /** Of its agent and of that of its build. */
  talks: Talks;
  board: BoardBody | null;
  linear: LinearState;
  unread: string | null;
  now: number;
  onError: OnReport;
  ended?: Ended;
}) {
  const { about } = work;
  // It has records like a project, and does the work itself.
  const isAlone = about.kind === "build";
  const builder = isAlone ? work : build;
  const threads = [...about.threads, ...(build?.about.threads ?? [])];
  const watches = [...about.watches, ...(build?.about.watches ?? [])];
  const pulls = [...work.pulls, ...(isAlone ? [] : (build?.pulls ?? []))];
  const end = ended ? null : endOfAll(pulls);
  // Until the first pull request, which shows its own range.
  const hasStarted = !ended && builder !== undefined && builder.about.is_unasked && builder.about.reach !== null && pulls.length === 0;
  const notesOf = (kind: NoteKind) => about.notes.filter((note) => note.kind === kind);
  const menu = menuOf({
    tickets: countRows(work, builder),
    // Its range also covers the pull requests that are still to come.
    pulls: pulls.length,
    asked: ended?.count ?? 0,
    talks: threads.length + watches.length + talks.count.told + talks.count.posted,
    mine: threads.filter(({ turn }) => turn === "me").length,
    decision: notesOf("decision").length,
    rejected: notesOf("rejected").length,
    memory: notesOf("memory").length,
  });
  const page = pageIn(useSearch(), menu);
  const name = menu.find((entry) => entry.page === page)?.name;
  useArrival();
  const hasMap = !ended && builder !== undefined && builder.about.tasks.length > 0;
  const wantedTask = numberIn(useHash(), "task");
  const ownTasks = ended ? allByState(about.tasks) : byState(about.tasks, now, wantedTask);
  // Before the first task, all of them would be.
  const untaken = hasMap ? ticketsWithoutTask(work, builder).length : 0;
  // The buttons stay after the first press, because the pull requests that are there already have a button of their own.
  const [isStartShown, setIsStartShown] = useState(hasStarted);
  if (hasStarted && !isStartShown) setIsStartShown(true);
  const { picked, pick } = usePick(work, page === "build" && hasMap ? builder : null);
  const tickets = <TicketList picking={hasMap ? { picked, onPick: pick } : null} work={work} build={ended ? undefined : builder} workspace={workspace} questions={questions} linear={linear} untaken={untaken} now={now} />;
  const lists = (
    <>
      {!ended && !builder && about.range && <WorkRange work={work.id} range={about.range} board={board} onError={onError} />}
      {/* Before the first pull request there is no page for them. */}
      {hasStarted && <p>実装を始めた。自動で進むのは {STEP_NAMES[builder.about.reach ?? "pull"]}まで</p>}
      {isStartShown && !hasStarted && !hasMap && <p>PR ごとの範囲は「PR」のページで変えられる</p>}
      {!ended && !hasMap && builder && (isStartShown || pulls.length === 0) && <ReachOfStart build={builder} onError={onError} />}
      {tickets}
      {!ended && builder && builder.about.tasks.length === 0 && builder.pulls.length === 0 && <p className="muted">エージェントが作業に分けている</p>}
      {ended && builder && builder.about.tasks.length > 0 && (
        <TaskList title={isAlone ? "作業" : "実装の作業"} groups={allByState(builder.about.tasks)} now={now} />
      )}
      {!isAlone && ownTasks.length > 0 && (
        <TaskList title={build ? "仕様の作業" : "作業"} groups={ownTasks} now={now} />
      )}
    </>
  );
  return (
    <>
      <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} face={!ended && <AgentFace work={work} />} name={work.name}>
        {!isAlone && !ended && <span className="phase-label">{PHASE_NAMES[about.phase]}<Extra>の段階</Extra></span>}
        {!ended && <WorkMenu work={work} build={build} questions={questions} onError={onError} />}
      </Bar>
      <div className="project-page">
        <ProjectMenu menu={menu} current={page} />
        <main data-part={`「${name}」`}>
          {ended?.head}
          <TrustRequest work={work} onError={onError} />
          {build && <TrustRequest work={build} onError={onError} />}
          {!isAlone && <Standstill work={work} agent="エージェント" />}
          {builder && <Standstill work={builder} agent="実装のエージェント" />}
          <header>
            <h2>{name}</h2>
            {page === "build" && build && !ended && <AgentButton work={build} onError={onError} />}
          </header>
          {builder && !ended && about.range && <EarlierStops work={work.id} range={about.range} board={board} />}
          {builder && !ended && about.range && <Narrowed work={work.id} range={about.range} onError={onError} />}
          {end && (page === "build" || page === "pulls") && <p>{end}</p>}
          {page === "build" && (
            <>
              <Goal text={about.goal} />
              {unread && <p><a href={`/lessons#work-${work.id}`}>{unread}</a></p>}
              {board && builder && hasMap ? (
                <Columns
                  map={(place) => <RouteMap build={builder} pulls={pulls} board={board} workspace={workspace} now={now} place={place} picked={picked} onPick={pick} onError={onError} />}
                  list={lists}
                  picked={picked && textOf(picked.pick)}
                />
              ) : lists}
            </>
          )}
          {page === "pulls" && <Pulls work={work} build={builder} questions={questions} isEnded={ended !== undefined} now={now} onError={onError} />}
          {page === "asked" && ended?.asked}
          {page === "talks" && (
            <>
              <ul className="entries">
                {inTurnOrder(threads).map((thread) => (
                  <ThreadRow key={thread.id} thread={thread} now={now} />
                ))}
              </ul>
              {watches.length > 0 && (
                <>
                  <h3>見ている Slack の場所</h3>
                  <ul>
                    {watches.map((spot) => (
                      <li key={`${spot.channel}:${spot.thread_ts}`}>
                        <a href={spot.link} target="_blank" rel="noreferrer">
                          {spot.place || spot.channel}
                        </a>
                        {spot.thread_ts && "のスレッド"}
                      </li>
                    ))}
                  </ul>
                </>
              )}
              {talks.posted.length > 0 && (
                <>
                  <h3>{POSTED_TITLE}</h3>
                  <PostedList work={work.id} talks={talks} board={board} />
                </>
              )}
              {talks.told.length > 0 && (
                <>
                  <h3>エージェントに届いた連絡</h3>
                  <ToldList work={work.id} talks={talks} board={board} works={[work, build]} receiverOf={isAlone ? undefined : (one) => (one.work === work.id ? "案件" : "実装")} />
                </>
              )}
            </>
          )}
          {(page === "decision" || page === "rejected" || page === "memory") && <Notes key={page} notes={notesOf(page)} now={now} />}
        </main>
      </div>
    </>
  );
}
