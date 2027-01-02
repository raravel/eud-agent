/**
 * One pane of the chat tab's split layout: a session header and that
 * session's conversation, read from its own store. Only the focused pane
 * (the selected session) takes input; the others show their session live and
 * take focus on click.
 */
import i18n from "@/lib/i18n";
import { useTranslation } from "react-i18next";
import { useSyncExternalStore, type ReactNode } from "react";
import { Columns2, Maximize2, Minimize2, Rows2, Square, X } from "lucide-react";

import { ConversationLog } from "@/components/ConversationLog";
import { SessionGames } from "@/components/SessionGames";
import type { SessionActivity } from "@/components/SessionSidebar";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { useDefaultLayout } from "react-resizable-panels";
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable";
import type { WorkerStatusKind } from "@/lib/protocol";
import { WORKER_PROFILE_LABELS, type WorkerProfile } from "@/lib/workerProfiles";
import {
  paneSizeStorage,
  type PaneDirection,
} from "@/lib/paneLayout";
import { cn } from "@/lib/utils";
import type { LogEntry, PanelStore } from "@/state/store";

export function workerStatusLabel(status: WorkerStatusKind): string {
  return i18n.t(`chat.pane.workerStatus.${status}`);
}

export interface SessionPaneProps {
  sessionId: string;
  name: string;
  providerLabel: string;
  activity: SessionActivity;
  store: PanelStore;
  focused: boolean;
  /** Name of the parent session when this session is a background worker. */
  workerParentName?: string;
  workerStatus?: WorkerStatusKind;
  readonly workerProfile?: WorkerProfile;
  canSplit: boolean;
  canClose: boolean;
  maximized?: boolean;
  onToggleMaximize?(): void;
  cancellable: boolean;
  onFocus(): void;
  onSplit(direction: PaneDirection): void;
  onClose(): void;
  onCancel(): void;
  /** Focused pane only: suggestion chips and message editing. */
  onSuggestion?: (text: string) => void;
  suggestionsEnabled?: boolean;
  onEditMessage?: (entry: LogEntry) => void;
  editDisabled?: boolean;
  /** Interactive cards (a question to answer) under the focused pane's log. */
  children?: ReactNode;
}

function ActivityText({ activity }: { activity: SessionActivity }) {
  const { t } = useTranslation();
  switch (activity) {
    case "running_read":
      return <span className="text-primary">{t("chat.pane.analyzing")}</span>;
    case "running_write":
      return <span className="text-primary">{t("chat.pane.changing")}</span>;
    case "waiting_input":
      return <span className="text-amber-400">{t("chat.pane.needsAnswer")}</span>;
    case "review":
      return <span className="text-amber-400">{t("chat.pane.needsReview")}</span>;
    default:
      return null;
  }
}

/**
 * One split of the pane tree: two resizable panes. Sizes persist per split id
 * through the library's default-layout storage.
 */
export function PaneSplitView<N extends { id: string }>({
  split,
  renderNode,
}: {
  split: { id: string; direction: PaneDirection; a: N; b: N };
  renderNode(node: N): ReactNode;
}) {
  const { t } = useTranslation();
  const { defaultLayout, onLayoutChanged } = useDefaultLayout({
    id: `eud-agent.pane-split:${split.id}`,
    panelIds: [split.a.id, split.b.id],
    storage: paneSizeStorage,
  });
  return (
    <ResizablePanelGroup
      id={split.id}
      orientation={split.direction}
      defaultLayout={defaultLayout}
      onLayoutChanged={onLayoutChanged}
    >
      <ResizablePanel id={split.a.id} minSize="15%" className="h-full min-h-0 min-w-0">
        {renderNode(split.a)}
      </ResizablePanel>
      <ResizableHandle
        withHandle
        aria-label={
          split.direction === "horizontal"
            ? t("chat.pane.resizeHorizontal")
            : t("chat.pane.resizeVertical")
        }
      />
      <ResizablePanel id={split.b.id} minSize="15%" className="h-full min-h-0 min-w-0">
        {renderNode(split.b)}
      </ResizablePanel>
    </ResizablePanelGroup>
  );
}

