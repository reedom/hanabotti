import assert from "node:assert/strict";
import { test } from "node:test";
import { darknessAt, filmAt, lay, type Part, subtitles } from "./timeline.ts";

const real = (scene: string, from: number, to: number): Part => ({ scene, from, to, isWait: false });
const wait = (scene: string, from: number, to: number): Part => ({ scene, from, to, isWait: true });
const scene = (name: string, seconds: number) => ({ name, seconds, caption: name });

test("only the waiting gets faster, so that the scene fits", () => {
  const pieces = lay([scene("a", 6)], [real("a", 10, 12), wait("a", 12, 24), real("a", 24, 25)]);
  assert.deepEqual(pieces.map(({ start, end, speed }) => [start, end, speed]), [[0, 2, 1], [2, 5, 4], [5, 6, 1]]);
  assert.equal(filmAt(pieces, 1), 11);
  assert.equal(filmAt(pieces, 3), 16);
});

test("a scene that is over early holds its last picture", () => {
  const pieces = lay([scene("a", 5), scene("b", 2)], [real("a", 0, 3), real("b", 9, 11)]);
  assert.equal(filmAt(pieces, 4.5), 3);
  assert.equal(filmAt(pieces, 5.5), 9.5);
});

test("waiting never gets slower", () => {
  const pieces = lay([scene("a", 5)], [wait("a", 0, 1), real("a", 1, 2)]);
  assert.equal(pieces[0].speed, 1);
  assert.equal(filmAt(pieces, 3), 1);
  assert.equal(filmAt(pieces, 4.5), 1.5);
});

test("a drawn scene has no film", () => {
  assert.equal(filmAt(lay([scene("a", 5)], []), 2), null);
});

test("a scene that does not fit is refused", () => {
  assert.throws(() => lay([scene("a", 2)], [real("a", 0, 3)]), /a/);
});

test("a caption that nobody can read in time is refused", () => {
  assert.throws(() => subtitles([{ name: "a", seconds: 1, caption: "一秒では読み終えられない長い字幕" }]), /a/);
});

test("the subtitles follow the scenes", () => {
  const text = subtitles([scene("a", 61.5), scene("b", 2)]);
  assert.equal(text, "1\n00:00:00,000 --> 00:01:01,500\na\n\n2\n00:01:01,500 --> 00:01:03,500\nb\n");
});

test("times that do not add up exactly stay times", () => {
  const scenes = [0.2, 8.1, 0.7].map((seconds) => scene("a", seconds));
  const ends = [...subtitles(scenes).matchAll(/--> (\S+)/g)].map(([, end]) => end);
  assert.deepEqual(ends, ["00:00:00,200", "00:00:08,300", "00:00:09,000"]);
});

test("the opening has no subtitle, and its time counts for the same words at the end", () => {
  const words = { caption: "二つに分けて読む文" };
  const scenes = [{ name: "opening", seconds: 0.5, drawn: "opening" as const, ...words }, scene("a", 1), { name: "end", seconds: 1, drawn: "end" as const, ...words }];
  assert.equal(subtitles(scenes), "1\n00:00:00,500 --> 00:00:01,500\na\n\n2\n00:00:01,500 --> 00:00:02,500\n二つに分けて読む文\n");
  assert.throws(() => subtitles(scenes.slice(1)), /end/);
});

test("the first picture is bright, and so is the way to the next scene", () => {
  const opening = { ...scene("opening", 1.5), drawn: "opening" as const };
  const scenes = [opening, { ...scene("t", 2), drawn: "terminal" as const }, scene("a", 2), { ...scene("end", 2), drawn: "end" as const }];
  const pieces = lay(scenes, [real("a", 0, 2)]);
  for (const at of [0, 1.49, 1.5, 1.6, 4]) assert.equal(darknessAt(scenes, pieces, at), 0, `${at}`);
  for (const at of [3.49, 5.51, 7.49]) assert.ok(darknessAt(scenes, pieces, at) > 0.9, `${at}`);
});
