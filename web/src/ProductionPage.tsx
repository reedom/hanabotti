import { type FormEvent, useState } from "react";
import type { OnReport } from "./api";
import { Bar, Extra } from "./Bar";
import { isInApp, send } from "./bridge";
import type { BoardBody } from "./generated/BoardBody";
import type { ProductionItem } from "./generated/ProductionItem";
import type { Release } from "./generated/Release";
import type { Who } from "./generated/Who";
import { Linked, LinksOf } from "./Linked";
import { byWork, dateText, GROUPS, groupOf, isLeft, isOwnersTurn, nameOfGroup, nameOfWho, type Part, partsOf, type ProductionBody, undoOf, waitsFor } from "./production";
import { hasPage } from "./projects";

const VIEW = "production-view";
type View = "order" | "works";
const VIEWS: Record<View, string> = { order: "順番で見る", works: "案件ごとに見る" };

type Done = { text: string; undo: ProductionBody };
type Change = (body: ProductionBody, done: Done) => Promise<boolean>;
type Shared = { board: BoardBody; change: Change };

const PullLink = ({ pull: { repo, number } }: { pull: { repo: string; number: number } }) => (
  <a href={`https://github.com/${repo}/pull/${number}`} target="_blank" rel="noreferrer">PR #{number}</a>
);

function WorkName({ item, board }: { item: ProductionItem; board: BoardBody }) {
  const isThere = board.works.some((work) => work.id === item.work && hasPage(work)) || board.closed.some(({ id }) => id === item.work);
  return isThere ? <a href={`/projects/${item.work}`}>{item.work_name}</a> : item.work_name;
}

const KINDS = { owner: "自分", agent: "エージェント", other: "ほかの人", unknown: "未定" };
type Kind = keyof typeof KINDS;

/** Who does it, and in which release. */
function ItemForm({ item, board, change, onClose }: Shared & { item: ProductionItem; onClose: () => void }) {
  const [kind, setKind] = useState<Kind>(typeof item.who === "string" ? item.who : "other");
  const [name, setName] = useState(typeof item.who === "string" ? "" : item.who.other);
  const [release, setRelease] = useState(String(item.release ?? ""));
  const [isBusy, setIsBusy] = useState(false);
  const who: Who = kind === "other" ? { other: name.trim() } : kind;
  const apply = async (wanted: Omit<Extract<ProductionBody, { item: unknown }>["item"], "id">, text: string) => {
    setIsBusy(true);
    const body = { id: item.id, ...wanted };
    if (await change({ item: body }, { text, undo: undoOf(item, body) })) onClose();
    else setIsBusy(false);
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    const next = release === "" ? null : Number(release);
    const wanted = { ...(JSON.stringify(who) !== JSON.stringify(item.who) && { who }), ...(next !== item.release && { release: next }) };
    if (Object.keys(wanted).length === 0) return onClose();
    void apply(wanted, `「${item.text}」を変えた`);
  };
  return (
    <form className="production-form" onSubmit={submit}>
      <label>だれが{" "}
        <select autoFocus value={kind} onChange={(event) => setKind(event.target.value as Kind)}>
          {(Object.keys(KINDS) as Kind[]).map((one) => <option key={one} value={one}>{KINDS[one]}</option>)}
        </select>
      </label>
      {kind === "other" && <label>名前か役割 <input required value={name} onChange={(event) => setName(event.target.value)} /></label>}
      <label>リリース{" "}
        <select value={release} onChange={(event) => setRelease(event.target.value)}>
          {board.production.releases.map(({ id, name }) => <option key={id} value={id}>{name}</option>)}
          <option value="">時期が決まっていない</option>
        </select>
      </label>
      <button type="submit" className="primary" disabled={isBusy || (kind === "other" && name.trim() === "")}>変える</button>
      <button type="button" disabled={isBusy} onClick={onClose}>やめる</button>
      {item.state === "open" && <button type="button" disabled={isBusy} onClick={() => apply({ state: "dropped" }, `「${item.text}」を外した`)}>要らないとして外す</button>}
    </form>
  );
}

