import { type ReactNode, useLayoutEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { columnsIn } from "./columnWidths";
import { coverOf, topOf, useKeptPlace } from "./keptPlace";

export type MapPlace = { width: number; isWide: boolean };

/**
 * The map beside the list if there is room for both, and above it otherwise. The elements are in the order in which they
 * show, so that the keys and a screen reader follow it.
 */
export function Columns({ map, list, picked }: { map: (place: MapPlace) => ReactNode; list: ReactNode; /** Another text for each choice. */ picked: string | null }) {
  const box = useRef<HTMLDivElement>(null);
  const listBox = useRef<HTMLDivElement>(null);
  const mapBox = useRef<HTMLDivElement>(null);
  const [columns, setColumns] = useState(() => columnsIn(0, false));
  const shown = useRef(columns);
  const { hold, settle, forget } = useKeptPlace(listBox, "li, summary, .list-head");
  /** The row that was pressed last, and where it was. */
  const pressed = useRef<{ key: string; top: number } | null>(null);
  const home = useRef<{ key: string; top: number } | null>(null);
  const before = useRef(picked);

  useLayoutEffect(() => {
    const fit = () => {
      const width = box.current?.clientWidth ?? 0;
      // For the height of the map, whose end has to show before the page scrolls.
      if (box.current) box.current.style.setProperty("--above", `${Math.round(topOf(box.current) + scrollY)}px`);
      const next = columnsIn(width, shown.current.isWide);
      if (width === 0 || (next.isWide === shown.current.isWide && next.map === shown.current.map)) return;
      const focused = document.activeElement;
      shown.current = next;
      flushSync(() => setColumns(next));
      // An element that moves in the page loses the focus.
      if (focused instanceof HTMLElement && focused !== document.activeElement && box.current?.contains(focused)) focused.focus({ preventScroll: true });
    };
    // Before the page shows, so that nothing jumps.
    const observer = new ResizeObserver(() => {
      fit();
      settle();
    });
    // The last one also hears of what changes above.
    for (const element of [box.current, listBox.current, mapBox.current, box.current?.parentElement]) if (element) observer.observe(element);
    addEventListener("scroll", hold, { passive: true });
    return () => {
      observer.disconnect();
      removeEventListener("scroll", hold);
    };
  }, []);

  useLayoutEffect(() => {
    if (before.current === picked) return;
    before.current = picked;
    const from = pressed.current;
    pressed.current = null;
    if (shown.current.isWide || !mapBox.current) {
      home.current = null;
      return;
    }
    // From here on the map is what the user looks at, or the row where they were.
    forget();
    if (picked !== null) {
      if (!from) return;
      home.current = from;
      const row = mapBox.current.querySelector("[data-picked=true]");
      const isFar = row !== null && topOf(row) - topOf(mapBox.current) > innerHeight / 2;
      scrollBy({ top: isFar ? topOf(row) - innerHeight / 3 : topOf(mapBox.current) - coverOf() - 8, behavior: "instant" });
      return;
    }
    const row = home.current && [...(listBox.current?.querySelectorAll("[data-row]") ?? [])].find((one) => one.getAttribute("data-row") === home.current?.key);
    if (row && home.current) scrollBy({ top: topOf(row) - home.current.top, behavior: "instant" });
    home.current = null;
  }, [picked]);

  const remember = (target: EventTarget) => {
    const row = target instanceof Element ? target.closest("[data-row]") : null;
    pressed.current = row && { key: row.getAttribute("data-row") ?? "", top: topOf(row) };
    // A press that chooses nothing is over by then. A choice shows before.
    setTimeout(() => (pressed.current = null));
  };
  const parts = [
    <div key="map" ref={mapBox} className="map-column">{map({ width: columns.map, isWide: columns.isWide })}</div>,
    <div key="list" ref={listBox} className="list-column" onClickCapture={({ target }) => remember(target)} onKeyDownCapture={({ target }) => remember(target)}>{list}</div>,
  ];
  return (
    <div ref={box} className="columns" data-wide={columns.isWide} style={columns.isWide ? { gridTemplateColumns: `minmax(0, 1fr) ${columns.map}px` } : undefined}>
      {columns.isWide ? parts.toReversed() : parts}
    </div>
  );
}
