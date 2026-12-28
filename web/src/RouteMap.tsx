import { type CSSProperties, type FocusEvent, Fragment, type ReactNode, type RefObject, useLayoutEffect, useRef, useState } from "react";
import { type OnReport, useTimes } from "./api";
import { isInApp } from "./bridge";
import { Face, type Look, Node, SmallFace } from "./Face";
import type { BoardBody } from "./generated/BoardBody";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Step } from "./generated/Step";
import type { WorkCard } from "./generated/WorkCard";
import { PARTS, useSteadyPlace } from "./keptPlace";
import { isWithin, limitText, STEPS } from "./labels";
import type { MapPlace } from "./Columns";
import { Details, OneTask } from "./OneTask";
import { isSame, type Pick, type Picked, textOf } from "./pick";
import { choicesOf, isAllowed, limitOf } from "./pullRows";
import { PullRange, ReachOfBuild } from "./Pulls";
import { RangeLimit } from "./RangeLimit";
import { ReachOfTask } from "./ReachPicker";
import { type Bay, endOfRange, type Group, type Heights, heightsOf, keyOf, placesIn, rangeText, type Route, routeOf, type Row, type Stop, stopOf, type TaskMark } from "./route";
import { TIME_ROW_HEIGHT, TimeAxis, TimeKey, TimeLines } from "./TimeMap";
import { breakdownOf, type Scale, scaleOf, type TimeRow, timesOf } from "./timeline";
import { useRanges } from "./useRanges";

const STEP_HEADS: [keyof ReturnType<typeof placesIn>, string][] = [["task", "実装"], ["pull", "PR"], ["merge", "マージ"], ["dev", "dev"], ["qa", "QA"]];
const BOSS_LOOKS = { busy: "busy", idle: "idle", silent: "silent", asking: "asking" } as const;
const BOSS_TEXTS = { busy: "まとめ役が対応中", idle: "まとめ役が待機中", silent: "まとめ役が反応していない", asking: "まとめ役がフォルダの確認で止まっている" };
const MARK_TEXTS: Record<TaskMark, string> = { subagent: "作業中", working: "作業中", asking: "回答待ち", done: "実装は終わった", next: "これから始まる", later: "まだ始まらない" };
const BAY_TEXTS = { own: "この案件", called: "この案件（まもなく始まる）", other: "", free: "空き" };

/** Half the width of the longest words below a pull request. */
const HALF_LABEL = 70;

const VIEW = "route-view";
/** Of the section, on both sides together with its lines. */
const PADDING = 38;
/** The names of the steps or the times, which stay above the rows. */
const HEADS = 40;
const VIEWS = { route: "路線図", time: "時間" } as const;
type View = keyof typeof VIEWS;

const at = (x: number, y: number) => `translate(${x} ${y})`;

function PullLine({ stop, y, width, boss }: { stop: Stop; y: number; width: number; boss: Look | null }) {
  const { pull, state } = stop;
  const places = placesIn(width);
  const end = endOfRange(stop.pull);
  const steps = STEPS.filter((step) => isWithin(step, pull.last));
  const isDone = (step: Step) => STEPS.indexOf(step) < STEPS.indexOf(stop.at) || (state === "ended" && step === stop.at);
  // The words would leave the map at its right edge.
  const isAtEdge = state !== "ended" && width - places[stop.at] < HALF_LABEL;
  return (
    <>
      {end !== pull.last && <path className="track" data-kind="beyond" d={`M${places[end]} ${y}H${places[pull.last]}`} />}
      <path className="track" d={`M${places.pull} ${y}H${places[end]}`} />
      <path className="track" data-kind="done" d={`M${places.pull} ${y}H${places[stop.at]}`} />
      {end !== pull.last && <path className="range-end" data-own={pull.reach_by !== "work"} d={`M${places[end] + 13} ${y - 8}v16`} />}
      {steps.map((step) => (
        <g key={step} transform={at(places[step], y)}>
          {step === stop.at && boss ? <Face look={boss} /> : <Node kind={isDone(step) ? "done" : step === stop.at && state !== "ended" ? state : "open"} />}
        </g>
      ))}
      <text className="stop-label" data-state={state} x={isAtEdge ? width : places[stop.at]} y={y + 23} textAnchor={isAtEdge ? "end" : "middle"}>
        #{pull.number}
        {state !== "ended" && ` ${stop.text}`}
      </text>
    </>
  );
}

