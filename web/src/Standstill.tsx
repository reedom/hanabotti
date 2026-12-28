import type { WorkCard } from "./generated/WorkCard";
import { silenceOf } from "./labels";

/** Tells that an agent does not respond, or that a limit keeps it. `agent` names it. */
export function Standstill({ work, agent }: { work: WorkCard; agent: string }) {
  const { session } = work;
  if (!session?.is_unresponsive && !session?.limit) return null;
  return <p className={session.is_unresponsive ? "warning" : "muted"}>{silenceOf(work, agent)}</p>;
}
