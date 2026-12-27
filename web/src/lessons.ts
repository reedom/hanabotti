import type { ClosedWork } from "./generated/ClosedWork";
import type { Question } from "./generated/Question";
import type { WorkCard } from "./generated/WorkCard";
import { isAtEnd, isSingle } from "./labels";

/** The work that a lesson is shown with. A build shows inside its project, also after both have ended. */
export const homeOf = (work: number, works: WorkCard[], closed: ClosedWork[]): number =>
  works.find(({ id }) => id === work)?.about.project ?? closed.find(({ build }) => build === work)?.id ?? work;

/** Undefined for a work that was removed. */
export const nameOf = (work: number, works: WorkCard[], closed: ClosedWork[]): string | undefined =>
  works.find(({ id }) => id === work)?.name ?? closed.find(({ id, build }) => id === work || build === work)?.name;

export type Group = { work: number; name: string; lessons: Question[] };

/** `shown` are those that the user has read on this visit. They keep their place. */
export function groupLessons(lessons: Question[], works: WorkCard[], closed: ClosedWork[], shown: number[]): Group[] {
  const groups = new Map<number, Question[]>();
  const listed = lessons.filter(({ id, state }) => state === "unread" || shown.includes(id)).toSorted((left, right) => left.id - right.id);
  for (const lesson of listed) {
    const home = homeOf(lesson.work, works, closed);
    groups.set(home, [...(groups.get(home) ?? []), lesson]);
  }
  return [...groups].map(([work, own]) => ({
    work,
    name: nameOf(work, works, closed) ?? "片付けた仕事",
    lessons: [...own.filter(({ depth }) => depth === "must"), ...own.filter(({ depth }) => depth !== "must")],
  }));
}

export type Count = { must: number; skim: number };

/** The unread lessons of one work with its build, or of all works. */
export function countUnread(lessons: Question[], works: WorkCard[], closed: ClosedWork[], work?: number): Count {
  const unread = lessons.filter((lesson) => lesson.state === "unread" && (work === undefined || homeOf(lesson.work, works, closed) === work));
  const must = unread.filter(({ depth }) => depth === "must").length;
  return { must, skim: unread.length - must };
}

export function countLabel({ must, skim }: Count): string | null {
  const parts = [must > 0 && `必ず理解する ${must}`, skim > 0 && `目を通す ${skim}`].filter(Boolean);
  return parts.length > 0 ? parts.join("、") : null;
}

/** Works that went as far as they can while the user still has to understand something. */
export function overdue(lessons: Question[], works: WorkCard[], questions: Question[]): { work: WorkCard; must: number }[] {
  return works
    .filter((work) => isSingle(work) || work.about.kind === "project")
    .filter((work) => {
      const parts = works.filter((one) => one === work || one.about.project === work.id).filter(({ about, pulls }) => pulls.length > 0 || about.kind === "build");
      return parts.length > 0 && parts.every((part) => isAtEnd(part, questions));
    })
    .map((work) => ({ work, must: countUnread(lessons, works, [], work.id).must }))
    .filter(({ must }) => must > 0);
}

/** The document that a path like /documents/12 opens. */
export function documentId(path: string): number | null {
  const id = /^\/documents\/(\d+)$/.exec(path)?.[1];
  return id === undefined ? null : Number(id);
}

/** The question or lesson that a path like /questions/12 opens. */
export function questionId(path: string): number | null {
  const id = /^\/questions\/(\d+)$/.exec(path)?.[1];
  return id === undefined ? null : Number(id);
}
