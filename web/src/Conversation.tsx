import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { AgentButton } from "./AgentButton";
import { markArrived } from "./arrival";
import { markRepliesSeen, type OnReport, shelveTopic, unshelveTopic, useConversation } from "./api";
import { isInApp } from "./bridge";
import { CopySaying } from "./CopySaying";
import { shortTime } from "./labels";
import { latestReply, type Peer, progressOf, refusalOf, restartOf, stateOf, versionOf } from "./peers";
import { AgentFace, PeerFace } from "./Face";
import { isInFront, useReturns } from "./front";
import type { BoardBody } from "./generated/BoardBody";
import type { Conversation as ConversationBody } from "./generated/Conversation";
import type { Question } from "./generated/Question";
import type { Said } from "./generated/Said";
import { Instructable } from "./Instructable";
import { Linked, LinksOf } from "./Linked";
import { SentPictures } from "./PastedPictures";
import { RangeCard } from "./RangeCard";
import { ReplyBody } from "./Reply";
import { receiverName } from "./subject";
import { Quoted } from "./Talk";
import { QUOTE_PURGED, timeOf } from "./ToldList";
import { TopicList } from "./TopicList";
import { placeFrom, type TopicAt } from "./topics";
import { textOf, titleIn, withCards } from "./transcript";
import { Working } from "./Working";
import { Writing } from "./Writing";

/** How far from the end still counts as the end. The browser rounds the places. */
const NEAR = 4;

/** Keeps the end in view, or else what the user reads, when something above or inside it gets higher. */
function usePlace() {
  const flow = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const place = useRef<{ isAtEnd: boolean; element: HTMLElement | null; top: number }>({ isAtEnd: true, element: null, top: 0 });
  const [isAtEnd, setIsAtEnd] = useState(true);
  const remember = () => {
    const box = flow.current;
    if (!box) return;
    const isEnd = box.scrollHeight - box.clientHeight - box.scrollTop <= NEAR;
    const parts = [...(content.current?.querySelectorAll<HTMLElement>("[data-said]") ?? [])];
    const element = parts.find((part) => part.offsetTop + part.offsetHeight > box.scrollTop) ?? null;
    place.current = { isAtEnd: isEnd, element, top: element ? element.offsetTop - box.scrollTop : 0 };
    setIsAtEnd(isEnd);
  };
  const restore = () => {
    const box = flow.current;
    if (!box) return;
    const { isAtEnd, element, top } = place.current;
    if (isAtEnd) box.scrollTop = box.scrollHeight;
    else if (element?.isConnected) box.scrollTop = element.offsetTop - top;
  };
  const goToEnd = () => {
    place.current = { ...place.current, isAtEnd: true };
    setIsAtEnd(true);
    restore();
  };
  const goTo = (element: HTMLElement) => {
    place.current = { isAtEnd: false, element, top: NEAR };
    setIsAtEnd(false);
    restore();
  };
  // Pictures and diagrams get their height later, and the field below grows with its text.
  useEffect(() => {
    const observer = new ResizeObserver(restore);
    for (const element of [flow.current, content.current]) if (element) observer.observe(element);
    return () => observer.disconnect();
  }, []);
  return { flow, content, isAtEnd, remember, restore, goToEnd, goTo };
}

/** A new object for each time that a link leads there: to the list of the threads, to one of them, or to what was said at a time in it. */
export type Arriving = { topic: number | null; at: number | null };

const keyOf = ({ kind, id }: Said) => `${kind} ${id}`;

function Time({ at }: { at: number }) {
  return <time dateTime={new Date(at).toISOString()} title={timeOf(at)}>{shortTime(at, Date.now())}</time>;
}

