import type { KeyboardEvent } from "react";
import { describe, expect, test, vi } from "vitest";
import { submitOn } from "./drafts";
import type { Question } from "./generated/Question";
import type { SendState } from "./generated/SendState";
import * as lists from "./questions";
import { afterAnswer, callsGroup, choose, draftKey, isOnItsWay, isSubmit, type Lane, NONE_CHOSEN, notified, offered, outcome, type Placed, sendNote, stepParts, visible } from "./questions";

function question(id: number, changes: Partial<Question> = {}): Question {
  return {
    id,
    work: 1,
    state: "open",
    is_held: false,
    is_blocking: false,
    answer: null,
    answered_by: null,
    messages: [],
    sending: null,
    created_at: 1,
    ended_at: null,
    kind: "question",
    pull: null,
    title: "Which order?",
    effect: "",
    background: "",
    advice: "",
    prompts: [],
    panels: [],
    draft: null, build: null, moving: null,
    depth: null, follows: null,
    documents: [],
    pictures: [],
    tool: null,
    blocks: null, action: null, same_as: null, shown_with: null, is_pull_explained: false,
    ...changes,
  };
}

const placed = (ids: number[], lane: Lane = "other"): Placed[] => ids.map((id) => ({ id, lane }));
const idsOf = (cards: Placed[]) => cards.map(({ id }) => id);

/** The order alone, for questions that block nothing. */
function arrange(ids: number[], questions: Question[], isHidden: boolean) {
  const { current, pending } = lists.arrange(placed(ids), questions, isHidden);
  return { current: idsOf(current), pending };
}

function without(id: number, ids: number[], questions: Question[], isInScope: (question: Question) => boolean) {
  const { shown, next } = lists.without(id, placed(ids), questions, isInScope);
  return { shown: idsOf(shown), next };
}

describe("arrange", () => {
  const shown = (ids: number[], questions: Question[], isHidden = false) => arrange(ids, questions, isHidden).current;
  const after = (id: number, follows: number, changes: Partial<Question> = {}) => question(id, { follows, ...changes });

  test("answered questions keep their place", () => {
    const answered = question(1, { state: "answered" });
    expect(shown([], [question(1), question(2), question(3)])).toEqual([1, 2, 3]);
    expect(shown([1, 2, 3], [question(2), question(3), answered])).toEqual([1, 2, 3]);
    expect(shown([1, 2, 3], [question(2), question(3), question(4), answered])).toEqual([1, 2, 3, 4]);
  });
  test("questions that ended before are not shown", () => {
    expect(shown([], [question(2), question(1, { state: "closed" })])).toEqual([2]);
  });
  test("forgotten questions disappear", () => {
    expect(shown([1, 2], [question(2)])).toEqual([2]);
  });

  test("続きは、カードが動くなら、押されるまで待つ", () => {
    const questions = [question(1, { state: "answered" }), question(2), after(3, 1), question(4)];
    expect(arrange([1, 2], questions, false)).toEqual({ current: [1, 2, 4], pending: [3] });
    expect(arrange([1, 2], questions, true)).toEqual({ current: [1, 3, 2, 4], pending: [] });
  });
  test("何も動かないなら、すぐに出す", () => {
    expect(arrange([1, 2], [question(1), question(2, { state: "answered" }), after(3, 2)], false)).toEqual({ current: [1, 2, 3], pending: [] });
    expect(arrange([], [question(1), after(3, 2), question(2)], false)).toEqual({ current: [1, 2, 3], pending: [] });
  });
  test("続きの続きも、元のカードの下に順に並ぶ", () => {
    const ended = { state: "answered" } as const;
    const questions = [question(1, ended), question(2), after(3, 1, ended), after(4, 3), after(5, 1), after(6, 4)];
    expect(shown([1, 2], questions, true)).toEqual([1, 4, 6, 5, 2]);
    expect(shown([1, 3, 2], questions, true)).toEqual([1, 3, 4, 6, 5, 2]);
  });
  test("元のカードが片付けられていれば、一覧の先頭に出す", () => {
    const questions = [question(1, { state: "answered" }), question(2), after(3, 1)];
    expect(arrange([2], questions, false)).toEqual({ current: [2], pending: [3] });
    expect(shown([2], questions, true)).toEqual([3, 2]);
  });
});

