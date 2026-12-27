import type { Box } from "./quotes";

const NAME = "nothing-here";
type Point = { left: number; top: number };

/** Says beside the area that there is nothing in it to ask about. */
export const showNothing = ({ left, bottom }: Box) => dispatchEvent(new CustomEvent<Point>(NAME, { detail: { left, top: bottom } }));

/** Calls `show` with the place, and with null once the user goes on. */
export function watchNothing(show: (place: Point | null) => void): () => void {
  const stop = new AbortController();
  const options = { capture: true, signal: stop.signal };
  addEventListener(NAME, (event) => show((event as CustomEvent<Point>).detail), options);
  for (const type of ["pointerdown", "keydown", "scroll", "resize", "blur"]) addEventListener(type, () => show(null), options);
  return () => stop.abort();
}
