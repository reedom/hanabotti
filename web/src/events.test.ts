import { afterEach, expect, test, vi } from "vitest";
import { isAwake, listen } from "./events";

class Stream extends EventTarget {
  static opened: Stream[] = [];
  isClosed = false;
  constructor(readonly url: string) {
    super();
    Stream.opened.push(this);
  }
  close() {
    this.isClosed = true;
  }
}

class Page extends EventTarget {
  constructor(public visibilityState: DocumentVisibilityState) {
    super();
  }
  turn(state: DocumentVisibilityState) {
    this.visibilityState = state;
    this.dispatchEvent(new Event("visibilitychange"));
  }
}

function start(hanabottiEvents?: EventTarget, page = new Page("visible")) {
  Stream.opened = [];
  vi.stubGlobal("window", { hanabottiEvents });
  vi.stubGlobal("document", page);
  vi.stubGlobal("EventSource", Stream);
  const heard: string[] = [];
  return { heard, stop: listen(() => heard.push("change"), () => heard.push("loss")) };
}

afterEach(() => vi.unstubAllGlobals());

test("a page of the app opens no stream of its own", () => {
  const shared = new EventTarget();
  const { heard, stop } = start(shared);
  expect(heard).toEqual(["change"]);
  for (const name of ["changed", "lost", "changed"]) shared.dispatchEvent(new Event(name));
  expect(heard).toEqual(["change", "change", "loss", "change"]);
  stop();
  shared.dispatchEvent(new Event("changed"));
  expect(heard).toHaveLength(4);
  expect(Stream.opened).toEqual([]);
});

test("a page in a browser, or in an older app, opens a stream", () => {
  const { heard, stop } = start();
  const [stream] = Stream.opened;
  expect(stream?.url).toBe("/api/events?client=web");
  for (const name of ["open", "changed", "error"]) stream?.dispatchEvent(new Event(name));
  expect(heard).toEqual(["change", "change", "loss"]);
  stop();
  expect(stream?.isClosed).toBe(true);
});

const open = () => Stream.opened.filter(({ isClosed }) => !isClosed);

test("a page in a browser has a stream only while the user sees it", () => {
  const page = new Page("visible");
  const { heard, stop } = start(undefined, page);
  open()[0]?.dispatchEvent(new Event("open"));
  page.turn("hidden");
  expect(open()).toEqual([]);
  expect(heard).toEqual(["change"]);
  page.turn("visible");
  // It loads once the stream is there, so that no change falls between the two.
  expect(heard).toEqual(["change"]);
  open()[0]?.dispatchEvent(new Event("open"));
  expect(heard).toEqual(["change", "change"]);
  open()[0]?.dispatchEvent(new Event("error"));
  expect(heard).toEqual(["change", "change", "loss"]);
  stop();
  page.turn("hidden");
  page.turn("visible");
  expect(open()).toEqual([]);
});

test("turning back and forth leaves one stream and loads once", () => {
  const page = new Page("visible");
  const { heard } = start(undefined, page);
  for (const state of ["hidden", "visible", "hidden", "visible", "visible"] as const) page.turn(state);
  expect(open()).toHaveLength(1);
  open()[0]?.dispatchEvent(new Event("open"));
  expect(heard).toEqual(["change"]);
});

test("a page that opens out of sight loads once and has no stream until the user sees it", () => {
  const page = new Page("hidden");
  const { heard } = start(undefined, page);
  expect(heard).toEqual(["change"]);
  expect(Stream.opened).toEqual([]);
  page.turn("visible");
  expect(open()).toHaveLength(1);
});

test("a page of the app hears the news out of sight as well", () => {
  const shared = new EventTarget();
  const { heard } = start(shared, new Page("hidden"));
  shared.dispatchEvent(new Event("changed"));
  expect(heard).toEqual(["change", "change"]);
  expect(isAwake()).toBe(true);
});
