import { changesUrl } from "./changes";
import { DiffLink } from "./PullChanges";
import { type ChangeEvent, type MouseEvent, type PointerEvent, useEffect, useId, useRef, useState } from "react";
import { isInApp, sendWith } from "./bridge";
import { Documents } from "./Documents";
import { submitOn, useDraft } from "./drafts";
import type { Answer } from "./generated/Answer";
import type { Draft } from "./generated/Draft";
import type { Prompt } from "./generated/Prompt";
import type { PromptAnswer } from "./generated/PromptAnswer";
import type { Question } from "./generated/Question";
import type { ToolCall } from "./generated/ToolCall";
import type { UserAction } from "./generated/UserAction";
import { ago, pullUrl } from "./labels";
import { Linked, LinksOf, LinkTo, Numbers } from "./Linked";
import { aroundNumber, numberOf } from "./links";
import { PastedPictures, type Pasted, PlainArea, SentPictures, usePictures } from "./PastedPictures";
import { countKey, countOf, forget, type Picture } from "./pictures";
import { Quotable } from "./Quotable";
import { useIsStopped } from "./StopAll";
import { afterAnswer, callsGroup, choose, draftKey, isOnItsWay, notified, offered, outcome, sendNote, stepParts, visible } from "./questions";
import { isDragged } from "./quotes";
import { Panels, Talk, Visible } from "./Talk";

/** The second click of a double click must not answer a card that the first one has opened. */
const CLICK_DELAY_MS = 500;

/** When cards moved under the pointer last. One that was open before could take the second click as well. */
let movedAt = Number.NEGATIVE_INFINITY;
export const hasJustMoved = () => performance.now() - movedAt < CLICK_DELAY_MS;
export const holdAnswers = () => {
  movedAt = performance.now();
};

/** The questions that the user answered on this page. */
const answeredHere = new Set<number>();
export const isAnsweredHere = (question: number) => answeredHere.has(question);

/** What the user is asking the agent. An answer does not end that. */
const ASKING = ["comment", "quoted"];

export function forgetDrafts(question: number, kept: string[] = []) {
  const keys = kept.map((field) => draftKey(question, field)).flatMap((draft) => [draft, countKey(draft)]);
  const isOver = (key: string) => key.startsWith(draftKey(question, "")) && !keys.includes(key);
  for (const key of Object.keys(localStorage)) {
    if (isOver(key)) localStorage.removeItem(key);
  }
  // They only take room if this fails, because nothing shows them any more.
  forget(isOver).catch(() => undefined);
}

/** What the user was writing when the question ended by itself. The field that asks the agent still has its own text. */
function unsentText(question: Question, canAsk: boolean): string {
  const read = <T,>(field: string, empty: T): T => {
    const stored = localStorage.getItem(draftKey(question.id, field));
    return stored === null ? empty : (JSON.parse(stored) as T);
  };
  const answers = read<PromptAnswer[]>("answers", []).map(({ text }) => text);
  const asked = canAsk ? [] : ASKING.map((field) => read(field, ""));
  const count = ["answers", ...(canAsk ? [] : ASKING)].reduce((sum, field) => sum + countOf(draftKey(question.id, field)), 0);
  const pictures = count > 0 ? `画像 ${count} 枚` : "";
  return [read("text", ""), ...answers, read("reason", ""), ...asked, pictures].filter((text) => text.trim() !== "").join(" / ");
}

function Exact({ text }: { text: string }) {
  return (
    <pre>
      <Visible text={text} />
    </pre>
  );
}

