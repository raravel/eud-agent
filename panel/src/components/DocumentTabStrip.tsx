/**
 * Tab strip of one center tab group (Orca-style): the tabs this group holds,
 * the "대화" tab included when it lives here. Tabs activate the group's
 * surface; every tab but 대화 can be closed individually or all at once.
 * Tabs drag to reorder, onto another group's strip, or onto a group's edge to
 * split it (the drop zones belong to the group view); the context menu splits
 * without dragging. The strip owns no document state — App keeps open tabs,
 * per-path contents and the group layout.
 */
import { useEffect, useRef, useState, type DragEvent } from "react";
import { useTranslation } from "react-i18next";
import { MessageSquare, X, type LucideIcon } from "lucide-react";

import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { cn } from "@/lib/utils";

export type DocumentTabId = "chat" | string;

/** The drag payload type of a center tab. */
export const CENTER_TAB_DRAG_TYPE = "application/x-eud-center-tab";

export interface DocumentTab {
  /** "chat", the workspace-relative file path, or the virtual plan tab id. */
  id: DocumentTabId;
  label: string;
  /** Leading icon, used by the virtual plan tab. */
  icon?: LucideIcon;
}

export type CenterSplitSide = "right" | "down";

export interface DocumentTabStripProps {
  tabs: DocumentTab[];
  activeTab: DocumentTabId;
  /** Whether this strip's group has focus (its active tab is underlined). */
  focused?: boolean;
  onSelect(id: DocumentTabId): void;
  onClose(id: DocumentTabId): void;
  onCloseAll(): void;
  /** The tab being dragged anywhere in the window, or null. */
  draggingTab?: DocumentTabId | null;
  onTabDragStart?(id: DocumentTabId): void;
  onTabDragEnd?(): void;
  /** A dragged tab dropped on this strip at `index` (counted before the move). */
  onTabDrop?(id: DocumentTabId, index: number): void;
  /** Whether the tab can split its group from the context menu. */
  canSplit?(id: DocumentTabId): boolean;
  onSplit?(id: DocumentTabId, side: CenterSplitSide): void;
}

