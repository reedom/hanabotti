import { describe, expect, test } from "vitest";
import type { PullCard } from "./generated/PullCard";
import type { WorkCard } from "./generated/WorkCard";
import { ADDRESS, aroundNumber, besideThePage, knownAbout, knownIn, numbersIn, withLinks } from "./links";

const pull = (repo: string, number: number): PullCard => ({
  repo, number, ticket: null, title: "", state: "open", checks: [], is_conflicting: false, review: null, doing: "", doing_at: null, needs_user: false,
  reach: "qa", last: "qa", last_reason: null, allowed_paths: [], done: "pull", results: [], merge_block: null, is_without_ci: false, explained_at: null, reach_by: "work", after: [], wake_at: null, checked_at: 0, left: null, ended_at: null, added: 0, head: null,
});

const work = (id: number, project: number | null, tickets: string[], pulls: PullCard[]): WorkCard => ({
  id, name: `work ${id}`, session: null, pulls,
  about: {
    kind: project === null ? "project" : "build", project, reach: null, range: null, is_unasked: false, is_unfinished: false, goal: "", goal_by: "user", phase: "build",
    tickets, ticket_copies: [], tasks: [], notes: [], threads: [], watches: [],
  },
});

const works = [
  work(1, null, ["DEMO-1"], []),
  work(2, 1, [], [pull("acme/app", 34), pull("acme/app", 35)]),
  work(3, null, [], [pull("acme/app", 40), pull("acme/infra", 41), pull("other/tool", 42), pull("acme/tool", 42)]),
  work(4, null, [], []),
];
const all = knownIn(works, "acme");
const linksIn = (text: string, home = 1, known = all) =>
  withLinks(text, knownAbout(known, home)).flatMap((part) => (typeof part === "string" ? [] : [[part.name, part.url]]));

const APP = "https://github.com/acme/app";

describe("番号のリンク", () => {
  test.each([
    ["DEMO-12 を直す", "DEMO-12", "https://linear.app/acme/issue/DEMO-12"],
    ["チケットDEMO-12。", "DEMO-12", "https://linear.app/acme/issue/DEMO-12"],
    ["acme/app#34", "acme/app#34", `${APP}/pull/34`],
    ["new/repo#7", "new/repo#7", "https://github.com/new/repo/issues/7"],
    ["app#34 と", "app#34", `${APP}/pull/34`],
    ["app #9 と", "app #9", `${APP}/issues/9`],
    ["infra #41", "infra #41", "https://github.com/acme/infra/pull/41"],
    ["#34 を見る", "#34", `${APP}/pull/34`],
    ["次は PR #34。", "PR #34", `${APP}/pull/34`],
    ["Merge pull request #35 from x", "#35", `${APP}/pull/35`],
    ["（#12）", "#12", `${APP}/issues/12`],
  ])("%s", (text, name, url) => {
    expect(linksIn(text)).toEqual([[name, url]]);
  });

  test.each([
    "UTF-8 と SHA-256",
    "feature/DEMO-12-export",
    "DEMO-12.md",
    "XDEMO-1a",
    "tool#42",
    "unknown#34",
    "unknown #34",
    "foo#34bar",
    "色は #123456",
    "#12345678",
    "color: #333",
    "作業 #34 と質問 #35",
    "docs/a/b#34",
    "&#34;",
    "#034",
  ])("リンクにしない: %s", (text) => {
    expect(linksIn(text)).toEqual([]);
  });

  test("リポジトリが複数ある仕事では、登録した PR の番号が 1 つだけ合うときだけ開く", () => {
    expect(linksIn("#41", 3)).toEqual([["#41", "https://github.com/acme/infra/pull/41"]]);
    expect(linksIn("#42 #99", 3)).toEqual([]);
    expect(linksIn("#34", 4)).toEqual([]);
  });

  test("実装の文でも、案件の文と同じものを開く", () => {
    expect(linksIn("#34", 2)).toEqual(linksIn("#34", 1));
  });

  test("Linear の設定が無ければ、チケットの番号をリンクにしない", () => {
    expect(linksIn("DEMO-12", 1, knownIn(works, null))).toEqual([]);
  });

  test("前後の文をそのまま残す", () => {
    const parts = withLinks("先に #34、次に  #35 と\nDEMO-1", knownAbout(all, 1));
    expect(parts.map((part) => (typeof part === "string" ? part : part.name)).join("")).toBe("先に #34、次に  #35 と\nDEMO-1");
    expect(withLinks("#34", all)).toEqual(["#34"]);
  });
});

test("文中の URL を、行き先の名前のリンクにする", () => {
  const text = "先に「72 時間」(https://acme.slack.com/archives/C1/p1?a=1&b=2)、次に https://slack.com.example.test/x。http://a.test";
  expect(withLinks(text, all)).toEqual([
    "先に「72 時間」(",
    { url: "https://acme.slack.com/archives/C1/p1?a=1&b=2", name: "Slack", isNumber: false },
    ")、次に ",
    { url: "https://slack.com.example.test/x", name: "slack.com.example.test", isNumber: false },
    "。http://a.test",
  ]);
});

test("URL の後に続く文は、リンクに入れない", () => {
  const urls = (text: string) => linksIn(text).map(([, url]) => url);
  expect(urls("https://a.test/xを見る。See https://a.test/x.")).toEqual(["https://a.test/x", "https://a.test/x"]);
  expect(urls("https://a.test/x.html?a=1, https://a.test/")).toEqual(["https://a.test/x.html?a=1", "https://a.test/"]);
});