function Item({ item, board, change, view }: Shared & { item: ProductionItem; view: View }) {
  const [isOpen, setIsOpen] = useState(false);
  const [isBusy, setIsBusy] = useState(false);
  const isDone = item.state === "done";
  const waits = isLeft(item) ? waitsFor(item.needs) : [];
  const next = isLeft(item) ? "done" : "open";
  const label = next === "done" ? "済んだことにする" : "残っているものに戻す";
  const canMove = isInApp() && !item.is_merged;
  const toggle = async () => {
    setIsBusy(true);
    const body = { id: item.id, state: next } as const;
    await change({ item: body }, { text: next === "done" ? `「${item.text}」を済んだことにした` : `「${item.text}」を残っているものに戻した`, undo: undoOf(item, body) });
    setIsBusy(false);
  };
  const who = nameOfWho(item.who);
  const state = item.pull?.state === "closed" && isLeft(item) ? "PR はマージされずに閉じられた。" : "";
  return (
    <li className="production-item" data-state={item.state} data-about={item.work} data-part={`本番に出すまでの項目 ${item.id}「${item.text}」`}>
      <LinksOf work={item.work}>
        {canMove ? (
          <button type="button" className="production-check" data-done={isDone} disabled={isBusy} aria-label={`${label}: ${item.text}`} title={label} onClick={toggle} />
        ) : (
          <span className="production-check" data-done={isDone} title={item.is_merged ? "PR がマージされて済んだ" : undefined} />
        )}
        <div>
          <p><b><Linked text={item.text} /></b>{item.pull && <> <PullLink pull={item.pull} /></>}</p>
          <p className="muted">
            {state && <span>{state}</span>}
            {item.reason && <span><Linked text={item.reason} /></span>}
            {waits.length > 0 && (
              <span>
                待っているもの:{" "}
                {waits.map((need, index) => (
                  <span key={index}>{index > 0 && "、"}{need.kind === "pull" ? <PullLink pull={need.pull} /> : <Linked text={need.text} />}</span>
                ))}
              </span>
            )}
            {isLeft(item) && item.time !== "before" && item.is_ready && <span>できるようになった</span>}
            {view === "order" ? <span><WorkName item={item} board={board} /></span> : <span>{nameOfGroup(item)}</span>}
          </p>
        </div>
        <p className="production-who" data-turn={isOwnersTurn(item)}>
          {isInApp() ? <button type="button" aria-expanded={isOpen} title="だれがするか、どのリリースかを変える" onClick={() => setIsOpen(!isOpen)}>{who}</button> : who}
        </p>
        {isOpen && <ItemForm item={item} board={board} change={change} onClose={() => setIsOpen(false)} />}
      </LinksOf>
    </li>
  );
}

function ReleaseForm({ release, change, onClose }: { release: Release; change: Change; onClose: () => void }) {
  const [name, setName] = useState(release.name);
  const [date, setDate] = useState(release.date);
  const [isBusy, setIsBusy] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setIsBusy(true);
    const { id } = release;
    const undo = { release: { id, name: release.name, date: release.date } };
    if (await change({ release: { id, name: name.trim(), date } }, { text: `リリース「${release.name}」を変えた`, undo })) onClose();
    else setIsBusy(false);
  };
  return (
    <form className="production-form" onSubmit={submit}>
      <label>名前 <input autoFocus required value={name} onChange={(event) => setName(event.target.value)} /></label>
      <label>日付 <input type="date" required value={date} onChange={(event) => setDate(event.target.value)} /></label>
      <button type="submit" className="primary" disabled={isBusy || name.trim() === "" || date === ""}>変える</button>
      <button type="button" disabled={isBusy} onClick={onClose}>やめる</button>
      <p className="muted">日付の根拠: <Linked text={release.grounds} /></p>
    </form>
  );
}

