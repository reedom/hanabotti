import { useState } from "react";

/** A command for the user to run in a terminal. */
export function CopiedCommand({ command }: { command: string }) {
  const [result, setResult] = useState<string | null>(null);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(command);
      setResult("コピーした");
    } catch {
      setResult("コピーできなかったので、文字を選んで写す");
    }
  };
  return (
    <>
      <code>{command}</code>
      {/* Only pages from a safe place have it. */}
      {navigator.clipboard && <button type="button" onClick={copy}>コピー</button>}
      <span role="status">{result}</span>
    </>
  );
}
