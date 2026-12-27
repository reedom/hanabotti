import { useEffect } from "react";
import type { WorkCard } from "./generated/WorkCard";
import { type Pick, type Picked, pickedIn, pickIn, searchWith } from "./pick";
import { goTo, useSearch } from "./ProjectMenu";
import { keyAction } from "./tray";
import { isTyping, wide } from "./WithTray";

/** What the address says is chosen in the list and the map. `build` is null when there is no map. */
export function usePick(work: WorkCard, build: WorkCard | null): { picked: Picked | null; pick: (next: Pick | null) => void } {
  const search = useSearch();
  const picked = build && pickedIn(pickIn(search), work, build);
  const pick = (next: Pick | null) => goTo(searchWith(location.search, next));
  const isPicked = picked !== null;
  useEffect(() => {
    if (!isPicked) return;
    // On the document, which hears of the key before the tray does, whose turn comes with the next press.
    const press = (event: KeyboardEvent) => {
      const { key, keyCode, isComposing, metaKey, ctrlKey, altKey, repeat, target } = event;
      if (event.defaultPrevented || document.querySelector("dialog[open]")) return;
      if (keyAction({ key, keyCode, isComposing, metaKey, ctrlKey, altKey, repeat, isTyping: isTyping(target) }) !== "close") return;
      const isCovered = !wide.matches && document.querySelector(".with-tray[data-open=true]") !== null;
      if (isCovered || (target instanceof Element && target.closest(".tray"))) return;
      event.preventDefault();
      event.stopPropagation();
      pick(null);
    };
    document.addEventListener("keydown", press);
    return () => document.removeEventListener("keydown", press);
  }, [isPicked]);
  return { picked, pick };
}
