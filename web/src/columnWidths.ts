/** The style sheet has the same number. */
const GAP = 24;
const LIST = 480;
const MAP = 560;
/** More would only make its lines longer, and the titles in the list need it. */
const MAX_MAP = 640;
/** Once they are beside each other, a little less is enough, so that they do not go back and forth at the limit. */
const SLACK = 24;

/** Whether the list and the map fit beside each other, and how wide the map gets. */
export function columnsIn(width: number, wasWide: boolean): { isWide: boolean; map: number } {
  const needed = LIST + GAP + MAP;
  if (width < needed - (wasWide ? SLACK : 0)) return { isWide: false, map: width };
  return { isWide: true, map: Math.min(MAX_MAP, width - GAP - LIST) };
}
