import { describe, expect, it } from "vitest";

import {
  centerTabForKey,
  emptyCenterTabGroup,
  loadCenterTabGroups,
  parseCenterTabGroups,
  pruneCenterTabGroups,
  saveCenterTabGroups,
} from "./centerTabGroups";

const key = (init: Partial<KeyboardEvent>) => ({
  altKey: false,
  ctrlKey: false,
  metaKey: false,
  shiftKey: false,
  code: "",
  key: "",
  ...init,
});

describe("centerTabForKey", () => {
  const tabs = ["chat", "src/a.eps", "src/b.eps", "virtual:sounds"];

  it("Alt+digit picks that position and Alt+9 the last tab", () => {
    expect(centerTabForKey(key({ altKey: true, code: "Digit1" }), tabs, "src/b.eps")).toBe("chat");
    expect(centerTabForKey(key({ altKey: true, code: "Digit3" }), tabs, "chat")).toBe("src/b.eps");
    expect(centerTabForKey(key({ altKey: true, code: "Digit9" }), tabs, "chat")).toBe("virtual:sounds");
    expect(centerTabForKey(key({ altKey: true, code: "Digit7" }), tabs, "chat")).toBeNull();
  });

  it("Ctrl+PageUp/PageDown step and wrap around", () => {
    expect(centerTabForKey(key({ ctrlKey: true, key: "PageDown" }), tabs, "chat")).toBe("src/a.eps");
    expect(centerTabForKey(key({ ctrlKey: true, key: "PageDown" }), tabs, "virtual:sounds")).toBe("chat");
    expect(centerTabForKey(key({ ctrlKey: true, key: "PageUp" }), tabs, "chat")).toBe("virtual:sounds");
  });

  it("ignores other keys and modifier mixes", () => {
    expect(centerTabForKey(key({ altKey: true, code: "ArrowLeft" }), tabs, "chat")).toBeNull();
    expect(centerTabForKey(key({ altKey: true, shiftKey: true, code: "Digit1" }), tabs, "chat")).toBeNull();
    expect(centerTabForKey(key({ ctrlKey: true, altKey: true, key: "PageUp" }), tabs, "chat")).toBeNull();
  });
});

describe("center tab group storage", () => {
  it("parses stored groups and drops malformed entries", () => {
    const groups = parseCenterTabGroups(
      JSON.stringify({
        s1: {
          documents: ["src/a.eps", 3],
          references: [{ id: "reference:x", hitId: "h", title: "T" }, { id: 1 }],
          datWiki: true,
          sounds: "yes",
          active: "src/a.eps",
        },
        s2: "broken",
      }),
    );
    expect(groups).toEqual({
      s1: {
        documents: ["src/a.eps"],
        references: [{ id: "reference:x", hitId: "h", title: "T" }],
        datWiki: true,
        sounds: false,
        active: "src/a.eps",
      },
    });
    expect(parseCenterTabGroups("not json")).toEqual({});
  });

  it("prunes deleted sessions and empty groups", () => {
    const kept = { ...emptyCenterTabGroup(), documents: ["src/a.eps"] };
    const pruned = pruneCenterTabGroups(
      { live: kept, gone: kept, empty: emptyCenterTabGroup() },
      new Set(["live", "empty"]),
    );
    expect(pruned).toEqual({ live: kept });
  });
});

describe("center tab group layouts", () => {
  it("keeps a stored layout and drops a malformed one", () => {
    const layout = {
      root: {
        kind: "split",
        id: "s",
        direction: "horizontal",
        a: { kind: "leaf", id: "g1", tabs: ["chat"], active: "chat" },
        b: { kind: "leaf", id: "g2", tabs: ["src/a.eps"], active: "src/a.eps" },
      },
      focused: "g2",
    };
    const groups = parseCenterTabGroups(
      JSON.stringify({
        s1: { documents: ["src/a.eps"], active: "src/a.eps", layout },
        s2: { documents: [], active: "chat", layout: { root: "broken" } },
      }),
    );
    expect(groups.s1.layout).toEqual(layout);
    expect(groups.s2.layout).toBeUndefined();
  });

  it("reads the old key until the new one is written, then never again", () => {
    localStorage.clear();
    const old = { s1: { ...emptyCenterTabGroup(), documents: ["src/a.eps"] } };
    localStorage.setItem("eud-agent.centerTabs/1:P", JSON.stringify(old));
    expect(loadCenterTabGroups("P").s1.documents).toEqual(["src/a.eps"]);
    saveCenterTabGroups("P", {});
    expect(loadCenterTabGroups("P")).toEqual({});
    expect(localStorage.getItem("eud-agent.centerTabs/1:P")).not.toBeNull();
  });

  it("treats a split layout as worth keeping", () => {
    const split = {
      ...emptyCenterTabGroup(),
      layout: {
        root: {
          kind: "split" as const,
          id: "s",
          direction: "vertical" as const,
          a: { kind: "leaf" as const, id: "a", tabs: ["chat"], active: "chat" },
          b: { kind: "leaf" as const, id: "b", tabs: ["virtual:plan"], active: "virtual:plan" },
        },
        focused: "a",
      },
    };
    expect(pruneCenterTabGroups({ live: split }, new Set(["live"]))).toEqual({ live: split });
  });
});
