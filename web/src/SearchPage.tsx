import { useEffect, useRef, useState } from "react";
import { useFound } from "./api";
import { Bar, Extra } from "./Bar";
import { isInApp } from "./bridge";
import type { BoardBody } from "./generated/BoardBody";
import type { Hit } from "./generated/Hit";
import type { Piece } from "./generated/Piece";
import { shortTime } from "./labels";
import type { InstructionDraft } from "./pictures";
import { type Choice, FOUND_NAMES, kindChoices, pageOf, searchFor, type Wanted, wantedIn, withRequest, workChoices } from "./search";
import { timeOf } from "./ToldList";
import { draftOf } from "./topics";

const STEP = 50;
const DRAFT = draftOf("concierge", null);

const Marked = ({ pieces }: { pieces: Piece[] }) => pieces.map(({ text, is_found }, index) => (is_found ? <mark key={index}>{text}</mark> : text));

function Choices<T>({ name, choices, chosen, onChoose }: { name: string; choices: Choice<T>[]; chosen: T; onChoose: (value: T) => void }) {
  return (
    <div className="found-choices" role="group" aria-label={name}>
      {choices.map((choice) => (
        <button key={String(choice.value)} type="button" aria-pressed={choice.value === chosen} onClick={() => onChoose(choice.value)}>
          {choice.name} <span className="number">{choice.count}</span>
        </button>
      ))}
    </div>
  );
}

function HitRow({ hit, wanted, now }: { hit: Hit; wanted: Wanted; now: number }) {
  return (
    <li>
      <a href={pageOf(hit, wanted)}>
        <span className="about">
          <b>{FOUND_NAMES[hit.kind]}</b>
          {hit.label && <span>{hit.label}</span>}
          {hit.is_shelved && <span>アーカイブしたスレッド</span>}
          <span className="work">{hit.name}</span>
          {hit.at !== null && <time dateTime={new Date(hit.at).toISOString()} title={timeOf(hit.at)}>{shortTime(hit.at, now)}</time>}
        </span>
        <span className="title"><Marked pieces={hit.title} /></span>
        {hit.text.length > 0 && <span className="text"><Marked pieces={hit.text} /></span>}
      </a>
    </li>
  );
}

/** Only writes the words into the field. The user sends them. */
function askConcierge(words: string) {
  const stored = localStorage.getItem(DRAFT);
  const draft = withRequest(stored === null ? { text: "", id: "" } : (JSON.parse(stored) as InstructionDraft), words);
  const value = JSON.stringify(draft);
  localStorage.setItem(DRAFT, value);
  // The browser tells only the other windows about it, and the conversation is in this one.
  dispatchEvent(new StorageEvent("storage", { key: DRAFT, newValue: value }));
  location.hash = "#talk";
}

export function SearchPage({ board, now }: { board: BoardBody | null; now: number }) {
  const [wanted, setWanted] = useState(() => wantedIn(location.search));
  // What an input method still converts is no word yet.
  const [typed, setTyped] = useState(wanted.words);
  const [limit, setLimit] = useState(STEP);
  const field = useRef<HTMLInputElement>(null);
  const { found, hasFailed } = useFound(wanted, limit);
  useEffect(() => {
    document.title = "探す";
    field.current?.focus();
  }, []);
  const want = (change: Partial<Wanted>) => {
    const next = { ...wanted, ...change };
    setWanted(next);
    setLimit(STEP);
    history.replaceState(history.state, "", `${location.pathname}?${searchFor(next)}`);
  };
  const nameOf = (work: number) => [...(board?.works ?? []), ...(board?.closed ?? [])].find(({ id }) => id === work)?.name;
  const hasWords = wanted.words.trim() !== "";
  return (
    <>
      <Bar href="/" back={<><Extra>一覧に</Extra>戻る</>} name="探す" />
      <main className="search-page">
        <input
          ref={field}
          className="find search-field"
          type="search"
          aria-label="すべての案件から探す"
          placeholder="すべての案件から探す"
          value={typed}
          onChange={(event) => {
            setTyped(event.target.value);
            if (!(event.nativeEvent as InputEvent).isComposing) want({ words: event.target.value });
          }}
          onCompositionEnd={(event) => want({ words: event.currentTarget.value })}
        />
        <div role="alert">{hasFailed && <p className="warning">探せなかった。もう一度打つとやり直す</p>}</div>
        {!hasWords && <p className="muted">質問と答え、決めたこと、作業、PR、チケット、会話、図解の題を、終えた案件も含めて探す。空白で区切ると、すべてを含むものだけが出る</p>}
        {hasWords && found && (
          <>
            <Choices name="種類" choices={kindChoices(found, wanted.kind)} chosen={wanted.kind} onChoose={(kind) => want({ kind })} />
            <Choices name="案件" choices={workChoices(found, wanted.work, nameOf)} chosen={wanted.work} onChoose={(work) => want({ work })} />
            <p className="muted" role="status">{found.count === 0 ? "見つからない" : `${found.count} 件。新しい順`}</p>
            <ul className="hits">
              {found.hits.map((hit) => <HitRow key={`${hit.kind} ${hit.page} ${hit.at}`} hit={hit} wanted={wanted} now={now} />)}
            </ul>
            {found.hits.length < found.count && (
              <button type="button" onClick={() => setLimit(limit + STEP)}>さらに表示（残り {found.count - found.hits.length} 件）</button>
            )}
            <p className="ask-concierge">
              <span className="muted">言葉が違うと見つからない。</span>
              {isInApp() ? (
                <button type="button" onClick={() => askConcierge(wanted.words)}>総合コンシェルジュに聞く</button>
              ) : (
                <span className="muted">Hanabotti アプリでは、総合コンシェルジュに聞ける</span>
              )}
            </p>
          </>
        )}
      </main>
    </>
  );
}
