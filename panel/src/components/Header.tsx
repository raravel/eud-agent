/**
 * Header (features/06 ## Behaviors → Status visibility): app title, project
 * name (from `status`), connection-state transitions (연결 중 → 연결됨 →
 * 재연결 중), and the RAG model state with elapsed seconds while loading
 * (`rag_warmup` started → done, elapsed formatted via lib/progress). Korean
 * labels throughout.
 */
import i18n from "@/lib/i18n";
import { useTranslation } from "react-i18next";
import {
  AppWindow,
  ExternalLink,
  FolderKanban,
  Hammer,
  MapIcon,
  PanelRightClose,
  PanelRightOpen,
  Play,
  Settings,
  SlidersHorizontal,
  Smartphone,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import { formatElapsed } from "@/lib/progress";
import type { Phase } from "@/state/store";

/** RAG model lifecycle for the header pill. `idle` shows no pill. */
export type RagState = "idle" | "loading" | "ready" | "unavailable";

export interface HeaderProps {
  /** Native project name from the `status` event ("" when unknown). */
  project: string;
  /** Whether the in-process Tauri transport is currently open. */
  connected: boolean;
  /** Panel phase — distinguishes "connecting" from "retry" wording. */
  phase: Phase;
  /** RAG model state + elapsed seconds (App tracks rag_warmup timing). */
  rag?: { state: RagState; elapsedSec?: number };
  /**
   * Whether the configured native project can currently be read.
   * When unavailable, the project notice carries the recovery instruction.
   */
  projectAvailable?: boolean;
  /** Whether the native project is open and its source list is available. */
  hasProject?: boolean;
  /** Build the project on the user's own request; the verdict opens 빌드 결과. */
  onProjectBuild?: () => void;
  /** True while that build runs — the trigger stays disabled until it settles. */
  projectBuilding?: boolean;
  /** Start the last built map in the play window; without it there is no Play button. */
  onPlay?: () => void;
  /** True while the play window opens. */
  playOpening?: boolean;
  /** True while a game is open or the `status` event reports a build. */
  playDisabled?: boolean;
  /** Open or focus the separate Map Agent workbench window. */
  onOpenMapAgent?: () => void;
  /** Open the Map window on its "맵 속성" dialog (제목·설명·플레이어·포스). */
  onOpenMapProperties?: () => void;
  /** Open the project's source map in the configured SCMDraft 2 (설정 → 컴파일). */
  onOpenScmdraft?: () => void;
  /** Toggle the project tools sidebar. */
  onProjectPanelToggle?: () => void;
  /** Whether the project tools sidebar is currently visible. */
  projectPanelOpen?: boolean;
  /** Open the general app settings dialog. */
  onSettingsOpen?: () => void;
  /** Return to the project launcher without changing project until a choice succeeds. */
  onProjectSwitch?: () => void;
  /** Open another project in its own window, keeping this one open. */
  onOpenNewWindow?: () => void;
  /** Open 폰 연결: remote access setup and the pairing QR in one dialog. */
  onPhoneConnect?: () => void;

}
/** One status pill descriptor: label + tone classes + whether it is in flight. */
interface Pill {
  label: string;
  tone: string;
  /** True while the state is transitional — the dot pulses. */
  busy?: boolean;
}

/**
 * Connection-state label + pill tone. A readable native project with no open
 * source list gets a no-project suffix; project unavailability is rendered by
 * ConnectionNotice instead.
 */
function connState(
  connected: boolean,
  phase: Phase,
  projectAvailable: boolean,
  hasProject: boolean,
): Pill {
  if (connected) {
    return {
      label:
        projectAvailable && !hasProject
          ? i18n.t("app.header.connectedNoProject")
          : i18n.t("app.header.connected"),
      tone: "border-emerald-500/30 bg-emerald-500/15 text-emerald-400",
    };
  }
  if (phase === "retry") {
    return {
      label: i18n.t("app.header.reconnecting"),
      tone: "border-amber-500/30 bg-amber-500/15 text-amber-400",
      busy: true,
    };
  }
  return {
    label: i18n.t("app.header.connecting"),
    tone: "border-border bg-muted text-muted-foreground",
    busy: true,
  };
}

/** RAG-state pill label + tone (null = no pill, e.g. idle). */
function ragPill(rag: HeaderProps["rag"]): Pill | null {
  if (!rag || rag.state === "idle") return null;
  switch (rag.state) {
    case "loading":
      return {
        label: i18n.t("app.header.ragLoading", {
          elapsed: formatElapsed(rag.elapsedSec ?? 0),
        }),
        tone: "border-border bg-muted text-muted-foreground",
        busy: true,
      };
    case "ready":
      return {
        label: i18n.t("app.header.ragReady"),
        tone: "border-emerald-500/30 bg-emerald-500/15 text-emerald-400",
      };
    case "unavailable":
      return {
        label: i18n.t("app.header.ragUnavailable"),
        tone: "border-amber-500/30 bg-amber-500/15 text-amber-400",
      };
  }
}

/** A rounded status pill with a state dot (color is reinforced by the label
 *  text, never the dot alone). */
function StatusPill({ pill }: { pill: Pill }) {
  return (
    <span
      className={cn(
        "flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-xs font-medium",
        pill.tone,
      )}
    >
      <span
        aria-hidden
        className={cn(
          "size-1.5 shrink-0 rounded-full bg-current",
          pill.busy && "animate-pulse motion-reduce:animate-none",
        )}
      />
      {pill.label}
    </span>
  );
}

export function Header({
  project,
  connected,
  phase,
  rag,
  projectAvailable = false,
  hasProject = true,
  onProjectBuild,
  projectBuilding = false,
  onPlay,
  playOpening = false,
  playDisabled = false,
  onOpenMapAgent,
  onOpenMapProperties,
  onOpenScmdraft,
  onProjectPanelToggle,
  projectPanelOpen = false,
  onSettingsOpen,
  onProjectSwitch,
  onOpenNewWindow,
  onPhoneConnect,
}: HeaderProps) {
  const { t } = useTranslation();
  const conn = connState(connected, phase, projectAvailable, hasProject);
  const ragInfo = ragPill(rag);
  const projectPanelLabel = projectPanelOpen
    ? t("app.header.closeProjectTools")
    : t("app.header.openProjectTools");
  return (
    <TooltipProvider delayDuration={300}>
    <header className="flex items-center justify-between gap-3 border-b border-border bg-card/60 px-4 py-2.5 backdrop-blur">
      {/* Branding tile + title + project context (same identity tile as the
          SetupScreen, scaled down). */}
      <div className="flex min-w-0 items-center gap-2.5">
        <span
          aria-hidden
          className="flex size-8 shrink-0 items-center justify-center overflow-hidden rounded-lg border border-emerald-500/30 bg-emerald-500/15"
        >
          <img
            src="/eud-agent.png"
            alt=""
            className="size-6 rounded-md object-contain"
          />
        </span>
        <div className="grid min-w-0">
          <span className="truncate text-sm font-semibold leading-tight">
            {t("app.header.name")}
          </span>
          {project && (
            <span className="max-w-[16rem] truncate text-xs text-muted-foreground">
              {project}
            </span>
          )}
        </div>
      </div>
      {/* Every action lives in this right-hand group, so the project-switch
          button sits at the header's right edge instead of floating between the
          identity tile and the actions. */}
      <div className="flex shrink-0 items-center gap-2">
        {onProjectBuild && (
          <Button
            type="button"
            size="default"
            variant="outline"
            className="gap-1.5"
            disabled={!projectAvailable || !hasProject || projectBuilding}
            title={t("app.header.buildTitle")}
            onClick={onProjectBuild}
          >
            {projectBuilding ? (
              <Spinner
                aria-hidden="true"
                className="size-4 shrink-0 motion-reduce:animate-none"
              />
            ) : (
              <Hammer className="size-4" aria-hidden="true" />
            )}
            {projectBuilding ? t("app.header.building") : t("app.header.build")}
          </Button>
        )}
        {onPlay && (
          <Button
            type="button"
            size="default"
            variant="outline"
            className="gap-1.5"
            disabled={
              !projectAvailable || !hasProject || projectBuilding || playOpening || playDisabled
            }
            onClick={onPlay}
          >
            {playOpening ? (
              <Spinner
                aria-hidden="true"
                className="size-4 shrink-0 motion-reduce:animate-none"
              />
            ) : (
              <Play className="size-4" aria-hidden="true" />
            )}
            {t("app.header.play")}
          </Button>
        )}
        {onOpenMapAgent && (
          <Button
            type="button"
            size="default"
            variant="secondary"
            className="gap-1.5"
            disabled={!projectAvailable || !hasProject}
            onClick={onOpenMapAgent}
          >
            <MapIcon className="size-4" aria-hidden="true" />
            {t("app.header.mapAgent")}
          </Button>
        )}
        {onOpenMapProperties && (
          <Button
            type="button"
            size="default"
            variant="outline"
            className="gap-1.5"
            disabled={!projectAvailable || !hasProject}
            title={t("app.header.mapPropertiesTitle")}
            onClick={onOpenMapProperties}
          >
            <SlidersHorizontal className="size-4" aria-hidden="true" />
            {t("app.header.mapProperties")}
          </Button>
        )}
        {onOpenScmdraft && (
          <Button
            type="button"
            size="default"
            variant="outline"
            className="gap-1.5"
            disabled={!projectAvailable || !hasProject}
            title={t("app.header.scmdraftTitle")}
            onClick={onOpenScmdraft}
          >
            <ExternalLink className="size-4" aria-hidden="true" />
            {t("app.header.scmdraft")}
          </Button>
        )}
        {onPhoneConnect && (
          <Button
            type="button"
            size="default"
            variant="outline"
            className="gap-1.5"
            title={t("app.header.phoneTitle")}
            onClick={onPhoneConnect}
          >
            <Smartphone className="size-4" aria-hidden="true" />
            {t("app.header.phone")}
          </Button>
        )}
        {ragInfo && <StatusPill pill={ragInfo} />}
        <StatusPill pill={conn} />
        {onSettingsOpen && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                size="icon"
                variant="ghost"
                aria-label={t("app.header.openSettings")}
                onClick={onSettingsOpen}
              >
                <Settings className="size-4" aria-hidden="true" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>{t("app.header.settings")}</TooltipContent>
          </Tooltip>
        )}
        {onProjectPanelToggle && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                size="icon"
                variant="ghost"
                aria-label={projectPanelLabel}
                aria-pressed={projectPanelOpen}
                onClick={onProjectPanelToggle}
              >
                {projectPanelOpen ? (
                  <PanelRightClose className="size-4" aria-hidden="true" />
                ) : (
                  <PanelRightOpen className="size-4" aria-hidden="true" />
                )}
              </Button>
            </TooltipTrigger>
            <TooltipContent>
              {projectPanelLabel}
            </TooltipContent>
          </Tooltip>
        )}
        {onOpenNewWindow && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                size="icon"
                variant="ghost"
                aria-label={t("app.header.openNewWindow")}
                onClick={onOpenNewWindow}
              >
                <AppWindow className="size-4" aria-hidden="true" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>{t("app.header.openNewWindowTooltip")}</TooltipContent>
          </Tooltip>
        )}
        {onProjectSwitch && (
          <Button
            type="button"
            variant="outline"
            className="gap-1.5"
            onClick={onProjectSwitch}
          >
            <FolderKanban className="size-4" aria-hidden="true" />
            {t("app.header.switchProject")}
          </Button>
        )}
      </div>
    </header>
    </TooltipProvider>
  );
}
