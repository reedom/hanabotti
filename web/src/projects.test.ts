import { describe, expect, test } from "vitest";
import type { PullCard } from "./generated/PullCard";
import type { Question } from "./generated/Question";
import type { Task } from "./generated/Task";
import type { Thread } from "./generated/Thread";
import type { Ticket } from "./generated/Ticket";
import type { Told } from "./generated/Told";
import type { WorkCard } from "./generated/WorkCard";
import { byState, changedOn, dueLabel, dueOf, unheardOf, inTurnOrder, parentOf, projectId, readState, senderOf, splitTitle, tasksWithoutTicket, ticketGroups } from "./projects";

const NOW = new Date(2026, 11, 23, 15, 0).getTime();
const HOUR = 3_600_000;

const task = (id: number, state: Task["state"], updated_at = NOW): Task => ({ id, title: `task ${id}`, note: "", state, after: [], tickets: [], pulls: [], question: null, waits: [], is_released: false, reach: null, paths: [], ahead: null, is_called: false, updated_at });

const thread = (id: number, turn: Thread["turn"], due: string | null): Thread => ({
  id,
  title: `thread ${id}`,
  turn,
  next: "",
  due,
  place: "#support",
  link: "https://acme.slack.com/x",
  updated_at: id,
  waiting_since: null,
  heard_by: "hanabotti",
});

describe("byState", () => {
  test("終わった作業は今日のものだけを出し、空の状態は出さない", () => {
    const groups = byState([task(1, "done", NOW - 16 * HOUR), task(2, "done"), task(3, "running"), task(4, "waiting")], NOW);
    expect(groups.map(({ name, tasks }) => [name, tasks.map(({ id }) => id)])).toEqual([
      ["回答待ち", [4]],
      ["進んでいる", [3]],
      ["今日終わった", [2]],
    ]);
  });
});

test("やり取りは、あなたの番、相手の番、終わったものの順。同じ番なら期限の近い順", () => {
  const threads = [thread(1, "done", null), thread(2, "them", null), thread(3, "them", "2026-12-24"), thread(4, "me", null)];
  expect(inTurnOrder(threads).map(({ id }) => id)).toEqual([4, 3, 2, 1]);
});

test.each([
  ["2026-12-22", { text: "期限 12/22 を過ぎた", tone: "bad" }],
  ["2026-12-23", { text: "期限 今日", tone: "bad" }],
  ["2027-01-05", { text: "期限 1/5", tone: "quiet" }],
])("期限 %s", (due, label) => {
  expect(dueLabel(due, NOW)).toEqual(label);
});

test("hanabotti が読まない所の返事を待つ間は、そのことを書く", () => {
  const waiting = thread(1, "them", "2027-01-05");
  expect(unheardOf(waiting)).toBeNull();
  expect(unheardOf({ ...waiting, heard_by: "agent" })).toBe("返事が来ても hanabotti には分からない。平日に 1 回、エージェントが見に行く");
  expect(unheardOf({ ...waiting, heard_by: "nobody" })).toBe("返事が来ても hanabotti には分からない");
  expect(unheardOf({ ...waiting, turn: "done", heard_by: "nobody" })).toBeNull();
});

test("相手の番では、日付は見直す日で、目立たせない", () => {
  expect(dueOf(thread(1, "them", "2026-12-22"), NOW)).toEqual({ text: "見直す日 12/22 を過ぎた", tone: "quiet" });
  expect(dueOf(thread(1, "me", "2026-12-22"), NOW)).toEqual({ text: "期限 12/22 を過ぎた", tone: "bad" });
  expect(dueOf(thread(1, "done", "2026-12-22"), NOW)).toBeNull();
});

test.each([
  ["/", null],
  ["/projects/12", 12],
  ["/projects/x", null],
])("%s が開く案件", (path, id) => {
  expect(projectId(path)).toBe(id);
});

test("送り主を、仕事と役割で示す", () => {
  expect(senderOf({ work: 7, name: "書き出し", role: "project" })).toBe("「書き出し」の案件のエージェント（仕事 7）");
  expect(senderOf({ work: 9, name: "Concierge", role: "concierge" })).toBe("総合コンシェルジュ");
  expect(senderOf(null)).toBe("送り主の記録なし");
});

