import { type KeyboardEvent, type ReactNode, type RefObject, useEffect, useRef, useState } from "react";
import type { OnReport } from "./api";
import { isInApp, send } from "./bridge";
import { canEnd, endingOf, nounOf } from "./ending";
import { takesEscape } from "./escape";
import type { Question } from "./generated/Question";
import type { WorkCard } from "./generated/WorkCard";
import { useTerminalName } from "./Linked";
import { useItems } from "./StopAll";

const SHOWN = 5;

function Part({ name, items, children }: { name: string; items: string[]; children: ReactNode }) {
  return (
    <section>
      <h3>{name} {items.length === 0 ? "なし" : `${items.length} 件`}</h3>
      {items.length > 0 && (
        <>
          <p className="muted">{children}</p>
          <ul>
            {items.slice(0, SHOWN).map((item, index) => <li key={index}>{item}</li>)}
            {items.length > SHOWN && <li className="muted">ほか {items.length - SHOWN} 件</li>}
          </ul>
        </>
      )}
    </section>
  );
}

type Closing = { work: WorkCard; build: WorkCard | undefined; questions: Question[]; onError: OnReport };

/** Only the app can end a work, so a browser has no button for it. */
const isOffered = (work: WorkCard) => isInApp() && canEnd(work);

/** Asks once more, because agents stop in the middle of what they do. */
function CloseDialog({ dialog, work, build, questions, onError }: Closing & { dialog: RefObject<HTMLDialogElement | null> }) {
  const [isBusy, setIsBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const terminal = useTerminalName();
  const { tasks, pulls, questions: open, agents, items } = endingOf(work, build, questions, useItems());
  const end = async () => {
    setIsBusy(true);
    const failure = await send({ action: "close", body: { work: work.id } });
    setError(failure);
    // The work may have ended all the same, and the next board takes this window away.
    onError(failure);
    setIsBusy(false);
  };
  return (
    <dialog ref={dialog} className="closing" aria-labelledby={`close-${work.id}`} onClose={() => setError(null)}>
      <div className="closing-body">
        <h2 id={`close-${work.id}`}>「{work.name}」を終える</h2>
        <p>記録は残り、後で再開できる。作業フォルダ、ブランチ、チケットには触れない。</p>
        <Part name="動いているエージェント" items={agents}>止めて、{terminal} の表示を閉じる</Part>
        <Part name="終わっていない作業" items={tasks.map(({ title }) => title)}>途中で止まる</Part>
        <Part name="開いている PR" items={pulls.map(({ number, title }) => `#${number} ${title}`)}>閉じない。自動のマージと、dev と QA の自動の確認は止まる</Part>
        <Part name="答え待ちの質問" items={open.map(({ title }) => title)}>取り下げる。再開しても戻らない</Part>
        <Part name="本番に出すまでにすること" items={items.map(({ text }) => text)}>「本番に出すまで」のページに残る</Part>
        <p>図解の中身は、終えてから 14 日で消える。その前に再開すれば残る。</p>
        <div role="alert">{error && <p className="warning">{error}</p>}</div>
        <div className="buttons">
          <button type="button" autoFocus disabled={isBusy} onClick={() => dialog.current?.close()}>やめる</button>
          <button type="button" className="danger" disabled={isBusy} onClick={end}>{isBusy ? "終えている" : "終える"}</button>
        </div>
      </div>
    </dialog>
  );
}

export function CloseButton(closing: Closing) {
  const dialog = useRef<HTMLDialogElement>(null);
  if (!isOffered(closing.work)) return null;
  return (
    <>
      <button type="button" aria-haspopup="dialog" onClick={() => dialog.current?.showModal()}>
        {nounOf(closing.work)}を終える
      </button>
      <CloseDialog dialog={dialog} {...closing} />
    </>
  );
}

/** What the user seldom does with the work of the page. Nothing shows when there is nothing to do. */
export function WorkMenu(closing: Closing) {
  const [isOpen, setIsOpen] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const item = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!isOpen) return;
    item.current?.focus();
    const leave = (event: PointerEvent) => {
      if (!(event.target instanceof Node && box.current?.contains(event.target))) setIsOpen(false);
    };
    addEventListener("pointerdown", leave);
    return () => removeEventListener("pointerdown", leave);
  }, [isOpen]);
  if (!isOffered(closing.work)) return null;
  const press = (event: KeyboardEvent) => {
    if (!isOpen) return;
    const isEscape = takesEscape(event.nativeEvent);
    if (!isEscape && event.key !== "Tab") return;
    setIsOpen(false);
    button.current?.focus();
    // The same key puts away what is beside the page.
    if (isEscape) event.stopPropagation();
  };
  const noun = nounOf(closing.work);
  return (
    <>
      <div ref={box} className="work-menu" onKeyDown={press}>
        <button ref={button} type="button" aria-haspopup="menu" aria-expanded={isOpen} aria-label={`この${noun}の操作`} title={`この${noun}の操作`} onClick={() => setIsOpen(!isOpen)}>
          …
        </button>
        {isOpen && (
          <div role="menu" aria-label={`この${noun}の操作`}>
            <button
              ref={item}
              type="button"
              role="menuitem"
              aria-haspopup="dialog"
              className="danger"
              onClick={() => {
                // The dialog gives the focus back to what has it now.
                button.current?.focus();
                setIsOpen(false);
                dialog.current?.showModal();
              }}
            >
              {noun}を終える
            </button>
          </div>
        )}
      </div>
      {/* Outside of the menu, which goes away first. */}
      <CloseDialog dialog={dialog} {...closing} />
    </>
  );
}
