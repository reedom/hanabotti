import { type CSSProperties, type ReactNode, useId, useLayoutEffect, useRef, useState } from "react";
import type { OnReport } from "./api";
import { isInApp } from "./bridge";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { ReachBy } from "./generated/ReachBy";
import type { Step } from "./generated/Step";
import type { WorkCard } from "./generated/WorkCard";
import { Changes, DiffLink } from "./PullChanges";
import { changesUrl, versionOf } from "./changes";
import { useSteadyPlace } from "./keptPlace";
import { ago, endOf, isStopped, isWithin, pullLabels, pullUrl, STEP_NAMES, STEPS } from "./labels";
import { Linked, LinksOf } from "./Linked";
import { changedOn } from "./projects";
import { clock, repoColor } from "./PullRow";
import {
  choicesOf, chosenRangeOf, endedAt, furtherOf, type GroupKind, groupsOf, heldByLimit, isDoubtful, isFound, isGoing, keyOf, limitOf, marksOf, nearest, notesOf, ownRangeOf, troublesOf, wordsOf,
} from "./pullRows";
import { RangeLimit } from "./RangeLimit";
import { ownOptions, reachOptions, ReachOfLater, type ReachWish, Segments } from "./ReachPicker";
import { rangeText } from "./route";
import { MarkShape, StepMark } from "./StepMark";
import { Asking, isRowPress } from "./TicketList";
import { type Ranges, useRanges } from "./useRanges";

const GROUP_NAMES: Record<GroupKind, string> = { going: "進行中", today: "今日済んだ", yesterday: "昨日済んだ", earlier: "それより前" };
/** Above the marks. */
const SHORT_NAMES: Record<Step, string> = { pull: "PR", merge: "マージ", dev: "dev", qa: "QA" };

const saidText = ({ reach, by }: { reach: Step; by: ReachBy }) => (by === "work" ? `全体と同じ、${STEP_NAMES[reach]}までにした` : `この PR だけ ${STEP_NAMES[reach]}まで自動で進めるようにした`);

/** The focus goes to `home` when the button goes away. */
function Passing({ onPress, home, children }: { onPress: () => void; home: () => HTMLElement | null | undefined; children: ReactNode }) {
  const button = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => () => {
    if (button.current !== null && document.activeElement === button.current) home()?.focus({ preventScroll: true });
  }, []);
  return <button ref={button} type="button" className="plain" onClick={onPress}>{children}</button>;
}

/** How far the later pull requests of a build go, and a button that lets the going ones go as far. */
export function ReachOfBuild({ build, ranges, onError }: { build: WorkCard; ranges: Ranges; onError: OnReport }) {
  const box = useRef<HTMLDivElement>(null);
  const reach = build.about.reach;
  const everyGoing = ranges.pulls.filter((pull) => isGoing(pull) && (ranges.heldIn(pull) ?? "going") === "going");
  const hasLimits = everyGoing.some((pull) => pull.reach_by === "work" && limitOf(pull) !== null);
  const going = everyGoing.filter((pull) => choicesOf(pull).length > 0);
  const { said } = ranges;
  if (reach === null) return null;
  return (
    <div ref={box}>
      <ReachOfLater build={build} onError={onError}>
        {(wish) => {
          const limited = heldByLimit(everyGoing, wish);
          const common = going.filter((pull) => pull.reach_by === "work");
          const shared = common.filter((pull) => !limited.includes(pull));
          const isShown = shared.some((pull) => nearest(pull, wish) !== pull.reach);
          const isSaid = said?.row === null && said.reach === wish;
          return (
            <>
              {isSaid && (
                <span className="same">
                  進行中の {said.from.size} 件を、{STEP_NAMES[said.reach]}までにした{" "}
                  {ranges.returning.length > 0 && <Passing onPress={ranges.goBack} home={() => box.current?.querySelector<HTMLElement>("[aria-pressed=true]")}>元に戻す</Passing>}
                </span>
              )}
              {/* The places are kept, so that no row moves when these show. */}
              {!isSaid && going.length > 0 && (
                <button type="button" className="plain same" data-shown={isShown} onClick={() => ranges.change(shared.map((pull) => ({ pull, reach: nearest(pull, wish), by: "work", isShared: true })), wish, null)}>
                  進行中の {shared.length} 件も同じにする
                </button>
              )}
              {going.length > 0 && <span className="muted same-not" data-shown={common.length < going.length && (isShown || isSaid)}>個別に選んだ {going.length - common.length} 件は変えない</span>}
              {hasLimits && <span className="muted" data-shown={limited.length > 0}>進行中の {limited.length} 件は、上限があるので変わらない</span>}
            </>
          );
        }}
      </ReachOfLater>
    </div>
  );
}