/** Shows all of the input. The description comes from the agent and may not match the command. */
function Tool({ tool }: { tool: ToolCall }) {
  const input = (tool.input ?? {}) as Record<string, unknown>;
  // Only here is the description a comment. Another tool may act on a field of that name.
  const comment = tool.name === "Bash" && typeof input.description === "string" ? input.description : null;
  const { command, ...others } = input;
  const rest = Object.fromEntries(Object.entries(others).filter(([key]) => comment === null || key !== "description"));
  return (
    <>
      <p>
        使うツール: <b>{tool.name}</b>
        {tool.agent && "（サブエージェント）"}
      </p>
      {tool.cwd && (
        <p className="muted">
          実行する場所: <Visible text={tool.cwd} />
        </p>
      )}
      {typeof command === "string" && <Exact text={command} />}
      {command !== undefined && typeof command !== "string" && <Exact text={JSON.stringify(command, null, 2)} />}
      {Object.keys(rest).length > 0 && <Exact text={JSON.stringify(rest, null, 2)} />}
      {comment !== null && (
        <p className="muted">
          エージェントの説明: <Visible text={comment} />
        </p>
      )}
    </>
  );
}

/** Marking the text of a choice is no click on it, although it ends as one. */
function useMarking() {
  const from = useRef<{ x: number; y: number } | null>(null);
  return {
    onPointerDown: ({ clientX: x, clientY: y }: PointerEvent) => {
      from.current = { x, y };
    },
    onClick: (event: MouseEvent<HTMLElement>) => {
      // The label passes its click on to the field, and the keys press the field alone.
      if (event.target instanceof HTMLInputElement) return;
      const isMarked = document.getSelection()?.isCollapsed === false;
      if (isDragged(from.current, { x: event.clientX, y: event.clientY }, isMarked)) event.preventDefault();
    },
  };
}

const NOTHING: PromptAnswer = { choices: [], text: "" };

function PromptField({
  prompt,
  name,
  hasTitle,
  answer,
  pasted,
  isLocked,
  onChange,
  onSubmit,
}: {
  prompt: Prompt;
  name: string;
  hasTitle: boolean;
  answer: PromptAnswer;
  /** None when the answer goes where no picture can follow. */
  pasted: Pasted | null;
  isLocked: boolean;
  onChange: (answer: PromptAnswer) => void;
  onSubmit: () => void;
}) {
  const hint = useId();
  const marking = useMarking();
  const choices = offered(prompt);
  const takesSeveral = prompt.is_multiple && choices.length > 0;
  const label = prompt.choices.length > 0 ? "補足、または別の答え" : "答え";
  const field = {
    rows: 2,
    "aria-label": label,
    placeholder: label,
    value: answer.text,
    onChange: (event: ChangeEvent<HTMLTextAreaElement>) => onChange({ ...answer, text: event.target.value }),
    onKeyDown: submitOn(onSubmit),
  };
  return (
    <fieldset aria-describedby={takesSeveral ? hint : undefined}>
      <legend className={hasTitle ? undefined : "hidden"}>{hasTitle ? <Linked text={prompt.text} /> : prompt.text}</legend>
      {takesSeveral && (
        <p id={hint} className="muted">
          いくつでも選べる
        </p>
      )}
      {choices.map((choice) => (
        <label key={choice.label} className="choice" {...marking}>
          <input
            type={prompt.is_multiple ? "checkbox" : "radio"}
            name={name}
            checked={answer.choices.includes(choice.label)}
            onChange={(event) => onChange({ ...answer, choices: choose(answer.choices, choice.label, event.target.checked, prompt.is_multiple) })}
          />
          <span>
            <b>{choice.label}</b>
            {choice.detail && <span className="muted">{choice.detail}</span>}
          </span>
        </label>
      ))}
      {!prompt.is_multiple && answer.choices.length > 0 && (
        <button type="button" className="plain" onClick={() => onChange({ ...answer, choices: [] })}>
          選択を外す
        </button>
      )}
      {pasted ? (
        <>
          <textarea {...field} onPaste={pasted.paste} />
          <PastedPictures pasted={pasted} isLocked={isLocked} />
        </>
      ) : (
        <PlainArea {...field} />
      )}
    </fieldset>
  );
}

