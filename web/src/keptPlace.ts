import { type RefObject, useEffect, useLayoutEffect, useRef } from "react";

/** A row that stays where it is on the screen when things above it change. */
type Held = { element: Element; top: number; isAbove: boolean };

/** Where a row was and is. `isAbove` says that it was over the top of what the user sees. */
export type Moved = { from: number; to: number; isAbove: boolean };

/** The smallest parts of a text, so that one of them is at the top while the user reads in the middle of a long card. */
export const PARTS = "h2, h3, h4, p, li, tr, pre, summary, figure, label, textarea, .route-name";
/** What does not scroll along with the text around it. */
const APART = '.bar, .menu, .alerts, dialog, .quote, .ask-panel, .columns[data-wide="true"] > .map-column';
/** These keep their place themselves. */
const KEPT = ".list-column, .pull-list";

/** A row may go to another group or away. Enough others have to be left to tell where the rest went. */
const ABOVE = 20;
const BELOW = 40;

/** What covers the top of the window. */
export const coverOf = () => {
  const covers = [...document.querySelectorAll(".bar, .menu")].map((one) => one.getBoundingClientRect());
  // Beside the page, the menu covers nothing.
  return Math.max(0, ...covers.filter(({ width, top }) => width > innerWidth / 2 && top < 100).map(({ bottom }) => bottom));
};

export const topOf = (element: Element) => element.getBoundingClientRect().top;

/** The end of what covers the top of a part that scrolls by itself. In the map, the names of the steps stay there. */
const coverIn = (box: Element) => {
  const heads = box.querySelector(":scope > div > :is(.route-heads, .time-axis)");
  return heads ? heads.getBoundingClientRect().bottom : topOf(box);
};

/** For each row, how many rows the longest chain has that ends with it and in which each two neighbors are in order. */
function chainsTo(rows: Moved[], isInOrder: (earlier: Moved, later: Moved) => boolean): number[] {
  const chains: { row: Moved; length: number }[] = [];
  for (const row of rows) {
    const lengths = chains.filter((chain) => isInOrder(chain.row, row)).map(({ length }) => length);
    chains.push({ row, length: 1 + Math.max(0, ...lengths) });
  }
  return chains.map(({ length }) => length);
}

/**
 * How far the page has to follow the rows: as far as the first one in sight that kept its order. The others went to
 * another place in the list, away from what the user reads. Those that kept it are in the longest chain.
 */
export function moveOf(rows: Moved[]): number {
  const sorted = rows.toSorted((left, right) => left.from - right.from);
  // The browser rounds the places.
  const isBelow = (upper: Moved, lower: Moved) => lower.to >= upper.to - 1;
  const above = chainsTo(sorted, isBelow);
  const below = chainsTo(sorted.toReversed(), (lower, upper) => isBelow(upper, lower)).toReversed();
  const chains = above.map((length, index) => length + (below[index] ?? 0));
  const longest = Math.max(...chains);
  const row = sorted.find(({ isAbove }, index) => !isAbove && chains[index] === longest) ?? sorted.find(({ isAbove }) => !isAbove);
  return row ? row.to - row.from : 0;
}

/**
 * Keeps the rows that the user reads where they are. WebKit does not do that by itself. `scroller` is what scrolls, if it
 * is not the page.
 */
export function useKeptPlace(listBox: RefObject<HTMLElement | null>, rowsIn: string, scroller?: RefObject<HTMLElement | null>) {
  const held = useRef<Held[]>([]);
  /** How far it was scrolled when the places were noted or restored. */
  const scrolled = useRef(0);
  const offset = () => (scroller ? (scroller.current?.scrollTop ?? 0) : scrollY);
  const forget = () => {
    held.current = [];
  };
  const note = () => {
    const list = listBox.current;
    scrolled.current = offset();
    forget();
    if (!list) return;
    const cover = scroller?.current ? coverIn(scroller.current) : coverOf();
    // Someone who has not scrolled into the list reads the top of the page.
    if (scrolled.current < 1 || topOf(list) >= cover) return;
    const isIn = (part: Element | null) => part !== null && part !== list && list.contains(part);
    const rows = [...list.querySelectorAll(rowsIn)].filter((row) => row.checkVisibility() && !row.querySelector(rowsIn) && !isIn(row.closest(APART)));
    const boxes = rows.map((element) => ({ element, box: element.getBoundingClientRect() }));
    const first = boxes.findIndex(({ box }) => box.bottom > cover + 1);
    if (first < 0 || isIn(rows[first]?.closest(KEPT) ?? null)) return;
    held.current = boxes
      .slice(Math.max(0, first - ABOVE), first + BELOW)
      .map(({ element, box: { top, bottom } }) => ({ element, top, isAbove: bottom <= cover + 1 }));
  };
  const hold = () => {
    // The event about a move of our own comes when the page may have changed again.
    if (Math.abs(offset() - scrolled.current) >= 1) note();
  };
  const settle = () => {
    // A scroll that has not been noted yet still will be.
    if (held.current.length === 0) return;
    const kept = held.current.filter(({ element }) => element.isConnected && element.checkVisibility());
    const by = moveOf(kept.map(({ element, top, isAbove }) => ({ from: top, to: topOf(element), isAbove })));
    if (Math.abs(by) >= 1) (scroller?.current ?? window).scrollBy({ top: by, behavior: "instant" });
    scrolled.current = offset();
    // What the user opened has moved the rows below it for good. New rows do not count yet, because they may still get
    // their height.
    if (kept.some(({ isAbove }) => !isAbove)) held.current = kept.map((row) => ({ ...row, top: topOf(row.element) }));
    else note();
  };
  useEffect(() => {
    // The event about the last scroll may come only when the page shows again, and has changed by then.
    document.addEventListener("visibilitychange", hold);
    return () => document.removeEventListener("visibilitychange", hold);
  }, []);
  return { hold, settle, forget };
}

/**
 * Keeps the place through every change of the list. Returns what to call after a scroll to somewhere else, because the
 * list may change again before the news of that scroll comes.
 */
export function useSteadyPlace(listBox: RefObject<HTMLElement | null>, rowsIn: string, scroller?: RefObject<HTMLElement | null>): () => void {
  const { hold, settle } = useKeptPlace(listBox, rowsIn, scroller);
  // After each change, because a row can go to another group while the list keeps its height.
  useLayoutEffect(settle);
  useLayoutEffect(() => {
    const list = listBox.current;
    if (!list) return;
    const sizes = new ResizeObserver(settle);
    for (const element of [list, list.parentElement]) if (element) sizes.observe(element);
    let frame = 0;
    // A part of the page may render alone. The frame comes before that shows, and after the news of a scroll.
    const parts = new MutationObserver(() => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(settle);
    });
    parts.observe(list, { childList: true, subtree: true });
    const target = scroller?.current ?? window;
    target.addEventListener("scroll", hold, { passive: true });
    return () => {
      sizes.disconnect();
      parts.disconnect();
      cancelAnimationFrame(frame);
      target.removeEventListener("scroll", hold);
    };
  }, []);
  return hold;
}
