import { expect, test } from "vitest";
import type { Topic } from "./generated/Topic";
import { arranged, draftOf, hasBegun, inSections, placeFrom, sectionsOf, talkIn } from "./topics";

test("リンクは、一覧、スレッド、その中の時刻を分ける", () => {
  expect(["#talk", "#talk-3", "#talk-3-1798", "#talks", "#question-3"].map(talkIn)).toEqual([
    { topic: null, at: null },
    { topic: 3, at: null },
    { topic: 3, at: 1798 },
    null,
    null,
  ]);
});

test("見ている間は行を動かさず、増えたものは最後に置く", () => {
  const rows = [9, 2, 1, 3].map((id) => ({ id }));
  expect(arranged(rows, [1, 2, 3]).map(({ id }) => id)).toEqual([1, 2, 3, 9]);
  expect(arranged(rows, [1, 8]).map(({ id }) => id)).toEqual([1, 9, 2, 3]);
});

test("アーカイブしても戻しても、一覧を開き直すまで場所を変えない", () => {
  const topic = (id: number, is_shelved = false): Topic => ({ id, is_shelved, title: "", last: "", is_last_from_user: false, at: 0, unseen: 0, unanswered: null, last_instruction: 1, last_reply: 0 });
  const shown = (topics: Topic[], sections: ReturnType<typeof sectionsOf>, restored: number[] = []) => {
    const { list, shelf } = inSections(topics, sections, restored);
    return [list.map(({ id }) => id), shelf.map(({ id }) => id)];
  };
  const opened = sectionsOf([topic(1), topic(2), topic(3, true), topic(4, true)], null);
  expect(opened).toEqual({ list: [1, 2], shelf: [3, 4] });
  // The user puts 1 away and takes 3 back.
  expect(shown([topic(3), topic(2), topic(1, true), topic(4, true)], opened, [3])).toEqual([[1, 2], [3, 4]]);
  // A reply brings 4 back.
  expect(shown([topic(4), topic(1), topic(2), topic(3, true)], opened)).toEqual([[1, 2, 4], [3]]);
  expect(sectionsOf([topic(1, true), topic(2, true)], 2)).toEqual({ list: [2], shelf: [1] });
});

test("書きかけは、スレッドごとに分ける", () => {
  const stored: Record<string, string> = { "instruction:7": '{"text":"新しい話","id":""}', "instruction:7:3": '{"text":"続き","id":""}', "instruction:7:4": '{"text":" ","id":""}', "instruction:7:5:pictures": "1" };
  const read = (key: string) => stored[key] ?? null;
  expect([draftOf("7", null), draftOf("7", 3)]).toEqual(["instruction:7", "instruction:7:3"]);
  expect([3, 4, 5, 6].map((topic) => hasBegun("7", topic, read))).toEqual([true, false, true, false]);
});

test("最後に見ていた所を読む", () => {
  expect([placeFrom(null), placeFrom('{"id":3}'), placeFrom("{}")]).toEqual([null, { id: 3 }, null]);
});
