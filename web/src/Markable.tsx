import { createContext, type KeyboardEvent, type ReactNode, type RefObject, useContext, useEffect, useEffectEvent, useRef, useState } from "react";
import type { Quote } from "./generated/Quote";
import { crop, namesIn, readIn, sharedBy, watchAreas } from "./area";
import { takesEscape } from "./escape";
import { showNothing } from "./nothing";
import { type Box, cut, type Edges, type Found, isSmall, overlap, placeIn, readNews } from "./quotes";
import { aroundSelection, pickIn, watchSelection } from "./selection";

/** What the user asks about. `frame` is the document that has it, and `area` is what the user drew elsewhere. */
type Subject = {
  quote: Quote;
  frame: HTMLIFrameElement | null;
  picture?: HTMLCanvasElement;
  area?: Box;
  /** Of the document. */
  title?: string;
  /** What the service calls the kind of the picture. */
  media?: string;
};
/** The places are those in the whole. `host` is the smallest thing around all that is marked. */
type Marked = Subject & { host: Element; left: number; top: number };
/** `about` is what the user of this component noted when the panel opened. */
export type Asked<T> = Subject & { left: number; top: number; about: T };

const GAP = 6;

const IsAsking = createContext(false);
/** Whether the user draws an area around here or writes about something. Then nothing should move that does not have to. */
export const useIsAsking = () => useContext(IsAsking);

/** What shows of the place that scrolls. */
function viewOf(root: Element): { top: number; bottom: number } {
  const list = root.closest(".asks, .flow")?.getBoundingClientRect();
  const cover = Number.parseFloat(getComputedStyle(root).getPropertyValue("--cover")) || 0;
  return { top: (list?.top ?? 0) + cover, bottom: Math.min(list?.bottom ?? innerHeight, innerHeight) };
}

/** Where the picture itself stands, without its border. */
function insideOf(image: HTMLImageElement): Box {
  const { left, top } = image.getBoundingClientRect();
  return { left: left + image.clientLeft, top: top + image.clientTop, right: left + image.clientLeft + image.clientWidth, bottom: top + image.clientTop + image.clientHeight };
}

/** A document may name any place, also one outside. */
function within(frame: HTMLIFrameElement, { left, bottom }: Edges): Edges {
  const box = frame.getBoundingClientRect();
  return { left: box.left + Math.min(Math.max(left, 0), box.width), bottom: box.top + Math.min(Math.max(bottom, 0), box.height) };
}

