import type { WorkCard } from "./generated/WorkCard";
import { agentStateOf } from "./labels";

export type Look = "work" | "busy" | "idle" | "next" | "silent" | "asking" | "other" | "none";

/** The eyes, the edge and the antenna of a main agent tell them apart without the color. The concierge has two antennas. */
export function Face({ look, isConcierge = false }: { look: Look; isConcierge?: boolean }) {
  const isClosed = look === "idle" || look === "next";
  return (
    <g className="face" data-look={look}>
      {(look === "work" || look === "busy") && <circle className="halo" r="16" />}
      {(look === "busy" || look === "idle" || look === "silent" || look === "asking" || look === "none") && <path className="antenna" d={isConcierge ? "M-5-10l-2-4M5-10l2-4" : "M0-10v-4m0-1v.1"} />}
      <rect x="-12" y="-10" width="24" height="20" rx="7" />
      {isClosed && <path d="M-6.5 0q2 2 4 0M2.5 0q2 2 4 0" />}
      {look === "silent" && <path d="m-6.5-2.5 4 5m0-5-4 5m9-5 4 5m0-5-4 5" />}
      {look === "asking" && <text y="4.5">?</text>}
      {(look === "work" || look === "busy") && (
        <>
          <ellipse className="eye" cx="-4.5" cy="-.5" rx="1.9" ry="2.7" />
          <ellipse className="eye" cx="4.5" cy="-.5" rx="1.9" ry="2.7" />
        </>
      )}
    </g>
  );
}

export const SmallFace = ({ look, isConcierge }: { look: Look; isConcierge?: boolean }) => (
  <svg className="small-face" viewBox="-13 -18 26 30" aria-hidden="true">
    <Face look={look} isConcierge={isConcierge} />
  </svg>
);

/** The main agent of a work. The same everywhere, so that the user knows it again. */
export function AgentFace({ work }: { work: WorkCard }) {
  const { look, text } = agentStateOf(work);
  return (
    <span className="agent-face" role="img" aria-label={text} title={text}>
      <SmallFace look={look} isConcierge={work.about.kind === "concierge"} />
    </span>
  );
}

/** For one that is not there, whose state stands beside it. */
export const PeerFace = ({ isConcierge }: { isConcierge: boolean }) => (
  <span className="agent-face">
    <SmallFace look="none" isConcierge={isConcierge} />
  </span>
);

export function Node({ kind }: { kind: "done" | "open" | "moving" | "asking" | "failing" }) {
  return (
    <g className="node" data-kind={kind}>
      <circle r={kind === "open" ? 6 : 8} />
      {kind === "done" && <path d="M-3.6.2l2.6 2.6 4.6-5" />}
      {kind === "moving" && <circle className="core" r="3" />}
      {kind === "asking" && <text y="4">?</text>}
      {kind === "failing" && <text y="4">!</text>}
    </g>
  );
}
