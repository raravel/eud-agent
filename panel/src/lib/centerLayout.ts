/**
 * Editor-group layout of the center column: a binary tree whose leaves are
 * tab groups, each with its own ordered tabs and active tab. Every open tab
 * (the conversation included) lives in exactly one group. Pure data
 * operations; App owns the state and stores one layout per session inside
 * its center tab group.
 */

import type { PaneDirection } from "./paneLayout";

export interface CenterGroup {
  kind: "leaf";
  id: string;
  tabs: string[];
  active: string;
}

export interface CenterSplit {
  kind: "split";
  id: string;
  /** `horizontal` puts `a` left of `b`; `vertical` puts `a` above `b`. */
  direction: PaneDirection;
  a: CenterNode;
  b: CenterNode;
}

export type CenterNode = CenterGroup | CenterSplit;

export interface CenterLayout {
  root: CenterNode;
  /** The group new tabs open in and the tab keys act on. */
  focused: string;
}

/** Where a dragged tab lands relative to a group. */
export type CenterDropZone = "left" | "right" | "top" | "bottom" | "center";
export type CenterFocusDirection = "left" | "right" | "up" | "down";

/** At most this many groups are shown at once. */
export const MAX_CENTER_GROUPS = 4;

const CHAT_TAB = "chat";

let sequence = 0;

function newId(prefix: string): string {
  sequence += 1;
  const random =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID().slice(0, 8)
      : Math.random().toString(36).slice(2, 10);
  return `${prefix}-${random}-${sequence}`;
}

function group(tabs: string[], active: string): CenterGroup {
  return { kind: "leaf", id: newId("center-group"), tabs, active };
}

/**
 * One group showing `active`, holding `tabs` in that order (the tabs fill in
 * and drop out through reconciliation).
 */
export function singleCenterLayout(active: string = CHAT_TAB, tabs: readonly string[] = [active]): CenterLayout {
  const ordered = [...new Set(tabs.includes(active) ? tabs : [...tabs, active])];
  const only = group(ordered, active);
  return { root: only, focused: only.id };
}

/** Groups in reading order (a before b). */
export function centerGroups(node: CenterNode): CenterGroup[] {
  return node.kind === "leaf" ? [node] : [...centerGroups(node.a), ...centerGroups(node.b)];
}

export function focusedCenterGroup(layout: CenterLayout): CenterGroup {
  const groups = centerGroups(layout.root);
  return groups.find((candidate) => candidate.id === layout.focused) ?? groups[0];
}

export function centerGroupOfTab(layout: CenterLayout, tab: string): CenterGroup | undefined {
  return centerGroups(layout.root).find((candidate) => candidate.tabs.includes(tab));
}

/** The active tab of every group: the tabs on screen. */
export function visibleCenterTabs(layout: CenterLayout): Set<string> {
  return new Set(centerGroups(layout.root).map((candidate) => candidate.active));
}

function mapGroups(node: CenterNode, apply: (leaf: CenterGroup) => CenterNode | null): CenterNode | null {
  if (node.kind === "leaf") return apply(node);
  const a = mapGroups(node.a, apply);
  const b = mapGroups(node.b, apply);
  if (a === null) return b;
  if (b === null) return a;
  return a === node.a && b === node.b ? node : { ...node, a, b };
}

function same(a: CenterLayout, b: CenterLayout): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/**
 * Drops empty groups (a split with one empty side becomes the other side)
 * and moves focus off a removed group onto the first group of the subtree
 * that took its place.
 */
function pruneEmpty(root: CenterNode, focused: string): CenterLayout {
  let nextFocused = focused;
  const prune = (node: CenterNode): CenterNode | null => {
    if (node.kind === "leaf") return node.tabs.length === 0 ? null : node;
    const a = prune(node.a);
    const b = prune(node.b);
    if (a === null || b === null) {
      const kept = a ?? b;
      if (kept && centerGroups(node).some((leaf) => leaf.id === focused && leaf.tabs.length === 0)) {
        nextFocused = centerGroups(kept)[0].id;
      }
      return kept;
    }
    return a === node.a && b === node.b ? node : { ...node, a, b };
  };
  const pruned = prune(root);
  if (pruned === null) return singleCenterLayout();
  const groups = centerGroups(pruned);
  if (!groups.some((leaf) => leaf.id === nextFocused)) nextFocused = groups[0].id;
  return { root: pruned, focused: nextFocused };
}

/**
 * Fits the layout to the open tabs: tabs that closed leave their group (its
 * active tab moving to a neighbour in the same group), a tab named by two
 * groups stays in the first, open tabs no group holds join the focused group
 * in `openTabs` order, and groups left empty close. Returns `layout` itself
 * when nothing changes.
 */
