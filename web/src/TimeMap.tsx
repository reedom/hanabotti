import { Face, type Look, Node } from "./Face";
import { type Group, keyOf } from "./route";
import { type Band, CHART_ORDER, clock, isAtEdge, KIND_TEXTS, type Kind, lengthText, type Scale, type TimeRow } from "./timeline";

/** The heights tell the kinds apart without the color. */
const HEIGHTS: Record<Kind | "next", number> = { work: 16, pull: 11, after: 7, ask: 16, next: 13 };
/** Room for two lines of a title and one below. */
export const TIME_ROW_HEIGHT = 54;
/** A shorter one would be hard to see. */
const MIN_WIDTH = 3;

function Bar({ kind, x, y, width, size = 1 }: { kind: Kind | "next"; x: number; y: number; width: number; size?: number }) {
  const height = HEIGHTS[kind] * size;
  return (
    <>
      <rect className="time-band" data-kind={kind} x={x} y={y - height / 2} width={width} height={height} rx={Math.min(4, width / 2)} />
      {kind === "ask" && width >= 12 && <text x={x + width / 2} y={y + 4}>?</text>}
    </>
  );
}

/** The names of the days, which stay in view as long as their day does, and below them the hours. */
export const TimeAxis = ({ scale: { parts, days, ticks, now, width }, isOver }: { scale: Scale; /** It ends before now. */ isOver: boolean }) => (
  <div className="time-axis" aria-hidden="true">
    <div>
      {days.map(({ x, name }, index) => <span key={x} style={{ width: (days[index + 1]?.x ?? width) - x }}><b>{name}</b></span>)}
    </div>
    <svg className="lines" width={width} height="20">
      <defs>
        <pattern id="time-hatch" width="6" height="6" patternUnits="userSpaceOnUse"><path d="M-1 1L1 -1M0 6L6 0M5 7L7 5" /></pattern>
      </defs>
      {ticks.map(({ x, name }) => <text key={x} x={x} y="14" textAnchor={isAtEdge(x) ? "start" : "middle"}>{name}</text>)}
      {parts.filter(({ isQuiet }) => isQuiet).map(({ from, to, left, right }) => <text key={from} x={(left + right) / 2} y="14">{lengthText(to - from)}</text>)}
      {!isOver && <text className="time-now-name" x={now} y="14">いま</text>}
    </svg>
  </div>
);

const titleOf = ({ kind, from, to }: Band) => `${KIND_TEXTS[kind]} ${clock(from)} から ${clock(to)}`;

const ONE_HEIGHT = 56;

/** The bar of a single task. What it shows stands below it in words. */
export const OneBar = ({ time: { bands, isOver }, scale }: { time: TimeRow; scale: Scale }) => (
  <svg className="lines" width={scale.width} height={ONE_HEIGHT} aria-hidden="true">
    {scale.parts.filter(({ isQuiet }) => isQuiet).map(({ from, left, right }) => <rect key={from} className="time-quiet" x={left} y="0" width={right - left} height={ONE_HEIGHT} />)}
    {scale.ticks.map(({ x }) => <path key={x} className="time-tick" d={`M${x} 0V${ONE_HEIGHT}`} />)}
    <path className="time-idle" d={`M0 ${ONE_HEIGHT / 2}H${scale.now}`} />
    {bands.map((band) => {
      const x = scale.at(band.from);
      return (
        <g key={band.from}>
          <title>{titleOf(band)}</title>
          <Bar kind={band.kind} x={x} y={ONE_HEIGHT / 2} width={Math.max(MIN_WIDTH, scale.at(band.to) - x)} size={1.8} />
        </g>
      );
    })}
    {!isOver && <path className="time-now" d={`M${scale.now} 0V${ONE_HEIGHT}`} />}
  </svg>
);

/** Shows nothing that the text of the rows does not say, so it is hidden from a screen reader. */
export function TimeLines({ group, times, scale, boss }: { group: Group; times: TimeRow[]; scale: Scale; boss: { at: string; look: Look } | null }) {
  const height = TIME_ROW_HEIGHT * times.length;
  const middleOf = (index: number) => (index + 0.5) * TIME_ROW_HEIGHT;
  const { width } = scale;
  const begin = scale.parts[0]?.from ?? 0;
  const barOf = (band: Band, y: number) => {
    const { kind, from, to } = band;
    const x = scale.at(from);
    return (
      <g key={from}>
        <title>{titleOf(band)}</title>
        <Bar kind={kind} x={x} y={y} width={Math.max(MIN_WIDTH, scale.at(to) - x)} />
      </g>
    );
  };
  return (
    <svg className="lines" width={width} height={height} viewBox={`0 0 ${width} ${height}`} aria-hidden="true">
      {scale.parts.filter(({ isQuiet }) => isQuiet).map(({ from, left, right }) => <rect key={from} className="time-quiet" x={left} y="0" width={right - left} height={height} />)}
      {scale.ticks.map(({ x }) => <path key={x} className="time-tick" d={`M${x} 0V${height}`} />)}
      {times.map(({ key, bands, until, isNext }, index) => {
        const y = middleOf(index);
        const shown = bands.filter(({ to }) => to > begin);
        const first = bands[0];
        return (
          <g key={key}>
            {first && until > begin && <path className="time-idle" d={`M${scale.at(first.from)} ${y}H${scale.at(until)}`} />}
            {shown.map((band) => barOf(band, y))}
            {isNext && <Bar kind="next" x={scale.now + 5} y={y} width={width - scale.now - 7} />}
          </g>
        );
      })}
      <path className="time-now" d={`M${scale.now} 0V${height}`} />
      {group.rows.map(({ task, mark, subagents }, index) => {
        const y = middleOf(index);
        const isWatched = boss !== null && task.pulls.includes(boss.at);
        return (
          <g key={task.id} transform={`translate(${scale.now} ${y})`}>
            {isWatched && <Face look={boss.look} />}
            {!isWatched && mark === "subagent" && <Face look="work" />}
            {!isWatched && mark === "working" && <Node kind="moving" />}
            {!isWatched && mark === "asking" && <Node kind="asking" />}
            {mark === "next" && <g transform={`translate(${(width - scale.now) / 2} 0)`}><Face look="next" /></g>}
            {subagents.length > 1 && <text x="15" y="-7" textAnchor="start">×{subagents.length}</text>}
          </g>
        );
      })}
      {group.rows.length === 0 && boss && group.stops.some(({ pull }) => keyOf(pull) === boss.at) && (
        <g transform={`translate(${scale.now} ${middleOf(0)})`}><Face look={boss.look} /></g>
      )}
    </svg>
  );
}

export const TimeKey = () => (
  <ul className="route-key" aria-hidden="true">
    {CHART_ORDER.map((kind) => (
      <li key={kind}><svg className="lines time-key"><Bar kind={kind} x={0} y={9} width={22} /></svg>{KIND_TEXTS[kind]}</li>
    ))}
    <li><svg className="lines time-key"><path className="time-idle" d="M2 9H20" /></svg>動いていない時間</li>
    <li><svg className="lines time-key"><Bar kind="next" x={1} y={9} width={20} /></svg>これから</li>
    <li><svg className="lines time-key"><rect className="time-quiet" x="0" y="2" width="22" height="14" /></svg>だれも作業していない長い時間（縮めてある）</li>
  </ul>
);
