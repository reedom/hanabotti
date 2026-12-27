import { type ReactNode, useState } from "react";
import { AskPanel, encodedPart } from "./AskPanel";
import type { Question } from "./generated/Question";
import { type Asked, Markable } from "./Markable";
import { Messages, useAsking } from "./Talk";

type Props = {
  question: Question;
  canSend: boolean;
  /** A document that shows already. */
  without?: number;
};

/** A part of the page about one question. The user can mark text in it, also in its documents, and ask the agent about that. */
export function Quotable({ className, children, ...props }: Props & { className?: string; children: ReactNode }) {
  const { question, canSend } = props;
  return (
    <Markable
      canSend={canSend}
      className={className}
      // What is held only waits. The others cannot be asked because their work has ended.
      isSilent={!canSend && !question.is_held}
      resetBy={question.id}
      begin={() => question.messages.length}
      panel={(asked, close) => <QuestionPanel {...props} asked={asked} onClose={close} />}
    >
      {children}
    </Markable>
  );
}

/** `asked.about` is how many messages there were before. */
function QuestionPanel({ question, canSend, asked, without, onClose }: Props & { asked: Asked<number>; onClose: () => void }) {
  const [error, setError] = useState<string | null>(null);
  const { text, setText, pasted, isBusy, canAsk, ask } = useAsking(question.id, "quoted", setError);
  return (
    <AskPanel
      asked={asked}
      canSend={canSend}
      canAsk={canAsk}
      isBusy={isBusy}
      text={text}
      onText={setText}
      pasted={pasted}
      error={error}
      onSubmit={() => ask(asked.quote, encodedPart(asked))}
      onClose={onClose}
    >
      <Messages messages={question.messages.slice(asked.about)} question={question} without={without} />
    </AskPanel>
  );
}
