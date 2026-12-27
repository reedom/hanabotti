import { cut, type Found, isDragged } from "./quotes";

/** What belongs together around the marked text. */
export const BLOCKS = "p, li, tr, pre, label, legend, caption, figcaption, blockquote, dt, dd, h1, h2, h3, h4, h5, h6, text";

export const isElement = (node: Node): node is Element => node.nodeType === Node.ELEMENT_NODE;

function blockOf(node: Node, root: Element): Element | null {
  const element = isElement(node) ? node : node.parentElement;
  const block = element?.closest(BLOCKS) ?? element;
  return block && root.contains(block) ? block : null;
}

/** Without what nobody reads there. A cell has no space of its own to keep it from the next one. */
function wordsOf(range: Range): string {
  const part = range.cloneContents();
  for (const element of part.querySelectorAll("script, style, textarea, button")) element.remove();
  for (const element of part.querySelectorAll("td, th, br, li, p, div")) element.after(" ");
  return part.textContent ?? "";
}

/** The smallest element that has all of the marked text. Three clicks mark a bit more than that. */
export function aroundSelection(page: Document): Element | null {
  const selection = page.getSelection();
  if (!selection || selection.rangeCount === 0) return null;
  const marked = selection.getRangeAt(0);
  const words = marked.toString().trim();
  const { startContainer: start, commonAncestorContainer: whole } = marked;
  const inside = page.createRange();
  for (let element = isElement(start) ? start : start.parentElement; element; element = element.parentElement) {
    if (element.contains(whole)) return element;
    inside.setStart(marked.startContainer, marked.startOffset);
    inside.setEnd(element, element.childNodes.length);
    if (inside.toString().trim() === words) return element;
  }
  return null;
}

/** The text that is marked in `root`. Null when some of it stands elsewhere. */
export function pickIn(root: Element): Found | null {
  const page = root.ownerDocument;
  const selection = page.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return null;
  // What is marked in a field that takes text is about what the user writes.
  if (page.activeElement?.matches("textarea, input:not([type=radio], [type=checkbox])")) return null;
  const marked = selection.getRangeAt(0);
  if (!marked.intersectsNode(root)) return null;
  // Three clicks mark a paragraph up to the start of the next one, which may stand outside.
  const inside = page.createRange();
  inside.selectNodeContents(root);
  if (inside.compareBoundaryPoints(Range.START_TO_START, marked) < 0) inside.setStart(marked.startContainer, marked.startOffset);
  if (inside.compareBoundaryPoints(Range.END_TO_END, marked) > 0) inside.setEnd(marked.endContainer, marked.endOffset);
  if (inside.toString().trim() === "" || inside.toString().trim() !== marked.toString().trim()) return null;
  const text = selection.toString();
  if (text.trim() === "") return null;
  // WebKit names a wrong place for a part of the text in a picture.
  const around = inside.commonAncestorContainer;
  const drawn = (isElement(around) ? around : around.parentElement)?.closest("svg text");
  const boxes = [...(drawn ?? inside).getClientRects()].filter(({ width, height }) => width > 0 && height > 0);
  const last = boxes.at(-1);
  if (!last) return null;

  const lead = page.createRange();
  const first = blockOf(inside.startContainer, root);
  if (first) {
    lead.setStart(first, 0);
    lead.setEnd(inside.startContainer, inside.startOffset);
  }
  const tail = page.createRange();
  const end = blockOf(inside.endContainer, root);
  if (end) {
    tail.selectNodeContents(end);
    tail.setStart(inside.endContainer, inside.endOffset);
  }
  return {
    picked: cut(text, first ? wordsOf(lead) : "", end ? wordsOf(tail) : ""),
    edges: { left: last.left, bottom: Math.max(...boxes.map(({ bottom }) => bottom)) },
  };
}

/** Lets the user mark text in what they can press, also in a link with Option held. The end of that is no press. */
export function keepPressesApart(page: Document): () => void {
  let from: { x: number; y: number } | null = null;
  const stop = new AbortController();
  const options = { capture: true, signal: stop.signal };
  page.addEventListener("pointerdown", ({ clientX: x, clientY: y, altKey, target }) => {
    from = { x, y };
    const link = altKey ? (target as Element).closest<HTMLAnchorElement>("a[href]") : null;
    if (!link) return;
    // WebKit marks nothing from within a link, and looks for one right after this event. The click comes after the release.
    const url = link.getAttribute("href") ?? "";
    link.removeAttribute("href");
    for (const type of ["pointerup", "pointercancel"]) page.addEventListener(type, () => link.setAttribute("href", url), { ...options, once: true });
  }, options);
  page.addEventListener("click", (event) => {
    if ((event.target as Element).closest("a, button, input, select, textarea, label")) return;
    if (page.getSelection()?.isCollapsed !== false || !isDragged(from, { x: event.clientX, y: event.clientY }, true)) return;
    event.preventDefault();
    event.stopPropagation();
  }, options);
  return () => stop.abort();
}

/** Calls `ask` when the user has marked text with Option held. */
export function watchSelection(page: Document, ask: () => void): () => void {
  let isDown = false;
  let from: { x: number; y: number } | null = null;
  const stop = new AbortController();
  const listen = <K extends keyof DocumentEventMap>(type: K, act: (event: DocumentEventMap[K]) => void) => page.addEventListener(type, act, { capture: true, signal: stop.signal });
  listen("pointerdown", ({ button, altKey, metaKey, clientX: x, clientY: y }) => {
    // Both keys together draw an area.
    isDown = button === 0 && !(altKey && metaKey);
    from = { x, y };
  });
  listen("pointerup", ({ altKey }) => {
    // A click on marked text ends the selection only after this event.
    if (isDown && altKey) setTimeout(ask);
    isDown = false;
  });
  listen("pointercancel", () => (isDown = false));
  // WebKit marks nothing from within a link. A short drag there ends as a click, and with Option that downloads.
  listen("click", (event) => {
    if (!(event.target as Element).closest("a") || !isDragged(from, { x: event.clientX, y: event.clientY }, event.altKey)) return;
    event.preventDefault();
    event.stopPropagation();
  });
  return () => stop.abort();
}
