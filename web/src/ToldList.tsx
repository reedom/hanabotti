import { useEffect } from "react";
import { useTalks, type OnReport } from "./api";
import { numberIn, useArrival, useHash } from "./arrival";
import { Bar, Extra } from "./Bar";
import { AgentFace } from "./Face";
import type { BoardBody } from "./generated/BoardBody";
import type { Told } from "./generated/Told";
import type { WorkCard } from "./generated/WorkCard";
import { silenceOf } from "./labels";
import { Linked, LinkTo } from "./Linked";
import { SentPictures } from "./PastedPictures";
import { readState, senderOf, type Talks } from "./projects";
import { Quoted } from "./Talk";
import { TrustRequest } from "./TrustRequest";

export const timeOf = (time: number) =>
  new Date(time).toLocaleString("ja-JP", { year: "numeric", month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });

/** The words of the user stay. */
export const QUOTE_PURGED = "選んだ部分は 14 日たったので消した";

function Older({ left, onRead, hasFailed }: { left: number; onRead: () => void; hasFailed: boolean }) {
  return (
    <>
      {left > 0 && <button type="button" onClick={onRead}>古いものを読む（残り {left} 件）</button>}
      <div role="alert">{hasFailed && <p className="warning">古いものを読めなかった</p>}</div>
    </>
  );
}

type SectionProps = { work: number; talks: Talks; board: BoardBody | null };

/** What agents were told, by each other and by the user, in full. `receiverOf` tells apart the agents of a project and its build. */
export function ToldList({ work, talks, board, works, receiverOf }: SectionProps & { works: (WorkCard | undefined)[]; receiverOf?: (told: Told) => string }) {
  const { shown, readOlder, hasFailed } = useTalks("told", work, talks.told, ({ id }) => id, board);
  const left = talks.count.told - shown.length;
  const wanted = numberIn(useHash(), "told");
  const isMissing = wanted !== null && !shown.some(({ id }) => id === wanted);
  useEffect(() => {
    if (isMissing && left > 0) readOlder();
  }, [isMissing, left]);
  useArrival(shown.length);
  return (
    <>
      <ul className="entries told">
        {shown.map((one) => (
          <li key={one.id} id={`told-${one.id}`} data-part={`連絡 ${one.id}`}>
            <p className="labels">
              <b>{one.is_from_user ? "オーナーの指示（アプリから）" : senderOf(one.sender)}</b>
              {receiverOf && <span data-tone="quiet">{receiverOf(one)}に届いた</span>}
              {one.is_spec_change && <span className="waiting">仕様の変更</span>}
              {one.is_from_user && <span data-tone="quiet">{readState(one, works.find((work) => work?.id === one.work))}</span>}
              {one.user_request !== null && !one.is_from_user && <span data-tone="quiet">オーナーの依頼</span>}
              <time className="muted" dateTime={new Date(one.created_at).toISOString()}>{timeOf(one.created_at)}</time>
            </p>
            {one.user_request && <blockquote aria-label="オーナーの元の言葉"><Linked text={one.user_request} /></blockquote>}
            {one.quote && <Quoted quote={one.quote} />}
            <SentPictures documents={one.pictures} />
            {one.is_purged ? (
              <p className="muted">{one.is_from_user ? QUOTE_PURGED : "本文は 14 日たったので消した"}</p>
            ) : (
              !one.is_from_user && <p className="told-text"><Linked text={one.text} /></p>
            )}
          </li>
        ))}
      </ul>
      <Older left={left} onRead={readOlder} hasFailed={hasFailed} />
    </>
  );
}

export const POSTED_TITLE = "承認なしで送った Linear のコメント";

/** The comments on tickets of the user that went out without their approval, in full. */
export function PostedList({ work, talks, board }: SectionProps) {
  const { shown, readOlder, hasFailed } = useTalks("posted", work, talks.posted, ({ question }) => question, board);
  return (
    <>
      <ul className="entries told">
        {shown.map((one) => (
          <li key={one.question} data-part={`送ったコメント（質問 ${one.question}）`}>
            <p className="labels">
              <b><Linked text={one.place} /></b>
              <time className="muted" dateTime={new Date(one.at).toISOString()}>{timeOf(one.at)}</time>
            </p>
            <p className="told-text"><Linked text={one.text} /></p>
            {one.link && <p><LinkTo link={{ url: one.link, name: "送ったコメントを開く" }} /></p>}
          </li>
        ))}
      </ul>
      <Older left={talks.count.posted - shown.length} onRead={readOlder} hasFailed={hasFailed} />
    </>
  );
}

/** For a work without a page of its own, like the concierge. */
export function ToldPage({ work, talks, board, onError }: { work: WorkCard; talks: Talks; board: BoardBody | null; onError: OnReport }) {
  return (
    <>
      <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} face={<AgentFace work={work} />} name={work.name} />
      <main>
        <TrustRequest work={work} onError={onError} />
        {work.session?.is_unresponsive && <p className="warning">{silenceOf(work, "エージェント")}</p>}
        {talks.posted.length > 0 && (
          <>
            <h2>{POSTED_TITLE}</h2>
            <PostedList work={work.id} talks={talks} board={board} />
          </>
        )}
        <h2>エージェントに届いた連絡</h2>
        {talks.told.length > 0 ? <ToldList work={work.id} talks={talks} board={board} works={[work]} /> : <p className="muted">届いた連絡はまだ無い</p>}
      </main>
    </>
  );
}