const ticket = (key: string, state: string, state_type: string, state_progress = 500): Ticket => ({
  key, title: key, state, state_type, state_progress, assignee: null, parent: null, parent_title: null, url: `https://linear.app/x/issue/${key}`, updated_at: "2026-12-20T01:00:00.000Z",
});

const pull = (number: number, ticket: string | null): PullCard => ({
  repo: "acme/app", number, ticket, title: "", state: "open", checks: [], is_conflicting: false, review: null, doing: "", doing_at: null, needs_user: false,
  reach: "qa", last: "qa", last_reason: null, allowed_paths: [], done: "pull", results: [], merge_block: null, is_without_ci: false, explained_at: null, reach_by: "work", after: [], wake_at: null, checked_at: NOW, left: null, ended_at: null, added: 0, head: null,
});

describe("チケットの行", () => {
  test("題の先頭の括弧だけを分け、題はそのまま残す", () => {
    expect(splitTitle("[見積書] CSV に列を足す")).toEqual({ labels: "[見積書]", rest: "CSV に列を足す" });
    expect(splitTitle("[FE][見積書] 列 [2] を足す")).toEqual({ labels: "[FE][見積書]", rest: "列 [2] を足す" });
    for (const title of ["列 [2] を足す", "[見積書]", "[閉じない", ""]) expect(splitTitle(title)).toEqual({ labels: "", rest: title });
  });

  test("親が案件のチケットなら出さない", () => {
    const copy = { ...ticket("DEMO-2", "Todo", "unstarted"), parent: "DEMO-1", parent_title: "まとめ" };
    expect([parentOf(copy, ["DEMO-1", "DEMO-2"]), parentOf(copy, ["DEMO-2"]), parentOf(null, [])]).toEqual([null, "まとめ", null]);
  });
});

describe("ticketGroups", () => {
  const names = (keys: string[], copies: Ticket[]) =>
    ticketGroups({ keys, copies, tasks: [], pulls: [], questions: [] }).map(({ name, isFolded, rows }) => [name, isFolded, rows.map(({ key }) => key)]);

  test("着手済みは完了に近い順で、その下に未着手、バックログ、トリアージ、完了、取り消し", () => {
    const copies = [
      ticket("DEMO-1", "Canceled", "canceled"),
      ticket("DEMO-2", "Done", "completed"),
      ticket("DEMO-3", "Triage", "triage"),
      ticket("DEMO-4", "Backlog", "backlog"),
      ticket("DEMO-5", "Todo", "unstarted"),
      ticket("DEMO-6", "In Progress", "started", 250),
      ticket("DEMO-7", "Ready for QA", "started", 750),
      ticket("DEMO-8", "Duplicate", "duplicate"),
    ];
    expect(names([], copies)).toEqual([
      ["Ready for QA", false, ["DEMO-7"]],
      ["In Progress", false, ["DEMO-6"]],
      ["Todo", false, ["DEMO-5"]],
      ["Backlog", false, ["DEMO-4"]],
      ["Triage", false, ["DEMO-3"]],
      ["Done", true, ["DEMO-2"]],
      ["Canceled", true, ["DEMO-1"]],
      ["Duplicate", true, ["DEMO-8"]],
    ]);
  });

  test("ほかのチームの同じ名前の状態は 1 つにまとめ、届く順番が変わっても並びは同じ", () => {
    const copies = [
      ticket("DEMO-1", "In Progress", "started", 250),
      ticket("OPS-1", "In Progress", "started", 500),
      ticket("OPS-2", "Doing", "started", 500),
      ticket("DEMO-2", "In Review", "started", 750),
    ];
    const expected = [
      ["In Review", false, ["DEMO-2"]],
      ["Doing", false, ["OPS-2"]],
      ["In Progress", false, ["DEMO-1", "OPS-1"]],
    ];
    expect(names([], copies)).toEqual(expected);
    expect(names([], copies.toReversed()).map(([name]) => name)).toEqual(expected.map(([name]) => name));
  });

  test("まだ取得していないチケットも、番号だけで出す", () => {
    expect(names(["DEMO-1", "DEMO-9"], [ticket("DEMO-1", "Todo", "unstarted")])).toEqual([
      ["Todo", false, ["DEMO-1"]],
      ["状態を取得していない", false, ["DEMO-9"]],
    ]);
  });

  test("作業と PR と質問は、そのチケットの行に付く", () => {
    const tasks = [
      { ...task(1, "running"), tickets: ["DEMO-1"] },
      { ...task(2, "waiting"), tickets: ["DEMO-2"], question: 7 },
      { ...task(3, "done"), tickets: ["DEMO-3"] },
    ];
    const open = { id: 8, state: "open", pull: { repo: "acme/app", number: 12 } } as Question;
    const copies = ["DEMO-1", "DEMO-2", "DEMO-3"].map((key) => ticket(key, "Todo", "unstarted"));
    const pulls = [pull(12, "DEMO-3"), pull(13, null)];
    const [group] = ticketGroups({ keys: [], copies, tasks, pulls, questions: [open] });
    expect(group?.rows.map(({ key, isRunning, question, pulls }) => [key, isRunning, question, pulls.map(({ number }) => number)])).toEqual([
      ["DEMO-1", true, null, []],
      ["DEMO-2", false, 7, []],
      ["DEMO-3", false, 8, [12]],
    ]);
  });

  test("枠を待つ作業が複数あるチケットには、先に始まるほうの件数を出す", () => {
    const tasks = [3, 1].map((ahead, id) => ({ ...task(id, "stopped"), tickets: ["DEMO-1"], ahead }));
    const copies = ["DEMO-1", "DEMO-2"].map((key) => ticket(key, "Todo", "unstarted"));
    const [group] = ticketGroups({ keys: [], copies, tasks, pulls: [], questions: [] });
    expect(group?.rows.map(({ ahead }) => ahead)).toEqual([1, null]);
  });
});

