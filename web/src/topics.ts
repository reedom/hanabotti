import type { Topic } from "./generated/Topic";
import type { InstructionDraft } from "./pictures";
import { countOf } from "./pictures";

/** A thread. The page does not learn the number of one that it has just begun, but knows what it called the first words. */
export type TopicAt = { id: number } | { begun_with: string };

/** Where the browser keeps what the user has begun to write. Without `topic`, that begins a thread. */
export const draftOf = (peer: string, topic: number | null) => (topic === null ? `instruction:${peer}` : `instruction:${peer}:${topic}`);

export function hasBegun(peer: string, topic: number, read: (key: string) => string | null = (key) => localStorage.getItem(key)): boolean {
  const key = draftOf(peer, topic);
  const stored = read(key);
  return (stored !== null && (JSON.parse(stored) as InstructionDraft).text.trim() !== "") || countOf(key, read) > 0;
}

/** The thread where the user was the last time. Null for the list. */
export function placeFrom(stored: string | null): TopicAt | null {
  if (stored === null) return null;
  const { id } = JSON.parse(stored) as { id?: unknown };
  return typeof id === "number" ? { id } : null;
}

export const queryOf = (at: TopicAt): Record<string, string> => ("id" in at ? { topic: `${at.id}` } : { begun_with: at.begun_with });

/** The thread, and the time in it, to which an address like "#talk-3-1798" leads. Null for another one. */
export function talkIn(hash: string): { topic: number | null; at: number | null } | null {
  const found = /^#talk(?:-(\d+)(?:-(\d+))?)?$/.exec(hash);
  if (!found) return null;
  const [, topic, at] = found;
  return { topic: topic === undefined ? null : Number(topic), at: at === undefined ? null : Number(at) };
}

/** The threads that the list showed when the user opened it, and those that lay below it, because they were put away. */
export type Sections = { list: number[]; shelf: number[] };

/** `kept` has just been put away in the thread itself, so the list still offers to undo that. */
export function sectionsOf(topics: Topic[], kept: number | null): Sections {
  const isListed = ({ id, is_shelved }: Topic) => !is_shelved || id === kept;
  return { list: topics.filter(isListed).map(({ id }) => id), shelf: topics.filter((topic) => !isListed(topic)).map(({ id }) => id) };
}

/** A thread stays in its section while the user looks, whatever they do with it, so that nothing moves under the pointer.
 * One from the shelf goes to the end of the list only when something new has brought it back. */
export function inSections(topics: Topic[], sections: Sections, restored: number[]): { list: Topic[]; shelf: Topic[] } {
  const isOnShelf = ({ id, is_shelved }: Topic) => sections.shelf.includes(id) && (is_shelved || restored.includes(id));
  return {
    list: arranged(topics.filter((topic) => !isOnShelf(topic)), sections.list),
    shelf: arranged(topics.filter(isOnShelf), sections.shelf),
  };
}

/** Rows stay in the order in which the user saw them first. Those that came since go to the end, where they move nothing. */
export function arranged<T extends { id: number }>(topics: T[], order: number[]): T[] {
  const known = order.flatMap((id) => topics.find((topic) => topic.id === id) ?? []);
  return [...known, ...topics.filter(({ id }) => !order.includes(id))];
}
