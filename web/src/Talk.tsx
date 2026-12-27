import { useState } from "react";
import { sendWith } from "./bridge";
import { Documents } from "./Documents";
import { submitOn, useDraft } from "./drafts";
import type { Message } from "./generated/Message";
import type { Panel } from "./generated/Panel";
import type { Question } from "./generated/Question";
import type { Quote } from "./generated/Quote";
import { ago } from "./labels";
import { Linked } from "./Linked";
import { PastedPictures, usePictures } from "./PastedPictures";
import { draftKey, visible } from "./questions";

export function Panels({ panels }: { panels: Panel[] }) {
  return panels.map((panel, index) => (
    <div key={index} className="panel">
      <table>
        <caption>{panel.title}</caption>
        <tbody>
          {panel.rows.map(([name, text], row) => (
            <tr key={row}>
              <th scope="row"><div><Linked text={name} /></div></th>
              <td><Linked text={text} /></td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  ));
}

export function Visible({ text }: { text: string }) {
  return visible(text).map((part, index) => (part.isHidden ? <mark key={index}>{part.text}</mark> : part.text));
}

/** The document that a quote is from. */
const sourceOf = ({ documents, pictures, messages }: Question, { document }: Quote) =>
  [documents, pictures, ...messages.map((message) => message.documents)].flat().find(({ id }) => id === document);

/**
 * What the user marked, letter by letter, because an agent or somebody else wrote it. `isWhole` also shows the words
 * around it, which go to the agent as well. `picture` is what goes with it. Once sent, it is a document.
 */
export function Quoted({ quote, title, isWhole = false, picture }: { quote: Quote; /** Of the document. */ title?: string; isWhole?: boolean; picture?: HTMLCanvasElement }) {
  return (
    <blockquote className="quote">
      {quote.document !== null && <span className="muted">{title ? `図「${title}」から` : "図から"}</span>}
      {quote.source !== null && <span className="muted"><Visible text={quote.source} /></span>}
      {quote.text !== "" && (
        <p>
          {isWhole && <span className="muted"><Visible text={quote.before} /></span>}
          <b><Visible text={quote.text} /></b>
          {isWhole && <span className="muted"><Visible text={quote.after} /></span>}
        </p>
      )}
      {quote.is_cut && <span className="muted">長いので、はじめの {[...quote.text].length.toLocaleString()} 文字だけ</span>}
      {/* The page may show no picture from a data URL. */}
      {picture && <div className="crop" ref={(place) => place?.replaceChildren(picture)} />}
      {quote.elements && (
        <details open={isWhole}>
          <summary>囲んだ所の HTML{quote.elements.is_cut && "（長いので、途中まで）"}</summary>
          <pre><Visible text={quote.elements.html} /></pre>
        </details>
      )}
    </blockquote>
  );
}

/** `messages` are some of the question. */
export function Messages({ messages, question, without }: { messages: Message[]; question: Question; without?: number }) {
  return (
    <>
      {messages.map((message, index) => (
        <div key={index} data-author={message.author}>
          <span className="muted">
            {message.author === "user" ? "あなた" : "エージェント"} {ago(message.at, Date.now())}
          </span>
          {message.quote && <Quoted quote={message.quote} title={sourceOf(question, message.quote)?.title} />}
          {message.text !== "" && <p><Linked text={message.text} /></p>}
          <Panels panels={message.panels} />
          <Documents documents={message.documents} without={without} />
        </div>
      ))}
      {messages.at(-1)?.author === "user" && <p className="muted">エージェントの返事を待っている</p>}
    </>
  );
}

/** The field to ask the agent of a question. `field` is where the draft is kept. */
export function useAsking(question: number, field: "comment" | "quoted", onError: (reason: string | null) => void) {
  const [text, setText] = useDraft(draftKey(question, field), "");
  const [isBusy, setIsBusy] = useState(false);
  const pasted = usePictures(draftKey(question, field));
  const canAsk = !isBusy && !pasted.isBusy && (text.trim() !== "" || pasted.pictures.length > 0);
  const ask = async (quote?: Quote, picture?: string) => {
    if (!canAsk) return;
    setIsBusy(true);
    const reason = await sendWith(pasted.pictures, (pictures) => ({
      action: "comment",
      body: { question, text, pictures, ...(quote && { quote }), ...(picture && { picture }) },
    }));
    onError(reason);
    if (reason === null) {
      setText("");
      await pasted.drop(pasted.pictures.map(({ id }) => id));
    }
    setIsBusy(false);
  };
  return { text, setText, pasted, isBusy, canAsk, ask };
}

export function Talk({
  question,
  canSend,
  hint,
  without,
  onError,
}: {
  question: Question;
  canSend: boolean;
  hint: string;
  without?: number;
  onError: (reason: string | null) => void;
}) {
  const { text, setText, pasted, isBusy, canAsk, ask } = useAsking(question.id, "comment", onError);
  if (!canSend && question.messages.length === 0) return null;
  return (
    <div className="talk" aria-live="polite">
      <h4>エージェントに聞く</h4>
      <Messages messages={question.messages} question={question} without={without} />
      {canSend && (
        <>
          <textarea
            rows={2}
            aria-label="エージェントに聞く"
            placeholder={hint}
            value={text}
            onChange={(event) => setText(event.target.value)}
            onKeyDown={submitOn(() => ask())}
            onPaste={pasted.paste}
          />
          <PastedPictures pasted={pasted} isLocked={isBusy} />
          <button type="button" disabled={!canAsk} onClick={() => ask()}>
            聞く
          </button>
        </>
      )}
    </div>
  );
}
