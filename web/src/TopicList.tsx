import { useEffect, useRef, useState } from "react";
import { type OnReport, shelveTopic, unshelveTopic, useTopics } from "./api";
import { isInApp } from "./bridge";
import type { BoardBody } from "./generated/BoardBody";
import type { Topic } from "./generated/Topic";
import { shortTime } from "./labels";
import { type Peer, progressText, refusalOf } from "./peers";
import { RangeCard } from "./RangeCard";
import { timeOf } from "./ToldList";
import { hasBegun, inSections, type Sections, sectionsOf } from "./topics";
import { Writing } from "./Writing";

type RowActions = { onOpen: (topic: number) => void; onShelve: (topic: Topic) => void; onUnshelve: (topic: Topic) => void };

/** `isOnShelf` says in which section it stands, which may differ from what the user has done with it since. */
function TopicRow({ topic, peer, isStopped, isOnShelf, hasFocus = false, onOpen, onShelve, onUnshelve }: RowActions & { topic: Topic; peer: Peer; isStopped: boolean; isOnShelf: boolean; hasFocus?: boolean }) {
  const action = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (hasFocus) action.current?.focus();
  }, []);
  const progress = topic.unanswered && progressText(topic.unanswered.is_read, peer.work, isStopped);
  const isJustAway = topic.is_shelved && !isOnShelf;
  const isJustBack = !topic.is_shelved && isOnShelf;
  const name = topic.is_shelved ? (isOnShelf ? "戻す" : "元に戻す") : "アーカイブ";
  return (
    <li>
      {isJustAway ? (
        <p className="put-away" role="status">
          <span className="title"><b>{topic.title}</b></span>
          <span className="last">アーカイブした</span>
        </p>
      ) : (
        <button type="button" className="open" data-unseen={topic.unseen > 0} onClick={() => onOpen(topic.id)}>
          <span className="title">
            <b>{topic.title}</b>
            <time dateTime={new Date(topic.at).toISOString()} title={timeOf(topic.at)}>{shortTime(topic.at, Date.now())}</time>
          </span>
          <span className="last">
            <span>{topic.is_last_from_user ? `あなた: ${topic.last}` : topic.last}</span>
            {isJustBack && <span role="status">一覧に戻した</span>}
            {hasBegun(peer.key, topic.id) && <span className="begun">書きかけあり</span>}
            {progress && <span className="muted">{progress}</span>}
            {topic.unseen > 0 && <span className="unseen">新しい返事 {topic.unseen}</span>}
          </span>
        </button>
      )}
      {/* The same button before and after, so that it keeps the focus. */}
      <button ref={action} type="button" className="shelve" aria-label={`「${topic.title}」を${name}`} onClick={() => (topic.is_shelved ? onUnshelve : onShelve)(topic)}>{name}</button>
    </li>
  );
}

/** The threads with one agent, and the field that begins one. */
export function TopicList({ peer, board, isShown, isStopped, kept, onOpen, onBegun, onError }: {
  peer: Peer;
  board: BoardBody | null;
  isShown: boolean;
  isStopped: boolean;
  /** The user has just put it away in the thread itself. */
  kept: number | null;
  onOpen: (topic: number) => void;
  /** `id` names the first words of the new thread. */
  onBegun: (id: string) => void;
  onError: OnReport;
}) {
  const { topics, hasFailed, reload } = useTopics(peer.id, isShown, board);
  // The rows may only move when the user comes back.
  const [sections, setSections] = useState<Sections | null>(null);
  const [restored, setRestored] = useState<number[]>([]);
  const [offered, setOffered] = useState(kept);
  if (sections === null && topics !== null) setSections(sectionsOf(topics, offered));
  const arrange = () => {
    setSections(topics && sectionsOf(topics, null));
    setRestored([]);
  };
  useEffect(() => {
    if (isShown) return;
    setOffered(null);
    setSections(null);
    setRestored([]);
  }, [isShown]);
  const { list, shelf } = inSections(topics ?? [], sections ?? { list: [], shelf: [] }, restored);
  const isListed = new Set(list.map(({ id }) => id));
  const latest = (topics ?? []).filter(({ id }) => isListed.has(id));
  const isInOrder = list.every(({ id }, index) => id === latest[index]?.id);
  const refusal = refusalOf(peer);
  const actions: RowActions = {
    onOpen,
    onShelve: async (topic) => {
      onError(await shelveTopic(topic.id, topic.last_instruction, topic.last_reply));
      reload();
    },
    onUnshelve: async (topic) => {
      setRestored((restored) => [...restored, topic.id]);
      onError(await unshelveTopic(topic.id));
      reload();
    },
  };
  return (
    <div className="topics">
      {isInApp() && !peer.isEnded ? (
        <Writing peer={peer} topic={null} label="新しいスレッドを始める" isStopped={isStopped} onSent={onBegun} />
      ) : (
        <p className="writing muted">{refusal ?? "書くには Hanabotti アプリを使う"}</p>
      )}
      {peer.work?.about.range?.is_in_thread === false && <RangeCard work={peer.work.id} board={board} onError={onError} />}
      <div role="alert">{hasFailed && <p className="warning">会話を読めなかった</p>}</div>
      {/* Always there, because a line that appears would move the rows. */}
      <p className="topics-order">
        <span className="muted">{list.length > 0 && `スレッド ${list.filter(({ is_shelved }) => !is_shelved).length}`}</span>
        {!isInOrder && <button type="button" onClick={arrange}>新しい順に並べ直す</button>}
      </p>
      <ul>
        {list.map((topic) => <TopicRow key={topic.id} topic={topic} peer={peer} isStopped={isStopped} isOnShelf={false} hasFocus={topic.id === offered} {...actions} />)}
      </ul>
      {topics?.length === 0 && <p className="empty">まだ何も書いていない{isInApp() && !peer.isEnded && <><br />Option を押しながら文字を選ぶと、そこについて聞ける</>}</p>}
      {shelf.length > 0 && (
        <details className="shelf">
          <summary>アーカイブしたスレッド（{shelf.filter(({ is_shelved }) => is_shelved).length}）</summary>
          <ul>
            {shelf.map((topic) => <TopicRow key={topic.id} topic={topic} peer={peer} isStopped={isStopped} isOnShelf {...actions} />)}
          </ul>
        </details>
      )}
    </div>
  );
}
