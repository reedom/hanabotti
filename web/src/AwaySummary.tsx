import { useEffect } from "react";
import { markAwayRead, type OnReport, tellPresent } from "./api";
import { isDue, shortened } from "./away";
import { AgentFace, PeerFace } from "./Face";
import { isInFront } from "./front";
import type { Away } from "./generated/Away";
import type { AwayCard } from "./generated/AwayCard";
import type { WorkCard } from "./generated/WorkCard";
import { shortTime } from "./labels";
import { ASKS } from "./questions";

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

function Card({ card, work }: { card: AwayCard; work: WorkCard | undefined }) {
  const { shown, rest } = shortened(card.troubles);
  return (
    <a href={`/projects/${card.home}`}>
      {/* A work that has ended has no agent any more. */}
      {work ? <AgentFace work={work} /> : <PeerFace isConcierge={false} />}
      <span className="card">
        <span className="name">
          {card.name}
          {card.is_owner_turn && <b data-tone="wait">あなたの番</b>}
        </span>
        {shown.map((trouble, index) => <span key={index} className="trouble">{trouble}</span>)}
        {rest > 0 && <span className="trouble">ほかに、うまくいっていないこと {rest} 件</span>}
        {card.changed && <strong>{card.changed}</strong>}
        {card.next && <span className="next"><span className="muted">次</span> {card.next}</span>}
        {card.done > 0 && <span className="muted">ほかに、済んだ PR {card.done} 件</span>}
      </span>
    </a>
  );
}

const Cards = ({ away, works }: { away: Away; works: WorkCard[] }) => (
  <ul>
    {away.cards.map((card) => (
      <li key={card.home}><Card card={card} work={works.find(({ id }) => id === card.home)} /></li>
    ))}
  </ul>
);

const rangeOf = ({ since, until }: Away, now: number) => `${shortTime(since, now)} から ${shortTime(until, now)} まで`;

export function AwaySummary({ away, works, waiting, now, onError }: { away: Away; works: WorkCard[]; waiting: number; now: number; onError: OnReport }) {
  return (
    <section className="away" aria-labelledby="away">
      <header>
        <h2 id="away">留守中のまとめ</h2>
        {waiting > 0 && <a href={ASKS}>回答待ち {waiting} 件</a>}
        <span className="muted">{rangeOf(away, now)}</span>
        <button type="button" onClick={async () => onError(await markAwayRead(away.id))}>読んだ</button>
      </header>
      <Cards away={away} works={works} />
    </section>
  );
}

/** The latest one stays, for what the user wants to look up again. */
export function ReadAway({ away, works, now }: { away: Away; works: WorkCard[]; now: number }) {
  return (
    <details className="away">
      <summary>前の留守中のまとめ <span className="muted">{rangeOf(away, now)}</span></summary>
      <Cards away={away} works={works} />
    </details>
  );
}
