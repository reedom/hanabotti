import { type ReactNode, type RefObject, useEffect, useRef, useState } from "react";
import { AskPanel, encodedPart } from "./AskPanel";
import { markRepliesSeen, useConversation } from "./api";
import { isInApp, sendWith } from "./bridge";
import { useDraft } from "./drafts";
import { isInFront, useReturns } from "./front";
import type { BoardBody } from "./generated/BoardBody";
import { Linked, LinksOf } from "./Linked";
import { type Asked, Markable } from "./Markable";
import { usePictures } from "./PastedPictures";
import { type Peer, progressOf, refusalOf } from "./peers";
import { type InstructionDraft, numbered } from "./pictures";
import { ReplyBody } from "./Reply";
import type { TopicAt } from "./topics";
import { Working } from "./Working";
import { exchangesOf, peerAbout, peerNow, receiverName, seenIn, sourceOf } from "./subject";

const EMPTY: InstructionDraft = { text: "", id: "" };
/** Apart from what the user has begun to write in a conversation. */
const DRAFT = "instruction:quoted";

/** Which part of the screen the user writes about. `opening` tells the times apart that the panel opened. */
type About = { peer: Peer; source: string; opening: number; /** The thread in which it stands. */ topic: number | null };

/**
 * A part of the page that belongs to no question. What the user writes about something in it goes to the agent of the
 * work that has it, as an instruction. `data-about` names the work and `data-part` the part. Without the former,
 * `work` has it.
 */
export function Instructable({ work, part, board, canSend = true, without, className, resetBy, box, children }: {
  work: number | null;
  part: string;
  board: BoardBody | null;
  canSend?: boolean;
  /** A document that shows already. */
  without?: number;
  className?: string;
  /** The panel goes when it changes. */
  resetBy?: string | null;
  box?: RefObject<HTMLDivElement | null>;
  children: ReactNode;
}) {
  const openings = useRef(0);
  const begin = (host: Element): About => {
    const about = host.closest<HTMLElement>("[data-about]")?.dataset.about;
    const parts: string[] = [];
    for (let element = host.closest<HTMLElement>("[data-part]"); element; element = element.parentElement?.closest<HTMLElement>("[data-part]") ?? null) {
      parts.unshift(element.dataset.part ?? "");
    }
    openings.current += 1;
    const peer = peerAbout(about === undefined ? work : Number(about), board);
    const { topic, topicWork } = host.closest<HTMLElement>("[data-topic]")?.dataset ?? {};
    const isInThread = topic !== undefined && Number(topicWork) === peer.id;
    return { peer, source: sourceOf([part, ...parts]), opening: openings.current, topic: isInThread ? Number(topic) : null };
  };
  return (
    <Markable
      canSend={canSend && isInApp() && board !== null}
      isSilent={!canSend}
      hasButtons
      resetBy={resetBy}
      className={className}
      box={box}
      begin={begin}
      panel={(asked, close) => <InstructionPanel asked={asked} board={board} without={without} onClose={close} />}
    >
      {children}
    </Markable>
  );
}

function InstructionPanel({ asked, board, without, onClose }: { asked: Asked<About>; board: BoardBody | null; without?: number; onClose: () => void }) {
  const { opening, source } = asked.about;
  const [error, setError] = useState<string | null>(null);
  const [draft, setDraft] = useDraft(DRAFT, EMPTY);
  const pasted = usePictures(DRAFT);
  const [isBusy, setIsBusy] = useState(false);
  const [sent, setSent] = useState<{ opening: number; id: string }[]>([]);
  // Nobody else gets it when that work has gone in the meantime.
  const current = peerNow(asked.about.peer, board);
  const peer = current ?? asked.about.peer;
  const refusal = current ? refusalOf(current) : "届く相手の仕事が無くなったので、送れない";
  const canAsk = !isBusy && !pasted.isBusy && (draft.text.trim() !== "" || pasted.pictures.length > 0);
  const own = sent.filter((one) => one.opening === opening).map(({ id }) => id);
  // What the user goes on to write in the same panel belongs together.
  const thread: TopicAt | null = asked.about.topic !== null ? { id: asked.about.topic } : own[0] !== undefined ? { begun_with: own[0] } : null;
  const submit = async () => {
    if (!canAsk || refusal !== null || peer.id === null) return;
    setIsBusy(true);
    const work = peer.id;
    const quote = { ...asked.quote, source };
    const picture = encodedPart(asked);
    const ids = pasted.pictures.map(({ id }) => id);
    const next = numbered(draft, ids, JSON.stringify([work, quote, thread]));
    setDraft(next);
    const failure = await sendWith(pasted.pictures, (pictures) => ({
      action: "instruct",
      body: { work, text: next.text, id: next.id, quote, pictures, ...(picture && { picture }), ...(thread && { topic: thread }) },
    }));
    setError(failure);
    if (failure === null) {
      setDraft(EMPTY);
      await pasted.drop(ids);
      setSent((sent) => [...sent, { opening, id: next.id }]);
    }
    setIsBusy(false);
  };
  return (
    <AskPanel
      asked={asked}
      to={receiverName(peer)}
      canSend={refusal === null}
      canAsk={canAsk}
      isBusy={isBusy}
      text={draft.text}
      onText={(text) => setDraft({ text, id: "" })}
      pasted={pasted}
      error={refusal ?? error}
      onSubmit={submit}
      onClose={onClose}
    >
      {own.length > 0 && thread && <Answers key={`${peer.key} ${opening}`} peer={peer} thread={thread} board={board} sent={own} without={without} />}
    </AskPanel>
  );
}

/** What the user has sent from the panel, and what came back. The conversation has it all too. */
function Answers({ peer, thread, board, sent, without }: { peer: Peer; thread: TopicAt; board: BoardBody | null; sent: string[]; without?: number }) {
  const { conversation, hasFailed } = useConversation(peer.id, thread, true, board, null);
  const [report, setReport] = useState<string | null>(null);
  const said = conversation?.said ?? [];
  const exchanges = exchangesOf(said, sent);
  const seen = seenIn(said, exchanges, conversation?.unseen ?? 0);
  const returns = useReturns();
  useEffect(() => {
    if (conversation && seen !== null && isInFront()) void markRepliesSeen(conversation.topic, seen);
  }, [seen, returns, conversation]);
  const progress = progressOf(said, peer.work, board?.stopped != null);
  return (
    <>
      {exchanges.map(({ instruction, replies }) => (
        <LinksOf key={instruction.id} work={instruction.work}>
          <div className="message" data-author="user">
            {instruction.user_request && <p><Linked text={instruction.user_request} /></p>}
          </div>
          {replies.map((reply) => (
            <div key={reply.id} className="message" data-author="agent">
              <ReplyBody reply={reply} questions={board?.questions ?? []} board={board} without={without} onError={setReport} />
            </div>
          ))}
          {replies.length === 0 && <p className="muted">{progress?.instruction === instruction.id ? `${progress.text}。` : ""}返事はここと「会話」に出る{progress?.instruction === instruction.id && <Working progress={progress} />}</p>}
        </LinksOf>
      ))}
      {report && <p role="alert" className="warning">{report}</p>}
      {hasFailed && <p className="warning">会話を読めなかった</p>}
      {!hasFailed && exchanges.length < sent.length && <p className="muted">送った。返事はここと「会話」に出る</p>}
    </>
  );
}
