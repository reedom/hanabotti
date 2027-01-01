import { describe, expect, test } from "vitest";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Task } from "./generated/Task";
import type { Thread } from "./generated/Thread";
import type { WorkCard } from "./generated/WorkCard";
import { keepPlaces, rangeOf, rowOf } from "./rows";

const task = (id: number, state: Task["state"], changes: Partial<Task> = {}) => ({ id, title: `作業 ${id}`, state, tickets: [], pulls: [], updated_at: id, ...changes }) as Task;
const thread = (id: number, turn: Thread["turn"]) => ({ id, title: `やり取り ${id}`, turn }) as Thread;
const pull = (number: number, isFailing: boolean, ticket: string | null = null) =>
  ({ repo: "acme/app", number, title: `PR ${number}`, state: "open", ticket, results: [], left: null, is_conflicting: false, checks: [{ state: isFailing ? "failed" : "passed" }] }) as unknown as PullCard;
const question = (id: number, work: number, isFirst = false) =>
  ({ id, work, state: "open", title: `質問 ${id}`, shown_with: null, is_blocking: isFirst, action: isFirst ? {} : null }) as Question;

type Parts = { tasks?: Task[]; threads?: Thread[]; pulls?: PullCard[]; isSilent?: boolean; goesOnAt?: number };
const card = (id: number, about: object, { tasks = [], threads = [], pulls = [], isSilent = false, goesOnAt }: Parts) =>
  ({ id, name: `仕事 ${id}`, pulls, session: { block: "b", is_unresponsive: isSilent, limit: goesOnAt === undefined ? null : { goes_on_at: goesOnAt, is_cancelled: false } }, about: { phase: "spec", project: null, tasks, threads, ...about } }) as unknown as WorkCard;

/** A project whose build has everything. */
const rowWith = (parts: Parts, questions: Question[] = []) => {
  const works = [card(1, { kind: "project" }, {}), card(2, { kind: "build", project: 1 }, parts)];
  return rowOf(works[0] as WorkCard, works, questions, []);
};

describe("いまの一言", () => {
  const all: Required<Omit<Parts, "goesOnAt">> = {
    tasks: [task(1, "running"), task(3, "running"), task(2, "running")],
    threads: [thread(1, "them"), thread(2, "me")],
    pulls: [pull(1, false), pull(2, true)],
    isSilent: false,
  };
  const said = (parts: Parts, questions: Question[] = []) => {
    const now = rowWith(parts, questions).now;
    return now && [now.label, now.text];
  };
  test("フォルダの確認待ちは、ほかの何よりも先に出す", () => {
    const works = [card(1, { kind: "project" }, {}), card(2, { kind: "build", project: 1 }, { ...all, isSilent: true })] as [WorkCard, WorkCard];
    works[1].session = { ...works[1].session, trust_folder: "/w/app" } as WorkCard["session"];
    const { now, rank } = rowOf(works[0], works, [question(9, 2, false)], []);
    expect([now?.label, now?.text, now?.tone, rank]).toEqual(["フォルダの確認", "/w/app を信頼するかを、実装のエージェントのタブで選ぶ", "wait", 1]);
    expect(rowOf(works[0], works, [], [], false, "tmux").now?.text).toBe("/w/app を信頼するかを、「tmux で開く」を押し、実装のエージェントのタブで選ぶ");
  });
  test("起動できないときは、理由を出す", () => {
    const works = [card(1, { kind: "project" }, {}), card(2, { kind: "build", project: 1 }, { ...all, isSilent: true })] as [WorkCard, WorkCard];
    works[1].session = { ...works[1].session, start_trouble: "ワークスペースを用意できませんでした" } as WorkCard["session"];
    expect(rowOf(works[0], works, [], []).now?.text).toBe("実装のエージェントを起動できない: ワークスペースを用意できませんでした");
  });
  test("対応の要るものから順に、最初の 1 つを出す", () => {
    const questions = [question(5, 2), question(4, 1), question(9, 2, true)];
    expect(said({ ...all, isSilent: true }, questions)).toEqual(["", "実装のエージェントが反応していない"]);
    expect(said(all, questions)).toEqual(["先に対応", "質問 9"]);
    expect(said(all, questions.slice(0, 2))).toEqual(["回答待ち", "質問 4"]);
    expect(said(all)).toEqual(["返信", "やり取り 2"]);
    expect(said({ ...all, threads: [thread(1, "them")] })).toEqual(["CI 失敗", "PR 2"]);
    const calm = { ...all, threads: [thread(1, "them")], pulls: [pull(1, false)] };
    expect(said(calm)).toEqual(["進行", "作業 3　ほか 2 件"]);
    expect(said({ ...calm, tasks: [task(1, "running")] })).toEqual(["進行", "作業 1"]);
    expect(said({ ...calm, tasks: [] })).toEqual(["返信を待っている", "やり取り 1"]);
    expect(said({ pulls: [pull(1, false)] })).toEqual(["", "PR 1 件のマージを待っている"]);
    const made = { ...pull(1, false), done: "pull", left: ["merge"] } as PullCard;
    expect(said({ pulls: [made], threads: [thread(1, "them")] })).toEqual(["", "PR 1 件が、PR 作成までで止まっている。まだしていないこと: マージ"]);
    expect(said({ pulls: [made, pull(2, false)] })).toEqual(["", "PR 1 件のマージを待っている"]);
    expect(said({ tasks: [task(1, "stopped")] })).toBeNull();
  });
  test("上限で待っていることは、オーナーの番の後、ほかの進み具合より先に出す", () => {
    const limited = { ...all, goesOnAt: new Date(2020, 0, 2, 15, 50).getTime() };
    expect(said(limited, [question(4, 1)])).toEqual(["回答待ち", "質問 4"]);
    expect(said({ ...limited, threads: [] })).toEqual(["", "実装のエージェントが Claude の上限で待っている（2020/1/2 15:50 に続ける予定）"]);
    expect(rowWith({ ...limited, threads: [], pulls: [] })).toMatchObject({ rank: 3, now: { tone: null } });
  });
  test("答えた質問と、ほかの仕事の質問は出さない", () => {
    expect(said({}, [{ ...question(1, 1), state: "answered" }, question(2, 3)])).toBeNull();
  });
});

