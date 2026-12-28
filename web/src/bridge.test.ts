import { afterEach, expect, test, vi } from "vitest";
import type { Shown } from "./generated/Shown";
import { noticeProblem, onPermission, onShown } from "./bridge";

afterEach(() => vi.unstubAllGlobals());

test("the page follows the permission that the app reports", () => {
  const hanabottiEvents = new EventTarget();
  const page: { hanabottiEvents: EventTarget; hanabottiPermission?: string } = { hanabottiEvents };
  vi.stubGlobal("window", page);
  const heard: (string | null)[] = [noticeProblem()];
  const stop = onPermission(() => heard.push(noticeProblem()));
  const report = (permission: string) => {
    page.hanabottiPermission = permission;
    hanabottiEvents.dispatchEvent(new Event("permission"));
  };
  for (const permission of ["refused", "mute", "allowed"]) report(permission);
  stop();
  report("refused");
  expect(heard).toEqual([null, expect.stringContaining("許可されていない"), expect.stringContaining("音"), null]);
});

test("a browser and an older app show no problem", () => {
  vi.stubGlobal("window", {});
  onPermission(() => {})();
  expect(noticeProblem()).toBeNull();
});

test("the page hears once what is left to do, also from before it was drawn", () => {
  const hanabottiEvents = new EventTarget();
  const page: { hanabottiEvents: EventTarget; hanabottiShown?: Shown } = { hanabottiEvents, hanabottiShown: { kind: "behind" } };
  vi.stubGlobal("window", page);
  const heard: Shown[] = [];
  const stop = onShown((shown) => heard.push(shown));
  const report = (shown: Shown) => {
    page.hanabottiShown = shown;
    hanabottiEvents.dispatchEvent(new Event("shown"));
  };
  report({ kind: "select", group: "shop" });
  stop();
  onShown((shown) => heard.push(shown))();
  report({ kind: "behind" });
  expect(heard).toEqual([{ kind: "behind" }, { kind: "select", group: "shop" }]);
});

test("a browser and an older app tell nothing about it", () => {
  vi.stubGlobal("window", {});
  const listener = vi.fn();
  onShown(listener)();
  expect(listener).not.toHaveBeenCalled();
});
