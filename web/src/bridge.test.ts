import { afterEach, expect, test, vi } from "vitest";
import { noticeProblem, onPermission } from "./bridge";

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
