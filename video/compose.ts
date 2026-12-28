import { readFileSync } from "node:fs";
import { basename, join } from "node:path";
import { chromium } from "playwright-core";
import { type Box, type Film, PAGE } from "./studio.ts";
import type { Scene } from "./scenes.ts";
import { darknessAt, ease, filmAt, type Piece, pieceAt } from "./timeline.ts";

export const RATE = 30;
/** Above the caption, so that the caption hides nothing. */
const AREA = { width: 1920, height: 930 };
const WORKERS = 5;
const TURN = 0.8;
const RING = 0.5;
/** No text gets larger than what was filmed. */
const MAX_SCALE = 2;

/** What the agents of the first scene wait for. */
const WAITING = [
  { name: "一覧を速く", before: ["一覧のコードを読みました", "読み込みの遅い所を見つけました"], lines: ["18 分前から待っています", "1 ページに何件ずつ出しますか？", "> "] },
  { name: "CSV の列", before: ["CSV の書き出しに担当者を足します", "いまの列の順番を調べました"], lines: ["25 分前から待っています", "列の順番は、画面に合わせますか？", "> "] },
  { name: "通知の文言", before: ["文言を 1 か所直しました", "テストを始める前に、確かめます"], lines: ["41 分前から待っています", "テストを実行してもよいですか？ (y/n)", "> "] },
  { name: "操作の履歴", before: ["履歴の画面を作りました", "手元のテストは通りました"], lines: ["52 分前から待っています", "この内容で PR を作ってもよいですか？", "> "] },
  { name: "請求書の控え", before: ["いまの送り方を調べました", "自動で送る仕組みを考えています"], lines: ["1 時間前から待っています", "送る時刻は、朝 9 時でよいですか？", "> "] },
  { name: "遅い画面", before: ["5 つの画面のうち 3 つを測りました", "いちばん遅い画面が分かりました"], lines: ["2 時間前から待っています", "先に、この画面から直しますか？", "> "] },
];

const between = (from: number, to: number, part: number) => from + (to - from) * part;

type View = { x: number; y: number; scale: number };

/** Shows all of the box, and as much around it as the picture has room for. */
export function viewOf(box: Box): View {
  const least = AREA.width / PAGE.width;
  const scale = Math.max(least, Math.min(MAX_SCALE, (AREA.width / box.width) * 0.94, (AREA.height / box.height) * 0.94));
  const [width, height] = [AREA.width / scale, AREA.height / scale];
  const inside = (wanted: number, room: number) => Math.min(Math.max(0, wanted), Math.max(0, room));
  return { scale, x: inside(box.x + box.width / 2 - width / 2, PAGE.width - width), y: inside(box.y + box.height / 2 - height / 2, PAGE.height - height) };
}

function viewAt(film: Film, at: number): View {
  const past = film.views.filter((view) => view.at <= at);
  const last = past.at(-1) ?? film.views[0];
  const [from, to] = [viewOf((past.at(-2) ?? last).box), viewOf(last.box)];
  const part = ease((at - last.at) / TURN);
  return { x: between(from.x, to.x, part), y: between(from.y, to.y, part), scale: between(from.scale, to.scale, part) };
}

function pointerAt(film: Film, at: number): { x: number; y: number } {
  const past = film.moves.filter(({ from }) => from <= at);
  const to = past.at(-1) ?? film.moves[0];
  const from = past.at(-2) ?? to;
  const part = to.to > to.from ? ease((at - to.from) / (to.to - to.from)) : 1;
  return { x: between(from.x, to.x, part), y: between(from.y, to.y, part) };
}

function filmed(film: Film, at: number) {
  const view = viewAt(film, at);
  const onArea = ({ x, y }: { x: number; y: number }) => ({ x: (x - view.x) * view.scale, y: (y - view.y) * view.scale });
  const pointer = onArea(pointerAt(film, at));
  const pressed = film.presses.findLast((press) => press <= at);
  const age = pressed === undefined ? 1 : (at - pressed) / RING;
  const frame = film.frames.findLast((one) => one.at <= at) ?? film.frames[0];
  const hint = film.hints.find(({ from, to }) => from <= at && at <= to)?.rows ?? null;
  return { hint, file: `film/${basename(frame.file)}`, view, pointer, ring: age < 1 ? { ...pointer, size: 30 + 90 * age, opacity: 1 - age } : null };
}

function terminal(seconds: number, length: number) {
  const front = Math.min(WAITING.length - 1, Math.floor((seconds / length) * WAITING.length));
  return { tabs: WAITING.map(({ name }) => name), front, before: WAITING[front].before, lines: WAITING[front].lines, isBlinkOn: seconds % 1 < 0.6 };
}

function pictureAt(at: number, scenes: Scene[], pieces: Piece[], film: Film) {
  const piece = pieceAt(pieces, at);
  const scene = scenes.find(({ name }) => name === piece.scene);
  if (!scene) throw new Error(`no scene ${piece.scene}`);
  const time = filmAt(pieces, at);
  const same = scene.drawn ? scenes.filter(({ drawn }) => drawn === scene.drawn) : [];
  const own = pieces.filter((one) => same.some(({ name }) => name === one.scene));
  const [start, end] = own.length > 0 ? [own[0].start, own[own.length - 1].end] : [0, 0];
  return {
    ...(time === null ? {} : filmed(film, time)),
    terminal: scene.drawn === "terminal" ? terminal(at - start, end - start) : null,
    // The first line stands there already. The opening looks the same, with the same room below.
    end: scene.drawn === "end" || scene.drawn === "opening" ? { more: scenes.filter(({ drawn }) => drawn === "end").slice(1).map(({ caption }) => caption), isMoreShown: scene.drawn === "end" && scene !== same[0] } : null,
    isFast: piece.speed > 1.2,
    caption: scene.caption,
    dark: darknessAt(scenes, pieces, at),
  };
}

/** Writes each picture of the video into the folder, which has those of the film. */
export async function compose(folder: string, icon: string, scenes: Scene[], pieces: Piece[], film: Film): Promise<void> {
  const count = Math.round(pieces[pieces.length - 1].end * RATE);
  const share = async (worker: number) => {
    // One browser draws the pictures of its pages one after the other.
    const browser = await chromium.launch({ channel: "chrome", headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 1920, height: 1080 }, deviceScaleFactor: 1 });
      // Nothing of this goes over the network.
      await page.route("http://video.invalid/**", (route) => {
        const path = new URL(route.request().url()).pathname;
        if (path === "/") return route.fulfill({ contentType: "text/html", body: readFileSync(new URL("frame.html", import.meta.url), "utf8") });
        return route.fulfill({ path: path === "/icon.png" ? icon : join(folder, path) });
      });
      await page.goto("http://video.invalid/");
      const [first, end] = [worker, worker + 1].map((one) => Math.round((count * one) / WORKERS));
      for (let index = first; index < end; index++) {
        await page.evaluate((picture) => (window as unknown as { draw: (picture: unknown) => Promise<void> }).draw(picture), pictureAt((index + 0.5) / RATE, scenes, pieces, film));
        await page.screenshot({ path: join(folder, "video", `${String(index).padStart(5, "0")}.png`) });
      }
    } finally {
      await browser.close();
    }
  };
  await Promise.all(Array.from({ length: WORKERS }, (_, worker) => share(worker)));
}