/** `tidy` takes the card away. When the user is `isElsewhere` by now, it leaves the focus and the place alone. */
type Tidying = { hasNext: boolean; tidy: (isElsewhere: boolean) => void };

const goOnLabel = ({ hasNext }: Tidying) => (hasNext ? "片付けて次へ" : "片付ける");

/** What a form shows once the answer is given. It keeps its size, so that nothing moves under the pointer. */
type AfterAnswer = { isDone: boolean; onSent: (isSent: boolean) => void; tidying?: Tidying };

/** What the card does after the answer. Goes in a form, whose element it needs. */
function useGoingOn({ isBusy, isEnded, tidying }: { isBusy: boolean; isEnded: boolean; tidying?: Tidying }) {
  const form = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const answeredFrom = useRef<HTMLElement | null>(null);
  const isElsewhere = useRef(false);
  const [isWanted, setIsWanted] = useState(false);
  const state = afterAnswer({ isBusy, isEnded, isWanted });
  const want = () => {
    isElsewhere.current = false;
    setIsWanted(true);
  };
  const isOpen = state === "open";
  useEffect(() => {
    const active = document.activeElement;
    if (isOpen) {
      setIsWanted(false);
      // The answer did not go out, so the user goes on where it was given.
      if (active === document.body || active === button.current) answeredFrom.current?.focus({ preventScroll: true });
      answeredFrom.current = null;
    } else if (!isWanted && (active === document.body || form.current?.contains(active))) {
      // What sent the answer takes no input any more. Whoever is elsewhere by now stays there.
      button.current?.focus({ preventScroll: true });
    }
  }, [isOpen]);
  useEffect(() => {
    if (state === "due") return tidying?.tidy(isElsewhere.current);
    if (state !== "waiting") return;
    const leave = ({ target }: Event) => {
      if (target instanceof Node && !form.current?.closest(".question")?.contains(target)) isElsewhere.current = true;
    };
    const stop = new AbortController();
    // WebKit gives a button no focus with a click.
    for (const type of ["pointerdown", "focusin"]) document.addEventListener(type, leave, { capture: true, signal: stop.signal });
    return () => stop.abort();
  }, [state]);
  return {
    form,
    button,
    state,
    want,
    /** Before the answer goes out. `goesOn`: the card goes once it is through. */
    begin: (goesOn: boolean) => {
      const active = document.activeElement;
      answeredFrom.current = active instanceof HTMLElement && form.current?.contains(active) ? active : null;
      if (goesOn) want();
    },
  };
}

type GoingOn = ReturnType<typeof useGoingOn>;

/** The main button of a form. It answers with `label` on it and goes on. After an answer that lets the card stay, it takes that away. */
function GoOnButton({ going: { button, state, want }, label, isReady, tidying, onAnswer }: { going: GoingOn; label: string; isReady: boolean; tidying?: Tidying; onAnswer: () => void }) {
  const isOpen = state === "open";
  const isSent = state === "waiting" || !tidying;
  return (
    <button ref={button} type="button" className="primary go-on" disabled={isOpen ? !isReady : isSent} onClick={isOpen ? onAnswer : want}>
      {isOpen ? label : isSent ? "送っている" : goOnLabel(tidying)}
    </button>
  );
}

