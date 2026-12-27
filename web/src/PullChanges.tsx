import { type ReactNode, useEffect, useRef, useState } from "react";
import { Bar } from "./Bar";
import { cardOf, commits, groupsOf, KIND_NAMES, kindOf, linesOf, withoutText } from "./changes";
import { Sheet } from "./Documents";
import type { ChangesBody } from "./generated/ChangesBody";
import type { Explanation } from "./generated/Explanation";
import type { FileChange } from "./generated/FileChange";
import type { Point } from "./generated/Point";
import type { PullKey } from "./generated/PullKey";
import type { WorkCard } from "./generated/WorkCard";
import { ago, pullUrl } from "./labels";
import { Linked, LinksOf } from "./Linked";

/** More lines of one file at once would hold up the page. */
const MOST_LINES = 2_000;

const STATES: Record<FileChange["state"], string | null> = { added: "新しい", removed: "消した", renamed: "移した", modified: null };

/** All of it is text. Nothing in it becomes a part of the page. */
function Text({ file, url, goal }: { file: FileChange; url: string; /** A line that has to show. */ goal: number | null }) {
  const [count, setCount] = useState(MOST_LINES);
  const reason = withoutText(file);
  if (reason !== null || file.patch === null) return <p className="muted">{reason}。<a href={url} target="_blank" rel="noreferrer">GitHub で見る</a></p>;
  const lines = linesOf(file.patch);
  const shown = lines.slice(0, Math.max(count, goal === null ? 0 : lines.findIndex(({ after }) => after === goal) + 1));
  return (
    <>
      <div className="patch" tabIndex={0} role="group" aria-label={`${file.path} の差分`}>
        <table>
          <tbody>
            {shown.map((line, at) => (
              <tr key={at} data-kind={line.kind} data-line={line.after ?? undefined}>
                <td>{line.before}</td>
                <td>{line.after}</td>
                <td>{line.kind === "added" ? "+" : line.kind === "removed" ? "-" : ""}</td>
                <td>{line.text}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {shown.length < lines.length && <button type="button" onClick={() => setCount(shown.length + MOST_LINES)}>続きを出す（残り {lines.length - shown.length} 行）</button>}
    </>
  );
}

function Pictures({ name, pictures }: { name: string; pictures: Explanation["before"] }) {
  return pictures.length > 0 && <div><b>{name}</b>{pictures.map((picture) => (
    <figure key={picture.id}>
      <figcaption>{picture.title}{!picture.is_purged && <> <a href={`/documents/${picture.id}/body`} target="_blank" rel="noreferrer">元の大きさで見る</a></>}</figcaption>
      <Sheet document={picture} />
    </figure>
  ))}</div>;
}

function Told({ told, isOld, known, onGo }: { told: Explanation | null; isOld: boolean; /** Null when GitHub could not be read. */ known: ReadonlySet<string> | null; onGo: (point: Point) => void }) {
  return (
    <section className="told-change">
      <h4>エージェントの説明</h4>
      {told === null ? <p className="muted">説明は無い</p> : (
        <>
          {isOld && <p className="old-words"><b>この説明は前のコミットのもの。</b>この後に push された分は、下の「GitHub の差分」だけに出る</p>}
          <p className="text"><Linked text={told.what} /></p>
          {told.points.length > 0 && (
            <>
              <h5>見てほしい所</h5>
              <ul>
                {told.points.map((point, at) => {
                  const place = `${point.path}${point.line === null ? "" : `:${point.line}`}`;
                  return (
                    <li key={at}>
                      <span><Linked text={point.why} /></span>
                      {known?.has(point.path) ? <button type="button" className="plain" onClick={() => onGo(point)}>{place}</button> : <span className="muted">{place}{known && "（いまの差分には無い）"}</span>}
                    </li>
                  );
                })}
              </ul>
            </>
          )}
          {told.before.length + told.after.length > 0 && <div className="two-screens"><Pictures name="前" pictures={told.before} /><Pictures name="後" pictures={told.after} /></div>}
          <p className="muted">{ago(told.at, Date.now())}に書いた。コミット {told.head.slice(0, 7)}</p>
        </>
      )}
    </section>
  );
}

/** What a pull request changes. Reads GitHub when it shows, and not by itself after that. `latest` is the newest commit that the service knows. */
export function Changes({ pull, latest }: { pull: PullKey; latest: string | null }) {
  const { repo, number } = pull;
  const [found, setFound] = useState<ChangesBody | "loading" | "failed">("loading");
  const [round, setRound] = useState(0);
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const [isMadeOpen, setIsMadeOpen] = useState(false);
  const [goal, setGoal] = useState<Point | null>(null);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(`/api/changes?${new URLSearchParams({ repo, number: String(number) })}`, { signal: aborter.signal });
        setFound(response.ok ? await response.json() : "failed");
      } catch {
        if (!aborter.signal.aborted) setFound("failed");
      }
    };
    void load();
    return () => aborter.abort();
  }, [repo, number, round]);
  useEffect(() => {
    if (!goal || !box.current) return;
    const file = [...box.current.querySelectorAll<HTMLElement>("[data-path]")].find(({ dataset }) => dataset.path === goal.path);
    const line = goal.line === null ? null : file?.querySelector<HTMLElement>(`[data-line="${goal.line}"]`);
    for (const old of box.current.querySelectorAll("[data-found]")) old.removeAttribute("data-found");
    line?.setAttribute("data-found", "");
    (line ?? file)?.scrollIntoView({ block: line ? "center" : "start" });
  }, [goal]);
  if (found === "loading") return <p className="muted">GitHub から読んでいる</p>;
  const again = (words: ReactNode) => (
    <p className="warning">{words} <button type="button" onClick={() => { setFound("loading"); setGoal(null); setRound(round + 1); }}>もう一度読む</button> <a href={pullUrl(pull)} target="_blank" rel="noreferrer">GitHub で見る</a></p>
  );
  if (found === "failed") return again("何が変わったかを読めなかった。");
  const { changes, explanation } = found;
  const { isOldTold, isPushed } = commits(found, latest);
  const files = changes?.files ?? [];
  const url = `${pullUrl(pull)}/files`;
  const toggle = (path: string, isOpen: boolean) => {
    if (open.has(path) === isOpen) return;
    const next = new Set(open);
    if (isOpen) next.add(path);
    else next.delete(path);
    setOpen(next);
  };
  const sum = (of: (file: FileChange) => number) => files.reduce((all, file) => all + of(file), 0);
  const list = (these: FileChange[]) => these.map((file) => (
    <details key={file.path} data-path={file.path} open={open.has(file.path)} onToggle={(event) => toggle(file.path, event.currentTarget.open)}>
      <summary>
        <span className="path">{file.previous && `${file.previous} → `}{file.path}</span>
        {STATES[file.state] && <small>{STATES[file.state]}</small>}
        <span className="counts"><ins>+{file.added}</ins> <del>-{file.removed}</del></span>
      </summary>
      {open.has(file.path) && <Text file={file} url={url} goal={goal?.path === file.path ? goal.line : null} />}
    </details>
  ));
  return (
    <LinksOf pull={pull}><div ref={box} className="changes">
      {isPushed && again("これを読んだ後に push された。下に出ているのは、前のコミット。")}
      <Told
        told={explanation}
        isOld={isOldTold}
        known={changes && new Set(files.map(({ path }) => path))}
        onGo={(point) => {
          toggle(point.path, true);
          if (kindOf(point.path) === "made") setIsMadeOpen(true);
          setGoal({ ...point });
        }}
      />
      <section>
        <h4>GitHub の差分</h4>
        {changes === null ? again("GitHub から読めなかった。変更が無いという意味ではない。") : (
          <>
            <p className="muted">{files.length} ファイル、<ins>+{sum(({ added }) => added)}</ins> <del>-{sum(({ removed }) => removed)}</del>。コミット {changes.head.slice(0, 7)}</p>
            {changes.is_cut && <p className="warning">ファイルが多すぎて、一部しか読めない。<a href={url} target="_blank" rel="noreferrer">GitHub で見る</a></p>}
            {groupsOf(files).map((group) => group.kind === "made" ? (
              <details key={group.kind} className="made" open={isMadeOpen} onToggle={(event) => setIsMadeOpen(event.currentTarget.open)}>
                <summary><b>{KIND_NAMES[group.kind]}</b> <span className="muted">{group.files.length}</span></summary>
                {list(group.files)}
              </details>
            ) : (
              <section key={group.kind}>
                <h5>{KIND_NAMES[group.kind]} <span className="muted">{group.files.length}</span></h5>
                {list(group.files)}
              </section>
            ))}
          </>
        )}
      </section>
    </div></LinksOf>
  );
}

export function ChangesPage({ pull, work }: { pull: PullKey; work: WorkCard | null }) {
  const card = cardOf(pull, work);
  const home = work?.about.project ?? work?.id;
  const name = `${pull.repo.split("/")[1]} #${pull.number}`;
  useEffect(() => {
    document.title = `${name} で何が変わったか`;
  }, [name]);
  return (
    <>
      <Bar href={home === undefined ? "/" : `/projects/${home}?page=pulls`} back="戻る" name={`${name} で何が変わったか`} />
      <main>
        {card && <h2><Linked text={card.title} /></h2>}
        <Changes pull={pull} latest={card?.head ?? null} />
      </main>
    </>
  );
}
