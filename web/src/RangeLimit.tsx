import type { PullCard } from "./generated/PullCard";
import { limitOf } from "./pullRows";

/** Stands where the buttons for the range are missing, or below them when they do not reach every step. */
export function RangeLimit({ pull, name }: { pull: PullCard; /** Where it is not clear which one it is about. */ name?: string }) {
  const limit = limitOf(pull);
  if (!limit) return null;
  return (
    <div className="range-limit">
      <p>{name && `${name}: `}{limit.why}</p>
      {limit.paths.length > 0 && (
        <ul aria-label="フォルダの外のファイル">
          {limit.paths.map((path) => <li key={path}><code>{path}</code></li>)}
          {limit.more > 0 && <li>ほか {limit.more} 件</li>}
        </ul>
      )}
      {limit.next && <p>{limit.next}</p>}
    </div>
  );
}
