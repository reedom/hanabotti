import { useEffect, useRef, useState } from "react";
import { sendWith } from "./bridge";
import { submitOn, useDraft } from "./drafts";
import { PastedPictures, usePictures } from "./PastedPictures";
import { type Peer, refusalOf } from "./peers";
import { type InstructionDraft, numbered } from "./pictures";
import { draftOf } from "./topics";

const EMPTY: InstructionDraft = { text: "", id: "" };
/** Writes into a thread, or begins one without `topic`. */
export function Writing({ peer, topic, label, isStopped, isFocused = false, onSent }: {
  peer: Peer;
  topic: number | null;
  /** Says where the words go. */
  label: string;
  isStopped: boolean;
  /** Whether the user was writing already when the field came. */
  isFocused?: boolean;
  /** `id` names what was sent. */
  onSent: (id: string) => void;
}) {
  const key = draftOf(peer.key, topic);
  const [draft, setDraft] = useDraft(key, EMPTY);
  const pasted = usePictures(key);
  const [isBusy, setIsBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  const { work } = peer;
  const reason = refusalOf(peer);
  const canSend = !isBusy && work !== undefined && reason === null && !pasted.isBusy && (draft.text.trim() !== "" || pasted.pictures.length > 0);
  const submit = async () => {
    if (!canSend) return;
    setIsBusy(true);
    const ids = pasted.pictures.map(({ id }) => id);
    const sent = numbered(draft, ids);
    setDraft(sent);
    const failure = await sendWith(pasted.pictures, (pictures) => ({
      action: "instruct",
      body: { work: work.id, text: sent.text, id: sent.id, pictures, ...(topic !== null && { topic: { id: topic } }) },
    }));
    setError(failure);
    if (failure === null) {
      setDraft(EMPTY);
      await pasted.drop(ids);
      onSent(sent.id);
    }
    setIsBusy(false);
    field.current?.focus();
  };
  useEffect(() => {
    if (isFocused) field.current?.focus();
  }, []);
  return (
    <div className="writing">
      <div role="alert">{(reason ?? error) && <p className="warning">{reason ?? error}</p>}</div>
      <textarea
        ref={field}
        rows={2}
        aria-label={label}
        placeholder={label}
        value={draft.text}
        readOnly={isBusy}
        onChange={(event) => setDraft({ text: event.target.value, id: "" })}
        onKeyDown={submitOn(submit)}
        onPaste={pasted.paste}
      />
      <PastedPictures pasted={pasted} isLocked={isBusy} />
      <div className="buttons">
        <span className="muted">{isStopped ? "止めている間は届かない。再開すると届く" : "Cmd+V で画像も付く。Cmd+Enter で送る"}</span>
        <button type="button" className="primary" disabled={!canSend} onClick={submit}>
          {topic === null ? "始める" : "送る"}
        </button>
      </div>
    </div>
  );
}