/** One thread with an agent. `at` never changes to another thread. */
function Thread({ peer, at, arriving, board, questions, unseen, isShown, isBegun, without, onKnown, onLeave, onError }: {
  peer: Peer;
  at: TopicAt;
  /** What a link leads to in it. */
  arriving: number | null;
  board: BoardBody | null;
  questions: Question[];
  /** How many of the replies in all threads the user has not seen in any window. */
  unseen: number;
  isShown: boolean;
  /** The user has just begun it here. */
  isBegun: boolean;
  /** A document that shows already. */
  without?: number;
  onKnown: (topic: number) => void;
  /** `kept` has just been put away here. */
  onLeave: (kept?: number) => void;
  onError: OnReport;
}) {
  const { conversation, readOlder, reload, hasFailed, isGone } = useConversation(peer.id, at, isShown, board, arriving);
  const { flow, content, isAtEnd, remember, restore, goToEnd, goTo } = usePlace();
  const returns = useReturns();
  const said = conversation?.said ?? [];
  const latest = latestReply(said);
  const topic = conversation?.topic ?? null;
  // What the user had in view at the end. Later ones lie below.
  const [passed, setPassed] = useState<number | null>(null);
  if (isAtEnd && passed !== latest) setPassed(latest);
  useLayoutEffect(restore, [conversation]);
  const hasArrived = useRef(false);
  useLayoutEffect(() => {
    if (!isShown || arriving === null || hasArrived.current) return;
    const element = content.current?.querySelector<HTMLElement>(`[data-said][data-at="${arriving}"]`);
    if (!element) return;
    hasArrived.current = true;
    markArrived(element);
    goTo(element);
  }, [conversation, isShown]);
  useEffect(() => {
    if (topic !== null) onKnown(topic);
  }, [topic]);
  useEffect(() => {
    if (isGone) onLeave();
  }, [isGone]);
  useEffect(() => {
    // Asked now, because this window hears nothing when the user leaves it from inside of a diagram.
    if (!isShown || !conversation || conversation.unseen === 0 || latest === null || !isInFront()) return;
    // The mark goes with the next board, or else that one tries again.
    void markRepliesSeen(conversation.topic, latest);
  }, [isShown, returns, conversation]);
  const shelveOrBack = async ({ topic, is_shelved, last_instruction, last_reply }: ConversationBody) => {
    if (is_shelved) {
      onError(await unshelveTopic(topic));
      return reload();
    }
    const refusal = await shelveTopic(topic, last_instruction, last_reply);
    onError(refusal);
    if (refusal === null) onLeave(topic);
  };
  const progress = progressOf(said, peer.work, board?.stopped != null);
  const face = peer.work ? <AgentFace work={peer.work} /> : <PeerFace isConcierge={peer.key === "concierge"} />;
  const copyOf = (one: Said) => {
    const text = textOf(one, said);
    return text !== null && <CopySaying text={text} onError={onError} />;
  };
  const hasOtherNews = conversation !== null && unseen > conversation.unseen;
  return (
    <>
      <header className="topic-head">
        <button type="button" onClick={() => onLeave()}>
          スレッド一覧{hasOtherNews && <span className="news"><span className="hidden">ほかのスレッドに新しい返事あり</span></span>}
        </button>
        <h3 title={conversation?.title}>{conversation?.title}</h3>
        {conversation && <button type="button" className="shelve" aria-label={`「${conversation.title}」を${conversation.is_shelved ? "一覧に戻す" : "アーカイブ"}`} onClick={() => shelveOrBack(conversation)}>{conversation.is_shelved ? "一覧に戻す" : "アーカイブ"}</button>}
      </header>
      <div className="flow-area" data-topic={topic ?? undefined} data-topic-work={peer.id ?? undefined}>
        <div ref={flow} className="flow" role="log" tabIndex={0} aria-label="やり取り" onScroll={remember}>
          <Instructable box={content} className="flow-body" work={peer.id} part={`${receiverName(peer)}との会話${conversation ? `「${conversation.title}」` : ""}`} board={board} canSend={!peer.isEnded} without={without}>
            {(conversation?.left ?? 0) > 0 && (
              <button type="button" className="older" onClick={readOlder}>
                古いものを読む（残り {conversation?.left} 件）
              </button>
            )}
            <div role="alert">{hasFailed && <p className="warning">会話を読めなかった</p>}</div>
            {withCards(said, conversation?.cards ?? []).map((one) =>
              one.kind === "card" ? (
                <div key={`card ${one.work}`} data-said="card" data-at={one.at}><RangeCard work={one.work} board={board} onError={onError} /></div>
              ) : one.kind === "instruction" ? (
                <article key={keyOf(one)} data-said="user" data-at={one.created_at} data-part={`オーナーの指示 ${one.id}`} aria-label="オーナー">
                  <LinksOf work={one.work}>
                    <div className="mine">
                      {one.quote && <Quoted quote={one.quote} title={titleIn(said, one.quote.document)} />}
                      {one.is_purged && <p className="muted">{QUOTE_PURGED}</p>}
                      {one.user_request && <p className="told-text"><Linked text={one.user_request} /></p>}
                      <SentPictures documents={one.pictures} />
                    </div>
                    <p className="when">
                      <Time at={one.created_at} />
                      {copyOf(one)}
                      {progress?.instruction === one.id && <span role="status">{progress.text}<Working progress={progress} /></span>}
                    </p>
                  </LinksOf>
                </article>
              ) : (
                <article key={keyOf(one)} data-said="agent" data-at={one.created_at} data-part={`エージェントの返事 ${one.id}`} aria-label={peer.name}>
                  {face}
                  <div>
                    <ReplyBody reply={one} questions={questions} board={board} without={without} onError={onError} />
                    <p className="when"><Time at={one.created_at} />{copyOf(one)}</p>
                  </div>
                </article>
              ),
            )}
          </Instructable>
        </div>
        {!isAtEnd && latest !== passed && (
          <button type="button" className="newer" onClick={goToEnd}>
            下に新しい返事がある
          </button>
        )}
      </div>
      {isInApp() && !peer.isEnded ? (
        conversation && <Writing key={conversation.topic} peer={peer} topic={conversation.topic} label={`「${conversation.title}」に続けて書く`} isStopped={board?.stopped != null} isFocused={isBegun} onSent={goToEnd} />
      ) : (
        <p className="writing muted">{refusalOf(peer) ?? "書くには Hanabotti アプリを使う"}</p>
      )}
    </>
  );
}

