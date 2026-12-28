import { useRef, useState } from "react";
import { isInApp, send } from "./bridge";
import type { PullCard } from "./generated/PullCard";
import { isAllowed, limitOf, outsideOf } from "./pullRows";

type OnError = (reason: string | null) => void;

/** A pull request can change a hundred files. The rest shows before the user allows them. */
const SHOWN = 3;

function Files({ name, paths, shown = paths.length }: { name: string; paths: string[]; shown?: number }) {
  return (
    <ul aria-label={name}>
      {paths.slice(0, shown).map((path) => <li key={path}><code>{path}</code></li>)}
      {paths.length > shown && <li>ほか {paths.length - shown} 件</li>}
    </ul>
  );
}

const sendOutside = ({ repo, number }: PullCard, paths: string[] | null) => send({ action: "reach", body: { pulls: [], outside: { repo, number, paths } } });

/** Asks on the spot, with every file. Files that come while it is open have to be seen first. */
function Allowing({ pull, paths, keepFocus, onError }: { pull: PullCard; paths: string[]; /** Called when the pressed button goes away. */ keepFocus: () => void; onError: OnError }) {
  /** Null while it is closed. */
  const [seen, setSeen] = useState<string[] | null>(null);
  const isSending = useRef(false);
  const show = (next: string[] | null) => {
    keepFocus();
    setSeen(next);
  };
  if (seen === null) return <p><button type="button" className="plain" onClick={() => show(paths)}>この PR だけ進められるようにする</button></p>;
  const added = paths.filter((path) => !seen.includes(path));
  const allow = async () => {
    if (isSending.current) return;
    isSending.current = true;
    keepFocus();
    onError(await sendOutside(pull, seen));
    isSending.current = false;
  };
  return (
    <div className="allowing" role="group" aria-label={`#${pull.number} を進められるようにする`}>
      <p>範囲を広げると、このファイルの変更も自動でマージされる</p>
      <Files name="フォルダの外のファイルの全部" paths={paths.filter((path) => seen.includes(path))} />
      {added.length > 0 && (
        <>
          <p>確かめている間に増えたファイル</p>
          <Files name="増えたファイル" paths={added} />
        </>
      )}
      <p>
        {added.length > 0 ? (
          <button type="button" onClick={() => show(paths)}>増えたファイルも確かめた</button>
        ) : (
          <button type="button" onClick={allow}>進められるようにする</button>
        )}{" "}
        <button type="button" className="plain" onClick={() => show(null)}>やめる</button>
      </p>
    </div>
  );
}

/** Stands where the buttons for the range are missing, or below them when they do not reach every step. */
export function RangeLimit({ pull, name, onError }: { pull: PullCard; /** Where it is not clear which one it is about. */ name?: string; onError: OnError }) {
  const limit = limitOf(pull);
  const outside = outsideOf(pull);
  const box = useRef<HTMLDivElement>(null);
  const keepFocus = () => box.current?.focus({ preventScroll: true });
  const takeBack = async () => {
    keepFocus();
    onError(await sendOutside(pull, null));
  };
  if (!limit && !isAllowed(pull)) return null;
  return (
    <div ref={box} className="range-limit" tabIndex={-1}>
      {isAllowed(pull) && (
        <>
          <p>
            {name && `${name}: `}自動でマージしてよいフォルダの外を変えているが、この PR だけ進められるようにしてある{" "}
            {isInApp() && <button type="button" className="plain" aria-label="進められるようにしたのを元に戻す" onClick={takeBack}>元に戻す</button>}
          </p>
          <Files name="進められるようにしたファイル" paths={pull.allowed_paths} shown={SHOWN} />
        </>
      )}
      {limit && (
        <>
          <p>{name && `${name}: `}{limit.why}</p>
          {limit.paths.length > 0 && <Files name="フォルダの外のファイル" paths={limit.paths} shown={SHOWN} />}
          {limit.next && <p>{limit.next}</p>}
        </>
      )}
      {outside && isInApp() && <Allowing pull={pull} paths={outside.paths} keepFocus={keepFocus} onError={onError} />}
    </div>
  );
}
