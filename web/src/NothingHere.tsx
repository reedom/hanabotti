import { useEffect, useState } from "react";
import { watchAreaKeys, watchAreas } from "./area";
import { isInApp } from "./bridge";
import { showNothing, watchNothing } from "./nothing";
import { keepPressesApart } from "./selection";

/** What marking something needs on the whole page, once. Also answers for areas where nobody can ask, so that no area ends in silence. */
export function NothingHere() {
  const [place, setPlace] = useState<{ left: number; top: number } | null>(null);
  useEffect(() => {
    if (!isInApp()) return;
    const isSilent = (target: Element) => target.closest("dialog") !== null || target.closest<HTMLElement>(".quotable")?.dataset.silent === "true";
    const isFree = (target: Element) => !isSilent(target) && target.closest<HTMLElement>(".quotable")?.dataset.canSend !== "true";
    const stops = [
      watchNothing(setPlace),
      watchAreaKeys(document, (target) => !isSilent(target)),
      keepPressesApart(document),
      watchAreas(document, (target) => (isFree(target) ? document.documentElement : null), (_, box) => showNothing(box)),
    ];
    return () => stops.forEach((stop) => stop());
  }, []);
  return (
    <div role="status">
      {place && <p className="nothing-here" style={{ left: `clamp(8px, ${place.left}px, 100vw - 278px)`, top: `min(${place.top + 6}px, 100vh - 44px)` }}>ここには聞けるものがありません</p>}
    </div>
  );
}
