import type { CSSProperties, KeyboardEvent, MouseEvent, ReactNode } from "react";
import type { LinearState } from "./generated/LinearState";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Task } from "./generated/Task";
import type { TaskState } from "./generated/TaskState";
import type { WorkCard } from "./generated/WorkCard";
import { isFailing, linearUrl, pullLabels, pullUrl } from "./labels";
import { Linked } from "./Linked";
import { isSame, type Pick, type Picked, textOf } from "./pick";
import { changedOn, parentOf, splitTitle, type TicketRow, tasksWithoutTicket, ticketGroups } from "./projects";

/** The kind of state in Linear that looks like the state of a task. */
const LOOKS: Record<TaskState, string> = { running: "started", waiting: "started", stopped: "unstarted", done: "completed" };

/** A row has room for no more in a narrow window. */
const PULLS_IN_ROW = 2;

/** A circle that fills up. The heading of the group says the state in words. */
function StateMark({ kind, progress }: { kind: string; progress: number }) {
  // The length around a circle with the radius of the pie.
  const around = 2 * Math.PI * 2.5;
  return (
    <svg className="state-mark" data-kind={kind} viewBox="0 0 16 16" aria-hidden="true">
      <circle className="ring" cx="8" cy="8" r="6.5" />
      {kind === "started" && (
        <circle className="pie" cx="8" cy="8" r="2.5" strokeDasharray={`${(around * progress) / 1000} ${around}`} />
      )}
      {kind === "completed" && <path d="m5 8.2 2.1 2.1L11 6.2" />}
      {(kind === "canceled" || kind === "duplicate") && <path d="m5.7 5.7 4.6 4.6m0-4.6-4.6 4.6" />}
    </svg>
  );
}

/** The state of a task, for a heading that says it in words. */
export const TaskMark = ({ state }: { state: TaskState }) => <StateMark kind={LOOKS[state]} progress={500} />;

export function Group({ name, count, isFolded, mark, children }: { name: string; count: number; isFolded: boolean; mark: ReactNode; children: ReactNode }) {
  return (
    // Left to the browser to open and close, so that it stays as it is when new data arrives.
    <details className="group-box" open={!isFolded}>
      <summary>
        {mark}
        <span className="name">{name}</span> <span className="muted">{count}</span>
      </summary>
      <ul>{children}</ul>
    </details>
  );
}

/** The groups that ended come last, side by side, because they are seldom of interest. */
export function Groups<T extends { isFolded: boolean }>({ groups, children }: { groups: T[]; children: (group: T) => ReactNode }) {
  const ended = groups.filter(({ isFolded }) => isFolded);
  return (
    <>
      {groups.filter(({ isFolded }) => !isFolded).map(children)}
      {ended.length > 0 && <div className="ended-groups">{ended.map(children)}</div>}
    </>
  );
}

export const Asking = ({ question }: { question: number }) => (
  <a className="mark waiting" href={`#question-${question}`}>
    回答待ち
  </a>
);

export const InLine = ({ ahead }: { ahead: number }) => <span className="mark muted">枠を待っている（前に {ahead} 件）</span>;

function Pull({ pull }: { pull: PullCard }) {
  const label = pullLabels(pull)[0];
  const tone = isFailing(pull) ? "bad" : label?.tone;
  return (
    <a className="mark" data-tone={tone} href={pullUrl(pull)} target="_blank" rel="noreferrer" title={`${pull.repo}: ${label?.text ?? ""}`}>
      #{pull.number}
      {isFailing(pull) && <span>{pull.checks.some(({ state }) => state === "failed") ? " CI 失敗" : " 衝突"}</span>}
    </a>
  );
}

/** What is chosen, and what a press on a row does. Null where there is no map that would show it. */
export type Picking = { picked: Picked | null; onPick: (pick: Pick | null) => void } | null;

/** Whether a press is about the row itself, and not about something in it or the end of marking its text. */
export function isRowPress({ target, currentTarget }: MouseEvent<HTMLElement>): boolean {
  const isElsewhere = target instanceof Element && target.closest("a, button") !== null;
  const selection = getSelection();
  return !isElsewhere && !(selection !== null && !selection.isCollapsed && selection.containsNode(currentTarget, true));
}

/** For a row that a press chooses, and for its title, which the keys reach. */
function pickable(picking: Picking, own: Pick, isShown: boolean) {
  if (!picking) return { row: {}, title: {} };
  const isPicked = isSame(picking.picked?.pick ?? null, own);
  const press = () => picking.onPick(isPicked ? null : own);
  return {
    row: {
      "data-row": textOf(own),
      "data-picked": isShown,
      onClick: (event: MouseEvent<HTMLElement>) => {
        if (isRowPress(event)) press();
      },
    },
    // Not a button element, whose text cannot be marked.
    title: {
      role: "button",
      tabIndex: 0,
      "aria-pressed": isPicked,
      onKeyDown: (event: KeyboardEvent) => {
        if (event.target !== event.currentTarget || event.repeat || (event.key !== "Enter" && event.key !== " ")) return;
        event.preventDefault();
        press();
      },
    },
  };
}