test("チケットの行が無い作業だけを、状態ごとに出す", () => {
  const tasks = [
    task(1, "done"),
    task(2, "stopped"),
    { ...task(3, "running"), tickets: ["DEMO-1"] },
    { ...task(4, "running"), tickets: ["DEMO-9"] },
  ];
  expect(tasksWithoutTicket(tasks, ["DEMO-1"]).map(({ name, isFolded, tasks }) => [name, isFolded, tasks.map(({ id }) => id)])).toEqual([
    ["進んでいる", false, [4]],
    ["まだ始めていない", false, [2]],
    ["終わった", true, [1]],
  ]);
});

test.each([
  ["2026-12-20T01:00:00.000Z", "12/20"],
  ["2025-03-04T01:00:00.000Z", "2025/3/4"],
  ["", null],
])("最後に変わった日 %s", (time, shown) => {
  expect(changedOn(time, NOW)).toBe(shown);
});

describe("指示の宛先", () => {
  const work = (id: number, kind: string, session: WorkCard["session"] = { block: null, is_unresponsive: false, limit: null, workspace: null, start_trouble: null, trust_folder: null, is_idle: false, subagents: null, version: null, restart: null }) =>
    ({ id, name: `work ${id}`, about: { kind, project: null }, session, pulls: [] }) as unknown as WorkCard;
  test("読まれる前と後を分け、反応が無ければ添える", () => {
    const told = (is_read: boolean) => ({ is_read }) as Told;
    const silent = work(1, "project", { block: null, is_unresponsive: true, limit: null, workspace: null, start_trouble: null, trust_folder: null, is_idle: false, subagents: null, version: null, restart: null });
    expect(readState(told(false), work(1, "project"))).toBe("まだ読まれていない");
    expect(readState(told(false), silent)).toContain("反応していない");
    const limited = work(1, "project", { ...silent.session!, limit: { goes_on_at: null, is_cancelled: false } });
    expect(readState(told(false), limited)).toBe("まだ読まれていない（エージェントが Claude の上限で止まっている）");
    const waiting = work(1, "project", { ...silent.session!, is_unresponsive: false, limit: { goes_on_at: 1, is_cancelled: false } });
    expect(readState(told(false), waiting)).toBe("まだ読まれていない（Claude の上限が戻ると読む）");
    expect(readState(told(true), silent)).toBe("エージェントが読んだ");
  });
});
