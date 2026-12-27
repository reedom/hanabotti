import type { Elements } from "./generated/Elements";
import type { Place } from "./generated/Place";
import { takesEscape } from "./escape";
import { type Box, boxBetween, cutHtml, isSmall, meets, overlap } from "./quotes";
import { BLOCKS, isElement } from "./selection";

/** Nobody reads these, or they belong to the page itself. */
const UNREAD = "script, style, textarea, template, defs, .ask-panel";

const isCenterIn = (box: Box, { left, right, top, bottom, width, height }: DOMRect) =>
  width > 0 && height > 0 && meets(box, { left: (left + right) / 2, right: (left + right) / 2, top: (top + bottom) / 2, bottom: (top + bottom) / 2 });

function* textsOf(root: Element, hasButtons: boolean): Generator<Text> {
  const unreadable = hasButtons ? UNREAD : `${UNREAD}, button`;
  const walker = root.ownerDocument.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const unread = node.parentElement?.closest(unreadable);
    // The user can also mark an area in the panel itself.
    if (!unread || unread.contains(root)) yield node as Text;
  }
}

/** What still shows of the area in the parts around an element that cut off what does not fit, like a list that scrolls. */
function clipping(root: Element, box: Box): (element: Element | null) => Box {
  const known = new Map<Element, Box>();
  const clip = (element: Element | null): Box => {
    if (!element || element === root) return box;
    const found = known.get(element);
    if (found) return found;
    const around = clip(element.parentElement);
    const { overflowX, overflowY } = getComputedStyle(element);
    const isCut = (overflowX !== "visible" || overflowY !== "visible") && element.getClientRects().length > 0;
    const shown = isCut ? overlap(around, element.getBoundingClientRect()) : around;
    known.set(element, shown);
    return shown;
  };
  return clip;
}

/** What an area has, and the elements that it is from. */
export type Read = { words: string; parts: Element[] };

export const wordsIn = (root: Element, box: Box): string => readIn(root, box, false).words;

/** The letters that stand in the area. */
export function readIn(root: Element, area: Box, hasButtons: boolean): Read {
  const parts: Element[] = [];
  const clip = clipping(root, area);
  const range = root.ownerDocument.createRange();
  let words = "";
  let last: Element | null = null;
  for (const text of textsOf(root, hasButtons)) {
    const box = clip(text.parentElement);
    range.selectNodeContents(text);
    if (![...range.getClientRects()].some((line) => meets(box, line))) continue;
    if (!text.parentElement?.checkVisibility({ visibilityProperty: true })) continue;
    // WebKit names a wrong place for a part of the text in a picture.
    const isDrawn = text.parentElement?.closest("svg") != null;
    let picked = isDrawn ? text.data.trim() : "";
    let at = 0;
    for (const letter of isDrawn ? "" : text.data) {
      range.setStart(text, at);
      at += letter.length;
      range.setEnd(text, at);
      if ([...range.getClientRects()].some((place) => isCenterIn(box, place))) picked += letter;
    }
    if (picked === "") continue;
    const block = text.parentElement?.closest(`td, th, ${BLOCKS}`) ?? null;
    if (words !== "" && block !== last) words += block?.closest("tr") && block.closest("tr") === last?.closest("tr") ? " " : "\n";
    last = block;
    words += picked;
    if (picked.trim() !== "") parts.push(text.parentElement);
  }
  return { words, parts };
}

/** The smallest element that has all of them. */
export function sharedBy(parts: Element[]): Element | null {
  let shared = parts[0] ?? null;
  while (shared && !parts.every((part) => shared?.contains(part))) shared = shared.parentElement;
  return shared;
}

/** Their names are about all that is in them. */
const WHOLES = "section, article, main, nav, aside, header, ul, ol, dl, table, [role=group], [role=log], [role=dialog]";

