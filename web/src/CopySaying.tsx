import { useEffect, useState } from "react";
import type { OnReport } from "./api";

const SHOWN_FOR = 2000;

/** Copies one thing that the user or an agent said. */
export function CopySaying({ text, onError }: { text: string; onError: OnReport }) {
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
      await navigator.clipboard.writeText(text);
      onError(null);
      setCopiedAt(Date.now());
    } catch {
      onError("クリップボードに書けなかったので、コピーしていない");
    }
  };
  return (
    <>
      <button type="button" className="copy" aria-label="この発言をコピー" title="この発言をコピー" onClick={copy}>
        <svg viewBox="0 0 16 16" aria-hidden="true">
          {copiedAt !== null ? <path d="m3 8.5 3.2 3.2L13 4.8" /> : <><rect x="5.5" y="5.5" width="8" height="8" rx="1.5" /><path d="M10.5 5.5V4A1.5 1.5 0 0 0 9 2.5H4A1.5 1.5 0 0 0 2.5 4v5A1.5 1.5 0 0 0 4 10.5h1.5" /></>}
        </svg>
      </button>
      <span className="hidden" role="status">{copiedAt !== null && "コピーした"}</span>
    </>
  );
}
