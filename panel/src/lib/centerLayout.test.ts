import { describe, expect, it } from "vitest";

import {
  activateCenterTab,
  canSplitWithCenterTab,
  centerFocusKey,
  centerGroupNeighbor,
  centerGroupOfTab,
  centerGroups,
  focusCenterGroup,
  focusedCenterGroup,
  MAX_CENTER_GROUPS,
  moveCenterTab,
  parseCenterLayout,
  reconcileCenterLayout,
  singleCenterLayout,
  visibleCenterTabs,
  type CenterLayout,
} from "./centerLayout";

const OPEN = ["chat", "a.eps", "b.eps", "c.eps"];

function layoutWith(open: readonly string[] = OPEN): CenterLayout {
  return reconcileCenterLayout(singleCenterLayout(), open);
}

function tabsOf(layout: CenterLayout): string[][] {
  return centerGroups(layout.root).map((group) => group.tabs);
}

describe("reconcileCenterLayout", () => {
  it("fills a fresh layout with the open tabs in order, keeping its active tab", () => {
    const layout = layoutWith();
    expect(tabsOf(layout)).toEqual([OPEN]);
    expect(focusedCenterGroup(layout).active).toBe("chat");
  });

  it("returns the same object when nothing changes", () => {
    const layout = layoutWith();
    expect(reconcileCenterLayout(layout, OPEN)).toBe(layout);
  });

  it("moves the active tab to its neighbour in the same group when it closes", () => {
    const layout = activateCenterTab(layoutWith(), "b.eps");
    const next = reconcileCenterLayout(layout, ["chat", "a.eps", "c.eps"]);
    expect(focusedCenterGroup(next).active).toBe("c.eps");
    const last = reconcileCenterLayout(activateCenterTab(layoutWith(), "c.eps"), ["chat", "a.eps", "b.eps"]);
    expect(focusedCenterGroup(last).active).toBe("b.eps");
  });

  it("closes a group whose last tab closed and focuses the group that took its place", () => {
    const base = layoutWith();
    const split = moveCenterTab(base, "c.eps", focusedCenterGroup(base).id, "right");
    expect(centerGroups(split.root)).toHaveLength(2);
    expect(split.focused).toBe(centerGroupOfTab(split, "c.eps")!.id);
    const next = reconcileCenterLayout(split, ["chat", "a.eps", "b.eps"]);
    expect(tabsOf(next)).toEqual([["chat", "a.eps", "b.eps"]]);
    expect(next.focused).toBe(centerGroups(next.root)[0].id);
  });

  it("opens new tabs in the focused group", () => {
    const base = layoutWith();
    const split = moveCenterTab(base, "c.eps", focusedCenterGroup(base).id, "right");
    const next = reconcileCenterLayout(split, [...OPEN, "d.eps"]);
    expect(tabsOf(next)).toEqual([["chat", "a.eps", "b.eps"], ["c.eps", "d.eps"]]);
  });
});

describe("activateCenterTab", () => {
  it("focuses the group holding the tab and shows it", () => {
    const base = layoutWith();
    const split = moveCenterTab(base, "c.eps", focusedCenterGroup(base).id, "right");
    const left = centerGroups(split.root)[0];
    const next = activateCenterTab(split, "a.eps");
    expect(next.focused).toBe(left.id);
    expect(focusedCenterGroup(next).active).toBe("a.eps");
    expect(visibleCenterTabs(next)).toEqual(new Set(["a.eps", "c.eps"]));
  });

  it("adds an unknown tab to the end of the focused group", () => {
    const next = activateCenterTab(layoutWith(), "d.eps");
    expect(tabsOf(next)).toEqual([[...OPEN, "d.eps"]]);
    expect(focusedCenterGroup(next).active).toBe("d.eps");
  });
});

describe("moveCenterTab", () => {
  it("splits toward each edge with the tab in the new group", () => {
    const base = layoutWith();
    const target = focusedCenterGroup(base).id;
    for (const [zone, direction, first] of [
      ["left", "horizontal", true],
      ["right", "horizontal", false],
      ["top", "vertical", true],
      ["bottom", "vertical", false],
    ] as const) {
      const next = moveCenterTab(base, "b.eps", target, zone);
      expect(next.root.kind).toBe("split");
      if (next.root.kind !== "split") continue;
      expect(next.root.direction).toBe(direction);
      const opened = first ? next.root.a : next.root.b;
      expect(opened).toMatchObject({ tabs: ["b.eps"], active: "b.eps" });
      expect(next.focused).toBe(opened.id);
    }
  });

  it("moves into another group at an index and closes the emptied group", () => {
    const base = layoutWith();
    const split = moveCenterTab(base, "c.eps", focusedCenterGroup(base).id, "right");
    const right = centerGroups(split.root)[1];
    const moved = moveCenterTab(split, "a.eps", right.id, "center", 0);
    expect(tabsOf(moved)).toEqual([["chat", "b.eps"], ["a.eps", "c.eps"]]);
    expect(focusedCenterGroup(moved).active).toBe("a.eps");
    const back = moveCenterTab(moved, "c.eps", centerGroups(moved.root)[0].id, "center");
    const merged = moveCenterTab(back, "a.eps", centerGroups(back.root)[0].id, "center");
    expect(tabsOf(merged)).toEqual([["chat", "b.eps", "c.eps", "a.eps"]]);
    expect(merged.root.kind).toBe("leaf");
  });

  it("reorders within one group, counting the index on the strip before the move", () => {
    const base = layoutWith();
    const id = focusedCenterGroup(base).id;
    expect(tabsOf(moveCenterTab(base, "a.eps", id, "center", 3))).toEqual([["chat", "b.eps", "a.eps", "c.eps"]]);
    expect(tabsOf(moveCenterTab(base, "c.eps", id, "center", 0))).toEqual([["c.eps", "chat", "a.eps", "b.eps"]]);
  });

  it("refuses a split past the group cap unless the move empties its own group", () => {
    let layout = layoutWith(["chat", "a.eps", "b.eps", "c.eps", "d.eps"]);
    for (const tab of ["a.eps", "b.eps", "c.eps"]) {
      layout = moveCenterTab(layout, tab, centerGroupOfTab(layout, "chat")!.id, "right");
    }
    expect(centerGroups(layout.root)).toHaveLength(MAX_CENTER_GROUPS);
    const chatGroup = centerGroupOfTab(layout, "chat")!.id;
    expect(canSplitWithCenterTab(layout, "d.eps", chatGroup)).toBe(false);
    expect(moveCenterTab(layout, "d.eps", chatGroup, "bottom")).toBe(layout);
    // a.eps is alone in its group: moving it keeps four groups.
    expect(canSplitWithCenterTab(layout, "a.eps", chatGroup)).toBe(true);
    const moved = moveCenterTab(layout, "a.eps", chatGroup, "bottom");
    expect(centerGroups(moved.root)).toHaveLength(MAX_CENTER_GROUPS);
  });

  it("does nothing when a group's only tab is dropped on its own edge", () => {
    const base = layoutWith();
    const split = moveCenterTab(base, "c.eps", focusedCenterGroup(base).id, "right");
    const right = centerGroupOfTab(split, "c.eps")!;
    expect(canSplitWithCenterTab(split, "c.eps", right.id)).toBe(false);
    expect(moveCenterTab(split, "c.eps", right.id, "left")).toBe(split);
  });
});

