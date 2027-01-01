import { createContext, type ReactNode, useContext, useRef, useState } from "react";
import type { OnReport } from "./api";
import { Extra } from "./Bar";
import { isInApp, send } from "./bridge";
import type { BoardBody } from "./generated/BoardBody";
import { goingOn, stillGoing } from "./stop";

const Context = createContext<{ board: BoardBody | null; onError: OnReport }>({ board: null, onError: () => {} });

/** Lets the bar of every page stop everything. */
export const Stoppable = ({ board, onError, children }: { board: BoardBody | null; onError: OnReport; children: ReactNode }) => (
  <Context value={{ board, onError }}>{children}</Context>
);

export const useIsStopped = (): boolean => useContext(Context).board?.stopped != null;

export const useItems = () => useContext(Context).board?.production.items ?? [];

/** The round whose list the user has closed. The other pages do not open it again. */
const CLOSED = "still-going-closed";

const clock = (time: number) => {
  const at = new Date(time);
  const isToday = at.toDateString() === new Date().toDateString();
  return at.toLocaleString("ja-JP", { ...(!isToday && { month: "numeric", day: "numeric" }), hour: "2-digit", minute: "2-digit" });
};

/** Stands in the bar, which keeps its height, so that nothing on the page moves. */
export function StopAll() {
  const { board, onError } = useContext(Context);
  const dialog = useRef<HTMLDialogElement>(null);
  const [isBusy, setIsBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [closed, setClosed] = useState(() => sessionStorage.getItem(CLOSED));
  // Until it is known, the button could say the opposite of what is true.
  if (!board) return null;
  const { stopped } = board;
  if (!stopped) {
    const stop = async () => {
      setIsBusy(true);
      onError(await send({ action: "stop", body: {} }));
      setIsBusy(false);
    };
    return isInApp() && (
      <button type="button" className="stop-all" disabled={isBusy} title="エージェント、自動のマージ、作業の開始を、すべての仕事で止める" onClick={stop}>
        すべて止める
      </button>
    );
  }
  const left = stillGoing(stopped, board);
  const next = goingOn(stopped, board);
  const isListed = left.length > 0 && closed !== String(stopped.round);
  const toggle = () => {
    const next = isListed ? String(stopped.round) : "";
    sessionStorage.setItem(CLOSED, next);
    setClosed(next);
  };
  const goOn = async () => {
    setIsBusy(true);
    const failure = await send({ action: "resume", body: { round: stopped.round } });
    setError(failure);
    setIsBusy(false);
  };
  const state = (
    <>
      <b>{left.length > 0 ? <>止めている<Extra>{`（残り ${left.length}）`}</Extra></> : <><Extra>すべて</Extra>止まった</>}</b>{" "}
      <time dateTime={new Date(stopped.at).toISOString()}>{clock(stopped.at)}</time>
    </>
  );
  return (
    <div className="stop-all stopped">
      <span role="status">
        {left.length > 0 ? <button type="button" aria-expanded={isListed} title="まだ止まっていないもの" onClick={toggle}>{state}</button> : state}
      </span>
      {isInApp() && <button type="button" aria-haspopup="dialog" onClick={() => dialog.current?.showModal()}>再開する</button>}
      {isListed && (
        <div className="still-going">
          <p>まだ止まっていないもの</p>
          <ul>{left.map((line) => <li key={line}>{line}</li>)}</ul>
          <button type="button" onClick={toggle}>閉じる</button>
        </div>
      )}
      <dialog ref={dialog} className="closing" aria-labelledby="go-on" onClose={() => setError(null)}>
        <div className="closing-body">
          <h2 id="go-on">すべて再開する</h2>
          <p>{next.length > 0 ? "再開すると、次のものが動き出す。" : "すぐに動き出すものは無い。"}</p>
          {next.map(({ name, items, count }) => (
            <section key={name}>
              <h3>{name} {count} 件</h3>
              {items.length > 0 && <ul>{items.map((item) => <li key={item}>{item}</li>)}</ul>}
            </section>
          ))}
          <div role="alert">{error && <p className="warning">{error}</p>}</div>
          <div className="buttons">
            <button type="button" autoFocus disabled={isBusy} onClick={() => dialog.current?.close()}>やめる</button>
            <button type="button" className="primary" disabled={isBusy} onClick={goOn}>{isBusy ? "再開している" : "再開する"}</button>
          </div>
        </div>
      </dialog>
    </div>
  );
}