/** Where the user is in the conversation with one agent. `key` changes with each thread that they open. */
type Place = { topic: TopicAt | null; arriving: number | null; isBegun: boolean; /** The list still offers to take this one back. */ kept: number | null; key: number };

/** The user and one agent. It stays in the page while another one shows, with what the user has written and where they read. */
export function Conversation({ peer, board, questions, unseen, isShown, wanted, without, onError }: {
  peer: Peer;
  board: BoardBody | null;
  questions: Question[];
  /** How many of the replies the user has not seen in any window. */
  unseen: number;
  isShown: boolean;
  wanted: Arriving | null;
  /** A document that shows already. */
  without?: number;
  onError: OnReport;
}) {
  const stored = `talk:${peer.key}`;
  const [place, setPlace] = useState<Place>(() => ({ topic: placeFrom(localStorage.getItem(stored)), arriving: null, isBegun: false, kept: null, key: 0 }));
  const go = (topic: TopicAt | null, { arriving = null, isBegun = false, kept = null }: Partial<Place> = {}) => setPlace(({ key }) => ({ topic, arriving, isBegun, kept, key: key + 1 }));
  const [followed, setFollowed] = useState<Arriving | null>(null);
  if (wanted !== null && wanted !== followed) {
    setFollowed(wanted);
    go(wanted.topic === null ? null : { id: wanted.topic }, { arriving: wanted.at });
  }
  useEffect(() => {
    // One that has just begun is kept as soon as its number is known.
    if (place.topic === null) localStorage.removeItem(stored);
    else if ("id" in place.topic) localStorage.setItem(stored, JSON.stringify(place.topic));
  }, [place]);
  const restart = restartOf(peer);
  const version = versionOf(peer, board?.installed_claude ?? null);
  const isStopped = board?.stopped != null;
  return (
    <section className="conversation" data-hidden={!isShown} aria-label={`${peer.name}との会話`}>
      <header className="peer">
        {peer.work ? <AgentFace work={peer.work} /> : <PeerFace isConcierge={peer.key === "concierge"} />}
        <p>
          <b>{peer.name}</b>
          <span className="muted">{stateOf(peer)}</span>
          {version && <span className="muted">{version}</span>}
          {restart && <span className="muted">{restart}</span>}
        </p>
        {peer.work?.session && <AgentButton work={peer.work} onError={onError} />}
      </header>
      {place.topic === null ? (
        <TopicList
          peer={peer}
          board={board}
          isShown={isShown}
          isStopped={isStopped}
          kept={place.kept}
          onError={onError}
          onOpen={(id) => go({ id })}
          onBegun={(id) => go({ begun_with: id }, { isBegun: true })}
        />
      ) : (
        <Thread
          key={place.key}
          peer={peer}
          at={place.topic}
          arriving={place.arriving}
          board={board}
          questions={questions}
          unseen={unseen}
          isShown={isShown}
          isBegun={place.isBegun}
          without={without}
          onKnown={(id) => setPlace((place) => (place.topic !== null && "id" in place.topic ? place : { ...place, topic: { id } }))}
          onLeave={(kept) => go(null, { kept })}
          onError={onError}
        />
      )}
    </section>
  );
}
