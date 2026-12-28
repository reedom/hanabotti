import { useState } from "react";
import type { Task } from "./generated/Task";
import { Linked } from "./Linked";
import { type byState, changedOn } from "./projects";
import { Asking, Group, Groups, InLine, TaskMark } from "./TicketList";
import { Waiting } from "./Waiting";
import { waitsOf } from "./waits";

/** While it is closed, a press anywhere opens it, so its links wait until then. */
function TaskRow({ task, now }: { task: Task; now: number }) {
  const [isOpen, setIsOpen] = useState(false);
  const hasMore = task.note !== "";
  const waits = waitsOf(task, now);
  const head = (
    <>
      <span className="title"><Linked text={task.title} isPlain={hasMore && !isOpen} /></span>
      <time className="muted" dateTime={new Date(task.updated_at).toISOString()}>{changedOn(task.updated_at, now)}</time>
    </>
  );
  return (
    <li id={`task-${task.id}`} data-part={`作業 ${task.id}`}>
      {hasMore ? (
        <details onToggle={(event) => setIsOpen(event.currentTarget.open)}>
          <summary>
            {head}
            {!isOpen && task.state !== "done" && <span className="note muted"><Linked text={task.note} isPlain /></span>}
          </summary>
          <p className="muted"><Linked text={task.note} /></p>
        </details>
      ) : (
        <div className="head">{head}</div>
      )}
      {waits && <Waiting waits={waits} />}
      {(task.ahead !== null || task.question !== null) && (
        <p>
          {task.ahead !== null && <InLine ahead={task.ahead} />}
          {task.question !== null && <Asking question={task.question} />}
        </p>
      )}
    </li>
  );
}

/** The tasks of an agent, by their state. Those that ended are folded. */
export function TaskList({ title, groups, now }: { title: string; groups: ReturnType<typeof byState>; now: number }) {
  return (
    <div className="ticket-list task-list">
      <div className="list-head">
        <h3>{title}</h3>
      </div>
      <Groups groups={groups.map((group) => ({ ...group, isFolded: group.state === "done" }))}>
        {({ state, name, tasks, isFolded }) => (
          <Group key={state} name={name} count={tasks.length} isFolded={isFolded} mark={<TaskMark state={state} />}>
            {tasks.map((task) => (
              <TaskRow key={task.id} task={task} now={now} />
            ))}
          </Group>
        )}
      </Groups>
    </div>
  );
}
