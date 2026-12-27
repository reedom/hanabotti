import { type ReactNode, useEffect, useRef } from "react";
import { submitOn } from "./drafts";
import type { Asked } from "./Markable";
import { type Pasted, PastedPictures } from "./PastedPictures";
import { Quoted } from "./Talk";

/** In Base64. A photo would grow a lot as PNG. */
export const encodedPart = ({ picture, media }: Pick<Asked<unknown>, "picture" | "media">) =>
  picture?.toDataURL(media === "jpeg" ? "image/jpeg" : "image/png", 0.92).split(",")[1];

/** The field beside what the user marked, with what came of it so far. */
export function AskPanel<T>({ asked, to, canSend, canAsk, isBusy, text, onText, pasted, error, onSubmit, onClose, children }: {
  asked: Asked<T>;
  /** Who gets it, where that is not plain. */
  to?: string;
  canSend: boolean;
  /** There is something to send. */
  canAsk: boolean;
  isBusy: boolean;
  text: string;
  onText: (text: string) => void;
  pasted: Pasted;
  error: string | null;
  onSubmit: () => Promise<void>;
  onClose: () => void;
  children: ReactNode;
}) {
  const { quote, picture, title, left, top } = asked;
  const panel = useRef<HTMLElement>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    field.current?.focus({ preventScroll: true });
    panel.current?.scrollIntoView({ block: "nearest" });
  }, [quote]);
  const submit = async () => {
    await onSubmit();
    // A click on the button took the focus, and the user may go on asking. Whoever is elsewhere by now stays there.
    if (document.activeElement === document.body || panel.current?.contains(document.activeElement)) field.current?.focus({ preventScroll: true });
  };
  return (
    <section ref={panel} className="ask-panel" role="dialog" aria-label="選んだ所を聞く" style={{ left: `clamp(0px, ${left}px, 100% - var(--beside) - min(400px, 100% - var(--beside)))`, top }} tabIndex={-1}>
      <header>
        <h4>ここを聞く</h4>
        <button type="button" onClick={onClose}>
          閉じる
        </button>
      </header>
      <Quoted quote={quote} title={title} isWhole picture={picture} />
      <div className="talk" aria-live="polite">
        {children}
      </div>
      {error && (
        <p className="warning" role="alert">
          {error}
        </p>
      )}
      {to && <p className="ask-to">届く相手: <b>{to}</b></p>}
      <textarea
        ref={field}
        rows={2}
        aria-label="選んだ所について聞くこと"
        placeholder="これなに？"
        disabled={!canSend}
        value={text}
        onChange={(event) => onText(event.target.value)}
        onKeyDown={submitOn(submit)}
        onPaste={pasted.paste}
      />
      <PastedPictures pasted={pasted} isLocked={isBusy || !canSend} />
      <button type="button" className="primary" disabled={!canSend || !canAsk} onClick={submit}>
        聞く
      </button>
    </section>
  );
}
