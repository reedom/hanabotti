import type { Answer } from "./generated/Answer";
import type { Choice } from "./generated/Choice";
import type { Prompt } from "./generated/Prompt";
import type { Question } from "./generated/Question";
import type { Sending } from "./generated/Sending";
import type { Service } from "./generated/Service";

/** The address of the list of questions beside the page. */
export const ASKS = "#asks";

/** The service knows it by the same words, as `NONE_CHOSEN`. */
export const NONE_CHOSEN = "どれも選ばない";

/** What the user can choose from. When nothing of it is needed, that has to be an answer too. */
export const offered = ({ choices, is_multiple }: Prompt): Choice[] =>
  is_multiple && choices.length > 0 && !choices.some(({ label }) => label === NONE_CHOSEN) ? [...choices, { label: NONE_CHOSEN, detail: "" }] : choices;

/** The choices after a click on one of them. */
export function choose(chosen: string[], label: string, isChosen: boolean, isMultiple: boolean): string[] {
  if (!isMultiple || label === NONE_CHOSEN) return isChosen ? [label] : [];
  const others = chosen.filter((other) => other !== label && other !== NONE_CHOSEN);
  return isChosen ? [...others, label] : others;
}

/** The questions that led to this one, the nearest first. A question follows only earlier ones, so this ends. */
function origins(id: number, questions: Question[]): number[] {
  const origin = questions.find((question) => question.id === id)?.follows ?? null;
  return origin === null ? [] : [origin, ...origins(origin, questions)];
}

/** The questions that have a card. The others asked for the same action as one of these. */
export const cardsOf = (questions: Question[]) => questions.filter(({ shown_with }) => shown_with === null);

/** The questions that the card of `card` stands for, one of each work that waits. */
export const askedWith = (card: Question, questions: Question[]) => questions.filter(({ id, shown_with }) => id === card.id || shown_with === card.id);

/** `first` is a small thing to do that keeps work from going on. A `blocking` question has to be thought about. */
export type Lane = "first" | "blocking" | "other";

/** A card on the list. It keeps the lane that it had when it was placed, so that an answer moves nothing. */
export type Placed = { id: number; lane: Lane };

export const comesFirst = ({ state, action }: Question) => state === "open" && action !== null;

const laneOf = (question: Question): Lane => (comesFirst(question) ? "first" : question.is_blocking ? "blocking" : "other");

/** What the card says above its title. It goes by the lane, so that the line does not come or go under the pointer. */
export function blockedText({ blocks }: Question, lane: Lane): string | null {
  if (lane === "other") return null;
  // A login speaks for itself, and an older one may not say what waits for it.
  if (lane === "first") return blocks?.text ?? null;
  return blocks ? `作業が止まっています：${blocks.text}` : "作業が止まっています";
}

/** Puts what blocks work on top. Follow-ups go along with the question above them. */
function sorted(placed: Placed[], questions: Question[]): Placed[] {
  const groups: Placed[][] = [];
  for (const card of placed) {
    const above = groups.at(-1);
    if (above?.some(({ id }) => origins(card.id, questions).includes(id))) above.push(card);
    else groups.push([card]);
  }
  const isBlocking = (group: Placed[]) => group.some(({ lane }) => lane === "blocking");
  return [...groups.filter(isBlocking), ...groups.filter((group) => !isBlocking(group))].flat();
}

/**
 * The questions to show. Answered ones keep their place, so that no other button moves under the pointer.
 * A follow-up belongs below the question that it follows, or on top when that one is gone.
 * While the list is in sight, `pending` has the open questions whose right place would move a card. One that is on the
 * list already stays where it is until then.
 */
export function arrange(shown: Placed[], questions: Question[], isHidden: boolean): { current: Placed[]; pending: number[] } {
  const known = new Map(questions.map((question) => [question.id, question]));
  const listed = shown.filter(({ id }) => known.has(id));
  const isFree = isHidden || listed.length === 0;
  const kept = listed.map((card) => {
    const question = known.get(card.id);
    return isFree && question?.state === "open" ? { ...card, lane: laneOf(question) } : card;
  });
  const isKept = (id: number) => kept.some((card) => card.id === id);
  const firsts = kept.filter(({ lane }) => lane === "first");
  const others = kept.filter(({ lane }) => lane !== "first");
  const added = questions.filter(({ id, state }) => state === "open" && !isKept(id)).toSorted((left, right) => left.id - right.id);
  for (const question of added) {
    const card = { id: question.id, lane: laneOf(question) };
    const indexOf = (id: number) => others.findIndex((other) => other.id === id);
    const origin = origins(card.id, questions).find((origin) => indexOf(origin) !== -1);
    if (card.lane === "first") firsts.push(card);
    else if (question.follows === null) others.push(card);
    else if (origin === undefined) others.unshift(card);
    else {
      const start = indexOf(origin) + 1;
      const end = others.findIndex((other, at) => at >= start && !origins(other.id, questions).includes(origin));
      others.splice(end === -1 ? others.length : end, 0, card);
    }
  }
  const placed = [...firsts, ...(isFree ? sorted(others, questions) : others)];
  if (isFree) return { current: placed, pending: [] };
  const last = placed.findLastIndex(({ id }) => isKept(id));
  const waiting = placed.filter(({ id }, at) => at < last && !isKept(id)).map(({ id }) => id);
  const risen = others.flatMap(({ id }) => (questions.some((question) => question.id === id && comesFirst(question)) ? [id] : []));
  return { current: placed.filter(({ id }) => !waiting.includes(id)), pending: [...new Set([...waiting, ...risen])] };
}

