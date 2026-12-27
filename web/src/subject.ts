import type { BoardBody } from "./generated/BoardBody";
import type { Said } from "./generated/Said";
import { homeOf } from "./lessons";
import { conciergeOf, ownerOf, type Peer } from "./peers";

/** The service refuses more. `src/quotes.rs` has the same number. */
const MAX_SOURCE = 300;

/** From the whole screen to its smallest part, which says the most. So the beginning goes when it gets too long. */
export function sourceOf(parts: string[]): string {
  const all = [...parts.join(" > ").replace(/\p{Surrogate}/gu, "\uFFFD")];
  return all.length > MAX_SOURCE ? `…${all.slice(1 - MAX_SOURCE).join("")}` : all.join("");
}

/** Who answers for a part of the screen. `about` is null where that has to do with no work or with several. */
export function peerAbout(about: number | null, board: BoardBody | null): Peer {
  const works = board?.works ?? [];
  const closed = board?.closed ?? [];
  // The agent of a project passes on what its build has to know.
  return (about === null ? null : ownerOf(homeOf(about, works, closed), works, closed)) ?? conciergeOf(works);
}

/** The same one, as it is now. Null when its work was removed. */
export function peerNow(peer: Peer, board: BoardBody | null): Peer | null {
  const works = board?.works ?? [];
  return peer.key === "concierge" ? conciergeOf(works) : ownerOf(peer.id, works, board?.closed ?? []);
}

export const receiverName = ({ key, name, work }: Peer) => (key === "concierge" || !work ? name : `「${work.name}」のエージェント`);

export type Exchange = { instruction: Extract<Said, { kind: "instruction" }>; replies: Extract<Said, { kind: "reply" }>[] };

/** What the panel has sent, by the ids that the page gave, with the answers. */
export function exchangesOf(said: Said[], sent: string[]): Exchange[] {
  return said.flatMap((one) => {
    if (one.kind !== "instruction" || one.page_id === null || !sent.includes(one.page_id)) return [];
    return [{ instruction: one, replies: said.filter((other) => other.kind === "reply" && other.instruction === one.id) as Exchange["replies"] }];
  });
}

/**
 * The last reply to mark as seen when the panel shows some. The mark covers all replies before it too, so there is
 * none while one that the panel does not show is among the `unseen`.
 */
export function seenIn(said: Said[], exchanges: Exchange[], unseen: number): number | null {
  if (unseen === 0) return null;
  const shown = new Set(exchanges.flatMap(({ replies }) => replies.map(({ id }) => id)));
  const latest = said.flatMap((one) => (one.kind === "reply" ? [one.id] : [])).toSorted((left, right) => right - left).slice(0, unseen);
  return latest.length === unseen && latest.every((id) => shown.has(id)) ? (latest[0] ?? null) : null;
}