export function reconcileCenterLayout(layout: CenterLayout, openTabs: readonly string[]): CenterLayout {
  const open = new Set(openTabs);
  const seen = new Set<string>();
  const filtered = mapGroups(layout.root, (leaf) => {
    const tabs = leaf.tabs.filter((tab) => {
      if (!open.has(tab) || seen.has(tab)) return false;
      seen.add(tab);
      return true;
    });
    let active = leaf.active;
    if (!tabs.includes(active)) {
      const index = leaf.tabs.indexOf(active);
      const before = index === -1 ? [] : leaf.tabs.slice(0, index).filter((tab) => tabs.includes(tab));
      active = tabs[before.length] ?? tabs[tabs.length - 1] ?? "";
    }
    return { ...leaf, tabs, active };
  }) as CenterNode;
  const missing = openTabs.filter((tab) => !seen.has(tab));
  let root = filtered;
  if (missing.length > 0) {
    const groups = centerGroups(root);
    const target = groups.find((leaf) => leaf.id === layout.focused) ?? groups[0];
    root = mapGroups(root, (leaf) =>
      leaf.id === target.id
        ? {
            ...leaf,
            tabs: [...leaf.tabs, ...missing],
            active: leaf.tabs.length === 0 ? missing[0] : leaf.active,
          }
        : leaf,
    ) as CenterNode;
  }
  const next = pruneEmpty(root, layout.focused);
  return same(next, layout) ? layout : next;
}

/**
 * Shows `tab`: the group holding it takes focus and shows it, and a tab no
 * group holds yet opens at the end of the focused group.
 */
export function activateCenterTab(layout: CenterLayout, tab: string): CenterLayout {
  const holder = centerGroupOfTab(layout, tab);
  const target = holder ?? focusedCenterGroup(layout);
  const root = mapGroups(layout.root, (leaf) =>
    leaf.id === target.id
      ? { ...leaf, tabs: holder ? leaf.tabs : [...leaf.tabs, tab], active: tab }
      : leaf,
  ) as CenterNode;
  const next = { root, focused: target.id };
  return same(next, layout) ? layout : next;
}

export function focusCenterGroup(layout: CenterLayout, groupId: string): CenterLayout {
  if (layout.focused === groupId) return layout;
  if (!centerGroups(layout.root).some((leaf) => leaf.id === groupId)) return layout;
  return { ...layout, focused: groupId };
}

/**
 * Whether `tab` can be dropped on an edge of `targetId`, splitting it: below
 * the group cap, or when the move empties the tab's own group (so the count
 * stays the same). Splitting a group with its own only tab does nothing.
 */
export function canSplitWithCenterTab(layout: CenterLayout, tab: string, targetId: string): boolean {
  const source = centerGroupOfTab(layout, tab);
  if (!source) return false;
  const emptiesSource = source.tabs.length === 1;
  if (emptiesSource && source.id === targetId) return false;
  return emptiesSource || centerGroups(layout.root).length < MAX_CENTER_GROUPS;
}

/**
 * Moves `tab` onto `targetId`. `center` puts it into that group (at `index`,
 * or the end); an edge splits the target and opens the tab in a new group on
 * that side. The moved tab becomes active and its group takes focus. A split
 * {@link canSplitWithCenterTab} refuses leaves the layout unchanged.
 */
export function moveCenterTab(
  layout: CenterLayout,
  tab: string,
  targetId: string,
  zone: CenterDropZone,
  index?: number,
): CenterLayout {
  const source = centerGroupOfTab(layout, tab);
  const groups = centerGroups(layout.root);
  if (!source || !groups.some((leaf) => leaf.id === targetId)) return layout;
  // Dropped back on its own group's surface: nothing moves.
  if (zone === "center" && source.id === targetId && index === undefined) return layout;
  if (zone !== "center" && !canSplitWithCenterTab(layout, tab, targetId)) return layout;

  const removed = mapGroups(layout.root, (leaf) => {
    if (leaf.id !== source.id) return leaf;
    const tabs = leaf.tabs.filter((candidate) => candidate !== tab);
    let active = leaf.active;
    if (active === tab) {
      const at = leaf.tabs.indexOf(tab);
      active = tabs[at] ?? tabs[at - 1] ?? "";
    }
    return { ...leaf, tabs, active };
  }) as CenterNode;

  let focused = targetId;
  let root: CenterNode;
  if (zone === "center") {
    root = mapGroups(removed, (leaf) => {
      if (leaf.id !== targetId) return leaf;
      const tabs = [...leaf.tabs];
      // An index counted on the strip before the tab left its own group.
      let at = index ?? tabs.length;
      if (source.id === targetId && index !== undefined && source.tabs.indexOf(tab) < index) at -= 1;
      tabs.splice(Math.max(0, Math.min(at, tabs.length)), 0, tab);
      return { ...leaf, tabs, active: tab };
    }) as CenterNode;
  } else {
    const opened = group([tab], tab);
    focused = opened.id;
    root = mapGroups(removed, (leaf) => {
      if (leaf.id !== targetId) return leaf;
      const direction: PaneDirection = zone === "left" || zone === "right" ? "horizontal" : "vertical";
      const first = zone === "left" || zone === "top";
      return {
        kind: "split",
        id: newId("center-split"),
        direction,
        a: first ? opened : leaf,
        b: first ? leaf : opened,
      };
    }) as CenterNode;
  }
  const next = pruneEmpty(root, focused);
  return same(next, layout) ? layout : next;
}

interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

function groupRects(node: CenterNode, rect: Rect, out: Map<string, Rect>): void {
  if (node.kind === "leaf") {
    out.set(node.id, rect);
    return;
  }
  if (node.direction === "horizontal") {
    groupRects(node.a, { ...rect, w: rect.w / 2 }, out);
    groupRects(node.b, { ...rect, x: rect.x + rect.w / 2, w: rect.w / 2 }, out);
  } else {
    groupRects(node.a, { ...rect, h: rect.h / 2 }, out);
    groupRects(node.b, { ...rect, y: rect.y + rect.h / 2, h: rect.h / 2 }, out);
  }
}

/**
 * The group next to the focused one in `direction`, judged on the tree's
 * even-split geometry: the nearest group on that side that overlaps it, or
 * null at the edge.
 */
export function centerGroupNeighbor(
  layout: CenterLayout,
  direction: CenterFocusDirection,
): CenterGroup | null {
  const rects = new Map<string, Rect>();
  groupRects(layout.root, { x: 0, y: 0, w: 1, h: 1 }, rects);
  const from = rects.get(focusedCenterGroup(layout).id);
  if (!from) return null;
  const eps = 1e-9;
  let best: { leaf: CenterGroup; distance: number; offset: number } | null = null;
  for (const leaf of centerGroups(layout.root)) {
    const rect = rects.get(leaf.id);
    if (!rect || leaf.id === layout.focused) continue;
    const horizontal = direction === "left" || direction === "right";
    const overlaps = horizontal
      ? rect.y < from.y + from.h - eps && rect.y + rect.h > from.y + eps
      : rect.x < from.x + from.w - eps && rect.x + rect.w > from.x + eps;
    if (!overlaps) continue;
    let distance: number;
    if (direction === "left") distance = from.x - (rect.x + rect.w);
    else if (direction === "right") distance = rect.x - (from.x + from.w);
    else if (direction === "up") distance = from.y - (rect.y + rect.h);
    else distance = rect.y - (from.y + from.h);
    if (distance < -eps) continue;
    const offset = horizontal
      ? Math.abs(rect.y + rect.h / 2 - (from.y + from.h / 2))
      : Math.abs(rect.x + rect.w / 2 - (from.x + from.w / 2));
    if (!best || distance < best.distance - eps || (Math.abs(distance - best.distance) <= eps && offset < best.offset)) {
      best = { leaf, distance, offset };
    }
  }
  return best?.leaf ?? null;
}

/** The focus direction of a Ctrl+Alt+Arrow key, or null for any other key. */
export function centerFocusKey(
  event: Pick<KeyboardEvent, "altKey" | "ctrlKey" | "metaKey" | "shiftKey" | "key">,
): CenterFocusDirection | null {
  if (!event.ctrlKey || !event.altKey || event.metaKey || event.shiftKey) return null;
  switch (event.key) {
    case "ArrowLeft":
      return "left";
    case "ArrowRight":
      return "right";
    case "ArrowUp":
      return "up";
    case "ArrowDown":
      return "down";
    default:
      return null;
  }
}

function parseNode(value: unknown, ids: Set<string>, depth: number): CenterNode | null {
  if (!value || typeof value !== "object" || depth > 8) return null;
  const raw = value as Record<string, unknown>;
  if (typeof raw.id !== "string" || ids.has(raw.id)) return null;
  ids.add(raw.id);
  if (raw.kind === "leaf") {
    const tabs = Array.isArray(raw.tabs)
      ? raw.tabs.filter((tab): tab is string => typeof tab === "string")
      : [];
    const active = typeof raw.active === "string" ? raw.active : (tabs[0] ?? "");
    return { kind: "leaf", id: raw.id, tabs, active };
  }
  if (raw.kind === "split" && (raw.direction === "horizontal" || raw.direction === "vertical")) {
    const a = parseNode(raw.a, ids, depth + 1);
    const b = parseNode(raw.b, ids, depth + 1);
    if (!a || !b) return null;
    return { kind: "split", id: raw.id, direction: raw.direction, a, b };
  }
  return null;
}

/** A stored layout, or null when it is malformed or over the group cap. */
export function parseCenterLayout(value: unknown): CenterLayout | null {
  if (!value || typeof value !== "object") return null;
  const raw = value as Record<string, unknown>;
  const root = parseNode(raw.root, new Set(), 0);
  if (!root || centerGroups(root).length > MAX_CENTER_GROUPS) return null;
  const focused = typeof raw.focused === "string" ? raw.focused : "";
  return pruneEmpty(root, focused);
}