/** The buttons for one pull request. Those of a build can go as far as the rest. */
export function PullRange({ name, pull, all, ranges, children }: { name: string; pull: PullCard; all: Step | null; ranges: Ranges; children?: ReactNode }) {
  const steps = choicesOf(pull);
  const pick = (to: Step | "same") => ranges.change([wishFor(pull, to, all)], to === "same" ? nearest(pull, all ?? pull.reach) : to, keyOf(pull));
  return (
    <div className="pull-range">
      <span>{name}</span>{" "}
      <Segments name={name} options={all === null ? reachOptions(steps) : ownOptions(steps)} value={chosenRangeOf(pull, all)} onPick={pick} /> {children}
    </div>
  );
}

const wishFor = (pull: PullCard, to: Step | "same", all: Step | null): ReachWish =>
  to === "same" ? { pull, reach: nearest(pull, all ?? pull.reach), by: "work", isSame: true } : { pull, reach: to, by: "user" };

/** The same where no list of the pull requests shows. */
export function ReachOfStart({ build, onError }: { build: WorkCard; onError: OnReport }) {
  const ranges = useRanges(build.pulls, () => undefined, onError);
  return <ReachOfBuild build={build} ranges={ranges} onError={onError} />;
}

const HEADS = <span className="step-heads" aria-hidden="true">{STEPS.map((step) => <span key={step}>{SHORT_NAMES[step]}</span>)}</span>;

/** The marks of the steps on one line, and behind them how far it goes by itself. */
function Track({ pull, questions, hasRange, isEnded, onPick }: { pull: PullCard; questions: Question[]; hasRange: boolean; isEnded: boolean; onPick: ((step: Step) => void) | null }) {
  const marks = marksOf(pull, questions).map((mark) => (isEnded && mark.kind === "run" ? { ...mark, kind: "wait" as const, name: `${STEP_NAMES[mark.step]}: まだ` } : mark));
  const choices = onPick ? choicesOf(pull) : [];
  const style = { "--all": marks.length - 1, "--done": STEPS.indexOf(pull.done), "--reach": STEPS.indexOf(pull.reach) } as CSSProperties;
  return (
    <div className="step-track" style={style}>
      {hasRange && <i className="range" />}
      {marks.map((mark) => (
        <StepMark
          key={mark.step}
          mark={mark}
          isEnd={mark.step === pull.reach}
          isDone={mark.step === pull.done}
          onPick={onPick && mark.result === null && choices.includes(mark.step) ? () => onPick(mark.step) : null}
        />
      ))}
    </div>
  );
}

