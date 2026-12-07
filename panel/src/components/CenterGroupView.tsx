/**
 * One group of the center column's editor-group layout: its tab strip and
 * the surfaces of its tabs. While a tab is dragged, a drop layer covers the
 * surface (iframes included, so a previewed page cannot swallow the drag):
 * the outer quarter of each side splits the group toward that side and the
 * middle moves the tab into it.
 */
import { useEffect, useState, type DragEvent, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import {
  CENTER_TAB_DRAG_TYPE,
  DocumentTabStrip,
  type DocumentTabStripProps,
} from "@/components/DocumentTabStrip";
import type { CenterDropZone } from "@/lib/centerLayout";
import { cn } from "@/lib/utils";

/** The drop zone under a pointer at fractions (x, y) of the surface. */
export function centerDropZone(x: number, y: number, canSplit: boolean): CenterDropZone {
  if (!canSplit) return "center";
  const edges: [CenterDropZone, number][] = [
    ["left", x],
    ["right", 1 - x],
    ["top", y],
    ["bottom", 1 - y],
  ];
  const [zone, distance] = edges.reduce((best, edge) => (edge[1] < best[1] ? edge : best));
  return distance < 0.25 ? zone : "center";
}

const ZONE_CLASS: Record<CenterDropZone, string> = {
  left: "inset-y-0 left-0 w-1/2",
  right: "inset-y-0 right-0 w-1/2",
  top: "inset-x-0 top-0 h-1/2",
  bottom: "inset-x-0 bottom-0 h-1/2",
  center: "inset-0",
};

export interface CenterGroupViewProps
  extends Omit<DocumentTabStripProps, "focused"> {
  groupId: string;
  /** One-based position, for the group's accessible name. */
  index: number;
  focused: boolean;
  /** Whether the dragged tab may split this group. */
  canSplitHere: boolean;
  onFocus(): void;
  /** The dragged tab dropped on the surface. */
  onZoneDrop(zone: CenterDropZone): void;
  children: ReactNode;
}

export function CenterGroupView({
  groupId,
  index,
  focused,
  canSplitHere,
  onFocus,
  onZoneDrop,
  children,
  ...strip
}: CenterGroupViewProps) {
  const { t } = useTranslation();
  const [zone, setZone] = useState<CenterDropZone | null>(null);
  const dragging = strip.draggingTab != null;
  useEffect(() => {
    if (!dragging) setZone(null);
  }, [dragging]);
  const zoneAt = (event: DragEvent<HTMLDivElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    return centerDropZone(
      (event.clientX - box.left) / Math.max(1, box.width),
      (event.clientY - box.top) / Math.max(1, box.height),
      canSplitHere,
    );
  };
  return (
    <section
      aria-label={t("workspace.tabs.groupLabel", { index })}
      data-center-group={groupId}
      data-focused={focused ? "true" : "false"}
      onMouseDownCapture={() => {
        if (!focused) onFocus();
      }}
      onFocusCapture={() => {
        if (!focused) onFocus();
      }}
      className="flex h-full min-h-0 w-full min-w-0 flex-col overflow-hidden"
    >
      <DocumentTabStrip {...strip} focused={focused} />
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {children}
        {dragging && (
          <div
            data-testid="center-drop-layer"
            aria-hidden="true"
            className="absolute inset-0 z-20"
            onDragOver={(event) => {
              if (!event.dataTransfer.types.includes(CENTER_TAB_DRAG_TYPE)) return;
              event.preventDefault();
              event.dataTransfer.dropEffect = "move";
              const next = zoneAt(event);
              if (next !== zone) setZone(next);
            }}
            onDragLeave={() => setZone(null)}
            onDrop={(event) => {
              if (!event.dataTransfer.types.includes(CENTER_TAB_DRAG_TYPE)) return;
              event.preventDefault();
              const dropped = zoneAt(event);
              setZone(null);
              onZoneDrop(dropped);
            }}
          >
            {zone && (
              <div
                className={cn(
                  "pointer-events-none absolute rounded-sm border-2 border-primary/70 bg-primary/15 transition-all",
                  ZONE_CLASS[zone],
                )}
              />
            )}
          </div>
        )}
      </div>
    </section>
  );
}
