import { useEffect, useState } from "react";
import { loadWhole, type OnReport } from "./api";
import type { Conversation } from "./generated/Conversation";
import { transcriptOf } from "./transcript";

const SHOWN_FOR = 2000;

/** Copies all of a thread, also what the user has not loaded yet. `agent` is what the agent is called. */
export function CopyThread({ work, conversation: { topic }, agent, onError }: { work: number; conversation: Conversation; agent: string; onError: OnReport }) {
  /** When the user has just copied it. */
  const [copiedAt, setCopiedAt] = useState<number | null>(null);
  useEffect(() => {
    if (copiedAt === null) return;
    const timer = setTimeout(() => setCopiedAt(null), SHOWN_FOR);
    return () => clearTimeout(timer);
  }, [copiedAt]);
  // Only pages from a safe place have it.
  if (!navigator.clipboard) return null;
  const copy = async () => {
    try {
      const text = loadWhole(work, topic).then((whole) => new Blob([transcriptOf(whole, agent)], { type: "text/plain" }));
      // Given before it is there, because the browser allows this only right after the click. Without the text nothing is copied.
      await navigator.clipboard.write([new ClipboardItem({ "text/plain": text })]);
      onError(null);
      setCopiedAt(Date.now());
    } catch {
      onError("会話を読めなかったか、クリップボードに書けなかったので、コピーしていない");
    }
  };
  return (
    <>
      <button type="button" className="copy" aria-label="会話全体をコピー" title="会話全体をコピー" onClick={copy}>
        <svg viewBox="0 0 16 16" aria-hidden="true">
          {copiedAt !== null ? <path d="m3 8.5 3.2 3.2L13 4.8" /> : <><rect x="5.5" y="5.5" width="8" height="8" rx="1.5" /><path d="M10.5 5.5V4A1.5 1.5 0 0 0 9 2.5H4A1.5 1.5 0 0 0 2.5 4v5A1.5 1.5 0 0 0 4 10.5h1.5" /></>}
        </svg>
      </button>
      <span className="hidden" role="status">{copiedAt !== null && "コピーした"}</span>
    </>
  );
}
