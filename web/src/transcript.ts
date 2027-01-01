import type { DocumentRef } from "./generated/DocumentRef";
import type { Panel } from "./generated/Panel";
import type { Quote } from "./generated/Quote";
import type { Card } from "./generated/Card";
import type { Said } from "./generated/Said";
import { QUOTE_PURGED } from "./ToldList";

/** Undefined for a document of an earlier reply, which has not been loaded. */
export const titleIn = (said: Said[], document: number | null) => said.flatMap((one) => (one.kind === "reply" ? one.documents : [])).find(({ id }) => id === document)?.title;

function quoteLines(quote: Quote, title: string | undefined): string {
  const lines = [
    ...(quote.document !== null ? [title ? `（図「${title}」から）` : "（図から）"] : []),
    ...(quote.source !== null ? [`（${quote.source}）`] : []),
    ...(quote.text !== "" ? quote.text.split("\n") : ["（囲んだ部分）"]),
    ...(quote.is_cut ? ["（長いので、途中まで）"] : []),
  ];
  return lines.map((line) => `> ${line}`).join("\n");
}

const panelLines = ({ title, rows }: Panel) => [title, ...rows.map(([name, text]) => `${name}: ${text}`)].join("\n");
const titles = (documents: DocumentRef[]) => documents.map(({ title, media }) => `${media === "html" ? "図" : "画像"}: ${title}`).join("\n");

/** One of the things said, as text that reads well wherever the user pastes it. Null when nothing of it is left. `said` has the documents that it may quote. */
export function textOf(one: Said, said: Said[]): string | null {
  if (one.kind === "reply") return joined([one.text, ...one.panels.map(panelLines), titles(one.documents)]);
  const own = joined([one.quote && quoteLines(one.quote, titleIn(said, one.quote.document)), one.user_request, titles(one.pictures)]);
  return own && joined([one.is_purged && `> （${QUOTE_PURGED}）`, own]);
}

const joined = (texts: (string | false | null)[]) => texts.filter(Boolean).join("\n\n") || null;

type Placed = Said | ({ kind: "card" } & Card);

/** The cards stand where the works began. What was said at the same moment comes first. */
export function withCards(said: Said[], cards: Card[]): Placed[] {
  const placed: Placed[] = [...said, ...cards.map((card) => ({ kind: "card" as const, ...card }))];
  const timeOf = (one: Placed) => (one.kind === "card" ? one.at : one.created_at);
  return placed.sort((one, other) => timeOf(one) - timeOf(other));
}