/** One answer at a time, and none from the click that opened the card. `seen` has the questions that the card stands for. */
function useAnswer(question: Question, seen: number[], { isDone, onSent, tidying }: AfterAnswer, onError: (reason: string | null) => void) {
  const [isUnderway, setIsUnderway] = useState(false);
  const [answered, setAnswered] = useState<Question | null>(null);
  // Each board brings the question anew. If it still shows as open then, it takes another answer.
  const isBusy = isUnderway || answered === question;
  const latest = useRef(question);
  useEffect(() => {
    latest.current = question;
  });
  const isLeaving = isOnItsWay(question, useIsStopped());
  const going = useGoingOn({ isBusy: isBusy || isLeaving, isEnded: isDone && !isLeaving, tidying });
  const [openedAt] = useState(() => performance.now());
  const submit = async (answer: Answer, { pasted = [], goesOn = true }: { pasted?: Picture[]; goesOn?: boolean } = {}) => {
    if (isBusy || hasJustMoved() || performance.now() - openedAt < CLICK_DELAY_MS) return;
    going.begin(goesOn && tidying !== undefined);
    setIsUnderway(true);
    setAnswered(question);
    answeredHere.add(question.id);
    // The page may hear that the question has ended before the reply comes.
    onSent(true);
    const failure = await sendWith(pasted, (pictures) => ({ action: "answer", body: { question: question.id, answer, seen, pictures } }));
    setIsUnderway(false);
    onError(failure);
    // A board from before the answer may have come in the meantime. The next one shows what became of the question.
    const isFromBefore = latest.current.sending?.approved_at === question.sending?.approved_at;
    setAnswered(failure === null && isFromBefore ? latest.current : null);
    if (failure === null) return forgetDrafts(question.id, ASKING);
    onSent(false);
  };
  return { isLocked: isBusy || isDone, going, submit };
}

const ACTION_NAMES = { login: "ログイン", grant: "権限の許可", connect: "接続の承認" };

/** A click selects all of a command. */
function Steps({ steps }: { steps: string }) {
  const parts = stepParts(steps);
  return (
    <>
      {parts.map(({ text, isCommand }, index) =>
        isCommand ? <Exact key={index} text={text} /> : <p key={index} className="text"><Visible text={text} /></p>,
      )}
      {parts.some(({ isCommand }) => isCommand) && <p className="muted">コマンドは、押すと全体が選ばれる。Cmd+C で写せる</p>}
    </>
  );
}

function Action({ action }: { action: UserAction }) {
  return (
    <div className="action">
      <p>
        {ACTION_NAMES[action.kind]}: <b><Visible text={action.service} /></b>
        {action.target && <>　<Visible text={action.target} /></>}
      </p>
      <Steps steps={action.steps} />
    </div>
  );
}

const SERVICE_NAMES = { slack: "Slack", github: "GitHub", linear: "Linear" };

function Place({ draft }: { draft: Draft }) {
  const around = aroundNumber(draft.place, draft.link);
  return (
    <>
      {draft.ticket && (
        <p>
          作るチケット: <b><Visible text={draft.ticket.title} /></b>
        </p>
      )}
      <p>
        {draft.ticket ? "作る場所" : "送り先"}: <b>{around ? <>{around[0]}<LinkTo link={{ url: draft.link, name: around[1] }} />{around[2]}</> : draft.place || `名前を確かめられない（${draft.channel}）`}</b>
        {draft.ticket ? "　" : draft.parent ? draft.service !== "slack" && draft.thread_ts === null ? "　次のコメントへの返事を、新しいコメントとして書く　" : "　次のメッセージのスレッドに返信する　" : "　新しく投稿する　"}
        {!around && <LinkTo link={{ url: draft.link, name: `${SERVICE_NAMES[draft.service]} で開く` }} />}
      </p>
      {draft.reason && <p>承認が要る理由: {draft.reason}</p>}
      {draft.parent && (
        <blockquote>
          <span className="muted">{draft.parent.author}</span>
          <p>
            <Visible text={draft.parent.text} />
          </p>
        </blockquote>
      )}
    </>
  );
}

