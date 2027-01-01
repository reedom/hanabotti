import { type ReactNode, useEffect, useState, useSyncExternalStore } from "react";
import { AgentButton } from "./AgentButton";
import { AwaySummary, ReadAway, usePresence } from "./AwaySummary";
import { hintOf, type OnReport, type Report, useBoard, useExplained } from "./api";
import type { WorkCard } from "./generated/WorkCard";
import { headline, isFinished, stateNameOf } from "./labels";
import { ClosedList, ClosedPage } from "./ClosedPage";
import { CopiedCommand } from "./CopiedCommand";
import { entryOf } from "./production";
import { ProductionPage } from "./ProductionPage";
import { Project } from "./Project";
import { FirstReach } from "./ReachPicker";
import { ChangesPage } from "./PullChanges";
import { pullOfPath, workOfPull } from "./changes";
import { SearchPage } from "./SearchPage";
import { UsagePage } from "./UsagePage";
import { isHigh, running } from "./usage";
import { Bar, Extra } from "./Bar";
import { noticeProblem, onPermission, onShown, send } from "./bridge";
import { countLabel, countUnread, documentId, homeOf, overdue, questionId } from "./lessons";
import { DocumentPage, Lessons, QuestionPage } from "./LessonPages";
import { awaitedOf } from "./awaited";
import { AwaitedPage } from "./AwaitedPage";
import { Inbox } from "./Inbox";
import { AgentFace, PeerFace } from "./Face";
import { Links, LinksOf } from "./Linked";
import { cardsOf } from "./questions";
import { hasPage, projectId, talksOf } from "./projects";
import { Stoppable } from "./StopAll";
import { ToldPage } from "./ToldList";
import { TrustRequest } from "./TrustRequest";
import { WorkList } from "./WorkList";
import { WithTray } from "./WithTray";

function ToldLink({ work, told }: { work: WorkCard; told: number }) {
  return told > 0 && <a href={`/projects/${work.id}`}>エージェントに届いた連絡 {told}</a>;
}

/** `work` is missing until the user starts the concierge. */
function Concierge({ work, told, onError }: { work: WorkCard | undefined; told: number; onError: OnReport }) {
  return (
    <section className="concierge" aria-label="総合コンシェルジュ">
      {work ? <AgentFace work={work} /> : <PeerFace isConcierge />}
      <span>総合コンシェルジュ</span>
      {!work && <span className="muted">始めていない</span>}
      {work && <TrustRequest work={work} />}
      {(work?.session?.is_unresponsive || work?.session?.limit) && <span className={work.session.is_unresponsive ? "warning" : "muted"}>{stateNameOf(work.session)}</span>}
      {work && <ToldLink work={work} told={told} />}
      {work && <AgentButton work={work} onError={onError} />}
    </section>
  );
}

