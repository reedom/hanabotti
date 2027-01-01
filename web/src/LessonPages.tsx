import { useEffect, useState } from "react";
import { Bar, Extra } from "./Bar";
import { markRead } from "./api";
import { markArrived, numberIn } from "./arrival";
import { isInApp } from "./bridge";
import { Documents, Sheet } from "./Documents";
import type { BoardBody } from "./generated/BoardBody";
import type { Explained } from "./generated/Explained";
import type { Question } from "./generated/Question";
import { ago } from "./labels";
import { hasPage } from "./projects";
import { Linked, LinksOf } from "./Linked";
import { countLabel, countUnread, groupLessons, homeOf, nameOf } from "./lessons";
import { Quotable } from "./Quotable";
import { ReplyBody } from "./Reply";
import { QuestionCard } from "./QuestionCard";
import { backToSearch } from "./search";
import { Talk } from "./Talk";

type OnError = (reason: string | null) => void;

/** `without` is a document that shows already. */
function Lesson({ lesson, canAsk, without, onRead, onError }: { lesson: Question; canAsk: boolean; without?: number; onRead?: () => void; onError: OnError }) {
  const isRead = lesson.state === "read";
  const canSend = canAsk && isInApp();
  const read = async () => {
    onRead?.();
    onError(await markRead(lesson.id));
  };
  return (
    <LinksOf work={lesson.work}><article className="question lesson" id={`lesson-${lesson.id}`} data-about={lesson.work} data-part={`学び ${lesson.id}「${lesson.title}」`} data-state={lesson.state} data-depth={lesson.depth}>
      <header>
        <p className={lesson.depth === "must" && !isRead ? "must" : "muted"}>
          {lesson.depth === "must" ? "必ず理解する" : "目を通す"}　<span className="muted">{ago(lesson.created_at, Date.now())}　<span className="number">学び {lesson.id}</span></span>
        </p>
        <h3><Linked text={lesson.title} /></h3>
      </header>
      <Quotable className="question-body" question={lesson} canSend={canSend} without={without}>
        <p className="text"><Linked text={lesson.background} /></p>
        <p className="text">
          <span className="muted">知っておく理由: </span>
          <Linked text={lesson.effect} />
        </p>
        <Documents documents={lesson.documents} without={without} />
        <button type="button" className={isRead ? undefined : "primary"} disabled={isRead} onClick={read}>
          {isRead ? "理解した ✓" : "理解した"}
        </button>
        <Talk question={lesson} canSend={canSend} hint="分からないこと、確かめたいこと" without={without} onError={onError} />
      </Quotable>
    </article></LinksOf>
  );
}

export function Lessons({ body, onError }: { body: BoardBody; onError: OnError }) {
  const { lessons, works, closed } = body;
  const [shown, setShown] = useState<number[]>([]);
  // A reply makes a lesson unread again. It stays where the user asked about it until that list is folded.
  const [held, setHeld] = useState<number[]>([]);
  // The page was empty when the browser looked for the place.
  useEffect(() => {
    const arrived = location.hash ? document.getElementById(location.hash.slice(1)) : null;
    arrived?.scrollIntoView({ block: "start" });
    if (arrived && numberIn(location.hash, "lesson") !== null) markArrived(arrived);
  }, []);
  const groups = groupLessons(lessons.filter(({ id }) => !held.includes(id)), works, closed, shown);
  const canAsk = (lesson: Question) => works.some(({ id }) => id === lesson.work);
  const earlier = lessons.filter(({ id, state }) => held.includes(id) || (state === "read" && !shown.includes(id)));
  return (
    <>
      <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} name="あとで理解すること" />
      <p className="summary">{countLabel(countUnread(lessons, works, closed)) ?? "残っていない"}</p>
      <main>
        {groups.map(({ work, name, lessons }) => (
          <section key={work} id={`work-${work}`} data-about={work} data-part={`仕事 ${work}「${name}」`} aria-labelledby={`lessons-${work}`}>
            <h2 id={`lessons-${work}`} className="group">
              {name}
            </h2>
            {lessons.map((lesson) => (
              <Lesson key={lesson.id} lesson={lesson} canAsk={canAsk(lesson)} onRead={() => setShown((ids) => [...ids, lesson.id])} onError={onError} />
            ))}
          </section>
        ))}
      </main>
      {earlier.length > 0 && (
        <details onToggle={({ currentTarget }) => setHeld(currentTarget.open ? earlier.map(({ id }) => id) : [])}>
          <summary>最近理解したもの {earlier.length} 件</summary>
          {earlier.map((lesson) => (
            <Lesson key={lesson.id} lesson={lesson} canAsk={canAsk(lesson)} onError={onError} />
          ))}
        </details>
      )}
    </>
  );
}