function ReleasePart({ part: { release, items, left }, view, now, ...shared }: Shared & { part: Part; view: View; now: number }) {
  const [isOpen, setIsOpen] = useState(false);
  const rows = (own: ProductionItem[]) => <ul>{own.map((item) => <Item key={item.id} item={item} view={view} {...shared} />)}</ul>;
  const dropped = items.filter(({ state }) => state === "dropped");
  const kept = items.filter(({ state }) => state !== "dropped");
  return (
    <section className="production-release">
      <header>
        <h2>{release?.name ?? "時期が決まっていない"}</h2>
        {release && <span>{dateText(release.date, now)}</span>}
        <span>残り {left} 件</span>
        <span className="muted">済んだもの {items.filter(({ state }) => state === "done").length} 件</span>
        {release && isInApp() && <button type="button" aria-expanded={isOpen} onClick={() => setIsOpen(!isOpen)}>名前と日付を変える</button>}
      </header>
      {release && isOpen && <ReleaseForm release={release} change={shared.change} onClose={() => setIsOpen(false)} />}
      {items.length === 0 && <p className="muted">することはまだ書かれていない</p>}
      {view === "order"
        ? GROUPS.map(({ group, name, about }) => {
            const own = kept.filter((item) => groupOf(item) === group);
            return own.length > 0 && <section key={group}><h3>{name} <small>{own.length} 件{about && `　${about}`}</small></h3>{rows(own)}</section>;
          })
        : byWork(kept).map(({ work, items }) => (
            <section key={work}><h3>{items[0] && <WorkName item={items[0]} board={shared.board} />} <small>残り {items.filter(isLeft).length} 件</small></h3>{rows(items)}</section>
          ))}
      {dropped.length > 0 && <details><summary>外したもの {dropped.length} 件</summary>{rows(dropped)}</details>}
    </section>
  );
}

/** What is left to do until everything is in production, of all works. */
export function ProductionPage({ board, now, onError }: { board: BoardBody | null; now: number; onError: OnReport }) {
  const [view, setView] = useState<View>(() => (localStorage.getItem(VIEW) === "works" ? "works" : "order"));
  const [done, setDone] = useState<Done | null>(null);
  const pick = (next: View) => {
    localStorage.setItem(VIEW, next);
    setView(next);
  };
  const change: Change = async (body, next) => {
    const failure = await send({ action: "production", body });
    onError(failure);
    if (failure === null) setDone(next);
    return failure === null;
  };
  const undo = async () => {
    if (!done) return;
    const failure = await send({ action: "production", body: done.undo });
    onError(failure);
    if (failure === null) setDone(null);
  };
  const { current, over } = partsOf(board?.production ?? { releases: [], items: [] }, now);
  const part = (one: Part) => board && <ReleasePart key={one.release?.id ?? "none"} part={one} view={view} now={now} board={board} change={change} />;
  return (
    <>
      <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} name="本番に出すまで" />
      <main className="production">
        {board === null && <p className="muted">読み込み中</p>}
        {board !== null && current.length + over.length === 0 && <p className="muted">本番に出すまでにすることは、まだ書かれていない</p>}
        {current.length + over.length > 0 && (
          <div className="segments" role="group" aria-label="並べ方">
            {(Object.keys(VIEWS) as View[]).map((one) => <button key={one} type="button" aria-pressed={view === one} onClick={() => pick(one)}>{VIEWS[one]}</button>)}
          </div>
        )}
        {current.map(part)}
        {over.length > 0 && <details><summary>終わったリリース {over.length} 件</summary>{over.map(part)}</details>}
      </main>
      {done && (
        <p role="status" className="production-undo">
          <span>{done.text}</span>
          <button type="button" onClick={undo}>元に戻す</button>
          <button type="button" onClick={() => setDone(null)}>閉じる</button>
        </p>
      )}
    </>
  );
}
