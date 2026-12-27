import { type ReactNode, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { takesEscape } from "./escape";
import { Linked } from "./Linked";
import { coverOf } from "./keptPlace";
import { STEP_NAMES } from "./labels";
import { type Mark, type MarkKind, wordsOf } from "./pullRows";

const SHAPES: Record<MarkKind, ReactNode> = {
  ok: <><circle className="filled" cx="10" cy="10" r="9" /><path className="on-fill" d="m6 10.3 2.8 2.8 5.4-5.6" /></>,
  part: <><circle className="edge" cx="10" cy="10" r="8" /><path className="edge" d="m6.3 10.3 2.6 2.6 5-5.2" /></>,
  none: <><circle className="faint" cx="10" cy="10" r="8.5" /><path className="dash" d="M6.5 10h7" /></>,
  bad: <><rect className="broken" x="1.5" y="1.5" width="17" height="17" rx="4" /><path className="on-fill" d="m6.5 6.5 7 7m0-7-7 7" /></>,
  wait: <circle className="faint" cx="10" cy="10" r="6.5" />,
  run: <><circle className="moving" cx="10" cy="10" r="8" /><path className="half" d="M10 4.6a5.4 5.4 0 0 1 0 10.8z" /></>,
};

export const MarkShape = ({ kind }: { kind: MarkKind }) => <svg className="step-shape" data-kind={kind} viewBox="0 0 20 20" aria-hidden="true">{SHAPES[kind]}</svg>;

/** Only one shows at a time, although the pointer and the focus can be on two marks. */
let hideOther: (() => void) | null = null;

/** Above everything else in the window, so that no box cuts it off. It touches the mark, so the pointer can move onto it. */
function Hint({ id, isShort, children }: { id: string; isShort: boolean; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const hint = box.current;
    const mark = hint?.parentElement;
    if (!hint || !mark) return;
    hint.showPopover?.();
    const place = () => {
      const at = mark.getBoundingClientRect();
      const { width, height } = hint.getBoundingClientRect();
      const left = Math.max(8, Math.min(at.left + at.width / 2 - width / 2, document.documentElement.clientWidth - width - 8));
      hint.style.left = `${left}px`;
      hint.style.top = `${at.top - height < coverOf() ? at.bottom : at.top - height}px`;
    };
    place();
    addEventListener("scroll", place, { passive: true });
    addEventListener("resize", place);
    return () => {
      removeEventListener("scroll", place);
      removeEventListener("resize", place);
    };
  });
  return <div ref={box} id={id} className="step-hint" data-short={isShort} popover="manual" role="tooltip">{children}</div>;
}

/** `onPick` is null where a press changes nothing. */
export function StepMark({ mark, isEnd, isDone, onPick }: { mark: Mark; isEnd: boolean; isDone: boolean; onPick: (() => void) | null }) {
  const [isShown, setIsShown] = useState(false);
  const id = useId();
  const { step, kind, result, name } = mark;
  const hide = useRef(() => setIsShown(false)).current;
  const show = () => {
    if (hideOther !== hide) hideOther?.();
    hideOther = hide;
    setIsShown(true);
  };
  useEffect(() => {
    if (!isShown) return;
    // Before anything else that the key closes.
    const press = (event: KeyboardEvent) => {
      if (!takesEscape(event)) return;
      event.stopPropagation();
      hide();
    };
    document.addEventListener("keydown", press, true);
    return () => document.removeEventListener("keydown", press, true);
  }, [isShown, hide]);
  const action = isEnd ? "ここまで自動で進む" : isDone ? "ここで止める" : `${STEP_NAMES[step]}まで自動で進める`;
  const shape = <MarkShape kind={kind} />;
  return (
    // A press on the mark or its hint does not open the row.
    <span className="step-mark" onClick={(event) => event.stopPropagation()} onMouseEnter={show} onMouseLeave={hide} onFocus={show} onBlur={hide}>
      {onPick ? (
        <button type="button" aria-pressed={isEnd} aria-label={`${name}。${action}`} onClick={() => !isEnd && onPick()}>{shape}</button>
      ) : (
        <span role="img" aria-label={name} {...(result && { tabIndex: 0, "aria-describedby": isShown ? id : undefined })}>{shape}</span>
      )}
      {isShown && (
        <Hint id={id} isShort={result === null}>
          {result ? (
            <>
              <b>{STEP_NAMES[step]}: {wordsOf(result)}</b>
              <p><Linked text={result.text} isPlain /></p>
              {result.unchecked !== null && <p><b>確かめていない点:</b> <Linked text={result.unchecked} isPlain /></p>}
            </>
          ) : onPick ? <>{name}<br />{action}</> : name}
        </Hint>
      )}
    </span>
  );
}
