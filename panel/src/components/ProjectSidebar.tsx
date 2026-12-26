import i18n from "@/lib/i18n";
import { useTranslation } from "react-i18next";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Database, FileText, FolderTree, History, Library, Music, RefreshCw } from "lucide-react";

import { DatWikiNav } from "@/components/DatWikiNav";
import { MemoryView } from "@/components/MemoryView";
import { RagView } from "@/components/RagView";
import { SoundNav } from "@/components/SoundNav";
import { WorkspaceFileTree } from "@/components/WorkspaceFileTree";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import type {
  DatWikiSchema,
  RagSearchHit,
  RagSearchResponse,
  SoundPanelList,
  WorkspaceFileEntry,
  WorkspaceListResponse,
  WorkspaceSearchResponse,
} from "@/lib/ipc";
import type { FileLineTarget } from "@/lib/projectFiles";
import { cn } from "@/lib/utils";
import type { MemoryViewState } from "@/state/store";

export type ProjectPanelTab = "wiki" | "memory" | "workspace" | "rag" | "sound" | "history";

export interface ProjectSidebarProps {
  open: boolean;
  project: string;
  activeTab: ProjectPanelTab;
  history: ReactNode;
  /** The DAT catalog the wiki tab searches; App owns the one fetch. */
  datWiki: DatWikiSchema | null;
  datWikiLoading: boolean;
  datWikiError: string | null;
  /** The saved map's sounds; App owns the fetch and its polling. */
  sounds: SoundPanelList | null;
  soundsLoading: boolean;
  soundsError: string | null;
  memory: MemoryViewState | null;
  workspace: WorkspaceListResponse | null;
  workspaceSelectedPath: string | null;
  workspaceLoading: boolean;
  workspaceError: string | null;
  onTabChange(tab: ProjectPanelTab): void;
  onClose(): void;
  onDatWikiRetry(): void;
  onDatWikiOpen(table: string, objectId: number): void;
  onSoundsRefresh(): void;
  onSoundOpen(mpqPath: string): void;
  onMemoryTabSelected(file: MemoryViewState["activeTab"]): void;
  onMemoryEdited(file: MemoryViewState["activeTab"], content: string): void;
  onMemorySave(payload: { file: MemoryViewState["activeTab"]; content: string }): void;
  onWorkspaceSelect(file: WorkspaceFileEntry, target?: FileLineTarget): void;
  onWorkspaceSearch(query: string): Promise<WorkspaceSearchResponse>;
  onWorkspaceRefresh(): void;
  onRagSearch(query: string): Promise<RagSearchResponse>;
  onRagOpen(hit: RagSearchHit): void;
  /** Search-hit id of the reference tab active in the center column. */
  activeRagId: string | null;
}

const WIDTH_KEY = "eud.project-sidebar.width";
const DEFAULT_WIDTH = 344;
const MIN_WIDTH = 300;
const MAX_WIDTH = 520;

function storedWidth(): number {
  if (typeof localStorage === "undefined") return DEFAULT_WIDTH;
  const stored = localStorage.getItem(WIDTH_KEY);
  if (stored === null) return DEFAULT_WIDTH;
  const value = Number(stored);
  return Number.isFinite(value)
    ? Math.min(MAX_WIDTH, Math.max(MIN_WIDTH, value))
    : DEFAULT_WIDTH;
}

const tabs = (): ReadonlyArray<{ id: ProjectPanelTab; label: string; icon: typeof Database }> => [
  { id: "workspace", label: i18n.t("workspace.sidebar.files"), icon: FolderTree },
  { id: "wiki", label: i18n.t("workspace.sidebar.datWiki"), icon: Database },
  { id: "sound", label: i18n.t("workspace.sidebar.sounds"), icon: Music },
  { id: "memory", label: i18n.t("workspace.sidebar.memory"), icon: FileText },
  { id: "rag", label: i18n.t("workspace.sidebar.references"), icon: Library },
  { id: "history", label: i18n.t("workspace.git.title"), icon: History },
];