function DraftForm({ question, draft, onError, ...after }: { question: Question; draft: Draft; onError: (reason: string | null) => void } & AfterAnswer) {
  const [text, setText] = useDraft(draftKey(question.id, "text"), question.sending?.text ?? draft.text);
  const [reason, setReason] = useDraft(draftKey(question.id, "reason"), "");
  const { isLocked, going, submit } = useAnswer(question, [], after, onError);
  const people = notified(text, draft.names, draft.service);
  const isUnknown = question.sending?.state === "unknown";
  return (
    <div ref={going.form} className="form">
      <fieldset className="form" disabled={isLocked}>
        <label htmlFor={`text-${question.id}`}>{draft.ticket ? "チケットの説明" : "送る文面"}（ここで直せる）</label>
        <PlainArea id={`text-${question.id}`} className="message" rows={6} value={text} onChange={(event) => setText(event.target.value)} />
        {visible(text).some((part) => part.isHidden) && (
          <>
            <p className="warning">見えない文字が含まれている</p>
            <Exact text={text} />
          </>
        )}
        {people.length > 0 && <p>通知が届く人: {people.join("、")}</p>}
        {callsGroup(text, draft.service) && <p className="warning">チャンネルやグループの全員に通知が届く</p>}
      </fieldset>
      <div className="buttons">
        <GoOnButton
          going={going}
          label={draft.ticket ? (isUnknown ? "できていないので、もう一度作る" : "このチケットを作る") : isUnknown ? "届いていないので、もう一度送る" : "この文面で送る"}
          isReady={text.trim() !== ""}
          tidying={after.tidying}
          onAnswer={() => submit({ send: { text, seen: question.sending?.approved_at ?? null } })}
        />
        {isUnknown && (
          <button type="button" disabled={isLocked} onClick={() => submit("arrived")}>
            {draft.ticket ? "できていた" : "届いていた"}
          </button>
        )}
      </div>
      <div className="refuse">
        <PlainArea
          rows={2}
          disabled={isLocked}
          aria-label="送らない理由"
          placeholder="送らない理由や、直してほしいこと（なくてもよい）"
          value={reason}
          onChange={(event) => setReason(event.target.value)}
        />
        <button type="button" disabled={isLocked} onClick={() => submit({ deny: { reason: reason.trim() } })}>
          送らない
        </button>
      </div>
    </div>
  );
}

function AnswerForm({ question, seen, onError, ...after }: { question: Question; seen: number[]; onError: (reason: string | null) => void } & AfterAnswer) {
  const [answers, setAnswers] = useDraft<PromptAnswer[]>(
    draftKey(question.id, "answers"),
    question.prompts.map(() => NOTHING),
  );
  const [reason, setReason] = useDraft(draftKey(question.id, "reason"), "");
  const { isLocked, going, submit } = useAnswer(question, seen, after, onError);
  const { tidying } = after;
  const isPermission = question.kind === "permission";
  const pasted = usePictures(draftKey(question.id, "answers"));
  const isComplete = !pasted.isBusy && answers.every(({ choices, text }) => choices.length > 0 || text.trim() !== "" || pasted.pictures.length > 0);
  const answerPrompts = (goesOn: boolean) => {
    if (isComplete) submit({ prompts: answers }, { pasted: pasted.pictures, goesOn });
  };
  const isStopped = useIsStopped();
  const deny = () => submit({ deny: { reason: reason.trim() } });
  return (
    <div ref={going.form} className="form">
      {!isPermission && (
        <fieldset className="form" disabled={isLocked}>
          {question.prompts.map((prompt, index) => (
            <PromptField
              key={index}
              prompt={prompt}
              name={`question-${question.id}-${index}`}
              hasTitle={question.prompts.length > 1}
              answer={answers[index] ?? NOTHING}
              pasted={question.is_held ? null : pasted}
              isLocked={isLocked}
              onChange={(answer) => setAnswers(answers.map((old, at) => (at === index ? answer : old)))}
              onSubmit={() => answerPrompts(true)}
            />
          ))}
        </fieldset>
      )}
      {isPermission && isStopped && <p className="muted">すべて止めている間に許可しても、実行しない。再開した後に、もう一度聞かれる</p>}
      <div className="buttons">
        {isPermission ? (
          <GoOnButton going={going} label="今回だけ許可" isReady tidying={tidying} onAnswer={() => submit("allow")} />
        ) : (
          <>
            <GoOnButton going={going} label={tidying?.hasNext ? "答えて次へ" : "答えて片付ける"} isReady={isComplete} tidying={tidying} onAnswer={() => answerPrompts(true)} />
            <button type="button" disabled={isLocked || !isComplete} onClick={() => answerPrompts(false)}>
              {after.isDone ? "答えた" : "答える"}
            </button>
          </>
        )}
      </div>
      {question.is_held && (
        <div className="refuse">
          <PlainArea
            rows={2}
            disabled={isLocked}
            aria-label={isPermission ? "許可しない理由" : "選ばずにエージェントへ返す文"}
            placeholder={isPermission ? "許可しない理由や、代わりにしてほしいこと（なくてもよい）" : "選ぶ前に聞きたいこと、ほかの指示"}
            value={reason}
            onChange={(event) => setReason(event.target.value)}
          />
          <button type="button" disabled={isLocked || (!isPermission && reason.trim() === "")} onClick={deny}>
            {isPermission ? "許可しない" : "選ばずにエージェントへ返す"}
          </button>
        </div>
      )}
    </div>
  );
}

