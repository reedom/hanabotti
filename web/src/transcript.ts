import type { Conversation } from "./generated/Conversation";
import type { DocumentRef } from "./generated/DocumentRef";
import type { Panel } from "./generated/Panel";
import type { Quote } from "./generated/Quote";
import type { Said } from "./generated/Said";
import { QUOTE_PURGED, timeOf } from "./ToldList";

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

/** All of a thread as text that reads well wherever the user pastes it. `agent` is what the agent is called. */
export function transcriptOf({ title, said }: Pick<Conversation, "title" | "said">, agent: string): string {
  const parts = said.map((one) => {
    const [name, texts] =
      one.kind === "instruction"
        ? ["オーナー", [one.quote && quoteLines(one.quote, titleIn(said, one.quote.document)), one.is_purged && `> （${QUOTE_PURGED}）`, one.user_request, titles(one.pictures)]]
        : [agent, [one.text, ...one.panels.map(panelLines), titles(one.documents)]];
    return [`${name}（${timeOf(one.created_at)}）`, ...texts.filter(Boolean)].join("\n\n");
  });
  return `${[title, ...parts].join("\n\n")}\n`;
}
