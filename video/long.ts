import { setTimeout as sleep } from "node:timers/promises";
import { CLOSE, PATIENCE, type Script, until } from "./studio.ts";

/** Follows one project from the first words of the user to the end, slowly enough for those who see it for the first time. */
export const long: Script = {
  scene: null,
  play: async ({ page, origin, next, works, pull, real, wait, look, lookFrom, boxOf, point, press, drag, write, scrollTo }) => {
    const list = page.getByRole("main");
    const main = list.getByRole("link", { name: "見積書の一覧を速くする", exact: true });
    const tray = page.getByRole("complementary");
    const map = page.locator("section, div").filter({ has: page.locator(".route-key") }).last();
    /** One group of lines, once the tasks are in the same pull request. */
    const lines = map.locator("svg.lines:not(.route-steps)");
    /** Shows where one is, before the picture goes closer. */
    const whole = async () => {
      await look(null);
      await sleep(1800);
    };
    /** After a cut, when nothing shows the way. */
    const arrive = async () => {
      await look(null);
      await sleep(900);
    };

    await list.getByRole("link", { name: "操作の履歴を残す", exact: true }).waitFor();
    await page.getByRole("button", { name: "会話", exact: true }).click();
    await arrive();

    await real("list", async () => {
      await sleep(2200);
      await look(list, CLOSE);
      await sleep(2700);
    });

    await real("goal", async () => {
      await whole();
      const field = tray.getByRole("textbox").first();
      await look(tray, CLOSE);
      await sleep(900);
      await press(field);
      await write("見積書の一覧が遅いです。1 万件でも、待たずに開けるようにしてください。", 3.2);
      await sleep(600);
      await press(tray.getByRole("button", { name: "始める" }));
      await sleep(1000);
    });
    await wait("goal", () => main.waitFor({ timeout: PATIENCE }));
    await real("goal", () => sleep(1200));
    await real("faces", async () => {
      await look(list, CLOSE);
      await sleep(1000);
      await point(main, 0.9);
      await sleep(2600);
    });
    await wait("read", () => page.getByText("回答待ち 1 件").waitFor({ timeout: PATIENCE }));
    await real("read", () => sleep(300));

    const card = tray.getByRole("button", { name: /1 ページに何件ずつ出しますか/ });
    await real("arrives", async () => {
      await whole();
      await press(page.getByRole("button", { name: /^回答待ち/ }));
      await card.waitFor();
      await sleep(400);
      await look(card, CLOSE);
      await sleep(3000);
    });
    const figure = tray.locator("iframe").first();
    const choice = tray.getByRole("radio").nth(1);
    await real("background", async () => {
      await sleep(6000);
      await scrollTo(figure);
      await look(figure, CLOSE);
      await sleep(4300);
      await scrollTo(choice);
      await look(tray.getByRole("group").first(), CLOSE);
      await sleep(5600);
    });

    const pager = figure.contentFrame().locator("#pager");
    const panel = page.getByRole("dialog", { name: "選んだ所を聞く" });
    await real("ask", async () => {
      await scrollTo(figure);
      await look(figure, CLOSE);
      await sleep(1000);
      const { x, y, width, height } = await boxOf(pager);
      await drag({ x: x + 6, y: y + 6 }, { x: x + width - 6, y: y + height - 6 }, { names: ["Alt", "Meta"], text: "⌥ Option と ⌘ Command を押しながら" });
      await panel.waitFor();
      await look(panel, CLOSE);
      await sleep(1200);
      await write("これなに？", 0.8);
      await sleep(400);
      await press(panel.getByRole("button", { name: "聞く", exact: true }));
      await sleep(600);
    });
    const reply = panel.locator('[data-author="agent"]').last();
    await wait("ask", () => reply.waitFor({ timeout: PATIENCE }));
    await real("ask", async () => {
      await scrollTo(reply);
      await look(reply, CLOSE);
      await sleep(6500);
    });
    await panel.getByRole("button", { name: "閉じる" }).click();
    await arrive();

    await real("answer", async () => {
      await scrollTo(choice);
      await look(tray.getByRole("group").first(), CLOSE);
      await sleep(1000);
      await press(choice);
      await sleep(600);
      const send = tray.getByRole("button", { name: "答えて片付ける" });
      await look(send, CLOSE);
      await sleep(900);
      await press(send);
      await sleep(600);
      await look(list, CLOSE);
      await sleep(800);
    });
    await wait("answer", async () => {
      await until("the work to begin", async () => (await works()).some(({ about }) => about.tasks.filter(({ state }) => state === "running").length === 4));
      await sleep(400);
    });
    await real("answer", async () => {
      await sleep(1000);
      await press(main);
    });

    await page.getByText("4 体が作業中").waitFor({ timeout: PATIENCE });
    await arrive();
    await real("route", async () => {
      await sleep(1300);
      await look(map);
      await sleep(1800);
    });
    await next();
    // Without the heading, which says that nobody works while the project waits for the checks.
    await wait("route", async () => {
      const steps = map.locator(".route-steps");
      await scrollTo(steps);
      await lookFrom(steps, map, 4);
      await pull("the pull request", () => true);
      await until("the lines to meet", async () => (await lines.count()) === 1);
    });
    await scrollTo(lines);
    await lookFrom(lines, map, 20);
    await sleep(800);
    await real("route", () => sleep(1500));

    await next();
    await pull("a failed check", ({ checks }) => checks.some(({ state }) => state === "failed"));
    await page.getByText("まとめ役が対応中").first().waitFor({ timeout: PATIENCE });
    await look(null);
    await real("repair", async () => {
      await sleep(1300);
      await lookFrom(lines, map);
      await sleep(2000);
    });
    await wait("repair", () => pull("the repair", ({ doing }) => doing === "確かめ終えました"));
    await scrollTo(lines);
    await lookFrom(lines, map);
    await sleep(800);
    await real("repair", () => sleep(1600));

    await page.getByRole("link", { name: /^PR/ }).first().click();
    const row = page.locator(".pull-line").first();
    await row.waitFor();
    await arrive();
    const range = page.locator(".pull-range");
    await real("reach", async () => {
      await sleep(1000);
      await press(row.locator(".pull-name"));
      await range.waitFor();
      await row.evaluate((element) => {
        element.style.scrollMarginTop = "100px";
        element.scrollIntoView({ behavior: "smooth", block: "start" });
      });
      await sleep(700);
      await lookFrom(row, row);
      await sleep(1800);
      await press(range.getByRole("button", { name: "QA 確認まで" }));
      await sleep(1500);
    });
    await wait("merge", () => pull("the QA check", ({ done }) => done === "qa"));
    await lookFrom(row, row);
    await sleep(900);
    await real("merge", () => sleep(2500));

    await page.goto(`${origin}/`);
    await main.waitFor();
    await arrive();
    const stop = page.getByRole("button", { name: "すべて止める" });
    await real("stop", async () => {
      await sleep(1000);
      await look(stop, CLOSE);
      await point(stop, 1.2);
      await sleep(2500);
    });

    await page.goto(`${origin}/lessons`);
    const read = page.getByRole("button", { name: "理解した", exact: true });
    await read.waitFor();
    await arrive();
    await real("lesson", async () => {
      await sleep(1000);
      await look(list, CLOSE);
      await sleep(12000);
    });
    await real("understood", async () => {
      await scrollTo(read);
      await look(read, CLOSE);
      await sleep(2000);
      await press(read);
      await sleep(1500);
    });

    await page.goto(`${origin}/`);
    await main.waitFor();
    await arrive();
    await real("empty", async () => {
      await sleep(1500);
      await look(tray, CLOSE);
      await sleep(2500);
    });
  },
};