describe("remaining", () => {
  const ended = (id: number, ended_at: number, changes: Partial<Question> = {}) => question(id, { state: "answered", answered_by: "user", ended_at, ...changes });
  const remaining = (ids: number[], questions: Question[], { tidied = {}, returnedAt = 0, isKept = () => false }: Partial<lists.Elsewhere> = {}) =>
    idsOf(lists.remaining(placed(ids), questions, { tidied, returnedAt, isKept }));

  test("ほかのページで片付けた回答は、見えているページからも外れる", () => {
    expect(remaining([1, 2, 3], [question(1), ended(2, 50), ended(3, 60)], { tidied: { 2: 50 } })).toEqual([1, 3]);
    expect(remaining([1], [ended(1, 50, { state: "closed", answered_by: null })], { tidied: { 1: 50 } })).toEqual([]);
  });
  test("片付けた後にもう一度答え待ちになった質問は残り、答え直しても、片付けるまで場所を保つ", () => {
    expect(remaining([1], [question(1)], { tidied: { 1: 50 } })).toEqual([1]);
    expect(remaining([1], [ended(1, 70)], { tidied: { 1: 50 } })).toEqual([1]);
  });
  test("見えていない間にほかのページで答えた質問は、戻ったときに外れる", () => {
    const questions = [question(1), ended(2, 50), ended(3, 101)];
    expect(remaining([1, 2, 3], questions, { returnedAt: 100 })).toEqual([1, 3]);
    expect(remaining([1, 2, 3], questions)).toEqual([1, 2, 3]);
  });
  test("戻ったときも、このページで答えたものと書きかけの文があるもの、答えずに閉じたものは残る", () => {
    const questions = [ended(1, 50), ended(2, 50), ended(3, 50, { state: "closed", answered_by: null })];
    expect(remaining([1, 2, 3], questions, { returnedAt: 100, isKept: ({ id }) => id === 1 })).toEqual([1, 3]);
  });
  test("片付けた記録は、board にある質問の分だけ残る", () => {
    const all = [question(1), ended(2, 50), ended(3, 60)];
    expect(lists.withTidied({ 1: 20, 9: 10 }, [ended(2, 50), question(1)], all)).toEqual({ 1: 20, 2: 50 });
  });
  test("読めない記録は、無いものとして扱う", () => {
    expect([null, "", "[", "null", "3"].map(lists.tidiedFrom)).toEqual([{}, {}, {}, {}, {}]);
    expect(lists.tidiedFrom('{"2":50}')).toEqual({ 2: 50 });
  });
});

describe("without", () => {
  const ended = { state: "answered" } as const;
  const all = () => true;
  test("続きがあれば、ほかの答え待ちより先に移る", () => {
    const questions = [question(1, ended), question(2), question(3, { follows: 1, ...ended }), question(4, { follows: 3 })];
    expect(without(1, [1, 3, 4, 2], questions, all)).toEqual({ shown: [3, 4, 2], next: 4 });
  });
  test("まだ出していない続きも、元のカードがあった場所に出して移る", () => {
    const questions = [question(1), question(2, ended), question(3), question(4, { follows: 2 })];
    expect(arrange([1, 2, 3], questions, false).pending).toEqual([4]);
    const { shown, next } = without(2, [1, 2, 3], questions, all);
    expect([shown, next]).toEqual([[1, 4, 3], 4]);
    expect(arrange(shown, questions, false)).toEqual({ current: [1, 4, 3], pending: [] });
  });
  test("ほかの質問の続きは、出さないままにする", () => {
    const questions = [question(1), question(2, ended), question(3), question(4, { follows: 1 })];
    expect(without(2, [1, 2, 3], questions, all)).toEqual({ shown: [1, 3], next: 3 });
  });
  test("下にある答え待ちへ、回答済みを飛ばして移る", () => {
    const questions = [question(1), question(2, ended), question(3, ended), question(4), question(5)];
    expect(without(2, [1, 2, 3, 4, 5], questions, all)).toEqual({ shown: [1, 3, 4, 5], next: 4 });
  });
  test("下に無ければ、上の答え待ちのうち一番上へ移る", () => {
    const questions = [question(1, ended), question(2), question(3), question(4, ended)];
    expect(without(4, [1, 2, 3, 4], questions, all)).toEqual({ shown: [1, 2, 3], next: 2 });
  });
  test("答え待ちが無ければ、移らずに残りを出す", () => {
    expect(without(2, [1, 2], [question(1, ended), question(2, ended)], all)).toEqual({ shown: [1], next: null });
  });
  test("見ている案件の外へは移らない", () => {
    const questions = [question(1, ended), question(2, { work: 2 }), question(3)];
    expect(without(1, [1, 2, 3], questions, ({ work }) => work === 1).next).toBe(3);
    expect(without(1, [1, 2], questions.slice(0, 2), ({ work }) => work === 1).next).toBeNull();
  });
  test("片付けた後に送信が失敗したら、答え待ちとしてまた出す", () => {
    const { shown } = without(1, [1, 2], [question(1, ended), question(2)], all);
    expect(arrange(shown, [question(1), question(2)], false).current).toEqual([2, 1]);
  });
});

