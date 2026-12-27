import type { Elements } from "./generated/Elements";
import type { Place } from "./generated/Place";
import type { Quote } from "./generated/Quote";

/** The service refuses more. `src/quotes.rs` has the same numbers. */
const MAX_TEXT = 2000;
const MAX_AROUND = 1000;
const MAX_HTML = 4000;

export type Picked = Omit<Quote, "document" | "place" | "source">;
/** Where the marked text stands in the window that shows it. */
export type Edges = { left: number; bottom: number };
export type Found = { picked: Picked; edges: Edges };

/** Half of a pair is no letter, and the service cannot read it. */
const letters = (text: string) => [...text.replace(/\p{Surrogate}/gu, "\uFFFD")];
const oneLine = (text: string) => letters(text.replace(/\s+/g, " "));

export function cut(text: string, before: string, after: string): Picked {
  const all = letters(text.trim());
  const lead = oneLine(before);
  const tail = oneLine(after);
  const half = MAX_AROUND / 2;
  return {
    text: all.slice(0, MAX_TEXT).join(""),
    before: lead.length > half ? `…${lead.slice(1 - half).join("")}` : lead.join(""),
    after: tail.length > half ? `${tail.slice(0, half - 1).join("")}…` : tail.join(""),
    is_cut: all.length > MAX_TEXT,
    elements: null,
  };
}

export function cutHtml(parts: string[]): Elements {
  const all = letters(parts.join("\n"));
  return { html: all.slice(0, MAX_HTML).join(""), is_cut: all.length > MAX_HTML };
}

function readElements(value: unknown): Elements | null | undefined {
  if (value === null) return null;
  if (typeof value !== "object") return undefined;
  const { html, is_cut } = value as Record<string, unknown>;
  if (typeof html !== "string" || typeof is_cut !== "boolean" || html === "" || letters(html).length > MAX_HTML) return undefined;
  return { html: letters(html).join(""), is_cut };
}

/** What a document tells the page. Its own scripts can tell the same, so this only opens the panel. */
export const newsOf = ({ picked, edges }: Found) => ({ hanabotti: "selection", picked: { ...picked, left: edges.left, bottom: edges.bottom } });

/** Undefined for what is no such news. */
export function readNews(data: unknown): Found | undefined {
  if (typeof data !== "object" || data === null) return undefined;
  const { hanabotti, picked } = data as Record<string, unknown>;
  if (hanabotti !== "selection" || typeof picked !== "object" || picked === null) return undefined;
  const { text, before, after, is_cut, left, bottom, elements: rawElements } = picked as Record<string, unknown>;
  if (typeof text !== "string" || typeof before !== "string" || typeof after !== "string" || typeof is_cut !== "boolean") return undefined;
  if (typeof left !== "number" || typeof bottom !== "number") return undefined;
  if (![left, bottom].every(Number.isFinite)) return undefined;
  const elements = readElements(rawElements);
  if (elements === undefined) return undefined;
  if ((text.trim() === "" && !elements) || letters(text).length > MAX_TEXT || letters(before).length + letters(after).length > MAX_AROUND) return undefined;
  const clean = (text: string) => letters(text).join("");
  return { picked: { text: clean(text), before: clean(before), after: clean(after), is_cut, elements }, edges: { left, bottom } };
}

type Point = { x: number; y: number };
export type Box = { left: number; top: number; right: number; bottom: number };

export const boxBetween = (from: Point, to: Point): Box => ({
  left: Math.min(from.x, to.x),
  top: Math.min(from.y, to.y),
  right: Math.max(from.x, to.x),
  bottom: Math.max(from.y, to.y),
});

export const overlap = (one: Box, other: Box): Box => ({
  left: Math.max(one.left, other.left),
  top: Math.max(one.top, other.top),
  right: Math.min(one.right, other.right),
  bottom: Math.min(one.bottom, other.bottom),
});

const SMALLEST = 8;
export const isSmall = ({ left, top, right, bottom }: Box) => right - left < SMALLEST || bottom - top < SMALLEST;

/** A line has no height, and still meets the area. */
export const meets = (one: Box, other: Box) => one.left <= other.right && other.left <= one.right && one.top <= other.bottom && other.top <= one.bottom;

/** The area in the pixels of the picture itself. `shown` is where the picture stands, at any size. */
export function placeIn(box: Box, shown: Box, size: { width: number; height: number }): Place {
  const along = (from: number, to: number, start: number, end: number, pixels: number) => {
    const at = (value: number) => Math.min(Math.max(((value - start) / (end - start)) * pixels, 0), pixels);
    const first = Math.min(Math.floor(at(from)), pixels - 1);
    return [first, Math.max(Math.ceil(at(to)) - first, 1)] as const;
  };
  const [left, width] = along(box.left, box.right, shown.left, shown.right, size.width);
  const [top, height] = along(box.top, box.bottom, shown.top, shown.bottom, size.height);
  return { left, top, width, height };
}

/** Whether the pointer went to mark something. A click on text that was marked before does not move. */
export const isDragged = (from: Point | null, to: Point, isMarking: boolean) => isMarking && from !== null && Math.hypot(to.x - from.x, to.y - from.y) > 3;
