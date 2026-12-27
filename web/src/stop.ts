import type { BoardBody } from "./generated/BoardBody";
import type { PullKey } from "./generated/PullKey";
import type { Stopped } from "./generated/Stopped";

const pullName = ({ repo, number }: PullKey) => `${repo.split("/")[1]} #${number}`;

const agentName = (board: BoardBody, id: number): string => {
  const work = board.works.find((work) => work.id === id);
  if (!work) return "終えた仕事のエージェント";
  if (work.about.kind === "concierge") return "総合コンシェルジュ";
  const project = work.about.project === null ? undefined : board.works.find(({ id }) => id === work.about.project);
  return project ? `「${project.name}」の実装のエージェント` : `「${work.name}」のエージェント`;
};

/** What was under way when the user stopped everything, and cannot be taken back. Empty once all is still. */
export function stillGoing(stopped: Stopped, board: BoardBody): string[] {
  return [
    ...stopped.agents.map((id) => `${agentName(board, id)}: いまのコマンドが終わると止まる`),
    ...stopped.merges.map((pull) => `${pullName(pull)}: GitHub にマージを頼んだ後`),
    ...stopped.sending.map((title) => `「${title}」: 送っている途中`),
  ];
}

/** What begins to move when it goes on. Only the parts that have something. */
export function goingOn({ next }: Stopped, board: BoardBody): { name: string; items: string[]; count: number }[] {
  const named = (name: string, items: string[]) => ({ name, items, count: items.length });
  return [
    named("マージの条件がそろった PR。CI とレビューをもう一度確かめてから、自動でマージする", next.merges.map(pullName)),
    named("途中で止めたエージェント。続きから始める", next.agents.map((id) => agentName(board, id))),
    { name: "まだ読まれていない連絡と答え", items: [], count: next.news },
    { name: "枠を待っている作業", items: [], count: next.tasks },
    { name: "承認なしで送る Linear のコメント", items: [], count: next.comments },
  ].filter(({ count }) => count > 0);
}