test("先に対応、オーナーの番、CI の失敗、そのほかの順に並ぶ", () => {
  expect(rowWith({ pulls: [pull(1, true)] }, [question(1, 2, true)]).rank).toBe(0);
  expect(rowWith({ pulls: [pull(1, true)] }, [question(1, 2)]).rank).toBe(1);
  expect(rowWith({ threads: [thread(1, "me")] }).rank).toBe(1);
  expect(rowWith({ isSilent: true }).rank).toBe(1);
  expect(rowWith({ pulls: [pull(1, true)] }).rank).toBe(2);
  expect(rowWith({ tasks: [task(1, "running")] }).rank).toBe(3);
});

test("件数には、実装の分も含める", () => {
  const works = [card(1, { kind: "project" }, { tasks: [task(1, "running")], threads: [thread(1, "me")] }), card(2, { kind: "build", project: 1 }, { tasks: [task(2, "running"), task(3, "stopped"), task(4, "done")], pulls: [pull(1, true)] })];
  const { phase, replies, waiting, failing, running, stopped } = rowOf(works[0] as WorkCard, works, [question(1, 1), question(2, 2)], []);
  expect([phase, replies, waiting, failing, running, stopped]).toEqual(["仕様検討", 1, 2, 1, 2, 1]);
});

test("範囲は、新しく始まる実装の範囲と違うときだけ目立たせる", () => {
  const of = (reach: string | null, first: "qa" | "dev" | null) => rangeOf(card(1, { kind: "project", range: reach && { reach, has_started: false } }, {}), first);
  expect(of("qa", "qa")).toEqual({ text: "QA まで", isOwn: false });
  expect(of("qa", "dev")).toEqual({ text: "QA まで", isOwn: true });
  expect(of("pull", "qa")).toEqual({ text: "PR 作成まで", isOwn: true });
  expect(of("pull", null)?.isOwn).toBe(false);
  expect(of(null, "qa")).toBeNull();
});

test("案件と実装が同じ依頼を出していれば、1 件と数える", () => {
  expect(rowWith({}, [question(1, 1, true), { ...question(2, 2, true), shown_with: 1 }]).waiting).toBe(1);
  expect(rowWith({}, [question(1, 9, true), { ...question(2, 2, true), shown_with: 1 }]).waiting).toBe(1);
});

test("CI の失敗は、同じチケットの進行中の作業と 1 行にまとめて、先に出す", () => {
  const tasks = [task(1, "running"), task(2, "running", { tickets: ["DEMO-2"] }), task(3, "stopped", { tickets: ["DEMO-3"] })];
  const pulls = [pull(1, true, "DEMO-2"), pull(2, true, "DEMO-2"), pull(3, true, "DEMO-3"), pull(4, true), pull(5, false)];
  expect(rowWith({ tasks, pulls }).tasks.map(({ title, isFailing }) => [title, isFailing])).toEqual([
    ["作業 2", true],
    ["PR 3", true],
    ["PR 4", true],
    ["作業 1", false],
  ]);
});

test("CI の失敗は、チケットよりも、その PR に入った作業の行に出す", () => {
  const tasks = [task(1, "running", { tickets: ["DEMO-2"] }), task(2, "running", { pulls: ["acme/app#1"] })];
  const [first] = rowWith({ tasks, pulls: [pull(1, true, "DEMO-2")] }).tasks;
  expect([first?.title, first?.isFailing]).toEqual(["作業 2", true]);
});

test("見ている間は、並びも、終わった作業への移動も待つ", () => {
  const placed = { projects: [1, 2, 3], singles: [4, 5], finished: [] };
  const wanted = { projects: [3, 6, 1], singles: [5], finished: [4] };
  expect(keepPlaces(placed, wanted)).toEqual({ projects: [1, 3, 6], singles: [4, 5], finished: [] });
});

test("読んでいない返事は、その案件の行だけに出る", () => {
  const works = [{ id: 1, about: { kind: "project", phase: "build", tasks: [], threads: [] }, pulls: [], session: null }] as unknown as WorkCard[];
  const counts = (work: number) => rowOf(works[0] as WorkCard, works, [], [{ work, count: 2 }]).unseen;
  expect([counts(1), counts(2)]).toEqual([2, 0]);
});
