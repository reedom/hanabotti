import type { PullCard } from "./generated/PullCard";
import { ago, endOf, linearUrl, mergeNote, pullLabels, pullUrl, STEP_NAMES } from "./labels";
import { Linked, LinksOf } from "./Linked";
import { ReachPicker } from "./ReachPicker";

/** The same repository always has the same color. */
export function repoColor(repo: string): number {
  return [...repo].reduce((sum, letter) => sum + letter.charCodeAt(0), 0) % 4;
}

function Ticket({ ticket, workspace }: { ticket: string; workspace: string | null }) {
  const url = linearUrl(ticket, workspace);
  if (url === null) return <span className="ticket">{ticket}</span>;
  return (
    <a className="ticket" href={url} target="_blank" rel="noreferrer">
      {ticket}
    </a>
  );
}

export function clock(time: number): string {
  return new Date(time).toLocaleTimeString("ja-JP", { hour: "2-digit", minute: "2-digit" });
}

export function PullRow({
  pull,
  workspace,
  isAsking,
  isEnded = false,
  onError,
}: {
  pull: PullCard;
  workspace: string | null;
  isAsking: boolean;
  /** Its project has ended. Nothing goes on by itself, and nobody looks at GitHub any more. */
  isEnded?: boolean;
  onError: (reason: string | null) => void;
}) {
  const note = mergeNote(pull);
  const end = endOf(pull);
  const isOpen = pull.state === "open";
  const failed = isOpen ? pull.checks.filter((check) => check.state === "failed") : [];
  return (
    <li className="pull" data-part={`PR ${pull.repo}#${pull.number}`}>
      {pull.ticket && <Ticket ticket={pull.ticket} workspace={workspace} />}
      <div className="pull-body">
        <div className="pull-head">
          <a href={pullUrl(pull)} target="_blank" rel="noreferrer">
            <span className="repo" data-color={repoColor(pull.repo)} title={pull.repo}>
              {pull.repo.split("/")[1]}
            </span>
            #{pull.number}
          </a>
          <span className="labels">
            {pullLabels(pull).map((label) => (
              <b key={label.text} data-tone={label.tone}>
                {label.text}
              </b>
            ))}
            {end && <b>{end.text}</b>}
          </span>
        </div>
        {isOpen && pull.checks.length > 0 && (
          <div className="checks" aria-hidden="true">
            {pull.checks.map((check, index) => (
              <span key={index} data-state={check.state} title={check.name} />
            ))}
          </div>
        )}
        {pull.title && <LinksOf pull={pull}><p className="pull-title"><Linked text={pull.title} /></p></LinksOf>}
        {failed.length > 0 && (
          <ul className="failed" aria-label="失敗したチェック">
            {failed.map((check, index) => (
              <li key={index}>
                {check.url.startsWith("https://github.com/") ? (
                  <a href={check.url} target="_blank" rel="noreferrer">
                    {check.name}
                  </a>
                ) : (
                  check.name
                )}
              </li>
            ))}
          </ul>
        )}
        {isOpen && !isEnded && pull.needs_user && (
          <p className="warning">{isAsking ? "2 回直しても通らず、回答待ち" : "エージェントは止まっている。あなたが確認中"}</p>
        )}
        {!isEnded && <ReachPicker pull={pull} onError={onError} />}
        {end?.note && <p className="muted">{end.note}</p>}
        {pull.state === "open" && !isEnded && pull.checked_at !== null && pull.last !== "qa" && (
          <p className="muted">設定により、自動では{STEP_NAMES[pull.last]}までしか進まない</p>
        )}
        {isOpen && !isEnded && pull.after.length > 0 && <p className="muted">先に {pull.after.join("、")} をマージする</p>}
        {note && !isEnded && <p className="muted">{note}</p>}
        {pull.wake_at !== null && <p className="muted">{pull.state === "merged" ? "環境への反映待ち。" : ""}エージェントが {clock(pull.wake_at)} にもう一度見る</p>}
        {pull.results.map((result) => (
          <p key={result.step} className="result-of-step" data-tone={result.is_ok ? undefined : "bad"}>
            <b>
              {STEP_NAMES[result.step]}
              {!result.is_ok ? "で不具合" : !result.is_checked ? "は環境では確かめていない" : ""}
            </b>{" "}
            <Linked text={result.text} />
            {result.unchecked !== null && <><br /><b>確かめていない点:</b> <Linked text={result.unchecked} /></>}
          </p>
        ))}
        {pull.doing && (
          <p className="doing">
            <Linked text={pull.doing} />
            {pull.doing_at !== null && <time>{ago(pull.doing_at, Date.now())}</time>}
          </p>
        )}
      </div>
    </li>
  );
}