const NODES: Partial<Record<TaskMark, "done" | "open" | "moving" | "asking">> = { working: "moving", asking: "asking", done: "done", next: "open", later: "open" };

/** Shows nothing that the text of the rows does not say, so it is hidden from a screen reader. */
function Lines({ group, heights, chosen, reach, width, boss }: { group: Group; heights: Heights; chosen: Heights["rows"]; reach: Step; width: number; boss: { at: string; look: Look } | null }) {
  const places = placesIn(width);
  const isMoving = (mark: TaskMark) => mark === "subagent" || mark === "working";
  const bend = (places.pull - places.task) / 2;
  return (
    <svg className="lines" width={width} height={heights.height} viewBox={`0 0 ${width} ${heights.height}`} aria-hidden="true">
      {/* Beside the name, whose edge it continues. */}
      {chosen.map(({ height, middle }) => <rect key={middle} className="picked" x="-12" y={middle - height / 2} width={width + 12} height={height} />)}
      {group.rows.map(({ task, mark }, index) => {
        const y = heights.rows[index]?.middle ?? 0;
        const joins = group.stops.flatMap(({ pull }, order) => (task.pulls.includes(keyOf(pull)) ? [heights.stops[order] ?? 0] : []));
        return (
          <g key={task.id}>
            {/* Nobody knows where a finished task without a pull request went. */}
            {joins.length === 0 && mark !== "done" && (
              <>
                <path className="track" d={`M${places.task} ${y}H${places[task.reach ?? reach]}`} />
                <path className="range-end" data-own={task.reach !== null} d={`M${places[task.reach ?? reach]} ${y - 8}v16`} />
              </>
            )}
            {joins.map((to) => (
              <path key={to} className="track" data-kind={mark === "done" ? "done" : undefined} d={`M${places.task} ${y}C${places.task + bend} ${y} ${places.pull - bend} ${to} ${places.pull} ${to}`} />
            ))}
            <path className="track" data-kind={mark === "done" ? "done" : undefined} d={`M${places.start} ${y}H${places.task}`} />
            {isMoving(mark) && <path className="track" data-kind="moving" d={`M${places.start} ${y}H${places.task - 16}`} />}
          </g>
        );
      })}
      {group.stops.map((stop, index) => {
        const key = keyOf(stop.pull);
        return <PullLine key={key} stop={stop} y={heights.stops[index] ?? 0} width={width} boss={boss?.at === key ? boss.look : null} />;
      })}
      {group.rows.map(({ task, mark, subagents }, index) => {
        const y = heights.rows[index]?.middle ?? 0;
        const node = NODES[mark];
        return (
          <g key={task.id}>
            <g transform={at(places.task, y)}>
              {node ? <Node kind={node} /> : <Face look="work" />}
              {subagents.length > 1 && <text x="17" y="-6" textAnchor="start">×{subagents.length}</text>}
              {mark === "working" && <text y="23">作業中</text>}
              {mark === "asking" && <text y="23" className="stop-label" data-state="asking">回答待ち</text>}
            </g>
            {mark === "next" && <g transform={at(places.sleep, y)}><Face look="next" /></g>}
          </g>
        );
      })}
    </svg>
  );
}

function RowName({ name, title, own = null, text, isRoomKept = false, spoken, isPicked, height, onPress }: { /** Of its choice. */ name: string; title: string; /** Where it stops, unlike the rest. */ own?: string | null; text: string; /** Keeps the line for `own`, so that no row moves when that shows. */ isRoomKept?: boolean; spoken: string; isPicked: boolean; height: number; onPress: () => void }) {
  return (
    <button type="button" className="route-name" aria-pressed={isPicked} data-picked={isPicked} data-name={name} data-part={name.replace(/^task:/, "作業 ").replace(/^pull:/, "PR ")} style={{ height }} onClick={onPress}>
      <b title={title}>{title}</b>
      <span className="hidden">。{spoken}。</span>
      {(own || text || isRoomKept) && <span title={[own, text].filter(Boolean).join("。")}>{own && <b className="own-range">{own}</b>} {text || "\u00a0"}</span>}
    </button>
  );
}