describe("先に対応", () => {
  const ended = { state: "answered", is_blocking: false } as const;
  const action = { kind: "login", service: "gcloud", target: "", steps: "" } as const;
  const login = (id: number, changes: Partial<Question> = {}) => question(id, { is_blocking: true, action, ...changes });
  const blocking = (id: number, changes: Partial<Question> = {}) => question(id, { is_blocking: true, ...changes });
  const lanes = (cards: Placed[]) => cards.map(({ id, lane }) => [id, lane]);
  const all = () => true;

  test("頼む操作、止まっている作業がある質問、ほかの質問の順に並ぶ", () => {
    const questions = [question(1), question(2, { action }), blocking(3), login(4)];
    const expected = [[2, "first"], [4, "first"], [3, "blocking"], [1, "other"]];
    expect(lanes(lists.arrange([], questions, false).current)).toEqual(expected);
    expect(lanes(lists.arrange(placed([1, 2, 3, 4]), questions, true).current)).toEqual(expected);
  });
  test("欄を見ている間に届いても、カードを動かさずに知らせる", () => {
    const shown = lists.arrange([], [question(1), question(2)], false).current;
    const questions = [question(1), question(2), login(3)];
    expect(lists.arrange(shown, questions, false)).toEqual({ current: shown, pending: [3] });
    expect(idsOf(lists.arrange(shown, questions, true).current)).toEqual([3, 1, 2]);
  });
  test("下に何も無ければ、すぐに出す", () => {
    const shown = lists.arrange([], [login(1)], false).current;
    expect(lists.arrange(shown, [login(1), login(2)], false)).toEqual({ current: placed([1, 2], "first"), pending: [] });
  });
  test("見ている間に枠が変わっても、カードはそのまま残る", () => {
    const shown = lists.arrange([], [blocking(1), blocking(2), question(3)], false).current;
    const resumed = [question(1), question(2), login(3)];
    expect(lists.arrange(shown, resumed, false)).toEqual({ current: shown, pending: [3] });
    expect(lanes(lists.arrange(shown, resumed, true).current)).toEqual([[3, "first"], [1, "other"], [2, "other"]]);
  });
  test("答えたカードは、片付けるまで元の枠に残る", () => {
    const shown = lists.arrange([], [login(1), blocking(2), question(3)], false).current;
    const answered = [login(1, ended), blocking(2, ended), question(3)];
    for (const isHidden of [false, true]) expect(lists.arrange(shown, answered, isHidden)).toEqual({ current: shown, pending: [] });
  });
  test("続きは、元のカードと一緒に上へ動く", () => {
    const questions = [question(1), question(2, ended), blocking(3, { follows: 2 }), question(4)];
    expect(idsOf(lists.arrange(placed([1, 2, 4]), questions, true).current)).toEqual([2, 3, 1, 4]);
  });
  test("続きの次に、残っている先に対応へ移る", () => {
    const shown = lists.arrange([], [login(1), login(2), question(3), question(4)], false).current;
    const questions = [login(1, ended), login(2), question(3), question(4)];
    expect(lists.without(1, shown, questions, all).next).toBe(2);
    expect(lists.without(1, shown, [...questions, question(5, { follows: 1 })], all).next).toBe(5);
    expect(lists.without(3, shown, [login(1, ended), login(2), question(3, ended), question(4)], all).next).toBe(2);
  });
  test("まだ出していない先に対応も、出して移る", () => {
    const shown = lists.arrange([], [question(1), question(2)], false).current;
    const result = lists.without(1, shown, [question(1, ended), question(2), login(3)], all);
    expect([idsOf(result.shown), result.next]).toEqual([[3, 2], 3]);
  });
});

