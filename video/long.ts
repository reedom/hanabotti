import { setTimeout as sleep } from "node:timers/promises";
import { CLOSE, PATIENCE, type Script, until } from "./studio.ts";

/** Follows one project from the first words of the user to the end, and shows how the other services take part. */
export const long: Script = {
  scene: null,
  play: async ({ page, origin, next, works, pull, real, wait, look, lookFrom, boxOf, point, press, drag, hint, write, scrollTo }) => {
    const list = page.getByRole("main");
    const main = list.getByRole("link", { name: "見積書の一覧を速くする", exact: true });
    const copies = list.getByRole("link", { name: "請求書の控えを自動で送る", exact: true });
    const tray = page.getByRole("complementary");
    const map = page.locator("section, div").filter({ has: page.locator(".route-key") }).last();
    /** One group of lines, once the tasks are in the same pull request. */
    const lines = map.locator("svg.lines:not(.route-steps)");
    /** Shows where one is, before the picture goes closer. */
    const arrive = async () => {
      await look(null);
      await sleep(900);
    };

    await list.getByRole("link", { name: "操作の履歴を残す", exact: true }).waitFor();
    await page.getByRole("button", { name: "会話", exact: true }).click();
    await arrive();

    await real("list", async () => {
      await sleep(1500);
      await look(list, CLOSE);
      await sleep(2700);
    });

    await real("goal", async () => {
      const field = tray.getByRole("textbox").first();
      await look(tray, CLOSE);
      await sleep(700);
      await press(field);
      await write("見積書の一覧が遅いです。1 万件でも、待たずに開けるようにしてください。", 2.2);
      await sleep(300);
      await press(tray.getByRole("button", { name: "始める" }));
      await sleep(500);
    });
    await wait("goal", () => main.waitFor({ timeout: PATIENCE }));
    await real("goal", async () => {
      await look(list, CLOSE);
      await sleep(700);
      await point(main);
      await sleep(900);
    });

    const card = tray.getByRole("button", { name: /1 ページに何件ずつ出しますか/ });
    await page.getByText("回答待ち 1 件").waitFor({ timeout: PATIENCE });
    await arrive();
    await real("arrives", async () => {
      await sleep(700);
      await press(page.getByRole("button", { name: /^回答待ち/ }));
      await card.waitFor();
      await sleep(300);
      await look(card, CLOSE);
      await sleep(2700);
    });
    const choice = tray.getByRole("radio").nth(1);
    await real("background", async () => {
      await sleep(2200);
      await scrollTo(choice);
      await look(tray.getByRole("group").first(), CLOSE);
      await sleep(3600);
    });

    const open = tray.getByRole("link", { name: "別のタブで開く" }).nth(1);
    // The film follows one tab. The app opens a tab for it, which looks the same.
    await open.evaluate((element) => element.removeAttribute("target"));
    const sheet = list.locator("iframe");
    await real("sheet", async () => {
      await scrollTo(tray.locator("iframe").nth(1));
      await look(tray.locator("figure").nth(1), CLOSE);
      await sleep(1300);
      await press(open);
      await sheet.waitFor();
      await look(null);
      await sleep(1900);
    });
    const inside = sheet.contentFrame();
    await real("touch", async () => {
      await look(sheet);
      await sleep(1000);
      await press(inside.getByRole("button", { name: "2", exact: true }));
      await sleep(1200);
      await press(inside.getByRole("button", { name: "3", exact: true }));
      await sleep(1500);
    });

    const panel = page.getByRole("dialog", { name: "選んだ所を聞く" });
    await real("ask", async () => {
      const { x, y, width, height } = await boxOf(inside.locator("#ahead"));
      const place = { from: { x: x + 5, y: y + 5 }, to: { x: x + Math.min(width, 380), y: y + height - 5 } };
      const hideHint = hint([
        { name: "文字を選ぶ", keys: "⌥ Option を押しながらドラッグ", isUsed: false },
        { name: "図を囲む", keys: "⌥ Option + ⌘ Command を押しながらドラッグ", isUsed: true },
      ]);
      await sleep(1000);
      await drag(place.from, place.to, ["Alt", "Meta"], 1);
      await panel.waitFor();
      await look(panel, CLOSE);
      await sleep(800);
      await write("これなに？", 0.6);
      await sleep(200);
      hideHint();
      await press(panel.getByRole("button", { name: "聞く", exact: true }));
      await sleep(300);
    });
    const reply = panel.locator('[data-author="agent"]').last();
    await wait("ask", () => reply.waitFor({ timeout: PATIENCE }));
    await real("ask", async () => {
      await scrollTo(reply);
      await look(reply, CLOSE);
      await sleep(3800);
    });

    await page.goto(`${origin}/`);
    await choice.waitFor();
    await scrollTo(choice);
    await look(tray.getByRole("group").first(), CLOSE);
    await sleep(900);
    await real("answer", async () => {
      await sleep(500);
      await press(choice);
      await sleep(400);
      await press(tray.getByRole("button", { name: "答えて片付ける" }));
      await sleep(400);
      await look(list, CLOSE);
      await sleep(700);
    });
    await wait("answer", async () => {
      await until("the work to begin", async () => (await works()).some(({ about }) => about.tasks.filter(({ state }) => state === "running").length === 4));
      await sleep(400);
    });
    await real("answer", async () => {
      await sleep(500);
      await press(main);
    });

    await page.getByText("4 体が作業中").waitFor({ timeout: PATIENCE });
    await arrive();
    const all = map.getByRole("group", { name: "これから作る PR を自動で進める範囲" });
    await real("choose", async () => {
      await sleep(500);
      await look(map);
      await sleep(1300);
      await press(all.getByRole("button", { name: "QA 確認まで" }));
      await sleep(1700);
    });
    const held = map.locator(".route-name").nth(1);
    const own = map.getByRole("group", { name: "この作業の PR を自動で進める範囲" });
    await real("hold", async () => {
      await press(held);
      await own.waitFor();
      await sleep(900);
      await press(own.getByRole("button", { name: "PR 作成まで" }));
      await sleep(2100);
      await press(held);
      await own.waitFor({ state: "detached" });
      await sleep(400);
    });
    await real("route", async () => {
      await sleep(700);
      await look(map);
      await sleep(1300);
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
    await real("route", () => sleep(2500));
    const tickets = list.getByRole("link", { name: "DEMO-12", exact: true }).last();
    await real("tickets", async () => {
      await tickets.evaluate((element) => element.scrollIntoView({ behavior: "smooth", block: "center" }));
      await sleep(700);
      await lookFrom(tickets, map, 90);
      await list.getByText("In Review").waitFor({ timeout: PATIENCE });
      await sleep(3600);
    });

    // An older project, because the work of this one takes less than a minute here.
    await page.goto(`${origin}/`);
    await list.getByRole("link", { name: "操作の履歴を残す", exact: true }).click();
    const time = page.getByRole("button", { name: "時間", exact: true });
    await scrollTo(time);
    await lookFrom(time, map, 30);
    await sleep(900);
    await real("time", async () => {
      await sleep(300);
      await press(time);
      await sleep(2700);
    });

    await page.goto(`${origin}/`);
    await main.click();
    await page.getByRole("button", { name: /^会話(?!と)/ }).click();
    const thread = tray.getByRole("textbox").first();
    const begin = tray.getByRole("button", { name: "始める" });
    const back = tray.getByRole("button", { name: /^スレッド一覧/ });
    const sorting = tray.getByRole("listitem").filter({ hasText: "一覧の並び順" });
    await thread.waitFor();
    await look(tray, CLOSE);
    await sleep(900);
    await real("threads", async () => {
      await press(thread);
      await write("CSV にも担当者の列を足せますか", 0.8);
      await press(begin);
      await tray.getByText("対応中").first().waitFor({ timeout: PATIENCE });
      await sleep(300);
      await press(back);
      await press(thread);
      await write("並び順は、日付の新しい順にしたい", 0.8);
      await press(begin);
      await back.waitFor();
      await sleep(300);
      await press(back);
    });
    await wait("between", () => sorting.getByText("新しい返事").waitFor({ timeout: PATIENCE }));
    await real("between", async () => {
      await sleep(1500);
      await press(sorting.locator("button.open"));
      await back.waitFor();
      await sleep(900);
      await press(thread);
      await write("同じ日のものは、金額の大きい順に", 0.8);
      await press(tray.getByRole("button", { name: "送る", exact: true }));
      await sleep(500);
      await press(back);
      await sleep(1300);
    });
    // The page keeps what stands beside it, and the next scenes need the questions there.
    await page.getByRole("button", { name: /^回答待ち/ }).click();

    await next();
    await page.goto(`${origin}/inbox`);
    const news = list.getByRole("listitem").filter({ hasText: "上限を決めてください" });
    await news.waitFor({ timeout: PATIENCE });
    await arrive();
    await real("review", async () => {
      await sleep(400);
      await look(list, CLOSE);
      await sleep(2500);
      await press(news.getByRole("button", { name: "済み", exact: true }));
      await news.waitFor({ state: "detached" });
      await sleep(300);
    });
    const row = page.locator(".pull-line").first();
    const range = page.locator(".pull-range");
    /** Goes to what the page says about the pull request, and has it at the top. */
    const openPull = async () => {
      await page.goto(`${origin}/`);
      await main.click();
      await page.getByRole("link", { name: /^PR/ }).first().click();
      await row.locator(".pull-name").click();
      await range.waitFor();
      await row.evaluate((element) => {
        element.style.scrollMarginTop = "100px";
        element.scrollIntoView({ block: "start" });
      });
      await lookFrom(row, row);
      await sleep(900);
    };
    await openPull();
    await real("review", () => sleep(2000));
    await wait("review", () => page.getByText(/再レビューを頼みました/).first().waitFor({ timeout: PATIENCE }));
    await real("review", async () => {
      await sleep(1300);
      await page.getByText(/上限を 200 件にした/).first().waitFor({ timeout: PATIENCE });
      await lookFrom(range, row, 10);
      await sleep(2500);
    });

    await page.goto(`${origin}/`);
    await copies.waitFor();
    await next();
    const text = tray.locator("textarea").first();
    await text.waitFor({ timeout: PATIENCE });
    await arrive();
    const send = tray.getByRole("button", { name: "この文面で送る" });
    await real("draft", async () => {
      await sleep(900);
      await look(tray.getByRole("button", { name: /この文面で聞いてよいですか/ }), CLOSE);
      await sleep(2000);
      await look(text, CLOSE);
      await sleep(600);
      await press(text);
      await page.keyboard.press("Meta+ArrowUp");
      await write("お疲れさまです。", 0.9);
      await sleep(700);
      await press(send);
      await send.waitFor({ state: "detached" });
      await sleep(700);
    });

    await copies.click();
    await list.getByText("控えを送る時刻を決める").last().waitFor();
    await arrive();
    await next();
    await real("replied", async () => {
      await look(list);
      await list.getByText("返事を読んで、時刻を決めている").first().waitFor({ timeout: PATIENCE });
      await sleep(2300);
    });
    await wait("replied", () => list.getByText("平日の朝 9 時に動く形で作っている").first().waitFor({ timeout: PATIENCE }));
    await real("replied", () => sleep(2000));

    await pull("the approval", ({ doing }) => doing === "確かめ終えました");
    await openPull();
    await page.getByText("レビュー承認済み").first().waitFor({ timeout: PATIENCE });
    await real("reach", async () => {
      await sleep(1300);
      await press(range.getByRole("button", { name: "QA 確認まで" }));
      await sleep(1300);
    });
    await wait("reach", () => pull("the QA check", ({ done }) => done === "qa"));
    await lookFrom(row, row);
    await sleep(900);
    await real("reach", () => sleep(2000));

    await page.goto(`${origin}/`);
    const decided = list.getByRole("link", { name: /^あとで理解する/ }).or(page.getByRole("link", { name: /^あとで理解する/ })).first();
    await decided.waitFor();
    await arrive();
    await real("decided", async () => {
      await sleep(500);
      await look(decided, CLOSE);
      await sleep(1300);
      await press(decided);
    });
    const read = page.getByRole("button", { name: "理解した", exact: true });
    await read.waitFor();
    await look(list, CLOSE);
    await sleep(900);
    await real("lesson", async () => {
      await sleep(4300);
      await scrollTo(read);
      await look(read, CLOSE);
      await sleep(500);
      await press(read);
      await sleep(900);
    });
  },
};