/** A part of the page in which the user can mark something, also in its documents, and write about that. One that stands in another has what is marked in it to itself. */
export function Markable<T>({
  canSend,
  hasButtons = false,
  className = "",
  isSilent = false,
  resetBy,
  box,
  begin,
  panel,
  children,
}: {
  canSend: boolean;
  /** The words of its buttons say something, like those of a row. */
  hasButtons?: boolean;
  className?: string;
  /** Nobody is there any more who could answer, so nothing says that one could ask here. */
  isSilent?: boolean;
  /** What is marked, and the panel, go when it changes. What the user has begun to write stays. */
  resetBy?: number | string | null;
  /** For a caller that needs the element too. */
  box?: RefObject<HTMLDivElement | null>;
  begin: (host: Element) => T;
  panel: (asked: Asked<T>, close: () => void) => ReactNode;
  children: ReactNode;
}) {
  const own = useRef<HTMLDivElement>(null);
  const root = box ?? own;
  const [asked, setAsked] = useState<Asked<T> | null>(null);
  const [isDrawing, setIsDrawing] = useState(false);
  const [shown, setShown] = useState(resetBy);
  if (shown !== resetBy) {
    setShown(resetBy);
    setAsked(null);
  }

  const open = useEffectEvent(({ host, left, top, ...subject }: Marked) => {
    const isInPanel = root.current?.querySelector(":scope > .ask-panel")?.contains(host);
    setAsked(asked && isInPanel ? { ...asked, picture: undefined, area: undefined, title: undefined, media: undefined, ...subject } : { ...subject, left, top, about: begin(host) });
  });

  useEffect(() => {
    if (!canSend) return;
    const isOwn = (element: Element | null) => element?.closest(".quotable") === root.current;
    const markedAt = ({ picked, edges }: Found, frame: HTMLIFrameElement | null, host: Element): Marked | null => {
      if (!root.current) return null;
      const box = root.current.getBoundingClientRect();
      const seen = frame ? within(frame, edges) : edges;
      return {
        // Which document it is comes from the page, because the document itself could name another one.
        quote: { ...picked, document: frame ? Number(frame.dataset.document) : null, place: null, source: null },
        frame,
        ...(frame && { title: frame.title }),
        host,
        left: seen.left - box.left,
        top: seen.bottom + GAP - box.top,
      };
    };
    const askSelected = () => {
      const found = root.current && pickIn(root.current);
      const around = found && aroundSelection(document);
      const seen = found && around && isOwn(around) ? markedAt(found, null, around) : null;
      if (seen) open(seen);
    };
    const hear = ({ source, data }: MessageEvent) => {
      const found = readNews(data);
      if (!found) return;
      const frame = [...(root.current?.querySelectorAll("iframe") ?? [])].find((one) => one.contentWindow === source && isOwn(one));
      // A document can make this up, so it takes no focus from where the user writes, only from itself.
      if (!frame || document.activeElement !== frame) return;
      const seen = markedAt(found, frame, frame);
      if (!seen) return;
      frame.contentWindow?.postMessage({ hanabotti: "shown" }, "*");
      open(seen);
    };
    const start = (target: Element) => (isOwn(target) ? (target.closest("img[data-document], .ask-panel") ?? root.current) : null);
    const ask = (host: Element, drawn: Box) => {
      if (!root.current) return;
      const own = root.current.getBoundingClientRect();
      // Text that is scrolled away stands under what the user sees.
      const box = overlap(drawn, { left: own.left, right: own.right, ...viewOf(root.current) });
      if (isSmall(box)) return showNothing(drawn);
      const isPicture = host instanceof HTMLImageElement;
      // A picture that did not load has no size.
      if (isPicture && host.naturalWidth === 0) return showNothing(drawn);
      const shown = isPicture ? insideOf(host) : null;
      const seen = shown ? overlap(box, shown) : box;
      const written = isPicture ? null : readIn(host, box, hasButtons);
      const { words, parts } = written && written.words.trim() === "" ? namesIn(host, box) : (written ?? { words: "", parts: [host] });
      if (!isPicture && words.trim() === "") return showNothing(drawn);
      const marked = markedAt({ picked: cut(words, "", ""), edges: seen }, null, sharedBy(parts) ?? host);
      if (!marked) return;
      // The panel covers what is drawn below it, and its content moves.
      const area = host.closest(".ask-panel") ? undefined : { left: seen.left - own.left, right: seen.right - own.left, top: seen.top - own.top, bottom: seen.bottom - own.top };
      if (!isPicture || !shown) return open({ ...marked, area });
      const place = placeIn(box, shown, { width: host.naturalWidth, height: host.naturalHeight });
      open({ ...marked, area, title: host.alt, media: host.dataset.media, picture: crop(host, place), quote: { ...marked.quote, document: Number(host.dataset.document), place } });
    };
    const stop = watchSelection(document, askSelected);
    const stopAreas = watchAreas(document, start, ask, setIsDrawing);
    addEventListener("message", hear);
    return () => {
      stop();
      stopAreas();
      removeEventListener("message", hear);
    };
  }, [canSend, resetBy]);

  // The document draws what the user marked there, and cannot know when that is over.
  const frame = asked?.frame ?? null;
  useEffect(() => () => frame?.contentWindow?.postMessage({ hanabotti: "done" }, "*"), [frame]);

  const close = () => {
    setAsked(null);
    root.current?.focus({ preventScroll: true });
  };
  // The focus may be beside the panel, after a click on the text.
  const press = (event: KeyboardEvent) => {
    if (!asked || !takesEscape(event.nativeEvent)) return;
    // The same key puts the questions away.
    event.stopPropagation();
    close();
  };
  return (
    <div ref={root} className={`quotable ${className}`} data-can-send={canSend} data-silent={isSilent} tabIndex={-1} onKeyDown={press}>
      <IsAsking value={isDrawing || asked !== null}>{children}</IsAsking>
      {asked?.area && (
        <div className="area" style={{ left: asked.area.left, top: asked.area.top, width: asked.area.right - asked.area.left, height: asked.area.bottom - asked.area.top }} />
      )}
      {asked && panel(asked, close)}
    </div>
  );
}
