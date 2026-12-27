import { execFile, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { promisify } from "node:util";
import { type Browser, chromium, type Locator, type Page } from "playwright-core";
import type { Part } from "./timeline.ts";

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
};

/** The one that the story opens. */
const PULL = 41;
type Pull = { number: number; done: string; doing: string; checks: { state: string }[] };
type Work = { about: { tasks: { state: string }[] }; pulls: Pull[] };

const run = promisify(execFile);
const PATIENCE = 20_000;
/** What fits in the picture at twice the size. */
const CLOSE = 430;

async function freePort(): Promise<number> {
  const server = createServer().listen(0, "127.0.0.1");
  await new Promise((resolve) => server.once("listening", resolve));
  const address = server.address();
  await new Promise((resolve) => server.close(resolve));
  if (address === null || typeof address === "string") throw new Error("no free port");
  return address.port;
}

async function until(what: string, isTrue: () => Promise<boolean>): Promise<void> {
  const end = Date.now() + PATIENCE;
  let last: unknown;
  while (!(await isTrue().catch((error: unknown) => void (last = error)))) {
    if (Date.now() > end) throw new Error(`waited too long for: ${what}`, { cause: last });
    await sleep(100);
  }
}

/** The made-up hanabotti, which touches nothing of the usual one. */
async function startStage(folder: string) {
  const program = process.env.HANABOTTI ?? "hanabotti";
  const port = await freePort();
  const origin = `http://127.0.0.1:${port}`;
  const service = spawn(program, ["stage", "start", "S1", "--no-app", "--folder", folder, "--port", String(port)], { stdio: ["ignore", "ignore", "inherit"] });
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
    const paths: Record<string, string> = { answer: "/api/questions/answer", reach: "/api/reach" };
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

/** Goes through the whole story once, and notes what the video needs of it. */
export async function shoot(folder: string): Promise<Film> {
  const pictures = join(folder, "film");
  const data = join(folder, "stage");
  for (const path of [pictures, data]) mkdirSync(path);
  const browser = await chromium.launch({ channel: "chrome", headless: true, args: ["--force-device-scale-factor=2"] });
  let stage: Awaited<ReturnType<typeof startStage>> | null = null;
  try {
    const { origin, key, next } = (stage = await startStage(data));
    const page = await openPage(browser, origin, key);
    const film: Film = { parts: [], frames: [], moves: [], presses: [], views: [] };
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
    /** Puts a place that is part of a long page at the top of the picture, with what names its columns. */
    const lookFrom = async (place: Locator, whole: Locator) => {
      const [{ y }, { x, width }] = [await boxOf(place), await boxOf(whole)];
      film.views.push({ at: now(), box: { x, y: y - 40, width, height: CLOSE } });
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

    const main = page.getByRole("link", { name: "見積書の一覧を速くする", exact: true });
    const tray = page.getByRole("complementary");
    const map = page.locator("section, div").filter({ has: page.locator(".route-key") }).last();
    await main.waitFor();
    await page.getByRole("button", { name: "会話", exact: true }).click();
    film.moves.push({ from: 0, to: 0, x: 780, y: 520 });
    await look(null);
    await sleep(500);

    await real("list", async () => {
      await sleep(1200);
      await look(page.getByRole("main"), CLOSE);
      await sleep(900);
      await point(main, 0.9);
      await sleep(600);
    });

    await real("question", async () => {
      await look(null);
      await next();
      await page.getByText("回答待ち 1 件").waitFor({ timeout: PATIENCE });
      await sleep(1100);
      const card = tray.getByRole("button", { name: /1 ページに何件ずつ出しますか/ });
      await press(page.getByRole("button", { name: /^回答待ち/ }));
      await sleep(300);
      await look(card, CLOSE);
      await tray.getByText("おすすめ", { exact: true }).waitFor();
      await sleep(1900);
      await scrollTo(tray.getByRole("radio").nth(1));
      await look(tray.getByRole("group").first(), CLOSE);
      await sleep(1100);
      await press(tray.getByRole("radio").nth(1));
      await sleep(300);
      const send = tray.getByRole("button", { name: "答えて片付ける" });
      await look(send, CLOSE);
      await sleep(400);
      await press(send);
      await sleep(500);
      await look(page.getByRole("main"), CLOSE);
      await sleep(700);
    });
    await wait("question", async () => {
      await until("the work to begin", async () => (await works()).some(({ about }) => about.tasks.filter(({ state }) => state === "running").length === 4));
      await sleep(400);
    });
    await real("question", async () => {
      await sleep(500);
      await press(main);
    });

    await page.getByText("4 体が作業中").waitFor({ timeout: PATIENCE });
    await look(map);
    await sleep(700);
    await real("route", () => sleep(1500));
    await next();
    // One group of lines, once the tasks are in the same pull request.
    const lines = map.locator("svg.lines:not(.route-steps)");
    await wait("route", async () => {
      await pull("the pull request", () => true);
      await until("the lines to meet", async () => (await lines.count()) === 1);
    });
    // The line above the map says that nobody works, while the project waits for the checks.
    await scrollTo(lines);
    await lookFrom(lines, map);
    await sleep(800);
    await real("route", () => sleep(1000));
    await next();
    await wait("route", () => pull("a failed check", ({ checks }) => checks.some(({ state }) => state === "failed")));
    await real("route", () => sleep(1200));
    await wait("route", () => pull("the repair", ({ doing }) => doing === "確かめ終えました"));
    await scrollTo(lines);
    await lookFrom(lines, map);
    await sleep(800);
    await real("route", () => sleep(1200));

    await page.getByRole("link", { name: /^PR/ }).first().click();
    const row = page.locator(".pull-line").first();
    await row.locator("button.opener").dispatchEvent("click");
    const range = page.locator(".pull-range");
    await range.waitFor();
    await row.evaluate((element) => {
      element.style.scrollMarginTop = "100px";
      element.scrollIntoView({ block: "start" });
    });
    await sleep(300);
    await lookFrom(row, row);
    await sleep(900);
    await real("reach", async () => {
      await sleep(1300);
      await press(range.getByRole("button", { name: "QA 確認まで" }));
      await sleep(1200);
    });
    await wait("reach", () => pull("the QA check", ({ done }) => done === "qa"));
    await lookFrom(row, row);
    await real("reach", () => sleep(1200));

    await page.goto(`${origin}/lessons`);
    const read = page.getByRole("button", { name: "理解した", exact: true });
    await read.waitFor();
    await look(null);
    await sleep(700);
    await real("lesson", async () => {
      await sleep(300);
      await look(page.getByRole("main"), CLOSE);
      await sleep(1900);
      await scrollTo(read);
      await look(read);
      await press(read);
      await sleep(900);
    });

    await page.goto(`${origin}/`);
    await main.waitFor();
    await look(null);
    await sleep(700);
    await real("empty", async () => {
      await sleep(900);
      await look(tray, CLOSE);
      await sleep(1000);
    });
    return film;
  } finally {
    await browser.close();
    await stage?.stop();
  }
}