/** When each question had ended that the user tidied away. One that opens again ends at another time. */
export type Tidied = Record<number, number>;

export function tidiedFrom(stored: string | null): Tidied {
  try {
    const tidied: unknown = JSON.parse(stored ?? "{}");
    return typeof tidied === "object" && tidied !== null ? (tidied as Tidied) : {};
  } catch {
    return {};
  }
}

/** `all` has the questions of the board. The others show nowhere any more, so nothing needs to be known about them. */
export function withTidied(tidied: Tidied, some: Question[], all: Question[]): Tidied {
  const next: Tidied = { ...tidied, ...Object.fromEntries(some.flatMap(({ id, ended_at }) => (ended_at === null ? [] : [[id, ended_at]]))) };
  return Object.fromEntries(Object.entries(next).filter(([id]) => all.some((question) => question.id === Number(id))));
}

/** What other pages have done. */
export type Elsewhere = {
  tidied: Tidied;
  /** When the user came back to this page last. 0 when they never left. */
  returnedAt: number;
  /** Whether the user answered the question on this page, or has begun to write there. */
  isKept: (question: Question) => boolean;
};

/** The cards that stay: all but those tidied on another page, and those answered there while this page was out of sight. */
export function remaining(shown: Placed[], questions: Question[], { tidied, returnedAt, isKept }: Elsewhere): Placed[] {
  return shown.filter(({ id }) => {
    const question = questions.find((question) => question.id === id);
    if (!question || question.state === "open" || question.ended_at === null) return true;
    if (tidied[id] === question.ended_at) return false;
    return question.answered_by !== "user" || question.ended_at > returnedAt || isKept(question);
  });
}

/**
 * What to show without the answered question `id`, and the question to go to: one that follows it, one that comes
 * first, the next one below, or the first one above. One that waits out of sight comes into sight for that. `isInScope`
 * tells which questions the list has now.
 */
export function without(id: number, shown: Placed[], questions: Question[], isInScope: (question: Question) => boolean): { shown: Placed[]; next: number | null } {
  const { current, pending } = arrange(shown, questions, false);
  const all = arrange(shown, questions, true).current;
  const waiting = new Set(questions.filter((question) => question.state === "open" && isInScope(question)).map((question) => question.id));
  const wanted =
    all.find((other) => waiting.has(other.id) && origins(other.id, questions).includes(id)) ??
    all.find((other) => waiting.has(other.id) && other.lane === "first" && other.id !== id);
  const placed = wanted !== undefined && pending.includes(wanted.id) ? all : current;
  const at = placed.findIndex((other) => other.id === id);
  const next = wanted ?? [...placed.slice(at + 1), ...placed.slice(0, Math.max(at, 0))].find((other) => waiting.has(other.id));
  return { shown: placed.filter((other) => other.id !== id), next: next?.id ?? null };
}

