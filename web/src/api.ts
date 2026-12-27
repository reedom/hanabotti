import { useEffect, useRef, useState } from "react";
import { isAwake, listen } from "./events";
import type { BoardBody } from "./generated/BoardBody";
import type { Conversation } from "./generated/Conversation";
import type { Explained } from "./generated/Explained";
import type { Found } from "./generated/Found";
import type { RecordsBody } from "./generated/RecordsBody";
import type { Shown } from "./generated/Shown";
import type { StateBody } from "./generated/StateBody";
import type { Topic } from "./generated/Topic";
import type { Times } from "./generated/Times";
import { searchFor, type Wanted } from "./search";
import { queryOf, type TopicAt } from "./topics";

export type Board = { body: BoardBody | null; isConnected: boolean };

/** Loads the board again whenever the service reports a change. */
export function useBoard(): Board {
  const [board, setBoard] = useState<Board>({ body: null, isConnected: true });
  useEffect(() => {
    let latest = 0;
    // What fails out of sight says nothing about the connection that the page makes when the user comes back.
    const lose = () => isAwake() && setBoard(({ body }) => ({ body, isConnected: false }));
    const load = async () => {
      const request = ++latest;
      try {
        const response = await fetch("/api/board");
        if (!response.ok) throw new Error(await response.text());
        const body: BoardBody = await response.json();
        // A slower answer to an earlier request must not replace a newer one.
        if (request === latest) setBoard({ body, isConnected: true });
      } catch {
        if (request === latest) lose();
      }
    };
    let stop = listen(load, lose);
    // The browser may close the stream of a page that it keeps for the way back.
    const resume = ({ persisted }: PageTransitionEvent) => {
      if (!persisted) return;
      stop();
      stop = listen(load, lose);
    };
    addEventListener("pageshow", resume);
    // Keeps the relative times current.
    const timer = setInterval(() => isAwake() && load(), 60_000);
    return () => {
      stop();
      removeEventListener("pageshow", resume);
      clearInterval(timer);
    };
  }, []);
  return board;
}

/** The question, lesson or reply of a document, which may be too old for the board. Null asks for nothing. Loads again with each new board. */
export function useExplained(address: string | null, board: BoardBody | null): { explained: Explained | null; reason: string | null } {
  const [found, setFound] = useState<{ explained: Explained | null; reason: string | null }>({ explained: null, reason: null });
  useEffect(() => {
    if (address === null) return;
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(address, { signal: aborter.signal });
        if (response.ok) setFound({ explained: await response.json(), reason: null });
        else setFound({ explained: null, reason: await response.text() });
      } catch {
        // The board says that the service is gone. What shows stays.
      }
    };
    load();
    return () => aborter.abort();
  }, [address, board]);
  return found;
}

/** Does not follow the board, so that no row moves while the user reads. The earlier result shows until the next one comes. */
export function useFound(wanted: Wanted, limit: number): { found: Found | null; hasFailed: boolean } {
  const [found, setFound] = useState<Found | null>(null);
  const [hasFailed, setHasFailed] = useState(false);
  const search = searchFor(wanted);
  const isEmpty = wanted.words.trim() === "";
  useEffect(() => {
    if (isEmpty) return;
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(`/api/search?${search}&limit=${limit}`, { signal: aborter.signal });
        if (!response.ok) throw new Error(await response.text());
        setFound(await response.json());
        setHasFailed(false);
      } catch {
        if (!aborter.signal.aborted) setHasFailed(true);
      }
    };
    load();
    return () => aborter.abort();
  }, [search, limit, isEmpty]);
  return { found, hasFailed };
}

/** What a project that has ended keeps. Loads again with each new board. */
export function useRecords(work: number, board: BoardBody | null): { records: RecordsBody | null; reason: string | null } {
  const [found, setFound] = useState<{ records: RecordsBody | null; reason: string | null }>({ records: null, reason: null });
  useEffect(() => {
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(`/api/records?work=${work}`, { signal: aborter.signal });
        if (response.ok) setFound({ records: await response.json(), reason: null });
        else setFound({ records: null, reason: await response.text() });
      } catch {
        // The board says that the service is gone. What shows stays.
      }
    };
    load();
    return () => aborter.abort();
  }, [work, board]);
  return found;
}