describe("centerGroupNeighbor", () => {
  it("finds the overlapping group on each side", () => {
    const base = layoutWith();
    // [chat a] | ( [b] over [c] )
    let layout = moveCenterTab(base, "b.eps", focusedCenterGroup(base).id, "right");
    layout = moveCenterTab(layout, "c.eps", centerGroupOfTab(layout, "b.eps")!.id, "bottom");
    const left = centerGroupOfTab(layout, "chat")!;
    const top = centerGroupOfTab(layout, "b.eps")!;
    const bottom = centerGroupOfTab(layout, "c.eps")!;
    expect(centerGroupNeighbor(layout, "up")?.id).toBe(top.id);
    expect(centerGroupNeighbor(layout, "left")?.id).toBe(left.id);
    expect(centerGroupNeighbor(layout, "right")).toBeNull();
    const fromLeft = focusCenterGroup(layout, left.id);
    expect(centerGroupNeighbor(fromLeft, "right")?.id).toBe(top.id);
    expect(centerGroupNeighbor(fromLeft, "down")).toBeNull();
    expect(bottom.id).not.toBe(top.id);
  });

  it("reads Ctrl+Alt+Arrow only", () => {
    const key = (init: Partial<KeyboardEvent>) => ({
      altKey: false,
      ctrlKey: false,
      metaKey: false,
      shiftKey: false,
      key: "",
      ...init,
    });
    expect(centerFocusKey(key({ ctrlKey: true, altKey: true, key: "ArrowLeft" }))).toBe("left");
    expect(centerFocusKey(key({ altKey: true, key: "ArrowLeft" }))).toBeNull();
    expect(centerFocusKey(key({ ctrlKey: true, altKey: true, shiftKey: true, key: "ArrowUp" }))).toBeNull();
  });
});

describe("parseCenterLayout", () => {
  it("round-trips a stored layout", () => {
    const base = layoutWith();
    const split = moveCenterTab(base, "c.eps", focusedCenterGroup(base).id, "bottom");
    expect(parseCenterLayout(JSON.parse(JSON.stringify(split)))).toEqual(split);
  });

  it("rejects malformed trees, duplicate ids and layouts over the cap", () => {
    expect(parseCenterLayout(null)).toBeNull();
    expect(parseCenterLayout({ root: { kind: "split", id: "s", direction: "diagonal" } })).toBeNull();
    const leaf = { kind: "leaf", id: "x", tabs: ["chat"], active: "chat" };
    expect(parseCenterLayout({ root: { kind: "split", id: "s", direction: "horizontal", a: leaf, b: leaf } })).toBeNull();
    const leaves = Array.from({ length: 5 }, (_, i) => ({ kind: "leaf", id: `g${i}`, tabs: [`t${i}`], active: `t${i}` }));
    const deep = leaves.reduce<unknown>((acc, item, i) =>
      acc === null ? item : { kind: "split", id: `s${i}`, direction: "vertical", a: acc, b: item }, null);
    expect(parseCenterLayout({ root: deep, focused: "g0" })).toBeNull();
  });

  it("falls back to the first group when the focused id is unknown", () => {
    const parsed = parseCenterLayout({ root: { kind: "leaf", id: "g", tabs: ["chat"], active: "chat" }, focused: "nope" });
    expect(parsed?.focused).toBe("g");
  });
});

describe("review fixes", () => {
  it("leaves the layout alone when a tab is dropped on its own group's surface", () => {
    const base = layoutWith();
    expect(moveCenterTab(base, "a.eps", focusedCenterGroup(base).id, "center")).toBe(base);
  });

  it("keeps a given tab order in a single layout", () => {
    const layout = reconcileCenterLayout(singleCenterLayout("b.eps", ["chat", "a.eps", "b.eps"]), OPEN);
    expect(tabsOf(layout)).toEqual([OPEN]);
    expect(focusedCenterGroup(layout).active).toBe("b.eps");
  });
});