test("止まっているものは、置いた枠に合わせて書く", () => {
  const known = question(1, { blocks: { text: "dev の確認", tasks: [12] } });
  expect(lists.blockedText(known, "first")).toBe("dev の確認");
  expect(lists.blockedText(question(1), "first")).toBeNull();
  expect(lists.blockedText(known, "blocking")).toBe("作業が止まっています：dev の確認");
  expect(lists.blockedText(question(1), "blocking")).toBe("作業が止まっています");
  expect(lists.blockedText(known, "other")).toBeNull();
});

test("手順から、写すコマンドだけを分ける", () => {
  expect(stepParts("`gcloud auth login` を実行する\n```sh\na\nb\n```\n終わり")).toEqual([
    { text: "gcloud auth login", isCommand: true },
    { text: "を実行する", isCommand: false },
    { text: "a\nb", isCommand: true },
    { text: "終わり", isCommand: false },
  ]);
});

describe("visible", () => {
  test("hidden characters are shown", () => {
    expect(visible("rm a\u202Eb\u0007")).toEqual([
      { text: "rm a", isHidden: false },
      { text: "U+202E", isHidden: true },
      { text: "b", isHidden: false },
      { text: "U+0007", isHidden: true },
    ]);
    for (const hidden of ["\r", "\u200b", "\u2066", "\u2028", "\u00a0", "\u{e0041}", "\ufe0f", "\u3164", "\u034f", "\u2800", "\u2003"]) {
      expect(visible(hidden).map((part) => part.isHidden)).toEqual([true]);
    }
  });
  test("line breaks and Japanese stay", () => {
    expect(visible("echo 'あ　い'\n\tls")).toEqual([{ text: "echo 'あ　い'\n\tls", isHidden: false }]);
  });
});

test("enter that confirms a conversion does not send", () => {
  const enter = { key: "Enter", metaKey: true, isComposing: false, keyCode: 13 };
  expect(isSubmit(enter)).toBe(true);
  expect(isSubmit({ ...enter, metaKey: false })).toBe(false);
  expect(isSubmit({ ...enter, isComposing: true })).toBe(false);
  expect(isSubmit({ ...enter, keyCode: 229 })).toBe(false);
  expect(isSubmit({ ...enter, key: "a" })).toBe(false);
});

test("the same request of several works has one card", () => {
  const all = [question(1), question(2, { work: 2, shown_with: 1 }), question(3)];
  expect(lists.cardsOf(all).map(({ id }) => id)).toEqual([1, 3]);
  expect(all.map((card) => lists.askedWith(card, all).map(({ id }) => id))).toEqual([[1, 2], [2], [3]]);
});

test("every field has its own draft", () => {
  expect(new Set([draftKey(1, "0"), draftKey(1, "1"), draftKey(10, "0"), draftKey(1, "comment")]).size).toBe(4);
});

