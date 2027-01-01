import type { Task } from "./generated/Task";
import type { Thread } from "./generated/Thread";
import type { WorkCard } from "./generated/WorkCard";

/** The weekdays after the one on which it began, up to today. Nobody is expected to answer on a weekend. */
export function weekdaysSince(since: number, now: number): number {
  const date = new Date(since);
  const today = new Date(now);
  today.setHours(0, 0, 0, 0);
  let count = 0;
  for (date.setHours(0, 0, 0, 0), date.setDate(date.getDate() + 1); date <= today; date.setDate(date.getDate() + 1)) {
    if (date.getDay() % 6 !== 0) count += 1;
  }
  return count;
}

/** Null until a weekday has passed, and once somebody has answered. */
export function daysText(since: number | null, now: number): string | null {
  const days = since === null ? 0 : weekdaysSince(since, now);
  return days === 0 ? null : `${days} 日`;
}

/** `work` is the project, also when its build waits. */
export type AwaitedAnswer = { work: WorkCard; thread: Thread; since: number; tasks: Task[] };

/** What the user waits for from others in all works. The longest wait comes first. */
export function awaitedOf(works: WorkCard[]): AwaitedAnswer[] {
  const isHeldBy = (task: Task, thread: Thread) =>
    task.state === "stopped" && task.waits.some(({ awaited, is_over }) => !is_over && awaited.kind === "thread" && awaited.id === thread.id);
  return works
    .flatMap((own) => {
      const work = works.find(({ id }) => id === own.about.project) ?? own;
      return own.about.threads.flatMap((thread) =>
        thread.waiting_since === null ? [] : [{ work, thread, since: thread.waiting_since, tasks: own.about.tasks.filter((task) => isHeldBy(task, thread)) }],
      );
    })
    .toSorted((left, right) => left.since - right.since);
}
