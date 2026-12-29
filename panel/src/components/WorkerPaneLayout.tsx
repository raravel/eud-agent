import { useEffect, useRef, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Bot, Check, ChevronDown, ChevronRight, MessageSquare } from "lucide-react";

import { ConversationLog } from "@/components/ConversationLog";
import { workerStatusLabel } from "@/components/SessionPane";
import {
  Dialog, DialogContent, DialogDescription, DialogTitle, DialogTrigger,
} from "@/components/ui/dialog";
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuRadioGroup,
  DropdownMenuRadioItem, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import type { PaneLeaf } from "@/lib/paneLayout";
import type { WorkerRecord } from "@/lib/protocol";
import { cn } from "@/lib/utils";
import type { PanelStore } from "@/state/store";

interface Target {
  leaf: PaneLeaf;
  name: string;
  worker: boolean;
}

interface Navigation {
  targets: Target[];
  selected: string | null;
  onSelect(id: string): void;
}

export function PaneTargetPicker({ targets, selected, onSelect }: Navigation) {
  const { t } = useTranslation();
  const current = targets.find(({ leaf }) => leaf.sessionId === selected);
  if (!current || targets.length < 2) return null;
  const Icon = current.worker ? Bot : MessageSquare;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button type="button" aria-label={t("chat.pane.target")} aria-description={current.name} title={current.name}
          className="inline-flex h-7 min-w-0 max-w-full cursor-pointer items-center gap-1.5 rounded-md bg-muted px-2 text-xs text-foreground hover:bg-accent">
          <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
          <span className="truncate">{current.name}</span>
          <ChevronDown aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" side="top" className="max-w-[min(20rem,85vw)]">
        <DropdownMenuRadioGroup value={current.leaf.sessionId} onValueChange={onSelect}>
          {targets.map(({ leaf, name, worker }) => {
            const Mark = worker ? Bot : MessageSquare;
            return (
              <DropdownMenuRadioItem key={leaf.id} value={leaf.sessionId}>
                <Mark aria-hidden className="size-4" />
                <span className="truncate">{name}</span>
              </DropdownMenuRadioItem>
            );
          })}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function WorkerPaneLayout({
  targets, selected, onSelect, renderPane, results,
}: Navigation & { renderPane(leaf: PaneLeaf): ReactNode; results: ReactNode }) {
  const { t } = useTranslation();
  const active = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    active.current?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [selected]);
  const [main, ...workers] = targets;
  const mainSelected = selected === main.leaf.sessionId;
  return (
    <div className="@container/agents flex min-h-0 min-w-0 flex-1 flex-col" data-worker-layout>
      <div role="group" aria-label={t("chat.pane.tabs")}
        className="flex shrink-0 gap-1 overflow-x-auto px-2 py-1 @min-[820px]/agents:hidden">
        {targets.map(({ name, leaf, worker }) => {
          const Icon = worker ? Bot : MessageSquare;
          const focused = selected === leaf.sessionId;
          return (
            <button key={leaf.id} type="button" aria-pressed={focused} title={name}
              ref={focused ? active : undefined}
              className="flex max-w-48 shrink-0 cursor-pointer items-center gap-1.5 rounded-md px-2.5 py-1.5 text-xs text-muted-foreground hover:bg-muted/50 aria-pressed:bg-muted aria-pressed:text-foreground"
              onClick={() => onSelect(leaf.sessionId)}>
              <Icon aria-hidden className="size-3.5 shrink-0" />
              <span className="truncate">{worker ? name : t("chat.pane.main")}</span>
            </button>
          );
        })}
      </div>
      <div className="flex min-h-0 flex-1">
        <div className={cn("min-w-0 flex-1 @min-[820px]/agents:block", !mainSelected && "hidden")}>
          {renderPane(main.leaf)}
        </div>
        <div className={cn(
          "min-w-0 flex-1 flex-col @min-[820px]/agents:flex @min-[820px]/agents:flex-[0_0_38%] @min-[820px]/agents:border-l @min-[820px]/agents:border-border/60",
          mainSelected ? "hidden" : "flex",
        )}>
          {workers.map(({ leaf }) => (
            <div key={leaf.id} className={cn(
              "min-h-0 flex-1 @min-[820px]/agents:block @min-[820px]/agents:not-first:border-t @min-[820px]/agents:border-border/60",
              selected !== leaf.sessionId && "hidden",
            )}>
              {renderPane(leaf)}
            </div>
          ))}
        </div>
      </div>
      {results && <div className="@min-[820px]/agents:ml-auto @min-[820px]/agents:w-[38%]">{results}</div>}
    </div>
  );
}

export function WorkerResults({ items }: { items: { worker: WorkerRecord; store: PanelStore }[] }) {
  const { t } = useTranslation();
  return (
    <div role="group" aria-label={t("chat.pane.results")}
      className="mx-auto flex w-full max-w-[824px] shrink-0 gap-1 overflow-x-auto px-3 py-1">
      {items.map(({ worker, store }) => {
        const status = workerStatusLabel(worker.status.kind);
        const state = store.getState();
        return (
          <Dialog key={worker.id}>
            <DialogTrigger asChild>
              <button type="button" aria-label={t("chat.pane.showResult", { name: worker.title })}
                className="flex h-8 max-w-full shrink-0 cursor-pointer items-center gap-1.5 rounded-md px-2 text-xs text-muted-foreground hover:bg-muted hover:text-foreground">
                {worker.status.kind === "settled" && <Check className="size-3.5 shrink-0" />}
                <span className="truncate">{worker.title}</span>
                <span className="shrink-0">{status}</span>
                <ChevronRight className="size-3.5 shrink-0" />
              </button>
            </DialogTrigger>
            <DialogContent className="flex h-[min(80vh,44rem)] flex-col sm:max-w-[824px]" closeLabel={t("chat.pane.close")}>
              <DialogTitle className="pr-6">{worker.title} · {status}</DialogTitle>
              <DialogDescription className="max-h-[30%] overflow-y-auto whitespace-pre-wrap">
                {worker.status.kind === "failed" ? worker.status.reason : worker.summary || worker.goal}
              </DialogDescription>
              <ConversationLog phase="ready" log={state.log} />
            </DialogContent>
          </Dialog>
        );
      })}
    </div>
  );
}