test("the outcome says who answered and how", () => {
  const answered = (answer: Question["answer"], changes: Partial<Question> = {}) =>
    outcome(question(1, { state: "answered", answered_by: "user", answer, ...changes }));
  expect(outcome(question(1))).toBeNull();
  const permission: Partial<Question> = { kind: "permission" };
  expect(answered("allow", permission)).toBe("今回だけ許可した");
  expect(answered({ deny: { reason: "" } }, permission)).toBe("許可しなかった");
  expect(answered({ deny: { reason: "危ない" } }, permission)).toBe("許可しなかった：危ない");
  expect(answered({ deny: { reason: "先に調べて" } })).toBe("選ばずに返した：先に調べて");
  expect(answered({ prompts: [{ choices: ["A", "B"], text: "" }, { choices: [], text: "C" }] })).toBe("A、B / C と回答");
  expect(answered({ prompts: [{ choices: ["A"], text: "" }] }, { answered_by: "agent" })).toBe("A と回答（エージェントが記録）");
  expect(answered({ prompts: [{ choices: ["済ませた"], text: "" }] }, { answered_by: "service" })).toBe("済んだことを確かめて閉じた");
  const pictures = [{ id: 9, title: "貼り付けた画像", media: "png" as const, is_purged: false }];
  expect(outcome(question(1, { state: "answered", answered_by: "user", answer: { prompts: [{ choices: [], text: "" }] }, pictures }))).toBe("画像 1 枚 と回答");
  expect(outcome(question(1, { state: "closed", is_held: true }))).toBe("エージェントのタブで回答済みか、取り消された");
  expect(outcome(question(1, { state: "closed" }))).toBe("答えが要らなくなった");
});

test("PR を移す質問は、選んだ答えと、移したかどうかを出す", () => {
  const moved = (label: string, from: number | null, is_moved: boolean | null) =>
    outcome(question(1, {
      kind: "move", state: "answered", answered_by: "user",
      answer: { prompts: [{ choices: [label], text: "" }] },
      moving: { from, reach: "merge", outcome: is_moved === null ? null : { is_moved, text: "PR が、もう開いていない" } },
    }));
  expect(moved("移す", 2, true)).toBe("移す と回答。移した");
  expect(moved("移す", 2, false)).toBe("移す と回答。条件が合わず、移さなかった");
  expect(moved("加える", null, true)).toBe("加える と回答。加えた");
  expect(moved("加える", null, false)).toBe("加える と回答。条件が合わず、加えなかった");
  expect(moved("今のままにする", 2, null)).toBe("今のままにする と回答");
});

describe("drafts", () => {
  const sending = (state: SendState) => ({ state, text: "72 hours", error: "is_archived", link: "", approved_at: 1 });
  const sent = (state: SendState) => question(1, { kind: "send", state: "answered", answer: { send: { text: "72 hours", seen: null } }, sending: sending(state) });

  test("the outcome tells whether the text went out", () => {
    expect(outcome(sent("approved"))).toBe("送信中");
    expect(outcome(sent("sending"))).toBe("送信中");
    expect(outcome({ ...sent("sent"), answered_by: "rule" })).toBe("承認なしで送った");
    expect(outcome(sent("sent"))).toBe("送った");
    expect(outcome(sent("not_sent"))).toBe("送れなかった");
    expect(outcome(sent("unknown"))).toBe("届いたか分からない");
    const refused = question(1, { kind: "send", state: "answered", answer: { deny: { reason: "" } }, sending: sending("unknown") });
    expect(outcome(refused)).toBe("届いたか分からないまま終わりにした");
    expect(outcome(question(1, { kind: "send", state: "answered", answer: { deny: { reason: "" } } }))).toBe("送らなかった");
    expect(outcome(question(1, { kind: "send", state: "answered", answer: "arrived", sending: sending("sent") }))).toBe("送った");
  });
  test("a failure names what to do first", () => {
    expect(sendNote(null, false)).toBeNull();
    expect(sendNote(sending("not_sent"), false)).toBe("送れなかった：is_archived");
    expect(sendNote(sending("unknown"), false)).toBe("届いたか分からない。もう一度送る前に、送り先を開いて確かめる");
    expect(sendNote(sending("unknown"), true)).toContain("できたか分からない");
  });
  test("group mentions stand out", () => {
    for (const text of ["<!channel> hi", "hi <!here|here>", "<!everyone>", "<!subteam^S1>", "<!new>"]) expect(callsGroup(text, "slack")).toBe(true);
    for (const text of ["@channel", "<@U1>", "<!date^1^{date}|x>"]) expect(callsGroup(text, "slack")).toBe(false);
  });
  test("people in the edited text are listed once", () => {
    expect(notified("<@U1> <@U2> <@U1|x>", [["U1", "Hana"]], "slack")).toEqual(["Hana（U1）", "U2"]);
    expect(notified("`@hanako cc/@acme/web a@b.example @hanako", [], "github")).toEqual(["@hanako", "@acme/web"]);
    const profile = "https://linear.app/acme/profiles/hanako";
    expect(notified(`@taro [here](${profile}) ${profile}?a=1 https://linear.app/acme/issue/DEMO-1`, [], "linear")).toEqual(["@hanako"]);
    expect(callsGroup("<!channel>", "github")).toBe(false);
  });
});