/** When the tasks and pull requests of a work changed. Null asks for nothing. Loads again with each new board. */
export function useTimes(work: number | null, board: BoardBody): { times: Times | null; reason: string | null } {
  const [found, setFound] = useState<{ work: number; times: Times | null; reason: string | null } | null>(null);
  useEffect(() => {
    if (work === null) return;
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(`/api/times?work=${work}`, { signal: aborter.signal });
        if (response.ok) setFound({ work, times: await response.json(), reason: null });
        else setFound({ work, times: null, reason: await response.text() });
      } catch {
        // The board says that the service is gone. What shows stays.
      }
    };
    load();
    return () => aborter.abort();
  }, [work, board]);
  return found?.work === work ? found : { times: null, reason: null };
}

/** The latest talks come with the board. Once the user asks for older ones, all that show are read again with each new board. */
export function useTalks<T>(kind: "told" | "posted", work: number, latest: T[], idOf: (one: T) => number, board: BoardBody | null): { shown: T[]; readOlder: () => void; hasFailed: boolean } {
  const [loaded, setLoaded] = useState<T[] | null>(null);
  const [hasFailed, setHasFailed] = useState(false);
  const [round, setRound] = useState(0);
  const isOlderWanted = useRef(false);
  const shown = loaded ?? latest;
  useEffect(() => {
    const last = shown.at(-1);
    if (last === undefined || (loaded === null && !isOlderWanted.current)) return;
    const aborter = new AbortController();
    const load = async () => {
      try {
        const query = new URLSearchParams({ work: `${work}`, from: `${idOf(last)}`, older: `${isOlderWanted.current}` });
        const response = await fetch(`/api/${kind}?${query}`, { signal: aborter.signal });
        if (!response.ok) throw new Error(await response.text());
        setLoaded(await response.json());
        isOlderWanted.current = false;
        setHasFailed(false);
      } catch {
        // The next board tries again.
        if (!aborter.signal.aborted) setHasFailed(isOlderWanted.current);
      }
    };
    load();
    return () => aborter.abort();
  }, [board, round]);
  const readOlder = () => {
    isOlderWanted.current = true;
    setRound((round) => round + 1);
  };
  return { shown, readOlder, hasFailed };
}

/**
 * What the user and an agent wrote. Loads while it shows, again with each new board. What was loaded once stays: a page
 * that ends at the latest ones would lose its first ones when others arrive, and move under the eyes of the user.
 * `wanted` is the time of one that has to be there.
 */
export function useConversation(work: number | null, at: TopicAt, isShown: boolean, board: BoardBody | null, wanted: number | null): { conversation: Conversation | null; readOlder: () => void; reload: () => void; hasFailed: boolean; /** There is no such thread any more. */ isGone: boolean } {
  const [isGone, setIsGone] = useState(false);
  const [conversation, setConversation] = useState<Conversation | null>(null);
  const [hasFailed, setHasFailed] = useState(false);
  const [round, setRound] = useState(0);
  const isOlderWanted = useRef(false);
  /** The last `wanted` that was loaded, also when there is none of that time. */
  const reached = useRef<number | null>(null);
  const from = conversation?.said[0]?.created_at;
  useEffect(() => {
    if (work === null || !isShown) return;
    const aborter = new AbortController();
    const load = async () => {
      try {
        const isBefore = wanted !== null && wanted !== reached.current && (from === undefined || wanted < from);
        const start = isBefore ? wanted : from;
        const query = new URLSearchParams({ work: `${work}`, ...queryOf(at), older: `${isOlderWanted.current && !isBefore}`, ...(start !== undefined && { from: `${start}` }) });
        const response = await fetch(`/api/conversation?${query}`, { signal: aborter.signal });
        if (response.status === 404) return setIsGone(true);
        if (!response.ok) throw new Error(await response.text());
        setConversation(await response.json());
        reached.current = wanted;
        isOlderWanted.current = false;
        setHasFailed(false);
      } catch {
        // The next board tries again.
        if (!aborter.signal.aborted) setHasFailed(from === undefined || isOlderWanted.current);
      }
    };
    load();
    return () => aborter.abort();
  }, [work, JSON.stringify(at), isShown, board, round, wanted]);
  const reload = () => setRound((round) => round + 1);
  const readOlder = () => {
    isOlderWanted.current = true;
    reload();
  };
  return { conversation, readOlder, reload, hasFailed, isGone };
}

/** All of a thread from its start. Fails rather than leave something out. */
export async function loadWhole(work: number, topic: number): Promise<Conversation> {
  const response = await fetch(`/api/conversation?${new URLSearchParams({ work: `${work}`, topic: `${topic}`, older: "false", from: "0" })}`);
  if (!response.ok) throw new Error(await response.text());
  const conversation: Conversation = await response.json();
  if (conversation.left > 0) throw new Error("a part of the thread is missing");
  return conversation;
}

