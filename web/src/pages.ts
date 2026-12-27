import type { Note } from "./generated/Note";
import type { NoteKind } from "./generated/NoteKind";

/** What the menu of a project leads to. */
export type Page = "build" | "pulls" | "asked" | "talks" | NoteKind;

const NAMES: [Page, string, "record"?][] = [
  ["build", "実装"],
  ["pulls", "PR"],
  ["asked", "質問と答え"],
  ["talks", "やり取り"],
  ["decision", "決めたこと", "record"],
  ["rejected", "見送った案", "record"],
  ["memory", "覚えていること", "record"],
];

export type Counts = {
  tickets: number;
  pulls: number;
  /** Only for a project that has ended. The questions of the others are beside the page. */
  asked: number;
  talks: number;
  /** The talks in which the user is next. */
  mine: number;
} & Record<NoteKind, number>;

export type Entry = { page: Page; name: string; count: number; mine: number; isRecord: boolean };

/** Without the pages that are empty. The first one has the goal. */
export function menuOf(counts: Counts): Entry[] {
  return NAMES.map(([page, name, kind]) => ({
    page,
    name,
    count: page === "build" ? counts.tickets : counts[page],
    mine: page === "talks" ? counts.mine : 0,
    isRecord: kind === "record",
  })).filter(({ page, count }) => page === "build" || count > 0);
}

export function pageIn(search: string, menu: Entry[]): Page {
  const wanted = new URLSearchParams(search).get("page");
  return menu.find(({ page }) => page === wanted)?.page ?? "build";
}

const plain = (text: string) => text.normalize("NFKC").toLowerCase();

/** Every word has to be there. */
export function matches({ text, reason }: Note, words: string): boolean {
  const all = plain(`${text} ${reason}`);
  return plain(words).split(/\s+/).every((word) => all.includes(word));
}
