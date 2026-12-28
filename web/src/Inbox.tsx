import { useEffect, useState } from "react";
import { finishItem, type OnReport, openItem, useInbox } from "./api";
import { Bar, Extra } from "./Bar";
import type { BoardBody } from "./generated/BoardBody";
import type { Item } from "./generated/Item";
import type { Source } from "./generated/Source";
import type { Standing } from "./generated/Standing";
import { ago } from "./labels";

const SOURCES: Record<Source, string> = { github: "GitHub", linear: "Linear", slack: "Slack", claude: "Claude" };
const CONNECTIONS: Record<string, string> = {
  connected: "Slack 接続中",
  connecting: "Slack に接続しています",
  incomplete: "Slack の一部を取得できていない（取りこぼしの可能性）",
  auth_failed: "Slack に接続できていない（認可が失効）",
  off: "Slack は使っていない",
};

const TITLE_STANDINGS: Record<Standing, string | null> = {
  unchecked: null,
  outsider: "リポジトリの外の人が付けた題",
  unknown: "付けた人を確かめられない題",
};

/** Why no agent got one of the messages. */
const STANDINGS: Record<Standing, string | null> = {
  unchecked: null,
  outsider: "リポジトリの外の人から",
  unknown: "リポジトリの人か確かめられない人から",
};

/** How many more messages of a list show at a time. */
const STEP = 100;

/** The states that leave nothing to warn about. */
const QUIET = new Set(["connected", "off"]);

function Items({ items, onDone, onError }: { items: Item[]; onDone: () => void; onError: OnReport }) {
  const finish = async (key: string) => {
    onError(await finishItem(key));
    onDone();
  };
  return (
    <ul className="messages">
      {items.map((item) => (
        <li key={item.key}>
          <b data-source={item.source}>{SOURCES[item.source]}</b>
          <div>
            <p>
              {item.title}
              {item.unclassified && <span className="tag">未分類</span>}
              {item.withheld_title && TITLE_STANDINGS[item.withheld_title] && (
                <span className="tag" title="エージェントには、題の代わりに番号とリンクを渡す">{TITLE_STANDINGS[item.withheld_title]}</span>
              )}
              {item.withheld && STANDINGS[item.withheld] && (
                <span className="tag" title="エージェントには渡していない">{STANDINGS[item.withheld]}</span>
              )}
              {item.open_events > 1 && <span className="tag">{item.open_events} 件</span>}
            </p>
            <p className="muted summary-text">{item.actor ? `${item.actor}: ${item.summary}` : item.summary}</p>
          </div>
          <time className="muted" title={new Date(item.occurred_at).toLocaleString("ja-JP")}>
            {ago(item.occurred_at, Date.now())}
          </time>
          <div className="buttons">
            <button type="button" onClick={async () => onError(await openItem(item.key))}>
              開く
            </button>
            {!item.done && (
              <button type="button" onClick={() => finish(item.key)}>
                済み
              </button>
            )}
          </div>
        </li>
      ))}
    </ul>
  );
}

/** What came in from all services. */
export function Inbox({ board, onError }: { board: BoardBody | null; onError: OnReport }) {
  const [hasDone, setHasDone] = useState(false);
  const [limit, setLimit] = useState(STEP);
  const { inbox, reload } = useInbox(board, hasDone, limit);
  const items = inbox?.items ?? [];
  const attention = items.filter(({ done, level }) => !done && level === "attention");
  const info = items.filter(({ done, level }) => !done && level === "info");
  const done = items.filter((item) => item.done);
  const older = (left: number) => left > 0 && <button type="button" onClick={() => setLimit(limit + STEP)}>古いものを読む（残り {left} 件）</button>;
  const list = (some: Item[]) => <Items items={some} onDone={reload} onError={onError} />;
  useEffect(() => {
    window.document.title = attention.length > 0 ? `(${attention.length}) hanabotti` : "hanabotti";
  }, [attention.length]);
  return (
    <>
      <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} name="連絡" />
      {inbox && (
        <main>
          <p className={QUIET.has(inbox.slack) ? "muted" : "warning"} role="status">
            {CONNECTIONS[inbox.slack]}
          </p>
          <h2>要対応 {attention.length}</h2>
          {attention.length > 0 ? list(attention) : <p className="muted">対応が必要なものはありません</p>}
          <details>
            <summary>参考 {inbox.unclassified > 0 ? `${inbox.infos}（未分類 ${inbox.unclassified}）` : inbox.infos}</summary>
            {list(info)}
            {older(inbox.infos - info.length)}
          </details>
          <details onToggle={(event) => setHasDone(event.currentTarget.open)}>
            <summary>済み</summary>
            {list(done)}
            {older(inbox.done - done.length)}
          </details>
        </main>
      )}
    </>
  );
}
