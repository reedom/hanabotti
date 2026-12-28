import type { PullCard } from "./generated/PullCard";
import type { PullKey } from "./generated/PullKey";
import type { WorkCard } from "./generated/WorkCard";
import { pullUrl } from "./labels";

const isSame = (one: PullKey, other: PullKey) => one.repo === other.repo && one.number === other.number;

export const cardOf = (pull: PullKey, work: WorkCard | null): PullCard | null => work?.pulls.find((card) => isSame(card, pull)) ?? null;

export const workOfPull = (pull: PullKey, works: WorkCard[]): WorkCard | null => works.find((work) => cardOf(pull, work) !== null) ?? null;

/** Another one when what the agent has said is new, or is old by now. */
export const versionOf = (card: PullCard | null) => `${card?.explained_at} ${card?.head}`;

export const changesUrl = ({ repo, number }: PullKey) => `/pulls/${repo}/${number}`;

export const diffUrl = (pull: PullKey) => `${pullUrl(pull)}/files`;

export function pullOfPath(path: string): PullKey | null {
  const found = /^\/pulls\/([\w.-]+\/[\w.-]+)\/(\d+)$/.exec(path);
  return found?.[1] ? { repo: found[1], number: Number(found[2]) } : null;
}