function PaneAction({
  label,
  disabled,
  onClick,
  children,
}: {
  label: string;
  disabled?: boolean;
  onClick(): void;
  children: ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          type="button"
          size="icon"
          variant="ghost"
          className="size-7"
          aria-label={label}
          disabled={disabled}
          onClick={(event) => {
            event.stopPropagation();
            onClick();
          }}
        >
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}

export function SessionPane({
  sessionId,
  name,
  providerLabel,
  activity,
  store,
  focused,
  workerParentName,
  workerStatus,
  workerProfile,
  canSplit,
  canClose,
  maximized,
  onToggleMaximize,
  cancellable,
  onFocus,
  onSplit,
  onClose,
  onCancel,
  onSuggestion,
  suggestionsEnabled,
  onEditMessage,
  editDisabled,
  children,
}: SessionPaneProps) {
  const { t } = useTranslation();
  const state = useSyncExternalStore(store.subscribe, store.getState, store.getState);
  const awaitsInput = !focused && (state.ask !== null || state.phase === "plan_review");
  return (
    <section
      aria-label={t(focused ? "chat.pane.labelFocused" : "chat.pane.label", { name })}
      data-session-id={sessionId}
      data-focused={focused ? "true" : "false"}
      onMouseDownCapture={(event) => {
        if (!focused && !(event.target as Element).closest("[data-pane-actions]")) onFocus();
      }}
      onFocusCapture={(event) => {
        if (!focused && !event.target.closest("[data-pane-actions]")) onFocus();
      }}
      className="flex h-full min-h-0 w-full min-w-0 flex-col overflow-hidden"
    >
      <div
        className={cn(
          "@container group/pane flex h-9 shrink-0 items-center gap-2 px-3 text-xs",
          focused ? "bg-muted/65 text-foreground" : "bg-background text-muted-foreground",
        )}
      >
        <span className="min-w-0 flex-1 truncate font-medium" title={name}>
          {name}
        </span>
        {workerParentName !== undefined && (
          <Badge
            variant="outline"
            className="hidden max-w-44 shrink justify-start border-transparent text-muted-foreground @min-[24rem]:flex group-hover/pane:hidden group-focus-within/pane:hidden"
            title={`${workerProfile ? WORKER_PROFILE_LABELS[workerProfile] : t("chat.pane.worker")} · ${workerParentName}`}
          >
            <span className="shrink-0">{workerProfile ? WORKER_PROFILE_LABELS[workerProfile] : t("chat.pane.worker")} ·</span>
            <span className="min-w-0 truncate">{workerParentName}</span>
          </Badge>
        )}
        {workerStatus !== undefined && (
          <span className="shrink-0 text-muted-foreground">
            {workerStatusLabel(workerStatus)}
          </span>
        )}
        {canClose && (
          <span className="hidden shrink-0 text-[11px] text-muted-foreground @min-[26rem]:inline-block group-hover/pane:hidden group-focus-within/pane:hidden">
            {providerLabel}
          </span>
        )}
        {awaitsInput ? (
          <Badge variant="secondary" className="shrink-0 text-amber-600 dark:text-amber-400">
            {t("chat.pane.needsAnswer")}
          </Badge>
        ) : (
          <span className="hidden min-w-0 shrink truncate @min-[36rem]:block">
            <ActivityText activity={activity} />
          </span>
        )}
        <div
          data-pane-actions
          className={cn(
            "flex shrink-0 items-center overflow-x-auto text-muted-foreground transition-opacity",
            maximized ? "max-w-full" : "max-w-0 opacity-0 group-hover/pane:max-w-full group-hover/pane:opacity-100 focus-within:max-w-full focus-within:opacity-100 [@media(hover:none)]:max-w-full [@media(hover:none)]:opacity-100",
          )}
        >
          {canSplit && !maximized && (
            <>
              <PaneAction label={t("chat.pane.splitHorizontal")} onClick={() => onSplit("horizontal")}>
                <Columns2 className="size-4" aria-hidden="true" />
              </PaneAction>
              <PaneAction label={t("chat.pane.splitVertical")} onClick={() => onSplit("vertical")}>
                <Rows2 className="size-4" aria-hidden="true" />
              </PaneAction>
            </>
          )}
          {canClose && onToggleMaximize && (
            <PaneAction label={t(maximized ? "chat.pane.restore" : "chat.pane.maximize")} onClick={onToggleMaximize}>
              {maximized ? <Minimize2 className="size-4" /> : <Maximize2 className="size-4" />}
            </PaneAction>
          )}
          {cancellable && (
            <PaneAction label={t("chat.pane.stop")} onClick={onCancel}>
              <Square className="size-3.5" aria-hidden="true" />
            </PaneAction>
          )}
          {canClose && (
            <PaneAction label={t("chat.pane.close")} onClick={onClose}>
              <X className="size-4" aria-hidden="true" />
            </PaneAction>
          )}
        </div>
      </div>
      <ConversationLog
        log={state.log}
        phase={state.phase}
        turn={state.turn}
        pendingSteers={state.pendingSteers}
        ragLoading={state.rag === "loading"}
        onSuggestion={focused ? onSuggestion : undefined}
        suggestionsEnabled={focused && suggestionsEnabled}
        onEditMessage={focused ? onEditMessage : undefined}
        editDisabled={!focused || editDisabled}
      />
      <SessionGames key={sessionId} sessionId={sessionId} />
      {focused && children}
    </section>
  );
}
