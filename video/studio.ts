import { execFile, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { promisify } from "node:util";
import { type Browser, chromium, type Locator, type Page } from "playwright-core";
import { ease, type Part } from "./timeline.ts";

/** Which keys do what. The one in use stands out. */
export type Hint = { rows: { name: string; keys: string; isUsed: boolean }[] };

/** The size of the pages in the video, half of what is filmed. */
export const PAGE = { width: 1360, height: 658 };
export type Box = { x: number; y: number; width: number; height: number };
/** Times are seconds since the start of the film, and places are on the page. */
export type Film = {
  parts: Part[];
  frames: { at: number; file: string }[];
  /** The pointer goes from the last place to this one. */
  moves: { from: number; to: number; x: number; y: number }[];
  presses: number[];
  /** What fills the picture from then on. */
  views: { at: number; box: Box }[];
  /** What the user holds down meanwhile, which nobody would see. */
  hints: ({ from: number; to: number } & Hint)[];
};

/** The one that the story opens first. */
const PULL = 41;
export type Pull = { number: number; done: string; doing: string; checks: { state: string }[] };
export type Work = { about: { tasks: { state: string }[] }; pulls: Pull[] };

const run = promisify(execFile);
export const PATIENCE = 20_000;
/** What fits in the picture at twice the size. */
export const CLOSE = 430;

async function freePort(): Promise<number> {
  const server = createServer().listen(0, "127.0.0.1");
  await new Promise((resolve) => server.once("listening", resolve));
  const address = server.address();
  await new Promise((resolve) => server.close(resolve));
  if (address === null || typeof address === "string") throw new Error("no free port");
  return address.port;
}

export async function until(what: string, isTrue: () => Promise<boolean>): Promise<void> {
  const end = Date.now() + PATIENCE;
  let last: unknown;
  while (!(await isTrue().catch((error: unknown) => void (last = error)))) {
    if (Date.now() > end) throw new Error(`waited too long for: ${what}`, { cause: last });
    await sleep(100);
  }
}

/** The made-up hanabotti, which touches nothing of the usual one. */
async function startStage(folder: string, scene: string | null) {
  const program = process.env.HANABOTTI ?? "hanabotti";
  const port = await freePort();
  const origin = `http://127.0.0.1:${port}`;
  const service = spawn(program, ["stage", "start", ...(scene ? [scene] : []), "--no-app", "--folder", folder, "--port", String(port)], { stdio: ["ignore", "ignore", "inherit"] });
  const ended = new Promise<void>((resolve) => service.once("close", () => resolve()));
  let isGone = false;
  void ended.then(() => (isGone = true));
  await until("hanabotti stage", async () => {
    if (isGone) return true;
    return (await fetch(`${origin}/api/board`)).ok;
  }).catch((error: unknown) => {
    service.kill();
    throw error;
  });
  if (isGone) throw new Error("hanabotti stage did not start");
  // The pages answer only with the key of the app, which leaves its hash there.
  const key = randomUUID();
  writeFileSync(join(folder, "app-key"), createHash("sha256").update(key).digest("hex"));
  return {
    origin,
    key,
    // It refuses while the story is not that far.
    next: () => until("hanabotti stage next", async () => {
      await run(program, ["stage", "next", "--folder", folder]);
      return true;
    }),
    stop: async () => {
      if (!isGone) await run(program, ["stage", "stop", "--folder", folder]);
      await ended;
    },
  };
}

/** Stands in for the app, so that the pages can answer. */
async function openPage(browser: Browser, origin: string, key: string): Promise<Page> {
  const context = await browser.newContext({ viewport: null, colorScheme: "light", locale: "ja-JP" });
  await context.addInitScript((key) => {
    const paths: Record<string, string> = { answer: "/api/questions/answer", comment: "/api/questions/comment", instruct: "/api/instructions", reach: "/api/reach" };
    const postMessage = async ({ action, body }: { action: string; body: unknown }) => {
      const headers = { "content-type": "application/json", "x-hanabotti": "1", "x-hanabotti-key": key };
      const response = await fetch(paths[action], { method: "POST", headers, body: JSON.stringify(body) });
      return response.ok ? null : response.text();
    };
    Object.assign(window, { webkit: { messageHandlers: { hanabotti: { postMessage } } } });
  }, key);
  const page = await context.newPage();
  const session = await context.newCDPSession(page);
  // The window of a browser without a screen still has room for its bars.
  const inner = await page.evaluate(() => ({ width: innerWidth, height: innerHeight }));
  const { windowId, bounds } = await session.send("Browser.getWindowForTarget");
  const [width, height] = [(bounds.width ?? 0) + PAGE.width - inner.width, (bounds.height ?? 0) + PAGE.height - inner.height];
  await session.send("Browser.setWindowBounds", { windowId, bounds: { width, height } });
  await page.goto(`${origin}/`);
  return page;
}

type Point = { x: number; y: number };
/** What a script films with. */
export type Studio = {
  page: Page;
  origin: string;
  next: () => Promise<void>;
  works: () => Promise<Work[]>;
  /** Waits for the first pull request. */
  pull: (what: string, isTrue: (pull: Pull) => boolean) => Promise<void>;
  /** Films a part of a scene as fast as it happens. */
  real: (scene: string, act: () => Promise<unknown>) => Promise<void>;
  /** Films a part in which nobody does anything, so that it may run faster. */
  wait: (scene: string, act: () => Promise<unknown>) => Promise<void>;
  look: (place: Locator | null, most?: number) => Promise<void>;
  lookFrom: (place: Locator, whole: Locator, above?: number) => Promise<void>;
  boxOf: (place: Locator) => Promise<Box>;
  point: (place: Locator, seconds?: number) => Promise<void>;
  press: (place: Locator) => Promise<void>;
  drag: (from: Point, to: Point, keys: string[], seconds?: number) => Promise<void>;
  /** Stays until the returned function is called. */
  hint: (rows: Hint["rows"]) => () => void;
  write: (text: string, seconds: number) => Promise<void>;
  scrollTo: (place: Locator) => Promise<void>;
};
export type Script = { /** Where the story starts. Null is before the user has asked for anything. */ scene: string | null; play: (studio: Studio) => Promise<void> };

/** Goes through the whole story once, and notes what the video needs of it. */
export async function shoot(folder: string, { scene, play }: Script): Promise<Film> {
  const pictures = join(folder, "film");
  const data = join(folder, "stage");
  for (const path of [pictures, data]) mkdirSync(path);
  const browser = await chromium.launch({ channel: "chrome", headless: true, args: ["--force-device-scale-factor=2"] });
  let stage: Awaited<ReturnType<typeof startStage>> | null = null;
  try {
    const { origin, key, next } = (stage = await startStage(data, scene));
    const page = await openPage(browser, origin, key);
    const film: Film = { parts: [], frames: [], moves: [{ from: 0, to: 0, x: 780, y: 520 }], presses: [], views: [], hints: [] };
    const began = Date.now() / 1000;
    const now = () => Date.now() / 1000 - began;

    const session = await page.context().newCDPSession(page);
    session.on("Page.screencastFrame", ({ data, metadata, sessionId }) => {
      void session.send("Page.screencastFrameAck", { sessionId });
      const at = (metadata.timestamp ?? Date.now() / 1000) - began;
      const file = join(pictures, `${film.frames.length}.jpg`);
      writeFileSync(file, Buffer.from(data, "base64"));
      film.frames.push({ at, file });
    });
    await session.send("Page.startScreencast", { format: "jpeg", quality: 92, maxWidth: PAGE.width * 2, maxHeight: PAGE.height * 2 });

    const part = async (scene: string, isWait: boolean, act: () => Promise<unknown>) => {
      const from = now();
      await act();
      film.parts.push({ scene, from, to: now(), isWait });
    };
    const real = (scene: string, act: () => Promise<unknown>) => part(scene, false, act);
    const wait = (scene: string, act: () => Promise<unknown>) => part(scene, true, act);
    const boxOf = async (place: Locator): Promise<Box> => {
      const box = await place.boundingBox();
      if (!box) throw new Error(`not on the page: ${place}`);
      return box;
    };
    /** Fills the picture with the top of the place, or with the whole page. */
    const look = async (place: Locator | null, most = PAGE.height) => {
      const box = place ? await boxOf(place) : { x: 0, y: 0, ...PAGE };
      const y = Math.max(0, box.y);
      film.views.push({ at: now(), box: { ...box, y, height: Math.min(most, box.height + box.y - y) } });
    };
    /** Puts a place that is part of a long page at the top of the picture, with that much of what is above it. */
    const lookFrom = async (place: Locator, whole: Locator, above = 40) => {
      const [{ y }, { x, width }] = [await boxOf(place), await boxOf(whole)];
      film.views.push({ at: now(), box: { x, y: y - above, width, height: CLOSE } });
    };
    const point = async (place: Locator, seconds = 0.7) => {
      const { x, y, width, height } = await boxOf(place);
      const [from, to] = [now(), { x: x + Math.min(width / 2, 160), y: y + height / 2 }];
      film.moves.push({ from, to: from + seconds, ...to });
      await sleep(seconds * 1000);
      await page.mouse.move(to.x, to.y);
    };
    const press = async (place: Locator) => {
      await point(place);
      await sleep(250);
      const { x, y } = film.moves[film.moves.length - 1];
      film.presses.push(now());
      await page.mouse.click(x, y);
    };
    const scrollTo = async (place: Locator) => {
      await place.evaluate((element) => element.scrollIntoView({ behavior: "smooth", block: "center" }));
      await sleep(900);
    };
    const works = async (): Promise<Work[]> => (await (await fetch(`${origin}/api/board`)).json()).works;
    /** The page follows the service a moment later. */
    const pull = async (what: string, isTrue: (pull: Pull) => boolean) => {
      await until(what, async () => (await works()).some(({ pulls }) => pulls.some((one) => one.number === PULL && isTrue(one))));
      await sleep(400);
    };
    /** Follows the pointer closely, because the page draws what is marked. */
    const drag = async (from: Point, to: Point, keys: string[], seconds = 1.6) => {
      const start = now();
      film.moves.push({ from: start, to: start + 0.6, ...from });
      await sleep(600);
      await page.mouse.move(from.x, from.y);
      for (const name of keys) await page.keyboard.down(name);
      await sleep(300);
      film.presses.push(now());
      await page.mouse.down();
      const began = now();
      film.moves.push({ from: began, to: began + seconds, ...to });
      for (let part = 0; part < 1; part = Math.min(1, (now() - began) / seconds)) {
        await page.mouse.move(from.x + (to.x - from.x) * ease(part), from.y + (to.y - from.y) * ease(part));
        await sleep(16);
      }
      await page.mouse.move(to.x, to.y);
      await sleep(300);
      await page.mouse.up();
      for (const name of keys) await page.keyboard.up(name);
    };
    const hint = (rows: Hint["rows"]) => {
      const from = now();
      return () => { film.hints.push({ from, to: now(), rows }); };
    };
    const write = async (text: string, seconds: number) => {
      for (const letter of text) {
        await page.keyboard.insertText(letter);
        await sleep((seconds * 1000) / text.length);
      }
    };

    await play({ page, origin, next, works, pull, real, wait, look, lookFrom, boxOf, point, press, drag, hint, write, scrollTo });
    return film;
  } finally {
    await browser.close();
    await stage?.stop();
  }
}
