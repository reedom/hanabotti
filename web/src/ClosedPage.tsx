import { useEffect, useMemo, useState } from "react";
import { type OnReport, useRecords } from "./api";
import { Bar, Extra } from "./Bar";
import { isInApp, send } from "./bridge";
import { nounOf } from "./ending";
import type { BoardBody } from "./generated/BoardBody";
import type { ClosedWork } from "./generated/ClosedWork";
import type { Question } from "./generated/Question";
import { Links, LinksOf, useTerminalName } from "./Linked";
import { Project } from "./Project";
import { changedOn, talksOf } from "./projects";
import { QuestionCard } from "./QuestionCard";

/** Lets the work go on, or closes a tab that is left, which has to come first. */
function Reopening({ closed, noun, onError }: { closed: ClosedWork; noun: string; onError: OnReport }) {
  const [isBusy, setIsBusy] = useState(false);
  const terminal = useTerminalName();
  const act = async (action: "close" | "reopen") => {
    setIsBusy(true);
    onError(await send({ action, body: { work: closed.id } }));
    setIsBusy(false);
  };
  return (
    <div className="reopening">
      <p>{new Date(closed.closed_at).toLocaleDateString("ja-JP")} に終えた{noun}。記録を読める。</p>
      {closed.is_tab_left && (
        <p className="warning">エージェントの {terminal} の表示を閉じられなかった。まだ動いているかもしれない。同じフォルダで 2 つのエージェントが動かないように、閉じるまで再開できない</p>
      )}
      {!isInApp() ? (
        <p className="muted">再開するには Hanabotti アプリを使う</p>
      ) : closed.is_tab_left ? (
        <button type="button" disabled={isBusy} onClick={() => act("close")}>{isBusy ? "閉じている" : "もう一度閉じる"}</button>
      ) : (
        <button type="button" disabled={isBusy} onClick={() => act("reopen")}>{isBusy ? "再開している" : "再開する"}</button>
      )}
    </div>
  );
}

/** What was asked and answered. Those that wait for the user again are beside the page. */
function Asked({ questions, nameOf }: { questions: Question[]; nameOf: (work: number) => string }) {
  const [opened, setOpened] = useState<number[]>([]);
  const [arriving, setArriving] = useState<number | null>(null);
  // A link in a text may name one of them.
  useEffect(() => {
    const follow = () => {
      const id = questions.find((question) => location.hash === `#question-${question.id}`)?.id;
      if (id === undefined) return;
      setOpened((ids) => [...ids.filter((other) => other !== id), id]);
      setArriving(id);
    };
    follow();
    addEventListener("hashchange", follow);
    return () => removeEventListener("hashchange", follow);
  }, []);
  // Once it is open, and before the next frame, in which the page keeps its place.
  useEffect(() => {
    if (arriving === null) return;
    document.querySelector(`.page-body #question-${arriving}`)?.scrollIntoView({ block: "start" });
    setArriving(null);
  }, [arriving]);
  const toggle = (id: number) => setOpened(opened.includes(id) ? opened.filter((other) => other !== id) : [...opened, id]);
  return questions.map((question) => (
    <QuestionCard key={question.id} question={question} work={nameOf(question.work)} canAsk={false} isOpen={opened.includes(question.id)} onToggle={() => toggle(question.id)} />
  ));
}

/** The records of a work that has ended. */
export function ClosedPage({ closed, board, now, onError }: { closed: ClosedWork; board: BoardBody; now: number; onError: OnReport }) {
  const { records, reason } = useRecords(closed.id, board);
  const [work, build] = records?.works ?? [];
  const asked = useMemo(() => (records?.questions ?? []).filter(({ state }) => state !== "open"), [records]);
  const more = useMemo(() => asked.map(({ id }): [number, string] => [id, `?page=asked#question-${id}`]), [asked]);
  if (!records || !work) return <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} name={reason ?? "読み込み中"} />;
  const nameOf = (id: number) => records.works.find((one) => one.id === id)?.name ?? closed.name;
  return (
    <Links body={{ ...board, works: [...board.works, ...records.works] }} more={more}>
      <LinksOf work={work.id}>
        <Project
          work={work}
          build={build}
          workspace={board.linear_workspace}
          questions={[]}
          talks={talksOf({ ...board, told: records.told, posted: records.posted, talk_counts: records.talk_counts }, work, build)}
          board={board}
          linear={board.linear}
          unread={null}
          now={now}
          onError={onError}
          ended={{
            head: <Reopening closed={closed} noun={nounOf(work)} onError={onError} />,
            count: asked.length,
            asked: <Asked questions={asked} nameOf={nameOf} />,
          }}
        />
      </LinksOf>
    </Links>
  );
}

/** The works that the user has ended, the latest first. */
export function ClosedList({ closed, now }: { closed: ClosedWork[]; now: number }) {
  if (closed.length === 0) return null;
  return (
    <details className="closed-works">
      <summary>終えた案件 {closed.length}</summary>
      <ul className="entries">
        {closed.map(({ id, name, closed_at, is_tab_left }) => (
          <li key={id}>
            <a href={`/projects/${id}`}>{name}</a>{" "}
            <time className="muted" dateTime={new Date(closed_at).toISOString()}>{changedOn(closed_at, now)} に終えた</time>
            {is_tab_left && <span className="warning"> 表示が閉じていない</span>}
          </li>
        ))}
      </ul>
    </details>
  );
}