function Details({ pull, asked, isStuck, isEnded, now, all, ranges, onError }: { onError: OnReport; pull: PullCard; asked: Question | undefined; isStuck: boolean; isEnded: boolean; now: number; all: Step | null; /** Null when nothing can be chosen here. */ ranges: Ranges | null }) {
  const end = endOf(pull);
  const isOpen = pull.state === "open";
  const failed = isOpen ? pull.checks.filter(({ state }) => state === "failed") : [];
  const choices = choicesOf(pull);
  const states = [
    ...(isOpen && !isEnded ? [...troublesOf(pull), ...notesOf({ ...pull, doing: "" }, clock)] : [...pullLabels(pull).map(({ text }) => text), end?.text, ...(isEnded ? [] : notesOf({ ...pull, doing: "" }, clock))]),
    end?.note,
  ].filter((text) => typeof text === "string");
  return (
    <div className="pull-details">
      {ranges && choices.length > 0 ? (
        <PullRange name="自動で進む範囲" pull={pull} all={all} ranges={ranges} />
      ) : !isEnded && isGoing(pull) && (choices.length > 0 || !limitOf(pull)) && <p>{rangeText(pull)}</p>}
      {!isEnded && <RangeLimit pull={pull} onError={onError} />}
      <dl>
        {isOpen && !isEnded && pull.needs_user && (
          <><dt>止まっている</dt><dd>{isStuck ? "2 回直しても通らず、回答待ち" : "エージェントは止まっている。あなたが確認中"}</dd></>
        )}
        {asked && <><dt>回答待ち</dt><dd><a href={`#question-${asked.id}`}><Linked text={asked.title} isPlain /></a></dd></>}
        {pull.results.map((result) => (
          <div key={result.step}>
            <dt>{STEP_NAMES[result.step]}</dt>
            <dd>
              <b data-tone={result.is_ok ? undefined : "bad"}>{wordsOf(result)}</b>
              <p><Linked text={result.text} /></p>
              {result.unchecked !== null && <p><b>確かめていない点:</b> <Linked text={result.unchecked} /></p>}
            </dd>
          </div>
        ))}
        {failed.length > 0 && (
          <>
            <dt>失敗したチェック</dt>
            <dd>
              <ul>
                {failed.map((check, index) => (
                  <li key={index}>
                    {check.url.startsWith("https://github.com/") ? <a href={check.url} target="_blank" rel="noreferrer">{check.name}</a> : check.name}
                  </li>
                ))}
              </ul>
            </dd>
          </>
        )}
        <dt>状態</dt>
        <dd>{states.map((text) => <p key={text}><Linked text={text} /></p>)}</dd>
        {pull.doing && (
          <><dt>最後の記録</dt><dd><Linked text={pull.doing} />{pull.doing_at !== null && <> <time className="muted">{ago(pull.doing_at, now)}</time></>}</dd></>
        )}
      </dl>
      {pull.explained_at === null ? <p><DiffLink pull={pull} /></p> : (
        <section className="changes" aria-label="何が変わったか">
          <h3>何が変わったか <DiffLink pull={pull} /> <a href={changesUrl(pull)} target="_blank" rel="noreferrer">広い画面で開く</a></h3>
          <Changes pull={pull} version={versionOf(pull)} />
        </section>
      )}
    </div>
  );
}

/** What stands before the colon of a title says little. */
const TITLE = /^([a-z]+(?:\([^)]*\))?!?:)\s*(.+)$/;

