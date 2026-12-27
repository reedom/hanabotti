import { Documents } from "./Documents";
import type { Question } from "./generated/Question";
import type { Reply } from "./generated/Reply";
import { Linked, LinksOf } from "./Linked";
import { Panels } from "./Talk";

/** What an agent answered to an instruction. `without` is a document that shows already. */
export function ReplyBody({ reply, questions, without }: { reply: Reply; questions: Question[]; without?: number }) {
  const state = questions.find(({ id }) => id === reply.question)?.state;
  return (
    <LinksOf work={reply.work}>
      <p className="told-text"><Linked text={reply.text} /></p>
      <Panels panels={reply.panels} />
      <Documents documents={reply.documents} without={without} />
      {reply.question !== null && <p>{state === "open" ? <a className="to-question" href={`#question-${reply.question}`}>質問に答える</a> : <span className="muted">{state === "answered" ? "質問に答えた ✓" : "この返事の質問は片付いた"}</span>}</p>}
    </LinksOf>
  );
}