/** How long a title gets depends on the width, so only the page knows the heights of the texts. */
function useTextHeights() {
  const names = useRef<HTMLDivElement>(null);
  const [heights, setHeights] = useState<number[]>([]);
  useLayoutEffect(() => {
    const measured = [...(names.current?.children ?? [])].map((name) =>
      [...name.querySelectorAll<HTMLElement>(":scope > :not(.hidden)")].reduce((sum, line) => sum + line.offsetHeight, 0),
    );
    if (measured.join() !== heights.join()) setHeights(measured);
  });
  return { names, heights };
}

/** What makes a task or its pull requests stop elsewhere. */
type RangeOf = (row: Row | undefined, stops: Stop[]) => ReactNode;

type Chart = { scale: Scale; rows: Map<string, TimeRow[]> };

/** The choice that a row of the map stands for. */
const pickOf = (group: Group, index: number): Pick => {
  const row = group.rows[index];
  return row ? { kind: "task", id: row.task.id } : { kind: "pull", key: group.key };
};

const isPickedRow = (picked: Picked | null, pick: Pick) =>
  picked !== null && (pick.kind === "task" ? picked.tasks.some(({ id }) => id === pick.id) : picked.pulls.some((pull) => pick.kind === "pull" && keyOf(pull) === pick.key));

const isPickedGroup = (picked: Picked | null, group: Group) =>
  (group.rows.length > 0 ? group.rows : [null]).some((_, index) => isPickedRow(picked, pickOf(group, index)));

/** Whether the user can still make one of these pull requests stop elsewhere. */
const hasChoice = (group: Group, keys: string[]) => group.stops.some(({ pull }) => keys.includes(keyOf(pull)) && choicesOf(pull).length > 0);

function GroupOfLines({ group, reach, width, boss, chart, workspace, picked, rangeOf, onPick }: { group: Group; reach: Step; width: number; boss: { at: string; look: Look } | null; chart: Chart | null; workspace: string | null; picked: Picked | null; rangeOf: RangeOf; onPick: (pick: Pick) => void }) {
  const spokenStops = (stops: Stop[]) => stops.map(({ pull, text }) => `PR ${pull.number} は${text}、${rangeText(pull)}`);
  const times = chart?.rows.get(group.key);
  const { names, heights: texts } = useTextHeights();
  const heights = heightsOf(group, texts);
  const heightOf = (index: number) => (times ? TIME_ROW_HEIGHT : (heights.rows[index]?.height ?? 0));
  const timeOf = (key: string) => times?.find((time) => time.key === key);
  const spokenTime = (key: string) => {
    const time = timeOf(key);
    return time ? [time.text, breakdownOf(time.bands)].filter(Boolean) : [];
  };
  const isPicked = (index: number) => isPickedRow(picked, pickOf(group, index));
  const nameOf = (index: number) => ({ name: textOf(pickOf(group, index)), isPicked: isPicked(index), height: heightOf(index), onPress: () => onPick(pickOf(group, index)) });
  const chosen = heights.rows.filter((_, index) => isPicked(index));
  const part = [...group.rows.map(({ task }) => `作業 ${task.id}`), ...group.stops.map(({ pull }) => `PR ${keyOf(pull)}`)].join("、");
  return (
    <li data-part={`エージェントの動きの図の ${part}`}>
      <div className="route-group" data-view={times ? "time" : "route"}>
        <div ref={names}>
          {group.rows.map(({ task, mark, subagents, own, text }, index) => {
            const joined = group.stops.filter(({ pull }) => task.pulls.includes(keyOf(pull)));
            const spoken = [`${MARK_TEXTS[mark]}${subagents.length > 0 ? `、サブエージェント ${subagents.length} 体` : ""}`, ...spokenStops(joined), ...spokenTime(String(task.id))].join("、");
            return <RowName key={task.id} title={task.title} own={own} text={timeOf(String(task.id))?.text ?? text} isRoomKept={task.state !== "done" || own !== null || hasChoice(group, task.pulls)} spoken={spoken} {...nameOf(index)} />;
          })}
          {group.rows.length === 0 && group.stops.map((stop) => (
            <RowName key={group.key} title={stop.pull.title || group.key} text={timeOf(group.key)?.text ?? stop.pull.doing} spoken={[...spokenStops([stop]), ...spokenTime(group.key)].join("、")} {...nameOf(0)} />
          ))}
        </div>
        {chart && times ? <TimeLines group={group} times={times} scale={chart.scale} boss={boss} /> : <Lines group={group} heights={heights} chosen={chosen} reach={reach} width={width} boss={boss} />}
      </div>
      {group.rows.filter((_, index) => isPicked(index)).map((row) => <Details key={row.task.id} row={row} stops={group.stops} workspace={workspace}>{rangeOf(row, group.stops)}</Details>)}
      {group.rows.length === 0 && isPicked(0) && <Details row={undefined} stops={group.stops} workspace={workspace}>{rangeOf(undefined, group.stops)}</Details>}
    </li>
  );
}