/** The question or lesson of a page that is about one alone. */
function About({ question, body, canAsk, without, onError }: { question: Question; body: BoardBody | null; canAsk: boolean; without?: number; onError: OnError }) {
  const [isOpen, setIsOpen] = useState(true);
  if (question.kind === "lesson") return <Lesson lesson={question} canAsk={canAsk} without={without} onError={onError} />;
  // It shows beside the page. A second form for the same answer would not follow the first one.
  if (question.state === "open") return <p>質問: <a href={`#question-${question.id}`}>{question.title}</a></p>;
  return <QuestionCard question={question} work={nameOf(question.work, body?.works ?? [], body?.closed ?? []) ?? "終わった作業"} canAsk={canAsk} isOpen={isOpen} without={without} onToggle={() => setIsOpen(!isOpen)} />;
}

/** Where a page about something in a work leads back to. */
function backTo(work: number, body: BoardBody | null): { href: string; back: string } {
  const works = body?.works ?? [];
  const closed = body?.closed ?? [];
  const homeId = homeOf(work, works, closed);
  if (closed.some(({ id }) => id === homeId)) return { href: `/projects/${homeId}`, back: "終えた案件に戻る" };
  const home = works.find(({ id }) => id === homeId);
  if (!home || !hasPage(home)) return { href: "/", back: "一覧に戻る" };
  return { href: `/projects/${homeId}`, back: home.about.kind === "project" ? "案件に戻る" : "作業に戻る" };
}

/** One question or lesson, also one that the lists do not have any more. */
export function QuestionPage({ question, reason, body, onError }: { question: Question | null; reason: string | null; body: BoardBody | null; onError: OnError }) {
  const title = question?.title;
  useEffect(() => {
    if (title) window.document.title = title;
  }, [title]);
  const search = backToSearch(location.search);
  if (question === null) return <Bar href={search ?? "/"} back={search ? "検索に戻る" : <><Extra>一覧に</Extra>戻る</>} name={reason ?? "読み込み中"} />;
  const { href, back } = search ? { href: search, back: "検索に戻る" } : backTo(question.work, body);
  return (
    <>
      <Bar href={href} back={back} name={question.kind === "lesson" ? "あとで理解すること" : "質問と答え"} />
      <main className="document">
        <About question={question} body={body} canAsk={body?.works.some(({ id }) => id === question.work) ?? false} onError={onError} />
      </main>
    </>
  );
}

/** One document with the question or lesson that it explains. */
export function DocumentPage({ id, explained, reason, body, onError }: { id: number; explained: Explained | null; reason: string | null; body: BoardBody | null; onError: OnError }) {
  const reply = explained && "instruction" in explained ? explained : null;
  const question = explained && !("instruction" in explained) ? explained : null;
  const document = (question ? [question, ...question.messages].flatMap(({ documents }) => documents).concat(question.pictures) : reply?.documents)?.find((one) => one.id === id);
  const title = document?.title;
  useEffect(() => {
    if (title) window.document.title = title;
  }, [title]);
  if (explained === null) {
    return (
      <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} name={reason ?? "読み込み中"} />
    );
  }
  const canAsk = body?.works.some((one) => one.id === explained.work) ?? false;
  return (
    <>
      <Bar {...backTo(explained.work, body)} name={document?.title ?? ""}>
        {/* In the app, this page has a tab of its own already. */}
        {!isInApp() && (
          <a href={`/documents/${id}`} target="_blank" rel="noreferrer">
            別のタブで開く
          </a>
        )}
      </Bar>
      <main className="document">
        {document && question && (
          <Quotable question={question} canSend={canAsk && !question.is_held && isInApp()} without={id}>
            <Sheet document={document} isLarge />
          </Quotable>
        )}
        {document && reply && <Sheet document={document} isLarge />}
        {reply && <ReplyBody reply={reply} questions={body?.questions ?? []} board={body} without={id} onError={onError} />}
        {question && <About question={question} body={body} canAsk={canAsk} without={id} onError={onError} />}
      </main>
    </>
  );
}