export function DocumentTabStrip({
  tabs,
  activeTab,
  focused = true,
  onSelect,
  onClose,
  onCloseAll,
  draggingTab = null,
  onTabDragStart,
  onTabDragEnd,
  onTabDrop,
  canSplit,
  onSplit,
}: DocumentTabStripProps) {
  const { t } = useTranslation();
  const documentCount = tabs.filter((tab) => tab.id !== "chat").length;
  const activeRef = useRef<HTMLDivElement | null>(null);
  const [dropIndex, setDropIndex] = useState<number | null>(null);
  // A tab picked by keyboard may sit outside the scrolled strip.
  useEffect(() => {
    activeRef.current?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [activeTab, tabs.length]);
  useEffect(() => {
    if (draggingTab === null) setDropIndex(null);
  }, [draggingTab]);

  const dragging = draggingTab !== null && onTabDrop !== undefined;
  const accept = (event: DragEvent) => {
    if (!dragging || !event.dataTransfer.types.includes(CENTER_TAB_DRAG_TYPE)) return false;
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    return true;
  };
  const drop = (event: DragEvent, index: number) => {
    if (!accept(event)) return;
    event.stopPropagation();
    const id = draggingTab;
    setDropIndex(null);
    if (id !== null) onTabDrop?.(id, index);
  };

  return (
    <div
      role="tablist"
      aria-label={t("workspace.tabs.label")}
      className="relative flex h-10 shrink-0 items-stretch gap-0.5 overflow-x-auto border-b border-border bg-card/40 px-1"
      onDragOver={(event) => {
        if (accept(event) && event.target === event.currentTarget) setDropIndex(tabs.length);
      }}
      onDragLeave={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropIndex(null);
      }}
      onDrop={(event) => drop(event, dropIndex ?? tabs.length)}
    >
      {tabs.map((tab, index) => {
        const active = tab.id === activeTab;
        const splittable = canSplit?.(tab.id) ?? false;
        return (
          <ContextMenu key={tab.id}>
            <ContextMenuTrigger asChild>
              <div
                ref={active ? activeRef : undefined}
                data-center-tab={tab.id}
                draggable={onTabDragStart !== undefined}
                onDragStart={(event) => {
                  event.dataTransfer.setData(CENTER_TAB_DRAG_TYPE, tab.id);
                  event.dataTransfer.effectAllowed = "move";
                  onTabDragStart?.(tab.id);
                }}
                onDragEnd={() => onTabDragEnd?.()}
                onDragOver={(event) => {
                  if (!accept(event)) return;
                  event.stopPropagation();
                  const box = event.currentTarget.getBoundingClientRect();
                  setDropIndex(event.clientX < box.left + box.width / 2 ? index : index + 1);
                }}
                onDrop={(event) => drop(event, dropIndex ?? index)}
                // Middle click closes, as in a browser; the mouse-down default
                // would start autoscroll.
                onMouseDown={(event) => {
                  if (event.button === 1) event.preventDefault();
                }}
                onAuxClick={(event) => {
                  if (event.button === 1 && tab.id !== "chat") onClose(tab.id);
                }}
                className={cn(
                  "group relative flex w-60 min-w-[120px] shrink items-stretch border-b-2 text-xs transition-colors",
                  active
                    ? cn("bg-background text-foreground", focused ? "border-primary" : "border-muted-foreground/40")
                    : "border-transparent text-muted-foreground hover:bg-muted hover:text-foreground",
                  draggingTab === tab.id && "opacity-50",
                )}
              >
                {dragging && dropIndex === index && (
                  <span aria-hidden="true" className="pointer-events-none absolute inset-y-1 -left-px w-0.5 rounded bg-primary" />
                )}
                {dragging && dropIndex === index + 1 && index === tabs.length - 1 && (
                  <span aria-hidden="true" className="pointer-events-none absolute inset-y-1 -right-px w-0.5 rounded bg-primary" />
                )}
                <button
                  type="button"
                  role="tab"
                  id={`document-tab-${tab.id}`}
                  aria-selected={active}
                  aria-controls={`document-panel-${tab.id}`}
                  aria-label={tab.id === "chat"
                      ? tab.label
                      : t("workspace.tabs.documentTab", { label: tab.label })}
                  title={tab.id.includes("/") ? tab.id : tab.label}
                  className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 px-2.5 outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                  onClick={() => onSelect(tab.id)}
                >
                  {tab.id === "chat" ? (
                    <MessageSquare className="size-3.5 shrink-0" aria-hidden="true" />
                  ) : tab.icon ? (
                    <tab.icon className="size-3.5 shrink-0" aria-hidden="true" />
                  ) : null}
                  <span className="min-w-0 flex-1 truncate text-left">{tab.label}</span>
                </button>
                {tab.id !== "chat" && (
                  <button
                    type="button"
                    aria-label={t("workspace.tabs.closeTab", { label: tab.label })}
                    title={t("workspace.tabs.closeTabTitle")}
                    className="mr-1 flex size-6 shrink-0 cursor-pointer items-center justify-center self-center rounded text-muted-foreground hover:bg-muted-foreground/20 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    onClick={() => onClose(tab.id)}
                  >
                    <X className="size-3.5" aria-hidden="true" />
                  </button>
                )}
              </div>
            </ContextMenuTrigger>
            <ContextMenuContent>
              <ContextMenuItem disabled={!splittable} onSelect={() => onSplit?.(tab.id, "right")}>
                {t("workspace.tabs.splitRight")}
              </ContextMenuItem>
              <ContextMenuItem disabled={!splittable} onSelect={() => onSplit?.(tab.id, "down")}>
                {t("workspace.tabs.splitDown")}
              </ContextMenuItem>
              {tab.id !== "chat" && (
                <>
                  <ContextMenuSeparator />
                  <ContextMenuItem onSelect={() => onClose(tab.id)}>
                    {t("workspace.tabs.close")}
                  </ContextMenuItem>
                </>
              )}
            </ContextMenuContent>
          </ContextMenu>
        );
      })}
      {documentCount > 0 && (
        <button
          type="button"
          className="ml-auto flex shrink-0 items-center px-2 text-[11px] text-muted-foreground hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          onClick={onCloseAll}
        >
          {t("workspace.tabs.closeAll")}
        </button>
      )}
    </div>
  );
}