/** The steps of an action. A command stands between backticks, so that the user can copy exactly that. */
export function stepParts(steps: string): { text: string; isCommand: boolean }[] {
  return steps
    .split(/```\w*\n([\s\S]*?)```|`([^`\n]+)`/)
    .flatMap((text, at) => (text === undefined || text.trim() === "" ? [] : [{ text: text.trim(), isCommand: at % 3 !== 0 }]));
}

export type Part = { text: string; isHidden: boolean };

/** Characters that take no space or change the direction would make a command look like another one. */
export function visible(text: string): Part[] {
  const parts: Part[] = [];
  let last = 0;
  for (const match of text.matchAll(/[^\P{Cc}\n\t]|[\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}\u2800]|[^\P{Zs} \u3000]/gu)) {
    if (match.index > last) parts.push({ text: text.slice(last, match.index), isHidden: false });
    const code = match[0].codePointAt(0) ?? 0;
    parts.push({ text: `U+${code.toString(16).toUpperCase().padStart(4, "0")}`, isHidden: true });
    last = match.index + match[0].length;
  }
  if (last < text.length) parts.push({ text: text.slice(last), isHidden: false });
  return parts;
}

type KeyPress = { key: string; metaKey: boolean; isComposing: boolean; keyCode: number };

/** WebKit reports the Enter that confirms a conversion with the key code 229 only. */
export function isSubmit({ key, metaKey, isComposing, keyCode }: KeyPress): boolean {
  return key === "Enter" && metaKey && !isComposing && keyCode !== 229;
}

export const draftKey = (question: number, field: string) => `draft:${question}:${field}`;

function describe(question: Question, answer: Answer): string {
  if (answer === "allow") return "今回だけ許可した";
  if (answer === "arrived" || "send" in answer) {
    const state = question.sending?.state;
    if (question.draft?.ticket) {
      if (state === "sent") return "作った";
      if (state === "unknown") return "できたか分からない";
      return state === "approved" || state === "sending" ? "作っている" : "作れなかった";
    }
    if (state === "sent") return question.answered_by === "rule" ? "承認なしで送った" : "送った";
    if (state === "unknown") return "届いたか分からない";
    return state === "approved" || state === "sending" ? "送信中" : "送れなかった";
  }
  if ("deny" in answer) {
    const { reason } = answer.deny;
    const refusals: Partial<Record<Question["kind"], string>> = { permission: "許可しなかった", send: "送らなかった" };
    const what =
      question.sending?.state === "unknown"
        ? "届いたか分からないまま終わりにした"
        : (refusals[question.kind] ?? "選ばずに返した");
    return reason ? `${what}：${reason}` : what;
  }
  const pictures = question.pictures.length > 0 ? `画像 ${question.pictures.length} 枚` : "";
  const answers = answer.prompts.map(({ choices, text }) => [...choices, text, pictures].filter(Boolean).join("、"));
  const said = `${answers.join(" / ")} と回答`;
  const { moving } = question;
  if (!moving?.outcome) return said;
  const [done, refused] = moving.from === null ? ["加えた", "加えなかった"] : ["移した", "移さなかった"];
  return `${said}。${moving.outcome.is_moved ? done : `条件が合わず、${refused}`}`;
}

/** Null while the question is open. */
export function outcome(question: Question): string | null {
  if (question.state === "open") return null;
  if (question.answered_by === "service") return "済んだことを確かめて閉じた";
  if (question.answer === null) {
    return question.is_held ? "エージェントのタブで回答済みか、取り消された" : "答えが要らなくなった";
  }
  return `${describe(question, question.answer)}${question.answered_by === "agent" ? "（エージェントが記録）" : ""}`;
}

/** What the main button does. `open` answers and goes on. `offered` takes away the card that was answered to stay. `waiting` does that once the answer is through, and `due` now. */
export type GoOnState = "open" | "offered" | "waiting" | "due";

export function afterAnswer({ isBusy, isEnded, isWanted }: { isBusy: boolean; isEnded: boolean; isWanted: boolean }): GoOnState {
  if (isEnded) return isWanted ? "due" : "offered";
  if (!isBusy) return "open";
  return isWanted ? "waiting" : "offered";
}

/** Whether an approved draft may still come back. While everything is stopped, nobody has to wait for it. */
export const isOnItsWay = ({ state, sending }: Question, isStopped: boolean) => state !== "open" && !isStopped && (sending?.state === "approved" || sending?.state === "sending");

/** Why an approved draft is back. */
export function sendNote(sending: Sending | null, isTicket: boolean): string | null {
  if (sending?.state === "not_sent") return `${isTicket ? "作れなかった" : "送れなかった"}：${sending.error}`;
  if (sending?.state === "unknown" && isTicket) return "できたか分からない。もう一度作る前に、Linear を開いて確かめる";
  if (sending?.state === "unknown") return "届いたか分からない。もう一度送る前に、送り先を開いて確かめる";
  return null;
}

/** Slack notifies everyone in the channel or group. */
export const callsGroup = (text: string, service: Service) => service === "slack" && /<!(?!date\^)/.test(text);

/** The people that the text mentions. An ID that the user added has no name yet. */
export function notified(text: string, names: [string, string][], service: Service): string[] {
  if (service === "linear") {
    // Linear makes a mention of the link of a person.
    return [...new Set([...text.matchAll(/https:\/\/linear\.app\/[^/\s]+\/profiles\/([^\s/?#)\]>]+)/gi)].map(([, name]) => `@${name}`))];
  }
  if (service === "github") {
    return [...new Set([...text.matchAll(/(?<!\w)@[A-Za-z0-9][\w-]*(?:\/[\w-]+)?/g)].map(([name]) => name))];
  }
  const known = new Map(names);
  const ids = [...text.matchAll(/<@([^>|]+)/g)].flatMap(([, id]) => id ?? []);
  return [...new Set(ids)].map((id) => (known.has(id) ? `${known.get(id)}（${id}）` : id));
}
