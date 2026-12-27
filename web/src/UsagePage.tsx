import { useEffect, useState } from "react";
import { Bar } from "./Bar";
import type { BoardBody } from "./generated/BoardBody";
import type { Limit } from "./generated/Limit";
import type { UsageBody } from "./generated/UsageBody";
import type { Used } from "./generated/Used";
import { ago } from "./labels";
import { shortTime } from "./peers";
import { amountText, homesOf, isHigh, KIND_NAMES, KINDS, type Kind, partName, running, shareText, startOfDay } from "./usage";

/** Claude Code tells only about some windows, and about none before the first reply. */
export function Limits({ limits, now }: { limits: Limit[]; now: number }) {
  const shown = running(limits, now);
  if (shown.length === 0) return <p className="muted">上限までの残りは、まだ分からない</p>;
  return (
    <ul className="limits">
      {shown.map((limit) => (
        <li key={limit.name} data-high={isHigh(limit)}>
          <b>{limit.title}</b>
          <span className="share" aria-hidden="true"><i style={{ width: `${Math.min(limit.used, 100)}%` }} /></span>
          <span>{Math.floor(limit.used)}% 使った</span>
          <span className="muted">{shortTime(limit.resets_at, now)} に戻る（{ago(limit.at, now)}の値）</span>
        </li>
      ))}
    </ul>
  );
}

function Parts({ parts }: { parts: Used[] }) {
  return (
    <div className="parts">
      <table>
        <thead><tr><th>だれが</th><th>モデル</th>{KINDS.map((kind) => <th key={kind}>{KIND_NAMES[kind]}</th>)}</tr></thead>
        <tbody>
          {parts.map((part) => (
            <tr key={`${part.is_build} ${part.is_subagent} ${part.model}`}>
              <td>{partName(part)}</td>
              <td>{part.model}</td>
              {KINDS.map((kind) => <td key={kind} title={part.tokens[kind].toLocaleString("ja-JP")}>{amountText(part.tokens[kind])}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function UsagePage({ board, now }: { board: BoardBody | null; now: number }) {
  const [body, setBody] = useState<UsageBody | "failed" | null>(null);
  const [span, setSpan] = useState<keyof UsageBody>("today");
  const [kind, setKind] = useState<Kind>("output");
  const today = startOfDay(now);
  useEffect(() => {
    document.title = "使用量";
  }, []);
  // The board comes again with every change, and at least each minute.
  useEffect(() => {
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(`/api/usage?today=${today}`, { signal: aborter.signal });
        if (!response.ok) throw new Error(await response.text());
        setBody(await response.json());
      } catch {
        // What came before is still true.
        if (!aborter.signal.aborted) setBody((old) => old ?? "failed");
      }
    };
    void load();
    return () => aborter.abort();
  }, [today, board]);
  const homes = body === null || body === "failed" ? [] : homesOf(body[span], kind);
  return (
    <>
      <Bar href="/" back="戻る" name="使用量" />
      <main className="usage">
        <section>
          <h2>上限まで</h2>
          {board ? <Limits limits={board.limits} now={now} /> : <p className="muted">読み込み中</p>}
        </section>
        <section>
          <h2>だれが使ったか</h2>
          <div className="usage-picks">
            <div role="group" aria-label="期間">
              <button type="button" aria-pressed={span === "today"} onClick={() => setSpan("today")}>今日</button>
              <button type="button" aria-pressed={span === "week"} onClick={() => setSpan("week")}>この 7 日</button>
            </div>
            <label>比べるもの <select value={kind} onChange={(event) => setKind(event.target.value as Kind)}>
              {KINDS.map((one) => <option key={one} value={one}>{KIND_NAMES[one]}</option>)}
            </select></label>
          </div>
          <p className="muted">単位はトークン。4 つは桁も意味も違うので、足した数は出さない</p>
          {body === null && <p className="muted">読み込み中</p>}
          {body === "failed" && <p className="warning">使用量を読めなかった</p>}
          {body !== null && body !== "failed" && homes.length === 0 && <p className="muted">まだ使っていない</p>}
          {homes.map((home) => (
            <details key={home.id} className="used">
              <summary>
                <b>{home.name}</b>
                <span className="share" aria-hidden="true"><i style={{ width: `${home.share * 100}%` }} /></span>
                <span>{shareText(home.share)}</span>
                <span className="muted">{amountText(home.amount)}</span>
              </summary>
              <Parts parts={home.parts} />
            </details>
          ))}
        </section>
      </main>
    </>
  );
}
