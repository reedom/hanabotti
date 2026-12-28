/** Tells at most once in this time that the user is there. */
const TELL_INTERVAL = 60_000;

export const isDue = (told: number | null, now: number) => told === null || now - told >= TELL_INTERVAL;

/** One project can have many. The page of the project has them all. */
const SHOWN_TROUBLES = 2;

export function shortened(troubles: string[]): { shown: string[]; rest: number } {
  // A line that says "1 more" takes as much room as the one that it hides.
  const shown = troubles.length <= SHOWN_TROUBLES + 1 ? troubles : troubles.slice(0, SHOWN_TROUBLES);
  return { shown, rest: troubles.length - shown.length };
}
