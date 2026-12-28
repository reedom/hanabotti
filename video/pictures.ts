/** Takes the pictures of the README from scratch, of the made-up hanabotti. */
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import type { Locator, Page } from "playwright-core";
import { type Box, PATIENCE, type Script, shoot } from "./studio.ts";

/** GitHub shows a picture about 830 wide, so a page as wide as the film would have letters too small to read. */
const WINDOW = { width: 1300, height: 760 };
const MOST_BYTES = 500_000;
const TARGET = fileURLToPath(new URL("../docs/images/", import.meta.url));
const MAIN = "見積書の一覧を速くする";

/** Around all of the places, with some of what is around them. */
async function around(places: Locator[], margin: number): Promise<Box> {
  const boxes = await Promise.all(places.map((place) => place.boundingBox()));
  const found = boxes.filter((box) => box !== null);
  if (found.length < places.length) throw new Error("a place of the picture is not on the page");
  const [left, top] = [Math.min(...found.map(({ x }) => x)) - margin, Math.min(...found.map(({ y }) => y)) - margin];
  const right = Math.max(...found.map(({ x, width }) => x + width)) + margin;
  const bottom = Math.max(...found.map(({ y, height }) => y + height)) + margin;
  return { x: Math.max(0, left), y: Math.max(0, top), width: right - Math.max(0, left), height: bottom - Math.max(0, top) };
}

const pathOf = (name: string) => join(TARGET, `${name}.png`);
const take = (page: Page, name: string, clip?: Box) => page.screenshot({ path: pathOf(name), animations: "disabled", clip });

/** Of the page alone, because the window of a browser without a screen has a smallest size. */
async function resize(page: Page, { width, height }: { width: number; height: number }) {
  page.setDefaultTimeout(PATIENCE);
  const session = await page.context().newCDPSession(page);
  await session.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 2, mobile: false });
}

async function openMain(page: Page) {
  await page.getByRole("main").getByRole("link", { name: MAIN, exact: true }).click();
}

const PICTURES: Record<string, Script> = {
  overview: {
    scene: "S10",
    play: async ({ page }) => {
      await resize(page, WINDOW);
      await openMain(page);
      await page.getByText("4 体が作業中").waitFor({ timeout: PATIENCE });
      await page.getByRole("button", { name: /^回答待ち/ }).click();
      await page.getByRole("complementary").getByText(/^全体/).first().click();
      await page.getByRole("button", { name: "この文面で送る" }).waitFor({ timeout: PATIENCE });
      await sleep(600);
      await take(page, "overview", { x: 0, y: 0, ...WINDOW });
    },
  },
  question: {
    scene: "S9",
    play: async ({ page }) => {
      // The whole card, which is longer than a window.
      await resize(page, { ...WINDOW, height: 2600 });
      await openMain(page);
      await page.getByRole("button", { name: /^回答待ち/ }).click();
      const title = page.getByRole("button", { name: /1 件も無いときに、何を出しますか/ });
      const card = page.locator('[id^="question-"]').filter({ has: title });
      await title.click();
      await card.getByRole("radio").nth(1).click();
      await sleep(600);
      await take(page, "question", await around([title, card.getByRole("button", { name: "答えて次へ" })], 8));
    },
  },
  route: {
    scene: "S2",
    play: async ({ page, next }) => {
      await resize(page, WINDOW);
      await openMain(page);
      await page.getByText("4 体が作業中").waitFor({ timeout: PATIENCE });
      const map = page.locator("section, div").filter({ has: page.locator(".route-key") }).last();
      await next();
      await page.getByText("2 体が作業中").waitFor({ timeout: PATIENCE });
      await sleep(300);
      await take(page, "route", await around([map], 12));
    },
  },
  ask: {
    scene: "S3",
    play: async ({ page, drag, write }) => {
      // The reply stands below what was asked, and all of it has to show.
      await resize(page, { ...WINDOW, height: 1000 });
      const open = page.getByRole("complementary").getByRole("link", { name: "別のタブで開く" }).first();
      await page.getByRole("button", { name: /^回答待ち/ }).click();
      // One tab is enough. The app opens another one, which looks the same.
      await open.evaluate((element) => element.removeAttribute("target"));
      await open.click();
      const sheet = page.getByRole("main").locator("iframe");
      const inside = sheet.contentFrame();
      const pages = await around([inside.getByText("前へ"), inside.getByText("次へ")], 0);
      await drag(pages, { x: pages.x + pages.width, y: pages.y + pages.height }, { names: ["Alt", "Meta"], text: "" }, 0.6);
      const panel = page.getByRole("dialog", { name: "選んだ所を聞く" });
      await panel.waitFor();
      await write("これなに？", 0.2);
      await panel.getByRole("button", { name: "聞く", exact: true }).click();
      await panel.locator('[data-author="agent"]').last().waitFor({ timeout: PATIENCE });
      for (const code of await panel.locator("details[open] > summary").all()) await code.click();
      await sleep(600);
      await take(page, "ask", await around([inside.getByRole("button", { name: "いま" }), inside.locator(".list"), panel], 14));
    },
  },
  reach: {
    scene: "S4",
    play: async ({ page }) => {
      await resize(page, WINDOW);
      await openMain(page);
      await page.getByRole("link", { name: /^PR/ }).first().click();
      const row = page.locator(".pull-line").first();
      await row.locator(".pull-name").click();
      const range = page.locator(".pull-range");
      await range.getByRole("button", { name: "QA 確認まで" }).click();
      // Soon after that it is merged, and "PR 作成まで" is no choice any more.
      await row.getByText(/QA 確認まで自動で進めるようにした/).waitFor({ timeout: PATIENCE });
      await take(page, "reach", await around([page.getByRole("heading", { name: /^進行中/ }), row, range], 12));
    },
  },
};

mkdirSync(TARGET, { recursive: true });
execFileSync("sips", ["-s", "format", "png", "-Z", "256", fileURLToPath(new URL("../app/AppIcon.icns", import.meta.url)), "--out", pathOf("icon")], { stdio: "ignore" });
const wanted = process.argv.slice(2);
const chosen = Object.entries(PICTURES).filter(([name]) => wanted.length === 0 || wanted.includes(name));
// Each one has to stop its own hanabotti, even when another fails.
const taken = await Promise.allSettled(chosen.map(async ([name, script]) => {
  const folder = mkdtempSync(join(tmpdir(), "hanabotti-pictures-"));
  try {
    await shoot(folder, script);
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
  const { size } = statSync(pathOf(name));
  if (size > MOST_BYTES) throw new Error(`${name}: ${size} バイトは、上限の ${MOST_BYTES} バイトより大きい`);
  console.log(pathOf(name), size);
}));
for (const [at, one] of taken.entries()) {
  if (one.status === "fulfilled") continue;
  console.error(`${chosen[at][0]}:`, one.reason);
  process.exitCode = 1;
}
