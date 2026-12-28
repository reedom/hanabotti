import type { ReactNode } from "react";
import { TimeAxis, OneBar } from "./TimeMap";
import type { Times } from "./generated/Times";
import { linearUrl, pullUrl } from "./labels";
import { Linked } from "./Linked";
import { keyOf, rangeText, type Row, type Stop } from "./route";
import { Asking } from "./TicketList";
import { Waiting } from "./Waiting";
import { breakdownOf, clock, happeningsOf, KIND_TEXTS, lengthText, scaleOf, spanOf, sumsOf, type TimeRow } from "./timeline";

/** What there is to say about one task, or about a pull request without any. */
export function Details({ row, stops, time, workspace, isHeaded = false, children }: { row: Row | undefined; stops: Stop[]; time?: TimeRow | undefined; workspace: string | null; /** The title and the tickets are above it already. */ isHeaded?: boolean; /** How far it goes. */ children: ReactNode }) {
  const own = row ? stops.filter(({ pull }) => row.task.pulls.includes(keyOf(pull))) : stops;
  const labels = row?.subagents.flatMap(({ label }) => label ?? []) ?? [];
  return (
    <div className="route-details" data-part={row && `作業 ${row.task.id}`}>
      {row && !isHeaded && <p><b>作業 {row.task.id}: <Linked text={row.task.title} /></b></p>}
      {row?.task.note && <p className="text"><Linked text={row.task.note} /></p>}
      {time && <p>{[time.text, breakdownOf(time.bands)].filter(Boolean).join("。")}</p>}
      {labels.length > 0 && <p className="muted">いまの作業: {labels.join("、")}</p>}
      {row && !isHeaded && row.task.tickets.length > 0 && <p>チケット: <Tickets keys={row.task.tickets} workspace={workspace} /></p>}
      {own.map(({ pull, text, question }) => (
        <p key={keyOf(pull)}>
          <a href={pullUrl(pull)} target="_blank" rel="noreferrer">{pull.repo.split("/")[1]} #{pull.number}</a> {pull.title}（{text}。{rangeText(pull)}）{" "}
          {question !== null && <Asking question={question} />}
        </p>
      ))}
      {row?.waits && <Waiting waits={row.waits} />}
      {row && row.task.question !== null && <p><Asking question={row.task.question} /></p>}
      {children}
    </div>
  );
}

function Tickets({ keys, workspace }: { keys: string[]; workspace: string | null }) {
  return keys.map((ticket) => {
    const url = linearUrl(ticket, workspace);
    return <span key={ticket}>{url ? <a href={url} target="_blank" rel="noreferrer">{ticket}</a> : ticket} </span>;
  });
}

/** Where the time of one task went. `width` is what its bar has. */
export function OneTask({ row, stops, time, times, width, workspace, now, children }: { row: Row | undefined; stops: Stop[]; time: TimeRow; times: Times; width: number; workspace: string | null; now: number; /** How far it goes. */ children: ReactNode }) {
  const own = row ? stops.filter(({ pull }) => row.task.pulls.includes(keyOf(pull))) : stops;
  const span = spanOf(time);
  const scale = span && scaleOf([time], width, now, span);
  const happenings = happeningsOf(row?.task.id ?? null, own.map(({ pull }) => pull), times, now);
  const hasDetails = stops.length > 0 || Boolean(children) || Boolean(row && (row.task.note || row.subagents.length > 0 || row.waits || row.task.question !== null));
  return (
    <article className="one-task" data-part={row ? `作業 ${row.task.id}` : own.map(({ pull }) => `PR ${keyOf(pull)}`).join("、")}>
      <h4>{row ? <Linked text={row.task.title} /> : own[0]?.pull.title || time.key}</h4>
      {row && <p className="muted">作業 {row.task.id} <Tickets keys={row.task.tickets} workspace={workspace} /></p>}
      {!scale && <p>{time.isNext ? `まだ始まっていない。${row?.task.note ? "" : (row?.text ?? "")}` : time.text}</p>}
      {scale && (
        <>
          <dl>
            {sumsOf(time.bands).map(({ kind, sum }) => (
              <div key={kind}>
                <dt>{KIND_TEXTS[kind]}</dt>
                {/* The times of a pull request come from GitHub, which knows its beginning. */}
                <dd>{lengthText(sum)}{!time.isStartKnown && (kind === "work" || kind === "ask") && "以上"}</dd>
              </div>
            ))}
          </dl>
          <div className="one-bar" {...(scale.width > width && { tabIndex: 0, role: "group", "aria-label": "この作業の時間の図" })}>
            <TimeAxis scale={scale} isOver={time.isOver} />
            <OneBar time={time} scale={scale} />
          </div>
        </>
      )}
      {happenings.length > 0 && (
        <ul className="happenings">
          {happenings.map(({ at, text, length, isAtLeast }) => (
            <li key={`${at}:${text}`}>
              <time dateTime={new Date(at).toISOString()}>{clock(at)}</time>
              <span>{text}</span>
              <span className="muted">{length !== null && `${lengthText(length)}${isAtLeast ? "以上" : ""}`}</span>
            </li>
          ))}
        </ul>
      )}
      {hasDetails && <Details row={row} stops={stops} workspace={workspace} isHeaded>{children}</Details>}
    </article>
  );
}