const LOOK_OF_BAY = { own: "work", called: "next", other: "other" } as const;

/** Names the project that has a place, on a press as well, because Safari gives a pressed button no focus. */
function Places({ bays, line }: { bays: Bay[]; line: string | null }) {
  const [shown, setShown] = useState<number | null>(null);
  const taken = bays.filter(({ kind }) => kind !== "free").length;
  return (
    <div className="bays">
      <span>全体の枠 {taken} / {bays.length}</span>
      <ul>
        {bays.map(({ kind, name }, index) => {
          const text = kind === "other" ? `「${name}」` : BAY_TEXTS[kind];
          const show = () => setShown(index);
          return (
            <li key={index}>
              <button type="button" aria-label={`枠 ${index + 1}: ${text}`} onClick={show} onFocus={show} onPointerEnter={show} onBlur={() => setShown(null)} onPointerLeave={() => setShown(null)}>
                {kind === "free" ? (
                  <svg className="small-face" viewBox="-13 -18 26 30" aria-hidden="true"><rect className="free" x="-11.5" y="-9.5" width="23" height="19" rx="7" /></svg>
                ) : (
                  <SmallFace look={LOOK_OF_BAY[kind]} />
                )}
              </button>
              {shown === index && <span className="bay-name" aria-hidden="true">{text}</span>}
            </li>
          );
        })}
      </ul>
      {line && <span><SmallFace look="next" /> {line}</span>}
    </div>
  );
}

const ViewPicker = ({ view, onPick }: { view: View; onPick: (view: View) => void }) => (
  <div className="route-views" role="group" aria-label="図の見方">
    {(Object.keys(VIEWS) as View[]).map((one) => (
      <button key={one} type="button" aria-pressed={view === one} onClick={() => onPick(one)}>{VIEWS[one]}</button>
    ))}
  </div>
);

const Key = () => (
  <ul className="route-key" aria-hidden="true">
    <li><SmallFace look="work" />作業中のサブエージェント</li>
    <li><SmallFace look="busy" />まとめ役が対応中</li>
    <li><SmallFace look="idle" />まとめ役が待機中</li>
    <li><SmallFace look="next" />これから始まる</li>
    <li><SmallFace look="other" />ほかの案件が使っている枠</li>
    <li><svg className="small-face" viewBox="-13 -18 26 30"><path className="range-end" d="M0-8v16" /></svg>自動で進むのはここまで</li>
  </ul>
);

/** The width of the page depends on the menu and on the list of questions, so the window does not tell it. */
/** Every task and pull request of a choice, with what the map knows about it. */
function itemsOf(picked: Picked, groups: Group[], questions: Question[]): { key: string; group: Group; row: Row | undefined }[] {
  return [
    ...picked.tasks.flatMap(({ id }) => {
      const group = groups.find(({ rows }) => rows.some(({ task }) => task.id === id));
      return group ? [{ key: String(id), group, row: group.rows.find(({ task }) => task.id === id) }] : [];
    }),
    // The map leaves out the ones that ended.
    ...picked.pulls.map((pull) => ({ key: keyOf(pull), group: { key: keyOf(pull), rows: [], stops: [stopOf(pull, questions)] }, row: undefined })),
  ];
}

const MISSING_TEXTS: Record<NonNullable<Picked["missing"]>, string> = {
  own: "案件のエージェントが受け持っている。図には、実装の作業だけが出る",
  ended: "終わっているチケット。ここで進めた作業の記録は無い",
  none: "まだ始まっていない。どの作業にも入っていない",
};

