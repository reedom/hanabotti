import { useEffect, useRef, useSyncExternalStore } from "react";

const follow = (listener: () => void) => {
  addEventListener("hashchange", listener);
  return () => removeEventListener("hashchange", listener);
};

export const useHash = () => useSyncExternalStore(follow, () => location.hash);

/** The number of what the address leads to, like 12 for "#note-12". */
export function numberIn(hash: string, kind: string): number | null {
  const [, number] = new RegExp(`^#${kind}-(\\d+)$`).exec(hash) ?? [];
  return number === undefined ? null : Number(number);
}

/** Marks one part of the page, so that the user sees which of many they came for. */
export function markArrived(element: HTMLElement) {
  for (const other of document.querySelectorAll<HTMLElement>("[data-arrived]")) delete other.dataset.arrived;
  element.dataset.arrived = "true";
}

/**
 * Opens and shows the record that the address leads to. The browser looks for it before the page has its rows. `rows`
 * changes when others have come. Once it was there, the user goes where they want.
 */
export function useArrival(rows: unknown = null) {
  const hash = useHash();
  const reached = useRef<string | null>(null);
  useEffect(() => {
    if (reached.current === hash || !/^#(note|task|thread|ticket|told)-/.test(hash)) return;
    // A task with a ticket has no row of its own. The map shows it as chosen.
    const element = document.getElementById(decodeURIComponent(hash.slice(1))) ?? document.querySelector<HTMLElement>(".page-body [data-picked=true]");
    if (!element) return;
    reached.current = hash;
    for (let box = element.closest("details"); box; box = box.parentElement?.closest("details") ?? null) box.open = true;
    const own = element.querySelector<HTMLDetailsElement>(":scope > details");
    if (own) own.open = true;
    markArrived(element);
    element.scrollIntoView({ block: "center" });
  }, [hash, rows]);
}
