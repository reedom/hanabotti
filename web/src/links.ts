import type { PullKey } from "./generated/PullKey";
import type { Question } from "./generated/Question";
import type { WorkCard } from "./generated/WorkCard";
import { linearUrl, pullUrl } from "./labels";

/** What tells a number in a text from any other one. */
export type Known = {
  works: WorkCard[];
  workspace: string | null;
  /** Letters like DEMO, from the tickets that hanabotti knows. Others may be names like UTF-8. */
  teams: Set<string>;
  pulls: PullKey[];
  /** Those of the work that the text is about. */
  home: PullKey[];
  /** Where each question shows that has a card. */
  questions: Map<number, string>;
};

/** `isHere` is one to a card of hanabotti, which opens where the user is. */
export type Link = { url: string; name: string; isNumber: boolean; isHere?: boolean };

/** The card beside every page. */
export const besideThePage = (questions: Pick<Question, "id">[]) => questions.map(({ id }): [number, string] => [id, `#question-${id}`]);

export function knownIn(works: WorkCard[], workspace: string | null, questions: [number, string][] = []): Known {
  const pulls = works.flatMap((work) => work.pulls);
  const tickets = [
    ...works.flatMap(({ about }) => [...about.tickets, ...about.ticket_copies.map(({ key }) => key)]),
    ...pulls.flatMap(({ ticket }) => ticket ?? []),
  ];
  return { works, workspace, teams: new Set(tickets.map((key) => key.replace(/-\d+$/, ""))), pulls, home: [], questions: new Map(questions) };
}

/** A project and its build are about the same pull requests. */
export function knownAbout(known: Known, work: number): Known {
  const project = known.works.find(({ id }) => id === work)?.about.project ?? work;
  return { ...known, home: known.works.filter(({ id, about }) => id === project || about.project === project).flatMap(({ pulls }) => pulls) };
}

const SITES = [
  ["slack.com", "Slack"],
  ["github.com", "GitHub"],
  ["linear.app", "Linear"],
] as const;

