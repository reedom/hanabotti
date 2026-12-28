import { useEffect, useState } from "react";
import { Bar } from "./Bar";
import { cardOf, diffUrl, versionOf } from "./changes";
import { Sheet } from "./Documents";
import type { Explanation } from "./generated/Explanation";
import type { PullKey } from "./generated/PullKey";
import type { WorkCard } from "./generated/WorkCard";
import { ago } from "./labels";
import { Linked, LinksOf } from "./Linked";

export const DiffLink = ({ pull }: { pull: PullKey }) => <a href={diffUrl(pull)} target="_blank" rel="noreferrer">GitHub で差分を見る</a>;

function Pictures({ name, pictures }: { name: string; pictures: Explanation["before"] }) {
  return pictures.length > 0 && <div><b>{name}</b>{pictures.map((picture) => (
    <figure key={picture.id}>
      <figcaption>{picture.title}{!picture.is_purged && <> <a href={`/documents/${picture.id}/body`} target="_blank" rel="noreferrer">元の大きさで見る</a></>}</figcaption>
      <Sheet document={picture} />
    </figure>
  ))}</div>;
}

function Told({ told }: { told: Explanation }) {
  return (
    <div className="told-change">
      {told.is_old && <p className="old-words"><b>この説明は前のコミットのもの。</b>この後に push された分は、GitHub の差分にだけ出る</p>}
      <p className="text"><Linked text={told.what} /></p>
      {told.points.length > 0 && (
        <>
          <h5>見てほしい所</h5>
          <ul>
            {told.points.map(({ path, line, why, link }, at) => (
              <li key={at}>
                <span><Linked text={why} /></span>
                <a href={link} target="_blank" rel="noreferrer" title="GitHub の差分で見る">{path}{line !== null && `:${line}`}</a>
              </li>
            ))}
          </ul>
        </>
      )}
      {told.before.length + told.after.length > 0 && <div className="two-screens"><Pictures name="前" pictures={told.before} /><Pictures name="後" pictures={told.after} /></div>}
      <p className="muted">{ago(told.at, Date.now())}に書いた。コミット {told.head.slice(0, 7)}</p>
    </div>
  );
}

/** What the agent says about a pull request. `version` changes when that may have changed. */
export function Changes({ pull, version }: { pull: PullKey; version: string }) {
  const { repo, number } = pull;
  const [told, setTold] = useState<Explanation | "none" | "loading" | "failed">("loading");
  const [round, setRound] = useState(0);
  useEffect(() => {
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(`/api/explanation?${new URLSearchParams({ repo, number: String(number) })}`, { signal: aborter.signal });
        setTold(response.ok ? ((await response.json()) ?? "none") : "failed");
      } catch {
        if (!aborter.signal.aborted) setTold("failed");
      }
    };
    void load();
    return () => aborter.abort();
  }, [repo, number, version, round]);
  if (told === "loading") return null;
  if (told === "none") return <p className="muted">エージェントの説明は無い</p>;
  if (told === "failed") return <p className="warning">説明を読めなかった。 <button type="button" onClick={() => setRound(round + 1)}>もう一度読む</button></p>;
  return <LinksOf pull={pull}><Told told={told} /></LinksOf>;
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
      <main className="changes">
        {card && <h2><Linked text={card.title} /></h2>}
        <p><DiffLink pull={pull} /></p>
        <Changes pull={pull} version={versionOf(card)} />
      </main>
    </>
  );
}
