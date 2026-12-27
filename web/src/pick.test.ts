import { describe, expect, it } from "vitest";
import type { WorkCard } from "./generated/WorkCard";
import { isSame, type Pick, pickedIn, pickIn, searchWith } from "./pick";

const task = (id: number, more = {}) => ({ id, title: `Task ${id}`, tickets: [], pulls: [], ...more });
const pull = (number: number, ticket: string | null = null) => ({ repo: "a/b", number, ticket });
const card = (tasks: object[], pulls: object[], tickets: string[] = []) => ({ pulls, about: { tasks, tickets, ticket_copies: [{ key: "D-9", state_type: "unstarted" }, { key: "D-10", state_type: "completed" }] } }) as unknown as WorkCard;

const work = card([task(8, { tickets: ["D-1", "D-4"] })], [], ["D-1", "D-2", "D-3", "D-4"]);
const build = card([task(1, { tickets: ["D-1"] }), task(2, { pulls: ["a/b#5"] }), task(3, { tickets: ["D-1"], pulls: ["a/b#5"] })], [pull(5, "D-2"), pull(6, "D-3"), pull(7)]);
const ids = (pick: Pick) => {
  const found = pickedIn(pick, work, build);
  return found && { tasks: found.tasks.map(({ id }) => id), pulls: found.pulls.map(({ number }) => number), own: found.own.map(({ id }) => id), tickets: found.tickets };
};

describe("the address", () => {
  it("keeps the page and brings the same choice back", () => {
    const picks: Pick[] = [{ kind: "task", id: 12 }, { kind: "ticket", key: "D-1" }, { kind: "pull", key: "a/b#5" }];
    for (const pick of picks) {
      const search = searchWith("?page=build", pick);
      expect(search).not.toContain("#");
      expect(new URLSearchParams(search).get("page")).toBe("build");
      expect(isSame(pickIn(search), pick)).toBe(true);
      expect(searchWith(search, null)).toBe("?page=build");
    }
    expect(searchWith("", null)).toBe("");
  });

  it("holds no choice when it is not one", () => {
    for (const search of ["", "?pick=", "?pick=task:x", "?pick=other:1", "?pick=ticket:"]) expect(pickIn(search)).toBeNull();
  });
});

describe("pickedIn", () => {
  it("has all tasks of a ticket, also those that have it only through a pull request", () => {
    expect(ids({ kind: "ticket", key: "D-1" })).toEqual({ tasks: [1, 3], pulls: [], own: [8], tickets: ["D-1"] });
    expect(ids({ kind: "ticket", key: "D-2" })).toEqual({ tasks: [2, 3], pulls: [], own: [], tickets: ["D-2"] });
  });

  it("has a pull request without a task", () => {
    expect(ids({ kind: "ticket", key: "D-3" })).toEqual({ tasks: [], pulls: [6], own: [], tickets: ["D-3"] });
    expect(ids({ kind: "pull", key: "a/b#7" })).toEqual({ tasks: [], pulls: [7], own: [], tickets: [] });
  });

  it("tells a ticket that only the project works on from one that has not begun", () => {
    expect(ids({ kind: "ticket", key: "D-4" })).toEqual({ tasks: [], pulls: [], own: [8], tickets: ["D-4"] });
    expect(ids({ kind: "ticket", key: "D-9" })).toEqual({ tasks: [], pulls: [], own: [], tickets: ["D-9"] });
  });

  it("says why there is nothing to show", () => {
    const missing = (key: string) => pickedIn({ kind: "ticket", key }, work, build)?.missing;
    expect(["D-1", "D-3", "D-4", "D-9", "D-10"].map(missing)).toEqual([null, null, "own", "none", "ended"]);
  });

  it("finds the tickets of a task", () => {
    expect(ids({ kind: "task", id: 3 })?.tickets).toEqual(["D-1", "D-2"]);
  });

  it("is nothing when it is gone", () => {
    expect([ids({ kind: "task", id: 99 }), ids({ kind: "ticket", key: "X-1" }), ids({ kind: "pull", key: "a/b#99" })]).toEqual([null, null, null]);
  });
});