describe("「答えて次へ」と「片付けて次へ」", () => {
  const steps = (isWanted: boolean) => [
    afterAnswer({ isBusy: false, isEnded: false, isWanted }),
    afterAnswer({ isBusy: true, isEnded: false, isWanted }),
    afterAnswer({ isBusy: false, isEnded: true, isWanted }),
  ];

  test("「答える」では、押すまで片付かない", () => {
    expect(steps(false)).toEqual(["open", "offered", "offered"]);
  });

  test("「答えて次へ」では、質問が終わったときに片付き、送信が失敗するともう一度答えられる", () => {
    expect(steps(true)).toEqual(["open", "waiting", "due"]);
  });

  test("返事より先に質問が終わっても片付く", () => {
    expect(afterAnswer({ isBusy: true, isEnded: true, isWanted: true })).toBe("due");
  });

  test("文面は、送り終わるまで片付けない。すべて止めている間は待たない", () => {
    const sent = (state: string, questionState = "answered") => ({ state: questionState, sending: { state } }) as unknown as Question;
    expect(["approved", "sending", "sent"].map((state) => isOnItsWay(sent(state), false))).toEqual([true, true, false]);
    expect(isOnItsWay(sent("not_sent", "open"), false)).toBe(false);
    expect(isOnItsWay(sent("approved"), true)).toBe(false);
    expect(isOnItsWay({ state: "answered", sending: null } as Question, false)).toBe(false);
  });
});

describe("choices", () => {
  const prompt = (labels: string[], is_multiple: boolean) => ({ text: "Which?", choices: labels.map((label) => ({ label, detail: "" })), is_multiple });
  const labels = (...given: Parameters<typeof prompt>) => offered(prompt(...given)).map(({ label }) => label);

  test("only a question that takes several offers to choose none", () => {
    expect(labels(["Filter", "Export"], true)).toEqual(["Filter", "Export", NONE_CHOSEN]);
    expect(labels(["Filter", "Export"], false)).toEqual(["Filter", "Export"]);
    expect(labels([], true)).toEqual([]);
    expect(labels(["Filter", NONE_CHOSEN], true)).toEqual(["Filter", NONE_CHOSEN]);
  });

  test("none and the others exclude each other", () => {
    expect(choose(["Filter"], "Export", true, true)).toEqual(["Filter", "Export"]);
    expect(choose(["Filter", "Export"], "Filter", false, true)).toEqual(["Export"]);
    expect(choose(["Filter", "Export"], NONE_CHOSEN, true, true)).toEqual([NONE_CHOSEN]);
    expect(choose([NONE_CHOSEN], "Filter", true, true)).toEqual(["Filter"]);
    expect(choose([NONE_CHOSEN], NONE_CHOSEN, false, true)).toEqual([]);
  });

  test("a question that takes one replaces the choice", () => {
    expect(choose(["Filter"], "Export", true, false)).toEqual(["Export"]);
  });
});

test("Cmd+Enter を押し続けても、1 回だけ送る", () => {
  const send = vi.fn();
  const press = (repeat: boolean) => ({ key: "Enter", metaKey: true, keyCode: 13, repeat, nativeEvent: { isComposing: false } }) as unknown as KeyboardEvent<HTMLTextAreaElement>;
  submitOn(send)(press(false));
  submitOn(send)(press(true));
  expect(send).toHaveBeenCalledOnce();
});