export function ProjectSidebar({
  open,
  project,
  activeTab: requestedTab,
  history,
  datWiki,
  datWikiLoading,
  datWikiError,
  sounds,
  soundsLoading,
  soundsError,
  memory,
  workspace,
  workspaceSelectedPath,
  workspaceLoading,
  workspaceError,
  onTabChange,
  onClose,
  onDatWikiRetry,
  onDatWikiOpen,
  onSoundsRefresh,
  onSoundOpen,
  onMemoryTabSelected,
  onMemoryEdited,
  onMemorySave,
  onWorkspaceSelect,
  onWorkspaceSearch,
  onWorkspaceRefresh,
  onRagSearch,
  onRagOpen,
  activeRagId,
}: ProjectSidebarProps) {
  const { t } = useTranslation();
  const [width, setWidth] = useState(storedWidth);
  const dragRef = useRef<{ startX: number; startWidth: number } | null>(null);

  useEffect(() => {
    try {
      localStorage.setItem(WIDTH_KEY, String(width));
    } catch {
      // Width persistence is optional; the current window keeps local state.
    }
  }, [width]);

  if (!open) return null;

  const activeTab = requestedTab === "history" && !history ? "workspace" : requestedTab;

  return (
    <>
      <button
        type="button"
        tabIndex={-1}
        aria-hidden="true"
        className="fixed inset-x-0 bottom-0 top-14 z-10 hidden cursor-default bg-black/50 backdrop-blur-[1px] max-[1140px]:block"
        onClick={onClose}
      />
    <aside
      aria-label={t("workspace.sidebar.tools")}
      style={{ width }}
      className="relative z-20 flex h-full max-w-full shrink-0 flex-col border-l border-border bg-background shadow-sm max-[1140px]:fixed max-[1140px]:bottom-0 max-[1140px]:right-0 max-[1140px]:top-14 max-[1140px]:h-auto max-[1140px]:shadow-2xl"
    >
      <header className="border-b border-border bg-card/40">
        <div className="flex min-h-12 items-center gap-2 px-3">
          <div className="min-w-0 flex-1">
            <h2 className="text-sm font-semibold">{t("workspace.sidebar.project")}</h2>
            <p className="truncate text-[11px] text-muted-foreground" title={project}>{project || t("workspace.sidebar.noProject")}</p>
          </div>
        </div>
        <div role="tablist" aria-label={t("workspace.sidebar.tools")} className="flex px-1">
          {tabs().filter(({ id }) => id !== "history" || history).map(({ id, label, icon: Icon }) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-label={label}
              title={label}
              aria-selected={activeTab === id}
              onClick={() => onTabChange(id)}
              className={cn(
                "flex min-h-12 min-w-0 flex-auto flex-col items-center justify-center gap-1 border-b-2 text-[11px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                activeTab === id
                  ? "border-primary text-foreground"
                  : "border-transparent text-muted-foreground hover:text-foreground",
              )}
            >
              <Icon className="size-3.5" aria-hidden="true" />
              <span className="max-w-full truncate">{id === "history" ? t("workspace.sidebar.history") : label}</span>
            </button>
          ))}
        </div>
      </header>

      <div className="flex min-h-0 flex-1 overflow-hidden">
        {activeTab === "history" && history}
        {activeTab === "wiki" && (
          <DatWikiNav
            schema={datWiki}
            loading={datWikiLoading}
            error={datWikiError}
            onRetry={onDatWikiRetry}
            onOpen={onDatWikiOpen}
          />
        )}
        {activeTab === "sound" && (
          <SoundNav
            list={sounds}
            loading={soundsLoading}
            error={soundsError}
            onRefresh={onSoundsRefresh}
            onOpen={onSoundOpen}
          />
        )}
        {activeTab === "memory" && memory && (
          <MemoryView
            memory={memory}
            embedded
            onClose={onClose}
            onTabSelected={onMemoryTabSelected}
            onEdited={onMemoryEdited}
            onSave={onMemorySave}
          />
        )}
        {activeTab === "memory" && !memory && (
          <div className="flex flex-1 items-center justify-center gap-2 p-4 text-xs text-muted-foreground">
            <Spinner className="size-4" /> {t("workspace.sidebar.openingMemory")}
          </div>
        )}
        {activeTab === "rag" && (
          <RagView onSearch={onRagSearch} onOpen={onRagOpen} activeId={activeRagId} />
        )}
        {activeTab === "workspace" && workspace && (
          <WorkspaceFileTree
            key={workspace.workspaceId}
            workspace={workspace}
            selectedPath={workspaceSelectedPath}
            loading={workspaceLoading}
            onSelect={onWorkspaceSelect}
            onSearch={onWorkspaceSearch}
            onRefresh={onWorkspaceRefresh}
          />
        )}
        {activeTab === "workspace" && !workspace && (
          <div className="flex flex-1 flex-col items-center justify-center gap-3 p-4 text-center text-xs text-muted-foreground">
            {workspaceLoading ? <Spinner className="size-4" /> : <FolderTree className="size-5" />}
            <span>{workspaceError ?? t("workspace.sidebar.openingWorkspace")}</span>
            {!workspaceLoading && (
              <Button type="button" size="sm" variant="outline" onClick={onWorkspaceRefresh}>
                <RefreshCw className="mr-1.5 size-3.5" aria-hidden="true" /> {t("workspace.sidebar.retry")}
              </Button>
            )}
          </div>
        )}
      </div>

      <div
        role="separator"
        aria-orientation="vertical"
        aria-label={t("workspace.sidebar.resize")}
        className="absolute inset-y-0 left-0 z-30 w-1.5 -translate-x-1/2 cursor-col-resize transition-colors hover:bg-primary/40 active:bg-primary/60"
        onPointerDown={(event) => {
          dragRef.current = { startX: event.clientX, startWidth: width };
          event.currentTarget.setPointerCapture(event.pointerId);
          event.preventDefault();
        }}
        onPointerMove={(event) => {
          const drag = dragRef.current;
          if (!drag) return;
          setWidth(Math.min(MAX_WIDTH, Math.max(MIN_WIDTH, drag.startWidth - (event.clientX - drag.startX))));
        }}
        onPointerUp={(event) => {
          if (!dragRef.current) return;
          dragRef.current = null;
          event.currentTarget.releasePointerCapture(event.pointerId);
        }}
      />
    </aside>
    </>
  );
}