const isAnswerable = (question: Question) => question.tool?.can_answer ?? true;

export function QuestionCard({
  question,
  work,
  canAsk,
  isOpen,
  blocked = null,
  waiting = [],
  without,
  onToggle,
  tidying,
}: {
  question: Question;
  work: string;
  /** Its agent can still be reached. */
  canAsk: boolean;
  isOpen: boolean;
  /** What stands still until the answer. */
  blocked?: string | null;
  /** The works that asked for the same, this one among them. */
  waiting?: { id: number; name: string; text: string | null; steps: string }[];
  /** A document that shows already. */
  without?: number;
  onToggle: () => void;
  /** Takes the card off the list once the question has ended. */
  tidying?: Tidying;
}) {
  const [error, setError] = useState<string | null>(null);
  const result = outcome(question);
  // Until the card is closed, the form stays with what the user has sent.
  const [isAnsweredHere, setIsAnsweredHere] = useState(false);
  if (!isOpen && isAnsweredHere) setIsAnsweredHere(false);
  const hasForm = isInApp() && isAnswerable(question) && (result === null || isAnsweredHere);
  const after = { isDone: result !== null, onSent: setIsAnsweredHere, tidying };
  const note = sendNote(question.sending, question.draft?.ticket != null);
  // The agent waits in the middle of a turn for what is held, and cannot read a message.
  const canSend = canAsk && !question.is_held && isInApp();
  const unsent = question.state === "closed" && isOpen ? unsentText(question, canSend) : "";
  const created = question.draft?.ticket && question.sending ? numberOf(question.sending.link) : null;
  const pull = question.pull && `${question.pull.repo.split("/")[1]} #${question.pull.number}`;
  return (
    <LinksOf work={question.work}><article className="question" id={`question-${question.id}`} data-about={question.work} data-part={`質問 ${question.id}「${question.title}」`} data-state={question.state} data-open={isOpen} data-follows={question.follows !== null}>
      <h3>
        <button type="button" aria-expanded={isOpen} onClick={onToggle}>
          <span className="muted">
            {question.follows !== null && <b className="follows">続き</b>}
            {[waiting.length > 1 ? `${work} ほか ${waiting.length - 1} 件` : work, pull, ago(question.created_at, Date.now())].filter(Boolean).join("　")}
            {/* Agents call it by this number. */}
            {"　"}<span className="number">質問 {question.id}</span>
          </span>
          {blocked && <span className="blocked">{blocked}</span>}
          <b>{question.title}</b>
          {/* The line stays when the question ends, so that nothing below moves. */}
          <span className={result !== null ? "result" : note ? "warning" : undefined}>{result ?? note ?? (question.effect || "回答待ち")}</span>
        </button>
      </h3>
      {isOpen && (
        <Quotable className="question-body" question={question} canSend={canSend} without={without}>
          {/* The heading is a button, which has no room for links. */}
          <Numbers
            texts={[work, question.title, result ?? note ?? question.effect]}
            first={question.pull && pull ? { url: pullUrl(question.pull), name: pull, isNumber: true } : null}
          />
          {question.moving?.outcome && <p className="text"><b>結果: </b><Visible text={question.moving.outcome.text} /></p>}
          {question.background && <p className="text"><Linked text={question.background} /></p>}
          {question.pull && (
            <p>{question.is_pull_explained ? <a href={changesUrl(question.pull)} target="_blank" rel="noreferrer">{pull} で何が変わったか</a> : <DiffLink pull={question.pull} />}</p>
          )}
          {question.action && <Action action={question.action} />}
          {waiting.length > 1 && (
            <div className="same">
              <p className="muted">同じことを {waiting.length} 件の依頼が待っている。答えはすべてに届く</p>
              <ul>
                {waiting.map(({ id, name, text, steps }) => (
                  <li key={id}><b><Linked text={name} /></b> <span className="muted">質問 {id}</span>{text && <>　<Linked text={text} /></>}
                    {/* The answer says that these are done as well. */}
                    {steps !== question.action?.steps && <Steps steps={steps} />}
                  </li>
                ))}
              </ul>
            </div>
          )}
          {question.tool && question.kind === "permission" && isAnswerable(question) && <Tool tool={question.tool} />}
          <Panels panels={question.panels} />
          <Documents documents={question.documents} without={without} />
          {question.draft && <Place draft={question.draft} />}
          {question.build && (
            <p>
              作業するフォルダ: <b><Visible text={question.build.cwd} /></b>
            </p>
          )}
          {question.draft && !hasForm && (
            <p className="text">
              <span className="muted">文面: </span>
              <Visible text={question.sending?.text ?? question.draft.text} />
            </p>
          )}
          {question.state !== "open" && !hasForm && question.sending?.link && (
            <p>
              {created ? (
                <>作ったチケット: <LinkTo link={{ url: question.sending.link, name: created.number }} /></>
              ) : (
                <LinkTo link={{ url: question.sending.link, name: question.draft?.ticket ? "作ったチケットを開く" : "送ったメッセージを開く" }} />
              )}
            </p>
          )}
          {!hasForm && <SentPictures documents={question.pictures} />}
          {question.advice && (
            <p className="text">
              <b>おすすめ</b>　<Linked text={question.advice} />
            </p>
          )}
          {hasForm &&
            (question.draft ? (
              <DraftForm question={question} draft={question.draft} onError={setError} {...after} />
            ) : (
              <AnswerForm question={question} seen={waiting.map(({ id }) => id)} onError={setError} {...after} />
            ))}
          {result === null &&
            !hasForm &&
            (!isAnswerable(question) ? (
              <p className="warning">この確認にはエージェントのタブで答える</p>
            ) : (
              <>
                {question.prompts.some(({ is_multiple }) => is_multiple) && <p className="muted">いくつでも選べる</p>}
                <ul className="choices">
                  {question.kind !== "permission" &&
                    question.prompts.flatMap((prompt) =>
                      prompt.choices.map((choice) => <li key={`${prompt.text} ${choice.label}`}>{choice.label}</li>),
                    )}
                </ul>
                <p className="muted">答えるには Hanabotti アプリを使う</p>
              </>
            ))}
          {unsent && (
            <p className="text">
              <span className="muted">送らなかった文: </span>
              {unsent}
            </p>
          )}
          {error && (
            <p className="warning" role="alert">
              {error}
            </p>
          )}
          {!question.is_held && <Talk question={question} canSend={canSend} hint={result === null ? "答える前に知りたいこと" : "この質問について知りたいこと"} without={without} onError={setError} />}
          {tidying && !hasForm && result !== null && <button type="button" className="primary" onClick={() => tidying.tidy(false)}>{goOnLabel(tidying)}</button>}
        </Quotable>
      )}
    </article></LinksOf>
  );
}
