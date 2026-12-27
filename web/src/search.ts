import type { Found } from "./generated/Found";
import type { FoundKind } from "./generated/FoundKind";
import type { Hit } from "./generated/Hit";
import type { InstructionDraft } from "./pictures";

export type Wanted = { words: string; kind: FoundKind | null; work: number | null };

export const FOUND_NAMES: Record<FoundKind, string> = {
  question: "質問と答え",
  lesson: "あとで理解すること",
  decision: "決めたこと",
  rejected: "見送った案",
  memory: "覚えていること",
  task: "作業",
  pull: "PR",
  ticket: "チケット",
  talk: "会話",
  document: "図解",
};

const isKind = (kind: string | null): kind is FoundKind => kind !== null && Object.hasOwn(FOUND_NAMES, kind);

/** What the address of the page says, so that the way back from a result leads to the same ones. */
export function wantedIn(search: string): Wanted {
  const params = new URLSearchParams(search);
  const kind = params.get("kind");
  const work = params.get("work") ?? "";
  return { words: params.get("words") ?? "", kind: isKind(kind) ? kind : null, work: /^\d+$/.test(work) ? Number(work) : null };
}

export function searchFor({ words, kind, work }: Wanted): string {
  return `${new URLSearchParams({ words, ...(kind && { kind }), ...(work !== null && { work: `${work}` }) })}`;
}

export type Choice<T> = { value: T; name: string; count: number };

/** The chosen one stays, also when other words leave nothing in it. */
export function kindChoices({ kinds }: Found, chosen: FoundKind | null): Choice<FoundKind | null>[] {
  const all = { value: null, name: "すべて", count: kinds.reduce((sum, { count }) => sum + count, 0) };
  const shown = kinds.map(({ kind, count }) => ({ value: kind, name: FOUND_NAMES[kind], count }));
  const isMissing = chosen !== null && !kinds.some(({ kind }) => kind === chosen);
  return [all, ...shown, ...(isMissing ? [{ value: chosen, name: FOUND_NAMES[chosen], count: 0 }] : [])];
}

export function workChoices({ works }: Found, chosen: number | null, nameOf: (work: number) => string | undefined): Choice<number | null>[] {
  const all = { value: null, name: "すべての案件", count: works.reduce((sum, { count }) => sum + count, 0) };
  const shown = works.map(({ work, name, count }) => ({ value: work, name, count }));
  const isMissing = chosen !== null && !works.some(({ work }) => work === chosen);
  return [all, ...shown, ...(isMissing ? [{ value: chosen, name: nameOf(chosen) ?? "この案件", count: 0 }] : [])];
}

/** The page of a question has no list to go back to, so it gets the address of this one. */
export const pageOf = ({ page }: Hit, wanted: Wanted) => (page.startsWith("/questions/") ? `${page}?from=${encodeURIComponent(searchFor(wanted))}` : page);

/** Where the page of a question leads back to. Null when the user did not come from a search. */
export function backToSearch(search: string): string | null {
  const from = new URLSearchParams(search).get("from");
  return from === null ? null : `/search?${searchFor(wantedIn(from))}`;
}

/** What the user has begun to write to the concierge stays. */
export function withRequest(draft: InstructionDraft, words: string): InstructionDraft {
  const request = `「${words.trim()}」について、前に決めたことや話したことを探してほしい。`;
  if (draft.text.includes(request)) return draft;
  return { text: draft.text.trim() === "" ? request : `${draft.text.trimEnd()}\n${request}`, id: "" };
}
