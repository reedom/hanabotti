import { useEffect } from "react";
import { markAwayRead, type OnReport, tellPresent } from "./api";
import { groupsOf, isDue, isOver, PART_NAMES } from "./away";
import { isInFront } from "./front";
import type { Away } from "./generated/Away";
import type { Question } from "./generated/Question";
import { shortTime } from "./peers";

/** An open window alone does not mean that the user is there, so this waits for something that they do. */
export function usePresence() {
  useEffect(() => {
    let told: number | null = null;
    const tell = async () => {
      const now = Date.now();
      if (!isInFront() || !isDue(told, now)) return;
      told = now;
      if ((await tellPresent()) !== null) told = null;
    };
    const signs = ["pointermove", "pointerdown", "keydown", "wheel"] as const;
    for (const sign of signs) addEventListener(sign, tell, { passive: true, capture: true });
    return () => {
      for (const sign of signs) removeEventListener(sign, tell, { capture: true });
    };
  }, []);
}

function Groups({ away, questions }: { away: Away; questions: Question[] }) {
  return groupsOf(away).map(({ part, homes }) => (
    <section key={part} data-part={part}>
      <h3>{PART_NAMES[part]}</h3>
      {homes.map(({ home, name, entries }) => (
        <div key={home}>
          <h4>{name}</h4>
          <ul>
            {entries.map((entry, index) => (
              <li key={index} data-over={isOver(entry, questions)}>
                <a href={entry.page}>{entry.text}</a>
                {entry.more && <span className="muted">{entry.more}</span>}
                {isOver(entry, questions) && <span className="muted">片付いた</span>}
              </li>
            ))}
          </ul>
        </div>
      ))}
    </section>
  ));
}

const rangeOf = ({ since, until }: Away, now: number) => `${shortTime(since, now)} から ${shortTime(until, now)} まで`;

export function AwaySummary({ away, questions, now, onError }: { away: Away; questions: Question[]; now: number; onError: OnReport }) {
  return (
    <section className="away" aria-labelledby="away">
      <header>
        <h2 id="away">留守中のまとめ</h2>
        <span className="muted">{rangeOf(away, now)}</span>
        <button type="button" onClick={async () => onError(await markAwayRead(away.id))}>読んだ</button>
      </header>
      <Groups away={away} questions={questions} />
    </section>
  );
}

/** The latest one stays, for what the user wants to look up again. */
export function ReadAway({ away, questions, now }: { away: Away; questions: Question[]; now: number }) {
  return (
    <details className="away">
      <summary>前の留守中のまとめ <span className="muted">{rangeOf(away, now)}</span></summary>
      <Groups away={away} questions={questions} />
    </details>
  );
}