/** The threads with one agent, the one with the latest word first. Null until they have come since the list shows. */
export function useTopics(work: number | null, isShown: boolean, board: BoardBody | null): { topics: Topic[] | null; hasFailed: boolean; reload: () => void } {
  const [topics, setTopics] = useState<Topic[] | null>(null);
  const [round, setRound] = useState(0);
  const [hasFailed, setHasFailed] = useState(false);
  useEffect(() => {
    if (work === null || !isShown) return setTopics(null);
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(`/api/topics?work=${work}`, { signal: aborter.signal });
        if (!response.ok) throw new Error(await response.text());
        setTopics(await response.json());
        setHasFailed(false);
      } catch {
        // The next board tries again.
        if (!aborter.signal.aborted) setHasFailed(true);
      }
    };
    load();
    return () => aborter.abort();
  }, [work, isShown, board, round]);
  return { topics, hasFailed, reload: () => setRound((round) => round + 1) };
}

/** The messages of all services, with the newest `limit` of each list that keeps growing. Loads again with each new board, which comes with every change. */
export function useInbox(board: BoardBody | null, hasDone: boolean, limit: number): { inbox: StateBody | null; reload: () => void } {
  const [inbox, setInbox] = useState<StateBody | null>(null);
  const [round, setRound] = useState(0);
  useEffect(() => {
    const aborter = new AbortController();
    const load = async () => {
      try {
        const response = await fetch(`/api/state?done=${hasDone ? 1 : 0}&limit=${limit}`, { signal: aborter.signal });
        if (response.ok) setInbox(await response.json());
      } catch {
        // The board says that the service is gone. What shows stays.
      }
    };
    load();
    return () => aborter.abort();
  }, [board, hasDone, limit, round]);
  return { inbox, reload: () => setRound((round) => round + 1) };
}

/** Something the user has to do. It is no failure. */
export type Hint = { hint: string; command?: string };
/** A text is the reason of a failure. */
export type Report = string | Hint | null;
export type OnReport = (report: Report) => void;

export const openItem = (key: string) => open("/api/open", { key });
/** Returns the reason when that fails. */
export const finishItem = (key: string) => post("/api/done", { key });

/** Returns the reason when that fails. */
export const markRead = (lesson: number) => post("/api/lessons/read", { lesson });

/** Brings the agent's tab to the front. */
export const focusAgent = (work: number) => open("/api/focus", { work });

async function open(path: string, body: object): Promise<Report> {
  const answer = await request(path, body);
  if (typeof answer === "string") return answer;
  return hintOf(await answer.json());
}

/** What is left for the user to do before they see the tab. */
export function hintOf(shown: Shown): Hint | null {
  switch (shown.kind) {
    case "front":
      return null;
    case "select":
      return selectSession(shown.group);
    case "behind":
      return { hint: "tmux でエージェントのタブを選んだ。tmux を開いているアプリは前に出ないので、自分で切り替える" };
    case "attach":
      return { hint: "tmux を開いているアプリが無い。ターミナルで次の命令を実行すると、エージェントのタブが開く", command: shown.command };
  }
}

/** Only Rex has sessions that the user may have to select. */
export const selectSession = (name: string): Hint => ({
  hint: `Rex で session「${name}」を開く。Rex の設定（General）で Remote Control を有効にすると、自動で切り替わる`,
});

async function post(path: string, body: object): Promise<string | null> {
  const answer = await request(path, body);
  return typeof answer === "string" ? answer : null;
}

/** Returns the reason when that fails. */
async function request(path: string, body: object): Promise<Response | string> {
  try {
    const response = await fetch(path, {
      method: "POST",
      headers: { "content-type": "application/json", "x-hanabotti": "1" },
      body: JSON.stringify(body),
    });
    return response.ok ? response : await response.text();
  } catch {
    return "hanabotti に接続できていない";
  }
}

/** `last` is the latest one that the page shows. Returns the reason when that fails. */
export const markRepliesSeen = (topic: number, last: number) => post("/api/replies/seen", { topic, last });

/** The numbers are the last ones that the page shows. Something later brings the thread back. */
export const shelveTopic = (topic: number, instruction: number, reply: number) => post("/api/topics/shelve", { topic, instruction, reply });

export const unshelveTopic = (topic: number) => post("/api/topics/unshelve", { topic });

/** The user does something in this window. */
export const tellPresent = () => post("/api/present", {});

export const markAwayRead = (away: number) => post("/api/away/read", { away });