function nameOf(element: Element): string {
  const drawn = element.matches("svg, svg *") ? element.querySelector(":scope > title")?.textContent : null;
  const said = element.getAttribute("aria-label") ?? element.getAttribute("title") ?? element.getAttribute("alt") ?? drawn;
  return (said ?? (element.matches("button") ? element.textContent : "") ?? "").trim();
}

/** The names of what the area touches, for parts without any words, like a line or a face. */
export function namesIn(root: Element, box: Box): Read {
  const named = new Map<Element, string>();
  for (const part of [...root.children].flatMap((child) => touched(child, box))) {
    if (part.closest(UNREAD) || !part.checkVisibility({ visibilityProperty: true })) continue;
    // One that is inside of the area as a whole may have the names within.
    const within = [part, ...part.querySelectorAll("*")].filter((one) => !one.matches(WHOLES) && nameOf(one) !== "");
    for (const one of within) if (!within.some((other) => other !== one && other.contains(one))) named.set(one, nameOf(one));
    if (within.length > 0) continue;
    for (let around: Element | null = part; around && around !== root && !around.matches(WHOLES); around = around.parentElement) {
      if (nameOf(around) === "") continue;
      named.set(around, nameOf(around));
      break;
    }
  }
  return { words: [...named.values()].join("\n"), parts: [...named.keys()] };
}

/** The smallest elements that the area touches. What only stands around the area is left out. */
function touched(element: Element, box: Box): Element[] {
  if (element.matches("script, style, template, defs")) return [];
  const own = element.getBoundingClientRect();
  if (own.width === 0 && own.height === 0) return [...element.children].flatMap((child) => touched(child, box));
  const isInside = own.left >= box.left && own.right <= box.right && own.top >= box.top && own.bottom <= box.bottom;
  if (isInside) return [element];
  // A child may stand outside of its parent.
  const inner = [...element.children].flatMap((child) => touched(child, box));
  const range = element.ownerDocument.createRange();
  const hasWords = [...element.childNodes].some((node) => {
    if (node.nodeType !== Node.TEXT_NODE || node.textContent?.trim() === "") return false;
    range.selectNodeContents(node);
    return [...range.getClientRects()].some((line) => meets(box, line));
  });
  if (hasWords) return [element];
  if (inner.length > 0 || !meets(box, own)) return inner;
  const isAround = own.left < box.left && own.right > box.right && own.top < box.top && own.bottom > box.bottom;
  return isAround && element.children.length > 0 ? [] : [element];
}

export function elementsIn(root: Element, box: Box): Elements | null {
  const found = [...root.children].flatMap((child) => touched(child, box));
  if (found.length === 0) return null;
  return cutHtml(
    found.map((element) => {
      const copy = element.cloneNode(true) as Element;
      for (const part of [copy, ...copy.querySelectorAll("*")]) {
        if (part.matches("script, style")) part.remove();
        // A picture within the page would take all the room.
        for (const { name, value } of [...part.attributes]) if (value.startsWith("data:")) part.setAttribute(name, "data:");
      }
      return copy.outerHTML;
    }),
  );
}

/** The part of the picture in its own pixels. */
export function crop(image: HTMLImageElement, { left, top, width, height }: Place): HTMLCanvasElement {
  const canvas = image.ownerDocument.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  canvas.getContext("2d")?.drawImage(image, left, top, width, height, 0, 0, width, height);
  return canvas;
}

const LINE = "box-sizing: border-box; border: 2px dashed #2f7de1; background: #2f7de122; pointer-events: none;";

export function drawIn(element: HTMLElement, position: "fixed" | "absolute", { left, top, right, bottom }: Box) {
  element.style.cssText = `${LINE} position: ${position}; z-index: 2147483647; left: ${left}px; top: ${top}px; width: ${right - left}px; height: ${bottom - top}px;`;
}