describe("自分のパソコンのアドレス", () => {
  test.each([
    "http://localhost:3000/a/b?c=1",
    "http://127.0.0.1:3000",
    "http://[::1]:3000/",
    "http://app.localhost:3000/",
    "http://localhost",
    "http://localhost?a=1",
    "http://localhost:3000/a#34",
    "http://localhost:3000/DEMO-12",
    "https://localhost:3000/a",
    "https://127.0.0.1/a",
    "https://[::1]:3000/a",
  ])("アドレスのままリンクにする: %s", (url) => {
    for (const [before, after] of [["", ""], ["", "。次に"], ["", "、次に"], ["（", "）"], ["(", ")"], ["", "を開く"], ["See ", "."], ["", ": 一覧"]]) {
      expect(withLinks(`${before}${url}${after}`, knownAbout(all, 1))).toEqual([before, { url, name: url, isNumber: false }, after].filter((part) => part !== ""));
    }
  });

  test.each([
    "http://a.test",
    "http://localhost.example.test",
    "http://localhost.example.test:3000/a",
    "http://localhost@example.test",
    "http://localhost:3000@example.test/",
    "http://localhost:a@example.test/",
    "http://mylocalhost:3000",
    "http://127.0.0.10/",
    "http://127.0.0.1.example.test/",
    "http://localhost:99999/",
  ])("リンクにしない: %s", (text) => {
    expect(withLinks(text, knownAbout(all, 1))).toEqual([text]);
  });
});

test.each([
  ["https://linear.app/acme/issue/DEMO-12", "DEMO-12"],
  ["https://linear.app/acme/issue/OTHER-3/some-title", "OTHER-3"],
  ["https://linear.app/acme/issue/DEMO-12/title#comment-0a1b2c3d", "DEMO-12 のコメント"],
  ["https://linear.app/acme/project/demo", "Linear"],
  ["https://github.com/acme/app/pull/34", "app #34"],
  ["https://github.com/acme/app/issues/9#issuecomment-123", "app #9 のコメント"],
  ["https://github.com/acme/app/pull/34#discussion_r12", "app #34 のコメント"],
  ["https://github.com/acme/app/pull/34/files#r12", "app #34 のコメント"],
  ["https://github.com/acme/app/pull/34/files", "GitHub"],
  ["https://github.com/acme/app", "GitHub"],
])("%s の名前", (url, name) => {
  expect(linksIn(`見る: ${url}`)).toEqual([[name, url]]);
});

test("見出しの番号を、1 つずつ集める", () => {
  const links = numbersIn(["DEMO-1 と #34", "PR #34 と https://a.test/"], knownAbout(all, 1));
  expect(links.map(({ name }) => name)).toEqual(["DEMO-1", "#34"]);
});

test("送り先の名前から、開く番号を見つける", () => {
  const comment = "https://linear.app/acme/issue/DEMO-1/title#comment-0a1b2c3d";
  expect(aroundNumber("Linear DEMO-1「DEMO-2 の続き」", comment)).toEqual(["Linear ", "DEMO-1", "「DEMO-2 の続き」"]);
  expect(aroundNumber("GitHub acme/app#34「直す」", `${APP}/pull/34`)).toEqual(["GitHub ", "acme/app#34", "「直す」"]);
  expect(aroundNumber("Linear DEMO-12", "https://linear.app/acme/issue/DEMO-1")).toBeNull();
  expect(aroundNumber("#support", "https://acme.slack.com/archives/C1/p1")).toBeNull();
});

describe("質問の番号", () => {
  const known = knownIn(works, "acme", besideThePage([{ id: 198 }, { id: 3 }]));

  test.each(["質問 198 の答えを受けた", "質問198。", "質問 #198 と", "（質問　198）"])("カードを開く: %s", (text) => {
    expect(linksIn(text, 1, known)).toEqual([[expect.stringMatching(/^質問.*198$/), "#question-198"]]);
  });

  test.each(["質問 199", "質問 1980", "質問 3 件", "質問3つ", "質問 3.5", "198"])("ただの文にする: %s", (text) => {
    expect(linksIn(text, 1, known)).toEqual([]);
  });

  test("同じ文のチケットと PR もリンクのまま", () => {
    expect(linksIn("質問 198 で決めた DEMO-1 を #34 で直す", 1, known).map(([name]) => name)).toEqual(["質問 198", "DEMO-1", "#34"]);
  });

  test("文は変わらない", () => {
    const text = "質問 198 と質問 3 件。";
    expect(withLinks(text, known).map((part) => (typeof part === "string" ? part : part.name)).join("")).toBe(text);
  });
});

test("letters that an address can have, and those that it can end with", () => {
  const letters = Array.from({ length: 0x180 }, (_, code) => String.fromCharCode(code)).filter((letter) => !/[a-zA-Z0-9]/.test(letter));
  const goesOn = (end: string) => letters.filter((letter) => ("https://a.test/x" + letter + end).split(ADDRESS)[1] === `https://a.test/x${letter}${end}`).join("");
  expect(goesOn("y")).toBe("!#$%&*+,-./:;=?@[\\]^_`{|}~");
  expect(goesOn("")).toBe("#$%&*+-/=@[\\]^_`{|}~");
});