function Row({ pull, kind, questions, hasRepo, isOpen, isEnded, now, all, ranges, onError, onToggle }: { onError: OnReport; pull: PullCard; kind: GroupKind; questions: Question[]; hasRepo: boolean; isOpen: boolean; isEnded: boolean; now: number; /** How far the rest goes. */ all: Step | null; ranges: Ranges; onToggle: () => void }) {
  const opener = useRef<HTMLButtonElement>(null);
  const id = useId();
  const key = keyOf(pull);
  const own = questions.filter(({ state, pull: about }) => state === "open" && about?.repo === pull.repo && about.number === pull.number);
  const [asked] = own;
  const [, label, rest] = TITLE.exec(pull.title) ?? [null, null, pull.title];
  const at = kind === "going" ? pull.doing_at : endedAt(pull);
  const time = at === null ? null : kind === "going" ? ago(at, now) : kind === "earlier" ? changedOn(at, now) : clock(at);
  const isChangeable = isInApp() && !isEnded;
  const pick = (reach: Step) => ranges.change([wishFor(pull, reach, all)], reach, key);
  // A file that the user has not seen takes the range back.
  const said = ranges.said?.row === key && ranges.said.reach === pull.reach && (
    <span className="said">
      <span>{saidText(ranges.said)}</span>{" "}
      {ranges.returning.length > 0 && <Passing onPress={ranges.goBack} home={() => opener.current}>元に戻す</Passing>}
    </span>
  );
  const troubles = troublesOf(pull);
  const end = isEnded || !isStopped(pull) ? null : endOf(pull);
  const further = isChangeable && end ? furtherOf(pull) : null;
  const stop = end && !said && (
    <span className="stopped-pull">
      <b>{end.text}</b>{" "}
      {further && <Passing onPress={() => pick(further)} home={() => opener.current}>{STEP_NAMES[further]}まで進める</Passing>}
    </span>
  );
  const notes = (isEnded ? [pull.doing] : [end && limitOf(pull)?.why, ...notesOf(pull, clock)]).filter((note) => typeof note === "string" && note !== end?.text) as string[];
  // Also while a wider range is on its way, so that no row moves.
  const hasStepsLeft = !isEnded && pull.state === "merged" && !isWithin(pull.last, pull.done);
  return (
    <li data-key={key} data-part={`PR ${key}`} data-kind={kind} data-open={isOpen}>
      {/* The keys reach the button in it. */}
      <div className="pull-line" onClick={(event) => isRowPress(event) && onToggle()}>
        <button ref={opener} type="button" className="opener" aria-expanded={isOpen} aria-controls={isOpen ? id : undefined} aria-label={`#${pull.number} の詳細`} onClick={onToggle} />
        <a className="number" href={pullUrl(pull)} target="_blank" rel="noreferrer">#{pull.number}</a>
        <span className="pull-name">
          {hasRepo && <span className="repo" data-color={repoColor(pull.repo)} title={pull.repo}>{pull.repo.split("/")[1]}</span>}
          <LinksOf pull={pull}>
            {pull.ticket !== null && !pull.title.includes(pull.ticket) && <span className="of-ticket"><Linked text={pull.ticket} /> </span>}
            {label && <small>{label} </small>}
            <Linked text={rest ?? ""} />
          </LinksOf>
          {pull.state === "closed" && <small> クローズ</small>}
        </span>
        {at !== null && <time dateTime={new Date(at).toISOString()}>{time}</time>}
        <Track pull={pull} questions={questions} hasRange={kind === "going" && !isEnded} isEnded={isEnded} onPick={isChangeable && kind === "going" ? pick : null} />
        {kind === "going" && (
          <p className="pull-now">
            {said}
            {!said && !stop && !isEnded && all !== null && ownRangeOf(pull) && <b className="own-range">{ownRangeOf(pull)}</b>}
            {stop}
            {!said && !stop && !isEnded && chosenRangeOf(pull, all) === null && <span>自動で進むのは {STEP_NAMES[pull.reach]}まで</span>}
            {asked && <Asking question={asked.id} />}
            {!asked && !isEnded && pull.state === "open" && pull.needs_user && <span className="mark waiting">あなたが確認中</span>}
            {troubles.length > 0 && <b data-tone="bad">{troubles.join("、")}</b>}
            <span>{notes.map((note) => note.replace(/。$/, "")).join("。")}</span>
          </p>
        )}
        {kind !== "going" && hasStepsLeft && <p className="pull-now">{said || stop || <span>{rangeText(pull)}</span>}</p>}
      </div>
      {isOpen && (
        <div id={id}>
          <Details pull={pull} asked={asked} isStuck={own.some((question) => question.kind === "stuck")} isEnded={isEnded} now={now} all={all} ranges={isChangeable ? ranges : null} onError={onError} />
        </div>
      )}
    </li>
  );
}

const KEYS = [["ok", "済み・問題なし"], ["part", "問題なし、確かめていない点あり"], ["none", "環境では確かめていない"], ["bad", "不具合"], ["run", "いま進んでいる"]] as const;

