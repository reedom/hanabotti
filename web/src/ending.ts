import type { ProductionItem } from "./generated/ProductionItem";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Task } from "./generated/Task";
import type { WorkCard } from "./generated/WorkCard";

/** What stops, or stays unfinished, when a work ends together with its build. */
export type Ending = {
  tasks: Task[];
  pulls: PullCard[];
  questions: Question[];
  agents: string[];
  /** What is left to do until it is in production. The page about that keeps it. */
  items: ProductionItem[];
};

export function endingOf(work: WorkCard, build: WorkCard | undefined, questions: Question[], items: ProductionItem[]): Ending {
  const parts = build && build !== work ? [work, build] : [work];
  const asked = questions.filter((question) => question.state === "open" && parts.some(({ id }) => id === question.work));
  const nameOf = (part: WorkCard) => (part.about.kind === "project" ? "案件のエージェント" : part === work ? "エージェント" : "実装のエージェント");
  return {
    tasks: parts.flatMap(({ about }) => about.tasks).filter(({ state }) => state !== "done"),
    pulls: parts.flatMap(({ pulls }) => pulls).filter(({ state }) => state === "open"),
    // The card of one may belong to another project, which goes on.
    questions: asked.filter(({ shown_with }) => !asked.some(({ id }) => id === shown_with)),
    items: items.filter((item) => item.state === "open" && parts.some(({ id }) => id === item.work)),
    agents: parts
      .filter(({ session }) => session !== null)
      .map((part) => {
        const count = part.session?.subagents?.length ?? 0;
        return count > 0 ? `${nameOf(part)}（サブエージェント ${count} 体）` : nameOf(part);
      }),
  };
}

/** A project and a work of its own end by themselves. A build ends with its project, and the concierge never does. */
export const canEnd = ({ about }: WorkCard) => about.kind !== "concierge" && about.project === null;

export const nounOf = ({ about }: WorkCard) => (about.kind === "project" ? "案件" : "作業");