/** Shows by the shape of the pointer that a press would draw an area, as long as both keys are held. `isPlace` leaves out some places. */
export function watchAreaKeys(page: Document, isPlace: (target: Element) => boolean = () => true): () => void {
  const sheet = new CSSStyleSheet();
  sheet.replaceSync("* { cursor: crosshair !important; }");
  const stop = new AbortController();
  const show = (isHeld: boolean) => {
    const others = page.adoptedStyleSheets.filter((one) => one !== sheet);
    if (isHeld === (others.length < page.adoptedStyleSheets.length)) return;
    page.adoptedStyleSheets = isHeld ? [...others, sheet] : others;
  };
  const options = { capture: true, signal: stop.signal };
  let isOver = true;
  page.addEventListener("pointermove", ({ target }) => (isOver = isElement(target as Node) ? isPlace(target as Element) : true), options);
  // The keys go to one document only, also while the pointer is over another one.
  for (const type of ["keydown", "keyup", "pointermove"] as const) page.addEventListener(type, ({ altKey, metaKey }) => show(altKey && metaKey && isOver), options);
  page.defaultView?.addEventListener("blur", () => show(false), options);
  return () => {
    stop.abort();
    show(false);
  };
}

/**
 * Lets the user draw an area with Option and Command held at the start. `begin` tells what the area is in, if that is
 * for the caller, and `end` gets it with the area. `report` hears when the user starts to draw and when that is over.
 */
export function watchAreas(page: Document, begin: (target: Element) => Element | null, end: (host: Element, box: Box) => void, report?: (isDrawing: boolean) => void): () => void {
  let drawing: { host: Element; x: number; y: number; shield: HTMLElement; line: HTMLElement } | null = null;
  // From the press on, nothing below hears of the mouse, also after Escape.
  let isTaken = false;
  const stop = new AbortController();
  const listen = <K extends keyof DocumentEventMap>(type: K, act: (event: DocumentEventMap[K]) => void) => page.addEventListener(type, act, { capture: true, signal: stop.signal });
  const drop = () => {
    if (!drawing) return;
    drawing.shield.remove();
    drawing = null;
    report?.(false);
  };
  const release = () => {
    drop();
    // The click comes right after this event.
    setTimeout(() => (isTaken = false));
  };
  listen("pointerdown", (event) => {
    // The last release may have gone elsewhere.
    drop();
    isTaken = false;
    const { button, altKey, metaKey, clientX: x, clientY: y, target } = event;
    if (button !== 0 || !altKey || !metaKey || !target || !isElement(target as Node)) return;
    const host = begin(target as Element);
    if (!host) return;
    event.preventDefault();
    event.stopPropagation();
    isTaken = true;
    page.getSelection()?.empty();
    // A document below would take the mouse.
    const shield = page.createElement("div");
    shield.style.cssText = "position: fixed; inset: 0; z-index: 2147483647; cursor: crosshair;";
    const line = page.createElement("div");
    shield.append(line);
    page.documentElement.append(shield);
    drawing = { host, x, y, shield, line };
    report?.(true);
  });
  listen("pointermove", (event) => {
    if (drawing) drawIn(drawing.line, "fixed", boxBetween(drawing, { x: event.clientX, y: event.clientY }));
  });
  listen("pointerup", (event) => {
    if (!isTaken) return;
    event.stopPropagation();
    const drawn = drawing;
    release();
    if (!drawn) return;
    const box = boxBetween(drawn, { x: event.clientX, y: event.clientY });
    if (!isSmall(box)) end(drawn.host, box);
  });
  listen("pointercancel", release);
  for (const type of ["mousedown", "mousemove", "mouseup", "click", "dblclick", "auxclick", "selectstart", "dragstart"] as const) {
    listen(type, (event) => {
      if (!isTaken) return;
      event.preventDefault();
      event.stopPropagation();
    });
  }
  listen("keydown", (event) => {
    if (!drawing || !takesEscape(event)) return;
    event.stopPropagation();
    drop();
  });
  return () => {
    drop();
    stop.abort();
  };
}