/** The pull requests of a project and its build, and how far they go. */
export function Pulls({ work, build, questions, isEnded, now, onError }: { work: WorkCard; build: WorkCard | undefined; questions: Question[]; isEnded: boolean; now: number; onError: OnReport }) {
  const list = useRef<HTMLDivElement>(null);
  const [words, setWords] = useState("");
  const [isOnlyDoubtful, setIsOnlyDoubtful] = useState(false);
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  /** Null until the user presses it. */
  const [isOldOpen, setIsOldOpen] = useState<boolean | null>(null);
  const actual = [...(build?.pulls ?? []), ...(build === work ? [] : work.pulls)];
  const ranges = useRanges(actual, (pull) => groups.find((group) => group.pulls.some((one) => keyOf(one) === keyOf(pull)))?.kind, onError);
  const { pulls, said } = ranges;
  const groups = groupsOf(pulls, ranges.heldIn, now);
  const isFiltering = isOnlyDoubtful || words.trim() !== "";
  const shown = groups
    .map((group) => ({ ...group, pulls: group.pulls.filter((pull) => (!isOnlyDoubtful || isDoubtful(pull)) && isFound(pull, words.trim())) }))
    .filter((group) => group.pulls.length > 0);
  const hasRepo = new Set(pulls.map(({ repo }) => repo)).size > 1;

  useSteadyPlace(list, "li[data-key]");

  const toggle = (key: string) =>
    setOpen((before) => {
      const next = new Set(before);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  return (
    <>
      {isEnded && <p>PR の状態は、終えたときのもの。いまの状態は GitHub で確かめる</p>}
      {build && !isEnded && <ReachOfBuild build={build} ranges={ranges} onError={onError} />}
      <p className="hidden" role="status">{said && (said.row === null ? `進行中の ${said.from.size} 件を、${STEP_NAMES[said.reach]}までにした` : saidText(said))}</p>
      {pulls.length > 1 && (
        <div className="pull-tools">
          <Segments
            name="出す PR"
            options={[{ value: "all", text: `すべて ${pulls.length}` }, { value: "doubtful", text: `気になる点あり ${pulls.filter(isDoubtful).length}` }]}
            value={isOnlyDoubtful ? "doubtful" : "all"}
            onPick={(value) => setIsOnlyDoubtful(value === "doubtful")}
          />
          <input className="find" type="search" aria-label="題や番号で絞り込む" placeholder="題や番号で絞り込む" value={words} onChange={(event) => setWords(event.target.value)} />
        </div>
      )}
      <div ref={list} className="pull-list">
        {shown.length === 0 && <p className="muted">見つからない</p>}
        {shown.map((group, index) => {
          const isFoldable = group.kind === "earlier" && !isFiltering;
          const isShown = !isFoldable || (isOldOpen ?? groups.length === 1);
          const name = <><span className="name">{group.kind === "going" && isEnded ? "済んでいないもの" : GROUP_NAMES[group.kind]}</span> <span className="muted">{group.pulls.length} 件</span></>;
          return (
            <section key={group.kind}>
              <div className="pull-group">
                <h3>{isFoldable ? <button type="button" aria-expanded={isShown} onClick={() => setIsOldOpen(!isShown)}>{name}</button> : name}</h3>
                {index === 0 && isShown && HEADS}
              </div>
              {isShown && (
                <ul>
                  {group.pulls.map((pull) => (
                    <Row key={keyOf(pull)} pull={pull} kind={group.kind} questions={questions} hasRepo={hasRepo} isOpen={open.has(keyOf(pull))} isEnded={isEnded} now={now} all={build?.about.reach ?? null} ranges={ranges} onError={onError} onToggle={() => toggle(keyOf(pull))} />
                  ))}
                </ul>
              )}
            </section>
          );
        })}
      </div>
      <p className="pull-keys">
        {!isEnded && <span><i />自動で進む範囲</span>}
        {KEYS.map(([kind, text]) => <span key={kind}><MarkShape kind={kind} />{text}</span>)}
      </p>
    </>
  );
}