function RouteSection({ route, build, pulls, board, workspace, now, place, picked, onPick, onError }: { route: Route; build: WorkCard; pulls: PullCard[]; board: BoardBody; workspace: string | null; now: number; place: MapPlace; picked: Picked | null; onPick: (pick: Pick | null) => void; onError: OnReport }) {
  const { width, isWide } = place;
  const ranges = useRanges(pulls, () => undefined, onError);
  const [isUnfolded, setIsUnfolded] = useState(false);
  const [view, setView] = useState<View>(() => (localStorage.getItem(VIEW) === "time" ? "time" : "route"));
  const { times, reason } = useTimes(view === "time" ? build.id : null, board);
  const { boss, others, groups, folded } = route;
  const isNarrow = width < 360;
  const lines = Math.round(Math.min(560, Math.max(isNarrow ? 190 : 230, width * 0.56)));
  const places = placesIn(lines);
  const watched = groups.flatMap(({ stops }) => stops).find(({ pull }) => keyOf(pull) === boss?.at);
  const bossAt = boss?.at ? { at: boss.at, look: BOSS_LOOKS[boss.state] } : null;
  // Without a mark for the end of the range of the project, its tasks end at their pull request.
  const reach = build.about.reach ?? "pull";
  const isPickFolded = folded.some((group) => isPickedGroup(picked, group));
  const isFoldOpen = isUnfolded || isPickFolded;
  const all = [...groups, ...folded];
  const items = picked ? itemsOf(picked, all, board.questions) : [];
  const isOne = picked !== null && view === "time" && times !== null;
  const chartOf = (): Chart | null => {
    if (view !== "time" || !times || isOne) return null;
    const rows = new Map([...groups, ...(isFoldOpen ? folded : [])].map((group) => [group.key, timesOf(group, times, now)]));
    return { rows, scale: scaleOf([...rows.values()].flat(), lines, now) };
  };
  const chart = chartOf();
  const { element: scroller, keep } = useKeptTime(chart?.scale ?? null, isWide);
  const drawn = useRef<HTMLDivElement>(null);
  useSteadyPlace(drawn, PARTS, scroller);
  const { section, noteFocus } = useKeptFocus(picked && textOf(picked.pick));
  const { isTall, keepTop } = useKeptTop(scroller, { isOne, isWide, picked: picked && textOf(picked.pick) });
  const isWider = chart !== null && chart.scale.width > lines;
  const pick = (next: View) => {
    localStorage.setItem(VIEW, next);
    setView(next);
  };
  const rangeOf: RangeOf = (row, stops) => {
    const own = stops.filter(({ pull }) => pull.state !== "closed" && (!row || row.task.pulls.includes(keyOf(pull))));
    if (row && own.length === 0) return row.task.state === "done" ? null : <ReachOfTask task={row.task} all={reach} onError={onError} />;
    // In the browser, the line about the pull request says how far it goes.
    const hasButtons = (pull: PullCard) => isInApp() && choicesOf(pull).length > 0;
    const shown = own.flatMap(({ pull }) => ranges.pulls.find((one) => keyOf(one) === keyOf(pull) && (hasButtons(one) || limitOf(one) || isAllowed(one))) ?? []);
    return shown.length === 0 ? null : shown.map((pull) => (
      <Fragment key={keyOf(pull)}>
        {hasButtons(pull) && <PullRange name={`#${pull.number} を自動で進める範囲`} pull={pull} all={build.about.reach} ranges={ranges} />}
        <RangeLimit pull={pull} name={`#${pull.number}`} onError={onError} />
      </Fragment>
    ));
  };
  const toggle = (next: Pick) => onPick(picked && isSame(picked.pick, next) ? null : next);
  const list = (some: Group[]) => (
    <ul>
      {some.map((group) => (
        <GroupOfLines key={group.key} group={group} reach={reach} width={lines} boss={bossAt} chart={chart} workspace={workspace} picked={picked} rangeOf={rangeOf} onPick={toggle} />
      ))}
    </ul>
  );
  const shape = isOne ? "one" : chart ? "time" : "route";
  const missing = picked?.missing && <p className="missing">{picked.pick.kind === "ticket" && `${picked.pick.key}: `}{MISSING_TEXTS[picked.missing]}</p>;
  return (
    <section ref={section} onFocusCapture={noteFocus} className="route" data-narrow={isNarrow} aria-label="エージェントの動き">
      <header>
        <h3>{route.headline}</h3>
        <div className="route-tools">
          <Places bays={route.bays} line={route.line} />
          <ViewPicker view={view} onPick={pick} />
        </div>
      </header>
      <ReachOfBuild build={build} ranges={ranges} onError={onError} />
      {boss && (
        <p className="route-boss">
          {!boss.at && <SmallFace look={BOSS_LOOKS[boss.state]} />}
          {`${build.session?.limit && boss.state !== "asking" ? `まとめ役が ${limitText(build.session.limit, now)}` : BOSS_TEXTS[boss.state]}${watched ? `（#${watched.pull.number} を待っている）` : ""}${others > 0 ? `、ほかに ${others} 体` : ""}`}
        </p>
      )}
      {picked && <p><button type="button" className="to-all" onClick={() => onPick(null)}>すべての作業に戻る</button></p>}
      {view === "time" && !times && <p className="muted" role="status">{reason ?? "時刻の記録を読んでいる"}</p>}
      <div
        className="route-scroll"
        data-view={shape}
        data-tall={isTall}
        ref={scroller}
        onScroll={() => {
          keep();
          keepTop();
        }}
        style={{ "--lines": `${lines}px`, "--chart": `${chart?.scale.width ?? lines}px` } as CSSProperties}
        {...((isWider || isTall) && { tabIndex: 0, role: "group", "aria-label": "作業の図" })}
      >
        <div ref={drawn}>
          {missing}
          {isOne && items.map(({ key, group, row }) => {
            const time = timesOf(group, times, now).find((time) => time.key === key);
            const stops = row ? group.stops.filter(({ pull }) => row.task.pulls.includes(keyOf(pull))) : group.stops;
            if (!time) return <article key={key} className="one-task"><p>時刻の記録が無い</p><Details row={row} stops={stops} workspace={workspace}>{rangeOf(row, stops)}</Details></article>;
            return <OneTask key={key} row={row} stops={stops} time={time} times={times} width={width - PADDING} workspace={workspace} now={now}>{rangeOf(row, stops)}</OneTask>;
          })}
          {!isOne && (
            <>
              {items.filter(({ key, row }) => !row && !all.some((group) => group.key === key)).map(({ key, group }) => <Details key={key} row={undefined} stops={group.stops} workspace={workspace}>{rangeOf(undefined, group.stops)}</Details>)}
              {chart ? (
                <TimeAxis scale={chart.scale} isOver={false} />
              ) : (
                <div className="route-heads">
                  <svg className="lines route-steps" width={lines} height="18" aria-hidden="true">
                    {STEP_HEADS.map(([step, name]) => <text key={step} x={places[step]} y="13">{name}</text>)}
                  </svg>
                </div>
              )}
              {list(groups)}
              {folded.length > 0 && (
                <details open={isFoldOpen} onToggle={(event) => {
                    // Not opened by the user, so it closes again with the choice.
                    if (!isPickFolded) setIsUnfolded(event.currentTarget.open);
                  }}>
                  <summary>ほかの済んだ作業 <span className="muted">{folded.reduce((sum, { rows }) => sum + rows.length, 0)}</span></summary>
                  {isFoldOpen && list(folded)}
                </details>
              )}
            </>
          )}
        </div>
      </div>
      {view === "time" && times ? <TimeKey /> : <Key />}
    </section>
  );
}

type Place = { time: number } | { fromEnd: number };
type Kept = { place: Place; left: number; end: number; scale: Scale; isWide: boolean; /** Another chart or none shows, so where that one is says nothing. */ isAway: boolean };

/** Keeps the time that is in view when new records change the scale, and now if that is in view. */
function useKeptTime(scale: Scale | null, isWide: boolean) {
  const element = useRef<HTMLDivElement>(null);
  const kept = useRef<Kept | null>(null);
  const shape = scale && [scale.width, ...scale.parts.map(({ right }) => right)].join();
  /** `last` is what the page showed when it was scrolled there. */
  const placeAt = (left: number, last: Kept): Place => {
    // The browser rounds what it is given. Taking that for a scroll would move the chart a little each time.
    if (Math.abs(left - last.left) <= 1) return last.place;
    const fromEnd = last.end - left;
    return fromEnd <= last.scale.width - last.scale.now ? { fromEnd } : { time: last.scale.timeAt(left) };
  };
  useLayoutEffect(() => {
    const { current } = element;
    const last = kept.current;
    if (!current || !scale) {
      if (last) kept.current = { ...last, isAway: true };
      return;
    }
    const end = current.scrollWidth - current.clientWidth;
    // A hand may have scrolled since the last event. At the end of a chart that got shorter, it was the browser, and an
    // element that moves in the page starts from the left again.
    const isScrolled = last !== null && !last.isAway && last.isWide === isWide && !(current.scrollLeft < last.left && current.scrollLeft >= end - 1);
    const place = last ? (isScrolled ? placeAt(current.scrollLeft, last) : last.place) : { fromEnd: 0 };
    current.scrollLeft = "time" in place ? scale.at(place.time) : end - place.fromEnd;
    kept.current = { place, left: current.scrollLeft, end, scale, isWide, isAway: false };
    // Not on every change of the page, because it would work against a hand that scrolls.
  }, [shape, isWide]);
  const keep = () => {
    const { current } = element;
    const last = kept.current;
    if (!current || !last || last.isAway) return;
    const place = placeAt(current.scrollLeft, last);
    if (place !== last.place) kept.current = { ...last, place, left: current.scrollLeft };
  };
  return { element, keep };
}

/** A choice takes away the row or the button that had the focus. It goes to the way back, and then to the row again. */
function useKeptFocus(picked: string | null) {
  const section = useRef<HTMLElement>(null);
  const focused = useRef<Element | null>(null);
  const before = useRef(picked);
  useLayoutEffect(() => {
    const last = before.current;
    before.current = picked;
    if (last === picked || document.activeElement !== document.body || !focused.current || focused.current.isConnected) return;
    const name = CSS.escape(last ?? "");
    const next = picked
      ? [section.current?.querySelector<HTMLElement>(".to-all")]
      : document.querySelectorAll<HTMLElement>(`[data-row="${name}"] .title, .route-name[data-name="${name}"]`);
    [...next].find((element) => element && element.getClientRects().length > 0)?.focus({ preventScroll: true });
  }, [picked]);
  const noteFocus = ({ target }: FocusEvent) => {
    focused.current = target;
  };
  return { section, noteFocus };
}

/** Brings the choice into view inside the map, and goes back to where all the tasks were. */
function useKeptTop(scroller: RefObject<HTMLDivElement | null>, { isOne, isWide, picked }: { isOne: boolean; isWide: boolean; picked: string | null }) {
  const [isTall, setIsTall] = useState(false);
  const top = useRef(0);
  useLayoutEffect(() => {
    const { current } = scroller;
    if (!current) return;
    // The page scrolls over a map that has nothing to scroll.
    const observer = new ResizeObserver(() => setIsTall(current.scrollHeight > current.clientHeight + 1));
    observer.observe(current);
    if (current.firstElementChild) observer.observe(current.firstElementChild);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => {
    const { current } = scroller;
    if (current) current.scrollTop = isOne ? 0 : top.current;
  }, [isOne, isWide]);
  useLayoutEffect(() => {
    const { current } = scroller;
    const row = current?.querySelector("[data-picked=true]");
    if (!current || !row || isOne) return;
    // Not with scrollIntoView, which would move the page too.
    const place = current.getBoundingClientRect();
    const box = row.getBoundingClientRect();
    if (box.top < place.top + HEADS || box.bottom > place.bottom) current.scrollTop += box.top - place.top - place.height / 3;
  }, [picked, isOne, isWide]);
  const keepTop = () => {
    // Above the list the map does not scroll.
    if (!isOne && isWide && scroller.current) top.current = scroller.current.scrollTop;
  };
  return { isTall, keepTop };
}

/** What the agents of a build do now, and what comes next. */
export function RouteMap({ build, pulls, board, workspace, now, place, picked, onPick, onError }: { build: WorkCard; /** Of the project as well. */ pulls: PullCard[]; board: BoardBody; workspace: string | null; now: number; place: MapPlace; picked: Picked | null; onPick: (pick: Pick | null) => void; onError: OnReport }) {
  const route = routeOf({ build, works: board.works, questions: board.questions, limit: board.parallel_tasks, now });
  return route && <RouteSection route={route} build={build} pulls={pulls} board={board} workspace={workspace} now={now} place={place} picked={picked} onPick={onPick} onError={onError} />;
}
