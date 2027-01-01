import { type AwaitedAnswer, awaitedOf, daysText } from "./awaited";
import { Bar } from "./Bar";
import type { BoardBody } from "./generated/BoardBody";
import { Linked } from "./Linked";
import { dueOf, hasPage, unheardOf } from "./projects";

function Answer({ answer: { work, thread, since, tasks }, now }: { answer: AwaitedAnswer; now: number }) {
  const days = daysText(since, now);
  const due = dueOf(thread, now);
  const unheard = unheardOf(thread);
  const page = hasPage(work) ? `/projects/${work.id}` : null;
  return (
    <li data-part={`やり取り「${thread.title}」`}>
      <p className="labels">
        <span>{days ? `${days}待っている` : "待ち始めたばかり"}</span>
        {due && <span data-tone={due.tone}>{due.text}</span>}
      </p>
      <p><b><Linked text={thread.title} /></b></p>
      {thread.next && <p><Linked text={thread.next} /></p>}
      {unheard && <p className="muted">{unheard}</p>}
      {tasks.length > 0 && (
        <p>
          止まっている作業:{" "}
          {tasks.map(({ id, title }, index) => (
            <span key={id}>{index > 0 && "、"}{page ? <a href={`${page}#task-${id}`}>{title}</a> : title}</span>
          ))}
        </p>
      )}
      <p className="muted">
        相手: <a href={thread.link} target="_blank" rel="noreferrer">{thread.place || "Slack"}</a>　仕事:{" "}
        {page ? <a href={`${page}?page=talks#thread-${thread.id}`}>{work.name}</a> : work.name}
      </p>
    </li>
  );
}

/** What others have not answered yet, of all works. */
export function AwaitedPage({ board, now }: { board: BoardBody | null; now: number }) {
  const answers = awaitedOf(board?.works ?? []);
  return (
    <>
      <Bar href="/" back="戻る" name="相手の返事待ち" />
      <main>
        {board === null && <p className="muted">読み込み中</p>}
        {board !== null && answers.length === 0 && <p className="muted">返事を待っているものはありません</p>}
        {answers.length > 0 && (
          <>
            <p className="muted">長く待っている順。土曜と日曜は数えない</p>
            <ul className="entries">{answers.map((answer) => <Answer key={answer.thread.id} answer={answer} now={now} />)}</ul>
          </>
        )}
      </main>
    </>
  );
}
