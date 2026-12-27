import type { Hindrance } from "./generated/Hindrance";
import type { Reason } from "./generated/Reason";
import type { ClosedWork } from "./generated/ClosedWork";
import type { Said } from "./generated/Said";
import type { Unseen } from "./generated/Unseen";
import type { WorkCard } from "./generated/WorkCard";
import type { WorkKind } from "./generated/WorkKind";
import { stateNameOf } from "./labels";

/** Whom the user talks with. */
export type Peer = {
  /** The browser keeps what the user has begun to write under it. */
  key: string;
  /** Null until the user starts the concierge. */
  id: number | null;
  /** What the button that chooses it says. */
  scope: string;
  name: string;
  /** Missing without an agent that could ever answer. */
  work: WorkCard | undefined;
  isEnded: boolean;
};

const scopeOf = (kind: WorkKind) => (kind === "project" ? "この案件" : "この作業");

const peerOf = (id: number, scope: string, work: WorkCard | undefined): Peer => ({ key: String(id), id, scope, name: `${scope}のエージェント`, work, isEnded: work === undefined });

/** The one that the page is about. Null on a page about all of them. An agent of a build takes its specification from its project, so `id` is never such a build. */
export function ownerOf(id: number | null, works: WorkCard[], closed: ClosedWork[]): Peer | null {
  const work = works.find((one) => one.id === id);
  if (work) return work.about.kind === "concierge" ? null : peerOf(work.id, scopeOf(work.about.kind), work);
  const ended = closed.find((one) => one.id === id);
  return ended ? peerOf(ended.id, scopeOf(ended.kind), undefined) : null;
}

export function conciergeOf(works: WorkCard[]): Peer {
  const work = works.find(({ about }) => about.kind === "concierge");
  return { key: "concierge", id: work?.id ?? null, scope: "全体", name: "総合コンシェルジュ", work, isEnded: false };
}

export function stateOf({ work, isEnded }: Peer): string {
  if (isEnded) return "終えた";
  return work ? stateNameOf(work.session) : "始めていない";
}

/** An agent keeps the version with which it started. Null until it has told. */
export function versionOf({ work }: Peer, installed: string | null): string | null {
  const version = work?.session?.version ?? null;
  if (version === null) return null;
  const isOther = installed !== null && installed !== version;
  return `Claude Code ${version}${isOther ? `（起動し直すと ${installed}）` : ""}`;
}

const WAITS: Record<Hindrance, string> = {
  unknown: "次にターンが終わる",
  turn: "いまの作業が終わる",
  subagents: "サブエージェントが終わる",
  news: "届いた連絡への対応が終わる",
  prompt: "許可や質問に答えてもらう",
  screen: "タブの入力欄が空く",
};

const REASONS: Record<Reason, string> = {
  claude: "Claude Code の更新",
  rules: "決まりの変更",
  settings: "設定の変更",
};

/** What keeps an old agent from its restart, or how the last one failed. Null when there is nothing to tell. */
export function restartOf({ work }: Peer): string | null {
  const restart = work?.session?.restart ?? null;
  if (restart === null || restart.stage === "done") return null;
  if (restart.stage === "failed") return "起動し直せず、前のまま動いている";
  if (restart.stage === "started_over") return "会話を引き継げず、記録から新しく始めた";
  const why = restart.reasons.length > 0 ? `${restart.reasons.map((reason) => REASONS[reason]).join("と")}を反映するため、` : "";
  if (restart.stage !== "asked") return `${why}起動し直している`;
  return why + (restart.waits_for ? `${WAITS[restart.waits_for]}のを待って起動し直す` : "順番が来たら起動し直す");
}

/** Why nothing can be sent now. */
export function refusalOf({ work, isEnded }: Peer): string | null {
  if (isEnded) return "終えたので、読めるだけ。再開すると書ける";
  if (!work) return "総合コンシェルジュをまだ始めていないので、送れない";
  return work.session ? null : "エージェントがいないので、送れない";
}

const WORKING = "読んだ。対応中";
export type Progress = { instruction: number; text: string; /** The agent has read it and works on it now. */ isWorking: boolean };

/** What became of the last instruction. Null once it has an answer, or when nobody works on it any more. */
export function progressOf(said: Said[], work: WorkCard | undefined, isStopped = false): Progress | null {
  const last = said.findLast((one) => one.kind === "instruction");
  if (!last || said.some((one) => one.kind === "reply" && one.instruction === last.id)) return null;
  const text = progressText(last.is_read, work, isStopped);
  return text === null ? null : { instruction: last.id, text, isWorking: text === WORKING };
}

/** The same for an instruction without an answer. */
export function progressText(isRead: boolean, work: WorkCard | undefined, isStopped: boolean): string | null {
  if (!work) return null;
  const { session } = work;
  const isBusy = session !== null && !session.is_idle && !session.is_unresponsive && !session.trust_folder;
  if (isRead) return isBusy ? WORKING : "読んだ";
  if (session?.trust_folder) return "届いた（フォルダの確認に答えると読む）";
  if (session?.is_unresponsive) return "届いた（エージェントが反応していない）";
  return isStopped ? "預かった。再開すると届く" : "届いた";
}

/** The numbers follow the order in which the replies came. */
export function latestReply(said: Said[]): number | null {
  const replies = said.flatMap((one) => (one.kind === "reply" ? [one.id] : []));
  return replies.length > 0 ? Math.max(...replies) : null;
}

export const unseenOf = ({ id }: Peer, unseen: Unseen[]): number => unseen.find(({ work }) => work === id)?.count ?? 0;

/** Leaves out what is the same today. */
export function shortTime(at: number, now: number): string {
  const [date, today] = [new Date(at), new Date(now)];
  const time = date.toLocaleTimeString("ja-JP", { hour: "2-digit", minute: "2-digit" });
  if (date.toDateString() === today.toDateString()) return time;
  const day = `${date.getMonth() + 1}/${date.getDate()}`;
  return `${date.getFullYear() === today.getFullYear() ? day : `${date.getFullYear()}/${day}`} ${time}`;
}
