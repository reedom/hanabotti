import { setTimeout as sleep } from "node:timers/promises";
import { CLOSE, PATIENCE, type Script, until } from "./studio.ts";

/** Shows the main points of one project in a minute. */
export const short: Script = {
  scene: "S1",
  play: async ({ page, origin, next, works, pull, real, wait, look, lookFrom, point, press, scrollTo }) => {
    const main = page.getByRole("link", { name: "見積書の一覧を速くする", exact: true });
    const tray = page.getByRole("complementary");
    const map = page.locator("section, div").filter({ has: page.locator(".route-key") }).last();
    await main.waitFor();
    await page.getByRole("button", { name: "会話", exact: true }).click();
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
  },
};