function Row({ row, listed, workspace, now, picking }: { row: TicketRow; listed: string[]; workspace: string | null; now: number; picking: Picking }) {
  const { key, copy, pulls, isRunning, ahead, question } = row;
  // The section below has all of them.
  const shown = pulls.toSorted((left, right) => Number(isFailing(right)) - Number(isFailing(left))).slice(0, PULLS_IN_ROW);
  const url = copy?.url || linearUrl(key, workspace);
  const changed = copy && changedOn(copy.updated_at, now);
  const parent = parentOf(copy, listed);
  const { labels, rest } = splitTitle(copy?.title ?? "");
  const own = pickable(picking, { kind: "ticket", key }, picking?.picked?.tickets.includes(key) ?? false);
  const title = (
    <span className="title" {...own.title}>
      {labels && <small>{labels} </small>}
      {rest || (picking && key)}
    </span>
  );
  const name = <><span className="key">{key}</span>{title}</>;
  return (
    <li id={`ticket-${key}`} {...own.row} data-part={`チケット ${key}`}>
      {picking && url ? (
        <span className="ticket-name">
          <a className="key" href={url} target="_blank" rel="noreferrer">{key}</a>
          {title}
        </span>
      ) : url ? (
        <a className="ticket-name" href={url} target="_blank" rel="noreferrer">
          {name}
        </a>
      ) : (
        <span className="ticket-name">{name}</span>
      )}
      <span className="marks">
        {isRunning && <span className="mark" data-tone="running">作業中</span>}
        {!isRunning && ahead !== null && <InLine ahead={ahead} />}
        {question !== null && <Asking question={question} />}
        {shown.map((pull) => (
          <Pull key={`${pull.repo}#${pull.number}`} pull={pull} />
        ))}
        {pulls.length > shown.length && <span className="mark muted">ほか {pulls.length - shown.length} 件</span>}
      </span>
      <span className="assignee muted">{copy?.assignee}</span>
      {changed && (
        <time className="muted" dateTime={copy.updated_at}>
          {changed}
        </time>
      )}
      {parent && <span className="parent muted">親: <Linked text={parent} /></span>}
    </li>
  );
}

/** A task that no ticket stands for. */
function PlainRow({ task, picking }: { task: Task; picking: Picking }) {
  const own = pickable(picking, { kind: "task", id: task.id }, picking?.picked?.tasks.some(({ id }) => id === task.id) ?? false);
  return (
    <li id={`task-${task.id}`} data-task {...own.row} data-part={`作業 ${task.id}`}>
      <span className="title" {...own.title}><Linked text={task.title} isPlain={picking !== null} /></span>
      <span className="marks">
        {task.ahead !== null && <InLine ahead={task.ahead} />}
        {task.question !== null && <Asking question={task.question} />}
      </span>
    </li>
  );
}

/** How many rows the list has. */
export function countRows(work: WorkCard, build: WorkCard | undefined): number {
  const listed = [...new Set([...work.about.tickets, ...work.about.ticket_copies.map(({ key }) => key)])];
  return listed.length + tasksWithoutTicket(build?.about.tasks ?? [], listed).flatMap(({ tasks }) => tasks).length;
}

/** The tickets of a project by their state, and the tasks of its build that have none. */
export function TicketList({
  work,
  build,
  workspace,
  questions,
  linear,
  untaken,
  now,
  picking,
}: {
  work: WorkCard;
  build: WorkCard | undefined;
  workspace: string | null;
  questions: Question[];
  linear: LinearState;
  /** How many tickets no task has yet. */
  untaken: number;
  now: number;
  picking: Picking;
}) {
  const ownTasks: Task[] = build?.about.tasks ?? [];
  const groups = ticketGroups({
    keys: work.about.tickets,
    copies: work.about.ticket_copies,
    tasks: build === work ? ownTasks : [...ownTasks, ...work.about.tasks],
    pulls: build === work ? work.pulls : [...work.pulls, ...(build?.pulls ?? [])],
    questions,
  });
  const hasTickets = groups.length > 0;
  const rows = groups.flatMap((group) => group.rows);
  const listed = rows.map(({ key }) => key);
  const others = tasksWithoutTicket(ownTasks, listed);
  if (!hasTickets && others.length === 0) return null;
  return (
    <div
      className="ticket-list"
      data-assigned={rows.some(({ copy }) => copy?.assignee)}
      // The same in every group, so that the titles stay in line.
      style={{ "--key": `${Math.max(0, ...listed.map(({ length }) => length))}ch` } as CSSProperties}
    >
      {hasTickets && (
        <div className="list-head">
          <h3>チケット</h3>
          {untaken > 0 && <span className="muted">まだどの作業にも入っていないチケットが {untaken} 件</span>}
        </div>
      )}
      {hasTickets && linear === "failing" && <p className="warning">Linear から取得できていない。表示は最後に取得した内容</p>}
      {hasTickets && linear === "no_key" && <p className="muted">Linear の API キーが無いので、題名と状態を取得できない</p>}
      <Groups groups={groups}>
        {({ kind, name, progress, isFolded, rows }) => (
          <Group key={`${kind}:${name}`} name={name} count={rows.length} isFolded={isFolded} mark={<StateMark kind={kind} progress={progress} />}>
            {rows.map((row) => (
              <Row key={row.key} row={row} listed={listed} workspace={workspace} now={now} picking={picking} />
            ))}
          </Group>
        )}
      </Groups>
      {others.length > 0 && (
        <div className="list-head">
          <h3>{hasTickets ? "チケットの無い作業" : "作業"}</h3>
        </div>
      )}
      <Groups groups={others}>
        {({ state, name, isFolded, tasks }) => (
          <Group key={state} name={name} count={tasks.length} isFolded={isFolded} mark={<TaskMark state={state} />}>
            {tasks.map((task) => <PlainRow key={task.id} task={task} picking={picking} />)}
          </Group>
        )}
      </Groups>
    </div>
  );
}