/** The number in the address of a ticket, a pull request or an issue, or of a comment on one. */
export function numberOf(url: string): { number: string; repo: string | null; isComment: boolean } | null {
  const ticket = /^https:\/\/linear\.app\/[^/?#]+\/issue\/([A-Z][A-Z0-9]*-\d+)(?:\/[^/?#]*)?(#comment-[\w-]+)?$/.exec(url);
  if (ticket?.[1]) return { number: ticket[1], repo: null, isComment: ticket[2] !== undefined };
  const pull = /^https:\/\/github\.com\/([\w-]+\/[\w.-]+)\/(?:pull|issues)\/(\d+)\/?(?:(?:files|changes)?(#(?:issuecomment-|discussion_r|pullrequestreview-|r)\d+))?$/.exec(url);
  if (pull?.[1] && pull[2]) return { number: pull[2], repo: pull[1], isComment: pull[3] !== undefined };
  return null;
}

function linkTo(url: string): Link {
  const found = numberOf(url);
  if (found) {
    const name = found.repo === null ? found.number : `${found.repo.split("/")[1]} #${found.number}`;
    return { url, name: found.isComment ? `${name} のコメント` : name, isNumber: true };
  }
  const { hostname } = new URL(url);
  // The port and the path tell which page it is.
  if (isLocal(hostname)) return { url, name: url, isNumber: false };
  const name = SITES.find(([host]) => hostname === host || hostname.endsWith(`.${host}`))?.[1] ?? hostname;
  return { url, name, isNumber: false };
}

/** Any address with https, and one with http on this computer. The host of the latter must end where it seems to. */
export const ADDRESS =
  /(https:\/\/[\w!#$%&*+,\-./:;=?@[\\\]^`{|}~]*[\w#$%&*+\-/=@[\\\]^`{|}~]|http:\/\/(?:(?:[a-z0-9-]+\.)*localhost|127\.0\.0\.1|\[::1\])(?::\d+)?(?![\w@%-]|[.:][\w@])(?:[/?#][\w!#$%&*+,\-./:;=?@[\\\]^`{|}~]*[\w#$%&*+\-/=@[\\\]^`{|}~]|\/)?)/;

const isLocal = (hostname: string) => /^(?:(?:.+\.)?localhost|127\.0\.0\.1|\[::1\])$/.test(hostname);

/** A ticket, or a number after "owner/name", after one word, or alone. Not inside of a longer name or path. */
const NUMBER =
  /(?<![\w./#@&-])(?:(?<ticket>[A-Z][A-Z0-9]*-[1-9]\d*)|(?:(?<repo>[A-Za-z0-9][A-Za-z0-9-]*\/[\w.-]+)|(?<word>\w[\w.-]*))?(?<space> ?)#(?<number>[1-9]\d*))(?![\w-]|\.\w)/g;

const MEANS_PULL = /^(?:prs?|request|issues?)$/i;

/** hanabotti has numbers of its own, and a color may look like a number. */
const MEANS_OTHER = /(?:仕事|作業|質問|記録|コメント|手順|色|colou?r|background|fill|stroke|border)[\s:：はを='"]*$/i;

function urlOf(repo: string, number: number, known: Known): string {
  const isPull = known.pulls.some((pull) => pull.repo === repo && pull.number === number);
  // GitHub sends a pull request on to its own page.
  return isPull ? pullUrl({ repo, number }) : `https://github.com/${repo}/issues/${number}`;
}

function only<T>(values: T[]): T | null {
  const [first, ...others] = new Set(values);
  return first !== undefined && others.length === 0 ? first : null;
}

/** Null when it is not certain what the number means. */
function resolve(match: RegExpExecArray, known: Known): string | null {
  const { ticket, repo, word, space, number: digits } = match.groups ?? {};
  if (ticket) return known.teams.has(ticket.replace(/-\d+$/, "")) ? linearUrl(ticket, known.workspace) : null;
  const number = Number(digits);
  const repos = known.pulls.map((pull) => pull.repo);
  if (repo) return !space || repos.includes(repo) ? urlOf(repo, number, known) : null;
  if (word) {
    const named = repos.filter((one) => one.split("/")[1] === word);
    if (named.length > 0) {
      const one = only(named);
      return one && urlOf(one, number, known);
    }
    if (!space || !MEANS_PULL.test(word)) return null;
  } else {
    if (MEANS_OTHER.test(match.input.slice(0, match.index))) return null;
    if (/^(?:\d{6}|\d{8})$/.test(digits ?? "") && !known.home.some((pull) => pull.number === number)) return null;
  }
  const home = only(known.home.map((pull) => pull.repo)) ?? only(known.home.filter((pull) => pull.number === number).map((pull) => pull.repo));
  return home && urlOf(home, number, known);
}

function withNumbers(text: string, known: Known): (string | Link)[] {
  const parts: (string | Link)[] = [];
  let end = 0;
  for (const match of text.matchAll(NUMBER)) {
    const url = resolve(match, known);
    if (url === null) continue;
    // The space before a number alone belongs to the text, and so do words like "pull request".
    const name = match[0].replace(/^(?:(?:request|issues?) | )/i, "");
    const start = match.index + match[0].length - name.length;
    parts.push(text.slice(end, start), { url, name, isNumber: true });
    end = start + name.length;
  }
  return [...parts, text.slice(end)];
}

/** Not a count like "質問 3 件". */
const QUESTION = /質問[ \u3000]?#?([1-9]\d*)(?![\d\w-]|\.\d|[ \u3000]?(?:件|個|つ|枚|回|人|分|点|種類|日|時間|番目))/g;

/** Splits off the questions that have a card. */
function withQuestions(text: string, known: Known): (string | Link)[] {
  const parts: (string | Link)[] = [];
  let end = 0;
  for (const match of text.matchAll(QUESTION)) {
    const url = known.questions.get(Number(match[1]));
    if (url === undefined) continue;
    parts.push(text.slice(end, match.index), { url, name: match[0], isNumber: true, isHere: true });
    end = match.index + match[0].length;
  }
  return [...parts, text.slice(end)];
}

/** The text with links for its addresses, most of which are too long to read, and for the numbers that mean one thing only. */
export function withLinks(text: string, known: Known): (string | Link)[] {
  return text
    .split(ADDRESS)
    // Every other part is an address.
    .flatMap((part, at) => (at % 2 === 1 && URL.canParse(part) ? [linkTo(part)] : withQuestions(part, known)))
    .flatMap((part) => (typeof part === "string" ? withNumbers(part, known) : [part]))
    .filter((part) => part !== "");
}

/** The tickets, pull requests and questions in some texts, each of them once. */
export function numbersIn(texts: string[], known: Known): Link[] {
  const links = texts.flatMap((text) => withLinks(text, known)).filter((part) => typeof part !== "string").filter(({ isNumber }) => isNumber);
  return [...new Map(links.toReversed().map((link) => [link.url, link])).values()].toReversed();
}

/** Splits the name of a place around the number that `url` opens. Null when the number is not in it. */
export function aroundNumber(place: string, url: string): [string, string, string] | null {
  const found = numberOf(url);
  if (!found) return null;
  const number = found.repo === null ? found.number : `${found.repo}#${found.number}`;
  const start = place.indexOf(number);
  if (start < 0 || /^\d/.test(place.slice(start + number.length))) return null;
  return [place.slice(0, start), number, place.slice(start + number.length)];
}
