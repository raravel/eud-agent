/**
 * Center-column tab groups, one per session: the documents, reference
 * articles and DAT wiki / 사운드 tabs a session opened, the tab it last
 * showed, and how its tabs were split into editor groups. Switching sessions
 * swaps the whole group, and the groups persist per project in localStorage
 * so they come back after a restart.
 */

import { parseCenterLayout, type CenterLayout } from "./centerLayout";

export interface CenterTabReference {
  /** The tab id (`reference:<url or hit id>`). */
  id: string;
  /** The search hit the article is fetched with. */
  hitId: string;
  title: string;
}

export interface CenterTabGroup {
  documents: string[];
  references: CenterTabReference[];
  datWiki: boolean;
  sounds: boolean;
  active: string;
  /** The editor-group layout; absent in groups stored before splitting. */
  layout?: CenterLayout;
}

export type CenterTabGroups = Record<string, CenterTabGroup>;

/** Before editor groups: one tab strip per session. Read once, never written. */
const LEGACY_STORAGE_PREFIX = "eud-agent.centerTabs/1:";
const STORAGE_PREFIX = "eud-agent.centerTabs/2:";

export function emptyCenterTabGroup(): CenterTabGroup {
  return { documents: [], references: [], datWiki: false, sounds: false, active: "chat" };
}

function strings(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
}

function parseGroup(value: unknown): CenterTabGroup | null {
  if (!value || typeof value !== "object") return null;
  const raw = value as Record<string, unknown>;
  const references = Array.isArray(raw.references)
    ? raw.references.flatMap((item): CenterTabReference[] => {
        if (!item || typeof item !== "object") return [];
        const ref = item as Record<string, unknown>;
        return typeof ref.id === "string" && typeof ref.hitId === "string" && typeof ref.title === "string"
          ? [{ id: ref.id, hitId: ref.hitId, title: ref.title }]
          : [];
      })
    : [];
  const group: CenterTabGroup = {
    documents: strings(raw.documents),
    references,
    datWiki: raw.datWiki === true,
    sounds: raw.sounds === true,
    active: typeof raw.active === "string" ? raw.active : "chat",
  };
  const layout = parseCenterLayout(raw.layout);
  if (layout) group.layout = layout;
  return group;
}

export function parseCenterTabGroups(text: string | null): CenterTabGroups {
  if (!text) return {};
  try {
    const value: unknown = JSON.parse(text);
    if (!value || typeof value !== "object" || Array.isArray(value)) return {};
    const groups: CenterTabGroups = {};
    for (const [sessionId, raw] of Object.entries(value)) {
      const group = parseGroup(raw);
      if (group) groups[sessionId] = group;
    }
    return groups;
  } catch {
    return {};
  }
}

/** True when the group holds nothing worth remembering. */
export function isEmptyCenterTabGroup(group: CenterTabGroup): boolean {
  return (
    group.documents.length === 0 &&
    group.references.length === 0 &&
    !group.datWiki &&
    !group.sounds &&
    group.active === "chat" &&
    (group.layout === undefined || group.layout.root.kind === "leaf")
  );
}

/**
 * Drops the groups of sessions that no longer exist and empty groups, so the
 * stored map never outgrows the project's sessions.
 */
export function pruneCenterTabGroups(
  groups: CenterTabGroups,
  liveSessionIds: ReadonlySet<string>,
): CenterTabGroups {
  const next: CenterTabGroups = {};
  for (const [sessionId, group] of Object.entries(groups)) {
    if (liveSessionIds.has(sessionId) && !isEmptyCenterTabGroup(group)) next[sessionId] = group;
  }
  return next;
}

/**
 * The project's stored groups. A project stored before editor groups is read
 * from the old key (each session then shows one group); the old key is kept.
 */
export function loadCenterTabGroups(projectPath: string): CenterTabGroups {
  try {
    const stored = localStorage.getItem(`${STORAGE_PREFIX}${projectPath}`);
    if (stored !== null) return parseCenterTabGroups(stored);
    return parseCenterTabGroups(localStorage.getItem(`${LEGACY_STORAGE_PREFIX}${projectPath}`));
  } catch {
    return {};
  }
}

export function saveCenterTabGroups(projectPath: string, groups: CenterTabGroups): void {
  try {
    // Even an empty map is written: a missing key would read the old one.
    localStorage.setItem(`${STORAGE_PREFIX}${projectPath}`, JSON.stringify(groups));
  } catch {
    // Tab persistence is a convenience; the open tabs stay in this window.
  }
}

/**
 * The tab to show after a center tab key: Alt+1..8 picks that position,
 * Alt+9 the last tab, and Ctrl+PageUp/PageDown step with wrap-around.
 * Returns null for any other key.
 */
export function centerTabForKey(
  event: Pick<KeyboardEvent, "altKey" | "ctrlKey" | "metaKey" | "shiftKey" | "code" | "key">,
  tabIds: readonly string[],
  active: string,
): string | null {
  if (tabIds.length === 0 || event.metaKey || event.shiftKey) return null;
  if (event.altKey && !event.ctrlKey) {
    const match = /^Digit([1-9])$/.exec(event.code);
    if (!match) return null;
    const digit = Number(match[1]);
    if (digit === 9) return tabIds[tabIds.length - 1];
    return tabIds[digit - 1] ?? null;
  }
  if (event.ctrlKey && !event.altKey && (event.key === "PageUp" || event.key === "PageDown")) {
    const index = Math.max(0, tabIds.indexOf(active));
    const step = event.key === "PageUp" ? -1 : 1;
    return tabIds[(index + step + tabIds.length) % tabIds.length];
  }
  return null;
}
