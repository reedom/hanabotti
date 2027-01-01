import { isInApp } from "./bridge";
import type { BoardBody } from "./generated/BoardBody";
import type { Range } from "./generated/Range";
import type { Step } from "./generated/Step";
import { STEP_NAMES, STEPS } from "./labels";
import { reachOptions, Segments, sendReaches, useWish } from "./ReachPicker";

type OnError = (reason: string | null) => void;

/** An agent made it shorter because the user said so. */
export function Narrowed({ work, range, onError }: { work: number; range: Range; onError: OnError }) {
  if (range.narrowed === null) return null;
  const { from, to, wish, words } = range.narrowed;
  const isSame = from === to;
  return (
    <p className="narrowed">
      エージェントが「{words}」を受けて、{isSame ? `個別に選んだものを ${STEP_NAMES[wish]}までに狭めた` : `${STEP_NAMES[from]}までから ${STEP_NAMES[to]}までに狭めた`}
      {isInApp() && <button type="button" onClick={async () => onError(await sendReaches([], { work: { id: work, reach: null } }))}>元に戻す</button>}
    </p>
  );
}

/** The settings of a repository count more than what the user chose for the work. */
export function EarlierStops({ work, range, board }: { work: number; range: Range; board: BoardBody | null }) {
  const earlier = board?.repository_stops.filter((stop) => stop.work === work && STEPS.indexOf(stop.reach) < STEPS.indexOf(range.reach)) ?? [];
  return earlier.map(({ repo, reach }) => <p key={repo}>{repo} に作る PR は、設定により {STEP_NAMES[reach]}まで</p>);
}

/** How far all of a project or of a work of its own goes, also before its build starts. */
export function WorkRange({ work, range, board, onError }: { work: number; range: Range; board: BoardBody | null; onError: OnError }) {
  const [shown, pick] = useWish<Step>(range.reach, (reach) => sendReaches([], { work: { id: work, reach } }), onError);
  return (
    <>
      <p>自動で進む範囲: {STEP_NAMES[shown]}まで</p>
      {isInApp() && <div className="reach-all"><Segments name="自動で進む範囲" options={reachOptions(STEPS)} value={shown} onPick={pick} /></div>}
      <EarlierStops work={work} range={range} board={board} />
      <Narrowed work={work} range={range} onError={onError} />
    </>
  );
}

/** Stands in the conversation in which the user asked for the work. It always shows what holds now. */
export function RangeCard({ work: id, board, onError }: { work: number; board: BoardBody | null; onError: OnError }) {
  const work = board?.works.find((one) => one.id === id);
  const ended = board?.closed.find((one) => one.id === id);
  const name = work?.name ?? ended?.name;
  const range = work?.about.range;
  if (name === undefined || (!range && !ended)) return null;
  return (
    <section className="range-card" aria-label={`「${name}」の範囲`}>
      <p>
        <a href={`/projects/${id}`}>{name}</a>
        <span className="muted">{ended ? "終えた" : range?.has_started ? "実装を始めた" : "実装はまだ始まっていない"}</span>
      </p>
      {range && <WorkRange work={id} range={range} board={board} onError={onError} />}
    </section>
  );
}
