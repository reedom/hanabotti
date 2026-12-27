import { focusAgent, type OnReport } from "./api";
import type { WorkCard } from "./generated/WorkCard";
import { useTerminalName } from "./Linked";

export function AgentButton({ work, onError }: { work: WorkCard; onError: OnReport }) {
  const terminal = useTerminalName();
  const { session } = work;
  if (!session?.block) return <span className="quiet">{session ? "エージェントを起動中" : "エージェントなし"}</span>;
  return (
    <button type="button" onClick={async () => onError(await focusAgent(work.id))}>
      {terminal} で開く
    </button>
  );
}
