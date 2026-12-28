import { AgentButton } from "./AgentButton";
import type { OnReport } from "./api";
import type { WorkCard } from "./generated/WorkCard";
import { reachTab } from "./labels";
import { useTerminalName } from "./Linked";

/** Only the user decides about it, in the tab of the agent. With `onError`, a button opens that tab. */
export function TrustRequest({ work, onError }: { work: WorkCard; onError?: OnReport }) {
  const terminal = useTerminalName();
  const folder = work.session?.trust_folder;
  const workspace = work.session?.workspace;
  if (!folder) return null;
  return (
    <p className="trust">
      <span>
        <b>フォルダの確認待ち</b>: <code>{folder}</code> を信頼するかを、{reachTab(terminal)}{workspace && `ワークスペース「${workspace}」の`}タブ「{work.name}」で選ぶ
      </span>
      {onError && <AgentButton work={work} onError={onError} />}
    </p>
  );
}