export function App() {
  const { body, isConnected } = useBoard();
  usePresence();
  const [report, setReport] = useState<Report>(null);
  useEffect(() => onShown((shown) => setReport(hintOf(shown))), []);
  const document = documentId(location.pathname);
  const question = questionId(location.pathname);
  const subject = document !== null ? `/api/documents/${document}` : question !== null ? `/api/questions/${question}` : null;
  const { explained, reason } = useExplained(subject, body);
  const unnoticed = useSyncExternalStore(onPermission, noticeProblem);
  const works = body?.works ?? [];
  const questions = body?.questions ?? [];
  const concierge = works.find((work) => work.about.kind === "concierge");
  const current = works.filter((work) => work !== concierge && !isFinished(work, questions));
  const waiting = cardsOf(questions).filter((question) => question.state === "open").length;
  const closed = body?.closed ?? [];
  const buildOf = (project: WorkCard) => works.find((work) => work.about.project === project.id);
  const of = (project: WorkCard) => questions.filter(({ work }) => work === project.id || work === buildOf(project)?.id);
  const now = Date.now();
  const lessons = body?.lessons ?? [];
  const unreadOf = (work: WorkCard) => countLabel(countUnread(lessons, works, closed, work.id));
  const unread = countLabel(countUnread(lessons, works, closed));
  const id = projectId(location.pathname);
  const opened = works.find((work) => work.id === id && (hasPage(work) || work.about.kind !== "build"));
  const ended = closed.find((work) => work.id === id);
  const talks = (work: WorkCard) => talksOf(body, work, buildOf(work));
  // The app shows it on the tab. The page of a document and the inbox set their own.
  const title = opened?.name ?? ended?.name ?? ({ "/lessons": "あとで理解すること", "/awaited": "相手の返事待ち", "/production": "本番に出すまで" }[location.pathname] ?? "hanabotti");
  useEffect(() => {
    if (subject === null && pullOfPath(location.pathname) === null && !["/inbox", "/search"].includes(location.pathname)) window.document.title = title;
  }, [title]);
  const alerts = (
      <div role="alert" className="alerts">
        {!isConnected && <p className="warning">hanabotti に接続できていない。表示は最後に取得した内容</p>}
        {body?.github === "failing" && <p className="warning">GitHub から取得できていない。表示は最後に取得した内容</p>}
        {typeof report === "string" && <p className="warning">{report}</p>}
        {report !== null && typeof report === "object" && (
          <p className="hint">
            {report.hint}
            {report.command && <CopiedCommand command={report.command} />}
            <button type="button" onClick={() => setReport(null)}>
              閉じる
            </button>
          </p>
        )}
      </div>
  );
  // The space for new alerts at the bottom is for what ends soon. This stays until the user changes the settings.
  const noticeAlert = unnoticed && (
    <p role="status" className="unnoticed">
      <span className="warning">{unnoticed}</span>
      <button type="button" onClick={async () => setReport(await send({ action: "notice_settings", body: {} }))}>
        通知の設定を開く
      </button>
    </p>
  );
  // The page looks like that of the usual hanabotti otherwise.
  const trialNote = body?.is_trial && (
    <p className="trial">
      <strong>お試し用</strong> 端末は {body.terminal}。ふだんの hanabotti とは、記録も設定も別
    </p>
  );
  const terminalAlert = body?.terminal_trouble && (
    <p role="status" className="unnoticed">
      <span className="warning">{body.terminal_trouble}</span>
    </p>
  );
  // Until it is known whose document this is, the user would talk with another agent, and see the questions of all works first.
  const isUnknown = subject !== null && explained === null && reason === null;
  const withTray = (page: ReactNode, part: string, project: number | null = null) => (
    <Links body={body}><Stoppable board={body} onError={setReport}><WithTray board={isUnknown ? null : body} project={project} part={part} without={document ?? undefined} onError={setReport}>
      {trialNote}
      {noticeAlert}
      {terminalAlert}
      {alerts}
      {page}
    </WithTray></Stoppable></Links>
  );
  if (document !== null) {
    return withTray(<DocumentPage id={document} explained={explained} reason={reason} body={body} onError={setReport} />, `図 ${document} のページ`, explained && homeOf(explained.work, works, closed));
  }
  if (question !== null) {
    const asked = explained && !("instruction" in explained) ? explained : null;
    return withTray(<QuestionPage question={asked} reason={reason} body={body} onError={setReport} />, `質問 ${question} のページ`, asked && homeOf(asked.work, works, closed));
  }
  const changed = pullOfPath(location.pathname);
  if (changed !== null) {
    const work = workOfPull(changed, works);
    return withTray(<ChangesPage pull={changed} work={work} />, `PR ${changed.repo}#${changed.number} で何が変わったかのページ`, work && homeOf(work.id, works, closed));
  }
  if (location.pathname === "/inbox") return withTray(<Inbox board={body} onError={setReport} />, "連絡のページ");
  if (location.pathname === "/search") return withTray(<SearchPage board={body} now={now} />, "検索のページ");
  if (location.pathname === "/awaited") return withTray(<AwaitedPage board={body} now={now} />, "相手の返事待ちのページ");
  if (location.pathname === "/production") return withTray(<ProductionPage board={body} now={now} onError={setReport} />, "「本番に出すまで」のページ");
  if (location.pathname === "/usage") return withTray(<UsagePage board={body} now={now} />, "使用量のページ");
  if (location.pathname === "/lessons") {
    return withTray(body ? <Lessons body={body} onError={setReport} /> : <Bar name="読み込み中" />, "「あとで理解すること」のページ");
  }
  if (id !== null) {
    return withTray(
      <LinksOf work={id}>{opened && !hasPage(opened) ? (
        <ToldPage work={opened} talks={talks(opened)} board={body} onError={setReport} />
      ) : opened ? (
        <Project work={opened} build={buildOf(opened)} workspace={body?.linear_workspace ?? null} questions={of(opened)} talks={talks(opened)} board={body} linear={body?.linear ?? "ok"} unread={unreadOf(opened)} now={now} onError={setReport} />
      ) : ended && body ? (
        <ClosedPage key={ended.id} closed={ended} board={body} now={now} onError={setReport} />
      ) : (
        <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} name={body ? "この仕事はありません" : "読み込み中"} />
      )}</LinksOf>,
      `仕事 ${id}「${opened?.name ?? ended?.name ?? ""}」のページ`,
      opened?.id ?? ended?.id ?? null,
    );
  }
  const away = body?.away ?? null;
  const awaited = awaitedOf(works).length;
  const production = entryOf(body?.production, now);
  const high = running(body?.limits ?? [], now).filter(isHigh);
  return withTray(
    <>
      <Bar name="hanabotti" />
      <header className="page">
        <h2>{body ? headline(current, waiting) : "読み込み中"}</h2>
        <nav>
          {production && <a href="/production">{production}</a>}
          {unread && <a href="/lessons">あとで理解する（{unread}）</a>}
          {awaited > 0 && <a href="/awaited">相手の返事待ち {awaited}</a>}
          <a href="/usage">使用量{high.map(({ title, used }) => ` ${title} ${Math.floor(used)}%`)}</a>
          <a href="/inbox">連絡{body && body.attention > 0 ? ` 要対応 ${body.attention}` : ""}</a>
        </nav>
      </header>
      {away && !away.is_read && <AwaySummary away={away} works={works} waiting={waiting} now={now} onError={setReport} />}
      {overdue(lessons, works, questions).map(({ work, must }) => (
        <p key={work.id} className="overdue">
          「{work.name}」は最後まで進んだが、<a href={`/lessons#work-${work.id}`}>必ず理解することが {must} 件残っている</a>
        </p>
      ))}
      {closed.filter(({ is_tab_left }) => is_tab_left).map((work) => (
        <p key={work.id} className="warning">終えた「{work.name}」のエージェントの表示を閉じられなかった。<a href={`/projects/${work.id}`}>もう一度閉じる</a></p>
      ))}
      {body && <Concierge work={concierge} told={concierge ? talks(concierge).count.told : 0} onError={setReport} />}
      {body && <FirstReach reach={body.first_reach} onError={setReport} />}
      <main>
        <WorkList
          works={works.filter((work) => work !== concierge)}
          questions={questions}
          workspace={body?.linear_workspace ?? null}
          unreadOf={unreadOf}
          unseen={body?.unseen ?? []}
          countOf={(work) => talks(work).count}
          first={body?.first_reach ?? null}
          onError={setReport}
        />
        <ClosedList closed={closed} now={now} />
        {away?.is_read && <ReadAway away={away} works={works} now={now} />}
      </main>
    </>,
    "仕事の一覧のページ",
  );
}
