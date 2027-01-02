/**
 * Panel app shell (v2) - wires the Tauri IPC v2 client + state store to the
 * chat-first review UI (features/06_changeset-review-panel.md).
 *
 * Components: a status-rich Header (connection transitions + RAG state/elapsed),
 * the ConversationLog cards, a live AgentStream under the turn, the
 * GitHistoryView record of what each turn committed, and the regated
 * InstructionBox shared under every
 * center tab. The selected session's plan is a virtual "계획 (rev N)" tab
 * hosting the PlanView approve surface. Plan cards are archived into the
 * conversation log as agent entries when a plan arrives, is superseded by a
 * higher revision, or is approved.
 *
 * Data flow: IpcClient (Tauri invoke + listen) -> store actions + log entries
 * -> React snapshot via useSyncExternalStore -> components -> user intents call
 * client.send + the matching store action. Two pieces of UI-only state live here
 * (not protocol state): the current turn's agent_event list (for AgentStream)
 * and the RAG warmup state/timing (for the Header pill).
 */
import i18n from "@/lib/i18n";
import { startCliUpdates } from "@/components/CliUpdate";
import { withSketchNotes } from "./sketch/model";
import { useTranslation } from "react-i18next";
import {
  startTransition,
  type ReactNode,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { toast } from "sonner";
import { Toaster } from "@/components/ui/sonner";
import { GameBar } from "@/components/GameBar";
import { closeSessionGames } from "@/components/SessionGames";
import { Header, type RagState } from "@/components/Header";
import type { BrowserSettingsActions } from "@/components/BrowserSettingsPanel";
import type { MapVaultSettingsActions } from "@/components/MapVaultSettingsPanel";
import type { RemoteSettingsActions } from "@/components/RemoteSettingsPanel";
import {
  SettingsDialog,
  type JevSettingsActions,
  type SettingsCategory,
} from "@/components/SettingsDialog";
import { E2ImportDialog } from "@/setup/E2ImportDialog";
import { E3sImportDialog } from "@/setup/E3sImportDialog";
import { NewMapWizard } from "@/setup/NewMapWizard";
import { ConversationLog } from "@/components/ConversationLog";
import { PaneSplitView, SessionPane } from "@/components/SessionPane";
import { PaneTargetPicker, WorkerPaneLayout, WorkerResults } from "@/components/WorkerPaneLayout";
import { WorkspacePathProvider } from "@/components/WorkspacePathCode";
import { BuildResultDialog } from "@/components/BuildResultDialog";
import { PhoneConnectDialog } from "@/components/PhoneConnectDialog";
import { GitConsentDialog } from "@/components/GitConsentDialog";
import { GitHistoryView } from "@/components/GitHistoryView";
import { AskCard } from "@/components/AskCard";
import { EMPTY_ASK_DRAFT } from "@/state/askDraft";
import { emptyPanelLog, serializePanelLog } from "@/state/panelLog";
import { PlanView } from "@/components/PlanView";
import {
  InstructionBox,
  type ChatPayload,
  type SteerPayload,
} from "@/components/InstructionBox";
import {
  steerAsChat,
  steerDraft,
  steerReturnsToComposer,
  whenTurnEnds,
} from "@/lib/steer";
import { ConnectionNotice } from "@/components/ConnectionNotice";
import {
  type DocumentTab,
  type DocumentTabId,
} from "@/components/DocumentTabStrip";
import { CenterGroupView } from "@/components/CenterGroupView";
import {
  activateCenterTab,
  canSplitWithCenterTab,
  centerFocusKey,
  centerGroupNeighbor,
  centerGroups,
  focusCenterGroup,
  focusedCenterGroup,
  moveCenterTab,
  reconcileCenterLayout,
  singleCenterLayout,
  visibleCenterTabs,
  type CenterLayout,
  type CenterNode,
} from "@/lib/centerLayout";
import {
  centerTabForKey,
  emptyCenterTabGroup,
  loadCenterTabGroups,
  pruneCenterTabGroups,
  saveCenterTabGroups,
  type CenterTabGroup,
  type CenterTabGroups,
} from "@/lib/centerTabGroups";
import { resetDatWikiSheets } from "@/components/DatWikiSheetFrame";
import { DatWikiView, type DatWikiFocus } from "@/components/DatWikiView";
import { SoundView, type SoundFocus } from "@/components/SoundView";
import { ReferenceDocument } from "@/components/ReferenceDocument";
import { WorkspaceDocument } from "@/components/WorkspaceDocument";
import { QuickOpenDialog } from "@/components/QuickOpenDialog";
import {
  SessionSidebar,
  type SessionActivity,
  type SessionSidebarRow,
} from "@/components/SessionSidebar";
import {
  ProjectSidebar,
  type ProjectPanelTab,
} from "@/components/ProjectSidebar";
import { createPanelStore, isBusyPhase } from "@/state/store";
import type { LogEntry, PanelStore, PlanState } from "@/state/store";
import {
  IpcClient,
  appSettingsGet,
  appSettingsSave,
  euddraftCheckUpdate,
  euddraftSettingsGet,
  euddraftUpdate,
  jevKeyClear,
  jevSettingsGet,
  mapTestSettingsGet,
  mapTestSettingsSave,
  mapTestRemove,
  jevSettingsSave,
  mapVaultKeyClear,
  mapVaultAutoApproveSet,
  mapVaultSettingsGet,
  mapVaultSettingsSave,
  REMOTE_PAIRING_EVENT,
  remoteDeviceList,
  remoteDeviceRevoke,
  toRemotePairingNotice,
  type RemotePairingNotice,
  remotePairBegin,
  remoteSettingsSave,
  remoteStatus,
  remoteTailscaleServe,
  remoteTailscaleInstall,
  remoteTailscaleLogin,
  TAILSCALE_INSTALL_EVENT,
  toTailscaleInstallProgress,
  browserProfileReset,
  attentionNotify,
  gitCommitDetail,
  gitConsentSet,
  gitLog,
  gitRevert,
  gitState,
  openScmdraft,
  projectOpenNewWindow,
  pickScmdraftPath,
  runProjectBuild,
  compactSession,
  isAgentTurnEndTransition,
  mentionSearch,
  openExternalUrl,
  ragArticle,
  ragSearch,
  notificationSoundPreview,
  projectRecentList,
  projectRecentRemove,
  skillList,
  projectTakeLaunchRequest,
  providerApiKeySave,
  providerBaseUrlSave,
  providerSettingsGet,
  providerDefaultsSave,
  providerInstall,
  providerLoginStart,
  providerLoginCancel,
  providerLoginStatus,
  providerLogout,
  providerStatusList,
  sessionModelSettingsGet,
  sessionModelSettingsSave,
  setupCreateProject,
  setupPickProjectPath,
  setupProjectOpen,
  setupStatus,
  setupProviderSelect,
  projectExportE3s,
  datWikiSchema,
  soundPanelList,
  soundPanelStamp,
  workspaceList,
  workspaceRead,
  workspaceReadBytes,
  workspaceSearch,
  sessionSearch,
  type AskAnswer,
  type AutonomousRunState,
  type AppSettings,
  type EuddraftSettings,
  type DatWikiSchema,
  type SoundPanelList,
  type MentionSearchRequest,
  type ProjectBuildReport,
  type ProviderId,
  type ProviderModel,
  type ProviderProgressEvent,
  type ProviderStatus,
  type ReasoningSelection,
  type RecentProject,
  type RepoState,
  type ServerMessage,
  type SessionMeta,
  type SessionModelSettings,
  type SessionRecord,
  type SkillSummary,
  type SetupMessage,
  type RagArticle,
  type RagSearchHit,
  type WorkspaceFileEntry,
  type WorkspaceListResponse,
  isForeignProjectPayload,
} from "@/lib/ipc";
import {
  cancelE2Import,
  formatImportIssueReason,
  importE2Project,
  importE3sProject,
  pickE2Relink,
  pickE2Source,
  pickE3sImportDestination,
  pickE3sSource,
  preflightE2Project,
  type E2ImportCompleted,
} from "@/lib/projectImport";
import {
  isE2ImportEventMessage,
  setupEnvironmentRequired,
  type AskKind,
  type E2ImportEventMessage,
  type SteerPushResult,
} from "@/lib/protocol";
import {
  createBlankProject,
  mapNewBrushes,
  mapNewOptions,
  pickStarcraftPath,
  type StarcraftAvailability,
} from "@/lib/mapNew";
import { progressLabel } from "@/lib/progress";
import { createProjectFileSource, type FileLineTarget } from "@/lib/projectFiles";
import { useProjectIdentityEffect } from "@/lib/projectIdentity";
import { useGamePlay } from "@/lib/gamePlay";
import { formatPathForDisplay } from "@/lib/utils";
import {
  bootstrapView,
  type BootstrapView,
} from "@/setup/bootstrap";
import { SetupScreen } from "@/setup/SetupScreen";
import { ProjectLauncher } from "@/setup/ProjectLauncher";
import { UpdateNotice } from "@/components/UpdateNotice";
import { createUpdater, type UpdateHandle } from "@/setup/update";
import { PROVIDER_LABELS, providerChatErrorText } from "@/providers/providerCopy";
import { invoke } from "@/lib/transport";
import { listenToCurrentWindow as listen } from "@/lib/windowEvents";
import type { MapTestSettingsActions } from "@/components/MapTestSettingsPanel";
import { ClipboardList, Database, Library, Music } from "lucide-react";
import { Button } from "@/components/ui/button";
import { TooltipProvider } from "@/components/ui/tooltip";
import {
  MAX_PANES,
  closePane,
  findPaneBySession,
  focusNeighbor,
  loadLegacyPaneLayout,
  loadPaneLayout,
  loadPaneOwner,
  paneLeaf,
  paneLeaves,
  paneSibling,
  prunePanes,
  removePaneLayout,
  replacePaneSession,
  savePaneLayout,
  savePaneOwner,
  showSession,
  splitPane,
  type PaneDirection,
  type PaneFocusDirection,
  type PaneNode,
  type StoredPaneLayout,
} from "@/lib/paneLayout";
import { closeWorkerPane, showWorkerPane } from "@/lib/workerPanes";
import {
  discardAttachment,
  formatAttachmentSize,
  stageAttachment,
} from "@/lib/attachments";

const PROVIDER_POLL_MS = 2000;
const PROVIDER_POLL_TIMEOUT_MS = 300000;
/** Stable so the settings section loads once per mount. */
const JEV_SETTINGS_ACTIONS: JevSettingsActions = {
  load: () => jevSettingsGet(),
  save: (enabled, apiKey) => jevSettingsSave(enabled, apiKey),
  clearKey: () => jevKeyClear(),
};
/** Stable so Settings → 컴파일 → 맵 실행 테스트 loads once per mount. */
const MAP_TEST_SETTINGS_ACTIONS: MapTestSettingsActions = {
  load: () => mapTestSettingsGet(),
  save: (enabled) => mapTestSettingsSave(enabled),
  remove: () => mapTestRemove(),
  onProgress: (listener) =>
    listen<{ stage?: string; pct?: number }>(
      "progress",
      ({ payload }) => {
        if (payload?.stage === "map_test_install" && typeof payload.pct === "number") {
          listener(payload.pct);
        }
      },
    ),
};
const BROWSER_SETTINGS_ACTIONS: BrowserSettingsActions = {
  resetProfile: () => browserProfileReset(),
};
/** Stable so Settings → MapVault loads once per mount. */
const MAPVAULT_SETTINGS_ACTIONS: MapVaultSettingsActions = {
  load: () => mapVaultSettingsGet(),
  save: (address, apiKey) => mapVaultSettingsSave(address, apiKey),
  clearKey: () => mapVaultKeyClear(),
  setAutoApprove: (enabled) => mapVaultAutoApproveSet(enabled),
};
/** Stable so Settings → 원격 접속 loads once per mount. */
const REMOTE_SETTINGS_ACTIONS: RemoteSettingsActions = {
  status: () => remoteStatus(),
  save: (enabled, port) => remoteSettingsSave(enabled, port),
  pairBegin: () => remotePairBegin(),
  devices: () => remoteDeviceList(),
  revoke: (id) => remoteDeviceRevoke(id),
  serve: () => remoteTailscaleServe(),
  install: () => remoteTailscaleInstall(),
  login: () => remoteTailscaleLogin(),
  openUrl: (url) => openExternalUrl(url),
  copy: (text) => navigator.clipboard.writeText(text),
  onPairing: (listener) => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void listen<unknown>(REMOTE_PAIRING_EVENT, ({ payload }) => {
      const notice = toRemotePairingNotice(payload);
      if (notice) listener(notice);
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  },
  onInstallProgress: (listener) => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void listen<unknown>(TAILSCALE_INSTALL_EVENT, ({ payload }) => {
      const progress = toTailscaleInstallProgress(payload);
      if (progress) listener(progress);
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  },
};

/** Say on the PC when a phone paired, with a way to remove it at once. */
function showPairingNotice(notice: RemotePairingNotice): void {
  if (notice.kind === "paired") {
    toast.info(i18n.t("app.pairing.paired", { name: notice.name }), {
      description: i18n.t("app.pairing.pairedHint"),
      duration: 15_000,
      action: {
        label: i18n.t("app.pairing.revoke"),
        onClick: () => {
          remoteDeviceRevoke(notice.deviceId)
            .then(() => toast.success(i18n.t("app.pairing.revoked", { name: notice.name })))
            .catch(() => toast.error(i18n.t("app.pairing.revokeFailed")));
        },
      },
    });
  } else if (notice.kind === "codeLocked") {
    toast.warning(
      i18n.t("app.pairing.codeLocked"),
    );
  }
}

/**
 * Native project refresh cadence. Status is local filesystem state; the source
 * list is reloaded only after recovery or a project identity change.
 */
const PROJECT_REFRESH_MS = 2000;

/** Maximum simultaneously open workspace document tabs in the center column. */
const MAX_DOCUMENT_TABS = 8;
const NO_WORKSPACE_FILES: WorkspaceFileEntry[] = [];
/** Center tab ids of reference (RAG) articles opened from the sidebar. */
const REFERENCE_TAB_PREFIX = "reference:";

/**
 * Virtual center tab id for the selected session's active plan. Workspace
 * paths are confined relative paths and never contain `:`, so it cannot
 * collide with a document tab.
 */
const PLAN_TAB_ID = "virtual:plan";

/** Virtual center tab id for the DAT wiki, which is one tab per window. */
const DAT_WIKI_TAB_ID = "virtual:dat-wiki";
const SOUND_TAB_ID = "virtual:sounds";
/** How often an open sound list checks whether the saved map changed. */
const SOUND_POLL_MS = 3000;

/** Tab label for a workspace document: its file name. */
function documentTabPresentation(path: string): Pick<DocumentTab, "label" | "icon"> {
  return { label: path.slice(path.lastIndexOf("/") + 1) };
}

/** One reference tab: the title from its search hit, then the loaded article. */
interface ReferenceTabState {
  hitId: string;
  title: string;
  article: RagArticle | null;
  loading: boolean;
  error: string | null;
}

/** Per-tab fetch state; contents persist across tab switches. */
interface DocumentTabState {
  content: string | null;
  loading: boolean;
  error: string | null;
  /** Why a listed file stays closed (binary or oversized); not an error. */
  notice: string | null;
}

/** Korean explanation for a file the viewer cannot show as text. */
function unreadableNotice(
  reason: "binary" | "too_large",
  size: number,
): string {
  const formatted = formatAttachmentSize(size);
  return reason === "too_large"
    ? i18n.t("app.fileNotice.tooLarge", { size: formatted })
    : i18n.t("app.fileNotice.binary", { size: formatted });
}

interface BootstrapState {
  active: boolean;
  view: BootstrapView;
  error: string | null;
}


interface SessionSlot {
  id: string;
  finishedWorkers?: string[];
  meta: SessionRecord;
  store: PanelStore;
  persisted: boolean;
  activity: SessionActivity;
  autonomousRun: AutonomousRunState | null;
  unsubscribe?: () => void;
  saveTimer?: number;
  observedLog: readonly LogEntry[];
  /** A message that could not be sent while another session was selected;
   * it returns to the composer when this session is selected again. */
  restoreDraft?: ChatPayload;
}

type PendingAskSnapshot = {
  sessionId: string;
  requestId: string;
  questions: Parameters<PanelStore["askReceived"]>[1];
  /** Remaining bounded wait reported by the core at restore time. */
  waitSeconds?: number;
  kind?: AskKind;
};


let draftSequence = 0;

function draftSession(
  project: string,
  provider: ProviderId,
  model: string,
): SessionRecord {
  draftSequence += 1;
  const now = Date.now();
  return {
    id: `draft-${draftSequence}`,
    name: i18n.t("app.session.newConversation"),
    project,
    kind: "eps",
    provider,
    model,
    createdAt: Math.floor(now / 1_000),
    lastConversationAt: now,
    pendingRequestIds: [],
    panelLog: emptyPanelLog(),
  };
}

/** Whether the session has a turn (or a question) its stop can end. */
function slotCancellable(slot: SessionSlot): boolean {
  return (
    isBusyPhase(slot.store.getState().phase) ||
    slot.activity === "running_read" ||
    slot.activity === "waiting_input" ||
    slot.activity === "running_write"
  );
}

const PANE_FOCUS_KEYS: Record<string, PaneFocusDirection> = {
  ArrowLeft: "left",
  ArrowRight: "right",
  ArrowUp: "up",
  ArrowDown: "down",
};

function syncProjectState(target: PanelStore, source: PanelStore): void {
  const state = source.getState();
  if (state.connected) target.wsOpen();
  else target.wsConnecting();
  target.applyStatus({ compiling: state.compiling, project: state.project });
  target.applyList({ files: state.hasProject ? state.files : undefined });
  target.projectAvailabilityChanged(state.projectAvailable);
  if (state.rag !== "unknown") target.ragWarmupChanged(state.rag);
  if (state.wikiData) {
    target.wikiReceived(state.wikiData.version, state.wikiData.entries);
  }
}


/**
 * A refusal the app already worded for a person (Korean, or an English
 * sentence: capitalized and ending in a period or parenthesis) is shown as it
 * is; anything else, such as a raw protocol code, is wrapped in the generic
 * open failure.
 */
export function projectOpenError(error: unknown): string {
  const detail = String(error).replace(/^Error:\s*/, "").replace(/^[a-z_]+:\s*/, "");
  const sentence = /[가-힣]/.test(detail) || /^[A-Z][A-Za-z'’]*\s[\s\S]*[.)]$/.test(detail);
  return sentence ? detail : i18n.t("app.project.openFailed", { detail });
}

export default function App() {
  // Re-render when the interface language changes; text is read with i18n.t.
  const { i18n: i18nHook } = useTranslation();
  const projectStore = useMemo(() => createPanelStore(), []);
  const sessionsRef = useRef(new Map<string, SessionSlot>());
  const [sessionRevision, setSessionRevision] = useState(0);
  const toastedLogBySessionRef = useRef(new Map<string, number>());
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  const selectedSessionIdRef = useRef<string | null>(null);
  // Split panes of the chat tab. The focused pane is the one showing the
  // selected session; `null` until a project's sessions are loaded.
  const [paneTree, setPaneTree] = useState<PaneNode | null>(null);
  const [maximizedPane, setMaximizedPane] = useState<string | null>(null);
  const paneTreeRef = useRef<PaneNode | null>(null);
  paneTreeRef.current = paneTree;
  // The root session whose layout is on screen. Each root session (a session
  // and the workers it started) keeps its own split layout.
  const [paneOwner, setPaneOwner] = useState<string | null>(null);
  const paneOwnerRef = useRef<string | null>(null);
  const focusedLeafRef = useRef<string | null>(null);
  const loadedProjectRef = useRef<string | null>(null);
  const clientRef = useRef<IpcClient | null>(null);
  const skillSelectionsByTurnIdRef = useRef(
    new Map<string, Record<string, boolean>>(),
  );
  const [skills, setSkills] = useState<SkillSummary[]>([]);
  const updater = useMemo(() => createUpdater(), []);

  const selectedSlot = useMemo(
    () =>
      (selectedSessionId
        ? sessionsRef.current.get(selectedSessionId)
        : undefined) ?? null,
    [selectedSessionId, sessionRevision],
  );
  const store = selectedSlot?.store ?? projectStore;
  const state = store.getState();
  const projectState = useSyncExternalStore(
    projectStore.subscribe,
    projectStore.getState,
    projectStore.getState,
  );

  // ---- UI-only state (not protocol state) ----
  // The per-turn streaming buffers (reasoning / answer / tools) live in the STORE
  // (state.turn) now — the AgentStream + live AgentAnswer render from there, and
  // the store resets them per turn. No App-local agent_event list is needed.
  // RAG warmup visibility for the Header pill. `startedAt` drives the elapsed
  // counter while loading; a 1s tick re-renders so the seconds advance.
  const [ragState, setRagState] = useState<RagState>("idle");
  const ragStartRef = useRef<number | null>(null);
  const [launcherVisible, setLauncherVisible] = useState(true);
  const [recentProjects, setRecentProjects] = useState<RecentProject[]>([]);
  const [recentLoading, setRecentLoading] = useState(true);
  const [launcherBusy, setLauncherBusy] = useState(false);
  const [launcherError, setLauncherError] = useState<string | null>(null);
  const [activeProjectPath, setActiveProjectPath] = useState<string | null>(null);
  const activeProjectPathRef = useRef<string | null>(null);
  activeProjectPathRef.current = activeProjectPath;
  // Project history (git). `repoState` decides whether the history view and the
  // consent question apply at all; `historyRevision` is the view's cue to
  // re-read the log after a turn committed or a revert landed.
  const [repoState, setRepoState] = useState<RepoState | null>(null);
  const [historyRevision, setHistoryRevision] = useState(0);
  const [pendingLaunchPath, setPendingLaunchPath] = useState<string | null>(null);
  const [launchInitializing, setLaunchInitializing] = useState(true);
  const launchQueueRef = useRef<string[]>([]);
  const launchBusyRef = useRef(false);
  const [ragElapsedSec, setRagElapsedSec] = useState(0);
  const [bootstrap, setBootstrap] = useState<BootstrapState>(() => ({
    active: false,
    view: bootstrapView(null, undefined),
    error: null,
  }));
  const bootstrapActiveRef = useRef(false);
  const [setup, setSetup] = useState<SetupMessage | null>(null);
  const setupRevision = useRef(0);
  const bootstrapRunningRef = useRef(false);
  const euddraftActionRef = useRef(false);
  const [euddraftAction, setEuddraftAction] = useState<
    "file" | "folder" | "install" | null
  >(null);
  const [providerStatuses, setProviderStatuses] = useState<ProviderStatus[]>([]);
  const [providerModels, setProviderModels] = useState<
    Partial<Record<ProviderId, ProviderModel[]>>
  >({});
  const [providerSelectedModels, setProviderSelectedModels] = useState<
    Partial<Record<ProviderId, string>>
  >({});
  const [providerSelectedReasoning, setProviderSelectedReasoning] = useState<
    Partial<Record<ProviderId, ReasoningSelection>>
  >({});
  const [providerVersions, setProviderVersions] = useState<
    Partial<Record<ProviderId, string>>
  >({});
  const [providerChannels, setProviderChannels] = useState<
    Partial<Record<ProviderId, string>>
  >({});
  const [providerBaseUrls, setProviderBaseUrls] = useState<
    Partial<Record<ProviderId, string>>
  >({});
  const [providerHasApiKeys, setProviderHasApiKeys] = useState<
    Partial<Record<ProviderId, boolean>>
  >({});
  const providerAttemptsRef = useRef<
    Partial<Record<ProviderId, string>>
  >({});
  const [providerLoginPending, setProviderLoginPending] = useState<
    Partial<Record<ProviderId, boolean>>
  >({});
  const [providerBusy, setProviderBusy] = useState<ProviderId | undefined>();
  const [providerErrors, setProviderErrors] = useState<
    Partial<Record<ProviderId, string>>
  >({});
  const providerPollsRef = useRef(new Map<ProviderId, number>());
  const draftProviderRef = useRef<{
    provider: ProviderId;
    model: string;
  }>({ provider: "codex", model: "pending" });
  const previewProvider =
    providerStatuses.find((status) => status.selectedAsDefault)?.provider ??
    setup?.defaultProvider ??
    "codex";
  draftProviderRef.current = {
    provider: previewProvider,
    model:
      providerSelectedModels[previewProvider] ??
      providerModels[previewProvider]?.find((candidate) => candidate.isDefault)
        ?.model ??
      "pending",
  };
  // Armed after setup completes. A cheap periodic native status refresh detects
  // external project removal and recovery without affecting the IPC transport.
  const [projectPollEnabled, setProjectPollEnabled] = useState(false);
  const projectSetupBusyRef = useRef(false);
  const [projectSetupAction, setProjectSetupAction] = useState<
    "open" | "create" | "import" | "export" | null
  >(null);
  const [e3sImportOpen, setE3sImportOpen] = useState(false);
  const [e2ImportOpen, setE2ImportOpen] = useState(false);
  const pendingE2CompletionRef = useRef<E2ImportCompleted | null>(null);
  const [newMapWizardOpen, setNewMapWizardOpen] = useState(false);
  const projectDialogOpenRef = useRef(false);
  projectDialogOpenRef.current = e3sImportOpen || e2ImportOpen || newMapWizardOpen;
  const [sessionSidebarCollapsed, setSessionSidebarCollapsed] = useState(false);
  const [projectSidebarOpen, setProjectSidebarOpen] = useState(true);
  const [projectPanelTab, setProjectPanelTab] =
    useState<ProjectPanelTab>("workspace");
  const [workspaceData, setWorkspaceData] =
    useState<WorkspaceListResponse | null>(null);
  const [workspaceLoading, setWorkspaceLoading] = useState(false);
  const [workspaceError, setWorkspaceError] = useState<string | null>(null);
  // Center-column document tabs (Orca-style: tree right, document center). The
  // tab list and per-path contents live here so switching tabs never refetches
  // and each tab keeps its own loading/error state.
  const [openDocumentTabs, setOpenDocumentTabs] = useState<string[]>([]);
  // The line a search match asked each document tab to reveal; a fresh object
  // per open so the same line reveals again.
  const [documentReveals, setDocumentReveals] = useState<Record<string, FileLineTarget>>({});
  const [quickOpenOpen, setQuickOpenOpen] = useState(false);
  // Reference articles are global (not project files), so they survive
  // workspace refreshes and project switches until the user closes them.
  // The DAT catalog is app-wide reference data, not project state: one fetch
  // serves both the sidebar's search and the center tab's browser.
  const [datWiki, setDatWiki] = useState<DatWikiSchema | null>(null);
  const [datWikiLoading, setDatWikiLoading] = useState(false);
  const [datWikiError, setDatWikiError] = useState<string | null>(null);
  const [datWikiTabOpen, setDatWikiTabOpen] = useState(false);
  const [datWikiFocus, setDatWikiFocus] = useState<DatWikiFocus | null>(null);
  const [sounds, setSounds] = useState<SoundPanelList | null>(null);
  const [soundsLoading, setSoundsLoading] = useState(false);
  const [soundsError, setSoundsError] = useState<string | null>(null);
  const [soundTabOpen, setSoundTabOpen] = useState(false);
  const [soundFocus, setSoundFocus] = useState<SoundFocus | null>(null);
  const soundsLoadingRef = useRef(false);
  // Refs, not state, so the loader can guard itself without re-creating its
  // callback (the sidebar tab and the center tab both call it).
  const datWikiRef = useRef<DatWikiSchema | null>(null);
  const datWikiLoadingRef = useRef(false);
  const [referenceTabs, setReferenceTabs] = useState<string[]>([]);
  const [referenceStates, setReferenceStates] = useState<Record<string, ReferenceTabState>>({});
  // The center column's editor groups: every open tab lives in one group,
  // and the focused group's active tab is `activeCenterTab`.
  const [centerLayoutState, setCenterLayout] = useState<CenterLayout>(() => singleCenterLayout());
  const activeCenterTab: DocumentTabId = focusedCenterGroup(centerLayoutState).active;
  const chatVisible = useMemo(
    () => visibleCenterTabs(centerLayoutState).has("chat"),
    [centerLayoutState],
  );
  // Shows a tab: its group takes focus, and a tab no group holds yet opens
  // in the focused group.
  const setActiveCenterTab = useCallback((id: DocumentTabId) => {
    setCenterLayout((layout) => activateCenterTab(layout, id));
  }, []);
  const [draggingCenterTab, setDraggingCenterTab] = useState<DocumentTabId | null>(null);
  // Each session keeps its own center tab group. The state above is the
  // group of `tabGroupOwnerRef` (the selected session once the swap effect
  // ran); the other sessions' groups wait in `tabGroupsRef`.
  const tabGroupsRef = useRef<CenterTabGroups>({});
  const tabGroupOwnerRef = useRef<string | null>(null);
  // The stale live-group reader of the commit that swapped groups; the
  // persist effect skips that commit, which still holds the previous tabs.
  const tabGroupSwappedRef = useRef<(() => CenterTabGroup) | null>(null);
  const [tabGroupsVersion, setTabGroupsVersion] = useState(0);
  const [documentStates, setDocumentStates] = useState<
    Record<string, DocumentTabState>
  >({});
  // Sessions whose virtual plan tab the user closed; a new plan revision
  // reopens it (see the plan-arrival effect below).
  const [planTabHidden, setPlanTabHidden] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  // A read that completes after its tab was closed/replaced reinserts an
  // invisible entry; prune those so per-path contents cannot accumulate.
  useEffect(() => {
    setDocumentStates((current) => {
      const open = new Set(openDocumentTabs);
      const orphans = Object.keys(current).filter((path) => !open.has(path));
      if (orphans.length === 0) return current;
      const next = { ...current };
      for (const path of orphans) delete next[path];
      return next;
    });
  }, [documentStates, openDocumentTabs]);
  // Self-update banner state: the pending update (null until found) and a
  // session-scoped "나중에" dismissal. The check fires once (guarded by the ref).
  const [update, setUpdate] = useState<UpdateHandle | null>(null);
  const [updateDismissed, setUpdateDismissed] = useState(false);
  const updateCheckedRef = useRef(false);
  const [sessionModelSettings, setSessionModelSettings] =
    useState<SessionModelSettings | null>(null);
  const [providerSettingsBusy, setProviderSettingsBusy] = useState(false);
  const [savingModel, setSavingModel] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [phoneConnectOpen, setPhoneConnectOpen] = useState(false);
  // Category a task asked the settings dialog to open on; cleared on close so the
  // gear button keeps the dialog's own last category.
  const [settingsCategory, setSettingsCategory] = useState<SettingsCategory>();
  useEffect(() => {
    if (!settingsOpen) setSettingsCategory(undefined);
  }, [settingsOpen]);
  const [appSettings, setAppSettings] = useState<AppSettings | null>(null);
  const [appSettingsBusy, setAppSettingsBusy] = useState(false);
  const [euddraftSettings, setEuddraftSettings] =
    useState<EuddraftSettings | null>(null);
  const [euddraftSettingsBusy, setEuddraftSettingsBusy] = useState<
    "load" | "check" | "update" | null
  >(null);
  const [euddraftSettingsError, setEuddraftSettingsError] = useState<string>();
  const [scmdraftPickBusy, setScmdraftPickBusy] = useState(false);
  const [scmdraftPickError, setScmdraftPickError] = useState<string>();
  // The header's own build: one at a time, and its verdict (or the reason it
  // never ran) opens the 빌드 결과 dialog.
  const [projectBuilding, setProjectBuilding] = useState(false);
  const [buildReport, setBuildReport] = useState<ProjectBuildReport | null>(null);
  const [buildError, setBuildError] = useState<string | null>(null);
  const [buildResultOpen, setBuildResultOpen] = useState(false);
  const [starcraftSettings, setStarcraftSettings] = useState<StarcraftAvailability | null>(null);
  const [starcraftPickBusy, setStarcraftPickBusy] = useState(false);
  const [starcraftPickError, setStarcraftPickError] = useState<string>();
  // Message undo/edit flow: the core must finish cancellation/rewind before the
  // input unlocks. `editDraft` is applied by InstructionBox without controlling
  // subsequent typing.
  const [editDraft, setEditDraft] = useState<ChatPayload | null>(null);
  const [messageActionBusy, setMessageActionBusy] = useState(false);
  const messageActionBusyRef = useRef(false);
  const projectCompilingRef = useRef(false);
  const selectedPhaseRef = useRef(state.phase);
  projectCompilingRef.current = projectState.compiling;
  selectedPhaseRef.current = state.phase;

  const bumpSessions = useCallback(() => {
    setSessionRevision((revision) => revision + 1);
  }, []);

  const bumpHistory = useCallback(() => {
    setHistoryRevision((revision) => revision + 1);
  }, []);

  const markConversationStarted = useCallback(
    (slot: SessionSlot) => {
      const newest = Array.from(sessionsRef.current.values()).reduce(
        (latest, candidate) =>
          Math.max(latest, candidate.meta.lastConversationAt),
        0,
      );
      slot.meta = {
        ...slot.meta,
        lastConversationAt: Math.max(Date.now(), newest + 1),
      };
      bumpSessions();
    },
    [bumpSessions],
  );

  const attachSlot = useCallback(
    (slot: SessionSlot) => {
      if (slot.unsubscribe) return;
      slot.unsubscribe = slot.store.subscribe((snapshot) => {
        bumpSessions();
        if (snapshot.log === slot.observedLog) return;
        slot.observedLog = snapshot.log;
        if (!slot.persisted) return;
        if (slot.saveTimer !== undefined) window.clearTimeout(slot.saveTimer);
        slot.saveTimer = window.setTimeout(() => {
          void invoke("session_update_log", {
            id: slot.id,
            panelLog: serializePanelLog(slot.store.getState().log),
          }).catch(() => {
            // Session autosave is best-effort; the durable store reports failures.
          });
        }, 500);
      });
    },
    [bumpSessions],
  );


  const registerSession = useCallback(
    (record: SessionRecord): SessionSlot => {
      const existing = sessionsRef.current.get(record.id);
      if (existing) {
        existing.meta = record;
        existing.autonomousRun = record.autonomousRun ?? null;
        if (record.contextUsage !== undefined) {
          existing.store.contextUsageReceived(record.contextUsage);
        }
        existing.store.setTeamTasks(record.teamTasks ?? []);
        existing.persisted = true;
        bumpSessions();
        return existing;
      }
      const sessionStore = createPanelStore();
      syncProjectState(sessionStore, projectStore);
      sessionStore.hydrate(record.panelLog ?? emptyPanelLog());
      if (record.contextUsage !== undefined) {
        sessionStore.contextUsageReceived(record.contextUsage);
      }
      sessionStore.setTeamTasks(record.teamTasks ?? []);
      const slot: SessionSlot = {
        id: record.id,
        meta: record,
        store: sessionStore,
        persisted: true,
        observedLog: sessionStore.getState().log,
        activity: record.pendingRequestIds.length > 0 ? "review" : "idle",
        autonomousRun: record.autonomousRun ?? null,
      };
      sessionsRef.current.set(slot.id, slot);
      attachSlot(slot);
      toastedLogBySessionRef.current.set(
        slot.id,
        record.panelLog?.logSeq ?? 0,
      );
      bumpSessions();
      return slot;
    },
    [attachSlot, bumpSessions, projectStore],
  );

  const syncPendingAsk = useCallback(
    async (slot: SessionSlot) => {
      const observedRequestId = slot.store.getState().ask?.requestId;
      try {
        const pending = await invoke<PendingAskSnapshot | null>("ask_pending", {
          sessionId: slot.id,
        });
        if (pending !== null && pending.sessionId === slot.id) {
          slot.activity = "waiting_input";
          slot.store.askReceived(
            pending.requestId,
            pending.questions,
            pending.waitSeconds,
            pending.kind,
          );
          bumpSessions();
          return;
        }
        if (
          observedRequestId !== undefined &&
          slot.store.getState().ask?.requestId === observedRequestId
        ) {
          slot.store.askAnswered();
        }
      } catch {
        // Push events remain the fast path; a failed snapshot must not erase one.
      }
    },
    [bumpSessions],
  );

  const createDraftSlot = useCallback((): SessionSlot => {
    const { provider, model } = draftProviderRef.current;
    const meta = draftSession(projectStore.getState().project, provider, model);
    const sessionStore = createPanelStore();
    syncProjectState(sessionStore, projectStore);
    const slot: SessionSlot = {
      id: meta.id,
      meta,
      store: sessionStore,
      persisted: false,
      observedLog: sessionStore.getState().log,
      activity: "idle",
      autonomousRun: null,
    };

    sessionsRef.current.set(slot.id, slot);
    attachSlot(slot);
    setSelectedSessionId(slot.id);
    selectedSessionIdRef.current = slot.id;
    bumpSessions();
    return slot;
  }, [attachSlot, bumpSessions, projectStore]);
  const clearProjectSessions = useCallback(() => {
    for (const slot of sessionsRef.current.values()) {
      slot.unsubscribe?.();
      if (slot.saveTimer !== undefined) {
        window.clearTimeout(slot.saveTimer);
        if (slot.persisted) {
          void invoke("session_update_log", {
            id: slot.id,
            panelLog: serializePanelLog(slot.store.getState().log),
          }).catch(() => toast.error(i18n.t("app.project.saveLogFailed")));
        }
      }
    }
    sessionsRef.current.clear();
    loadedProjectRef.current = null;
    setPlanTabHidden(new Set());
    setPaneTree(null);
    setPaneOwner(null);
    paneOwnerRef.current = null;
    focusedLeafRef.current = null;
    setSelectedSessionId(null);
    selectedSessionIdRef.current = null;
    projectStore.applyStatus({ compiling: false, project: "" });
    projectStore.applyList({ files: undefined });
    projectStore.projectAvailabilityChanged(false);
    setWorkspaceData(null);
    setWorkspaceError(null);
    setOpenDocumentTabs([]);
    setDocumentStates({});
    setCenterLayout(singleCenterLayout());
    setEditDraft(null);
    bumpSessions();
  }, [bumpSessions, projectStore]);

  const commitOpenedProject = useCallback(
    (projectPath: string, importIssues?: SetupMessage["importIssues"]) => {
      if (importIssues?.length) {
        toast.warning(i18n.t("app.import.issues", { count: importIssues.length }), {
          description: (
            <div className="max-h-60 overflow-y-auto break-all">
              <p>{i18n.t("app.import.issuesNote")}</p>
              <ul className="mt-2 space-y-2">
                {importIssues.map((issue) => (
                  <li key={issue.id}>
                    <div className="font-mono text-xs">{issue.path}</div>
                    <div>{formatImportIssueReason(issue.reason)}</div>
                    <details>
                      <summary className="cursor-pointer">
                        {i18n.t("app.import.reasonDetail")}
                      </summary>
                      <p className="whitespace-pre-wrap text-xs">{issue.reason}</p>
                    </details>
                  </li>
                ))}
              </ul>
            </div>
          ),
          duration: Infinity,
          closeButton: true,
        });
      }
      clearProjectSessions();
      setActiveProjectPath(projectPath);
      setLauncherVisible(false);
      setLauncherError(null);
      setSettingsOpen(false);
      clientRef.current?.invalidateProject();
      setProjectPollEnabled(false);
      void projectRecentList().then(setRecentProjects).catch(() => {});
    },
    [clearProjectSessions],
  );

  useEffect(() => {
    selectedSessionIdRef.current = selectedSessionId;
    setMaximizedPane((current) => current === selectedSessionId ? current : null);
  }, [selectedSessionId]);


  useEffect(
    () => () => {
      for (const slot of sessionsRef.current.values()) {
        slot.unsubscribe?.();
        if (slot.saveTimer !== undefined) window.clearTimeout(slot.saveTimer);
      }
    },
    [],
  );

  const applyProviderCatalog = useCallback((view: Awaited<ReturnType<typeof providerSettingsGet>>) => {
    const { provider, models, catalogError } = view;
    setProviderModels((current) => ({ ...current, [provider]: models }));
    if (provider === "claude-code") {
      setProviderErrors((current) => {
        if (!catalogError && !current[provider]?.startsWith("catalog:")) return current;
        return {
          ...current,
          [provider]: catalogError ? `catalog:${catalogError}` : undefined,
        };
      });
    }
  }, []);
  const loadProviderCatalog = useCallback(async (provider: ProviderId) => {
    const view = await providerSettingsGet(provider);
    setProviderStatuses((current) =>
      current.map((status) =>
        status.provider === provider ? view.status : status,
      ),
    );
    applyProviderCatalog(view);
    setProviderSelectedModels((current) => ({
      ...current,
      [provider]: view.selectedModel ?? undefined,
    }));
    setProviderSelectedReasoning((current) => ({
      ...current,
      [provider]: view.selectedReasoning ?? undefined,
    }));
    setProviderVersions((current) => ({
      ...current,
      [provider]: view.version ?? undefined,
    }));
    setProviderChannels((current) => ({
      ...current,
      [provider]: view.channel ?? undefined,
    }));
    setProviderBaseUrls((current) => ({
      ...current,
      [provider]: view.baseUrl ?? undefined,
    }));
    setProviderHasApiKeys((current) => ({
      ...current,
      [provider]: view.hasApiKey,
    }));
    return view.models;
  }, [applyProviderCatalog]);
  const loadProviders = useCallback(async () => {
    setProviderSettingsBusy(true);
    try {
      const statuses = await providerStatusList();
      setProviderStatuses(statuses);
      await Promise.all(
        statuses
          .filter(
            (status) =>
              status.availability === "ready" || status.provider === "ollama",
          )
          .map((status) => loadProviderCatalog(status.provider)),
      );
    } catch {
      toast.error(i18n.t("app.settings.providerStatusFailed"));
    } finally {
      setProviderSettingsBusy(false);
    }
  }, [loadProviderCatalog]);

  useEffect(() => {
    if (projectPollEnabled) void loadProviders();
  }, [projectPollEnabled, loadProviders]);

  useEffect(() => {
    setSessionModelSettings(null);
    if (!selectedSlot?.persisted) {
      setProviderSettingsBusy(false);
      return;
    }
    let active = true;
    setProviderSettingsBusy(true);
    void sessionModelSettingsGet(selectedSlot.id)
      .then((settings) => {
        if (active) setSessionModelSettings(settings);
      })
      .catch(() => {
        if (active) setSessionModelSettings(null);
      })
      .finally(() => {
        if (active) setProviderSettingsBusy(false);
      });
    return () => {
      active = false;
    };
  }, [selectedSlot?.id, selectedSlot?.persisted]);

  const handleSessionModelChange = useCallback(
    async (model: string, reasoning: ReasoningSelection | undefined, provider?: ProviderId) => {
      if (!provider) return;
      setSavingModel(true);
      try {
        if (selectedSlot?.persisted) {
          const saved = await sessionModelSettingsSave(selectedSlot.id, model, reasoning, provider);
          if (selectedSlot.meta.provider !== saved.provider) {
            selectedSlot.store.contextUsageReceived(null);
          }
          selectedSlot.meta = { ...selectedSlot.meta, provider: saved.provider, model: saved.selectedModel };
          bumpSessions();
          if (selectedSessionIdRef.current === selectedSlot.id) setSessionModelSettings(saved);
        } else {
          const view = await providerDefaultsSave(
            provider,
            model,
            reasoning,
            true,
          );
          applyProviderCatalog(view);
          setProviderStatuses((current) => current.map((status) => ({
            ...status,
            selectedAsDefault: status.provider === provider,
          })));
          if (selectedSlot && !selectedSlot.persisted) {
            selectedSlot.meta = { ...selectedSlot.meta, provider, model };
            bumpSessions();
          }
          setProviderSelectedModels((current) => ({
            ...current,
            [provider]: model,
          }));
          setProviderSelectedReasoning((current) => ({
            ...current,
            [provider]: reasoning,
          }));
        }
      } catch {
        toast.error(i18n.t("app.settings.modelSaveFailed"));
      } finally {
        setSavingModel(false);
      }
    },
    [applyProviderCatalog, bumpSessions, selectedSlot],
  );

  const loadAppSettings = useCallback(async () => {
    setAppSettingsBusy(true);
    try {
      setAppSettings(await appSettingsGet());
    } catch {
      setAppSettings(null);
      toast.error(i18n.t("app.settings.loadFailed"));
    } finally {
      setAppSettingsBusy(false);
    }
  }, []);

  useEffect(() => {
    void loadAppSettings();
  }, [loadAppSettings]);

  const loadEuddraftSettings = useCallback(async () => {
    setEuddraftSettingsBusy("load");
    setEuddraftSettingsError(undefined);
    try {
      setEuddraftSettings(await euddraftSettingsGet());
    } catch {
      setEuddraftSettings(null);
      setEuddraftSettingsError(
        i18n.t("app.settings.euddraftLoadFailed"),
      );
    } finally {
      setEuddraftSettingsBusy(null);
    }
  }, []);

  useEffect(() => {
    if (settingsOpen) void loadEuddraftSettings();
  }, [loadEuddraftSettings, settingsOpen]);

  useEffect(() => {
    if (!settingsOpen) return;
    let cancelled = false;
    setStarcraftPickError(undefined);
    mapNewOptions()
      .then((options) => {
        if (!cancelled) setStarcraftSettings(options.starcraft);
      })
      .catch(() => {
        if (cancelled) return;
        setStarcraftSettings(null);
        setStarcraftPickError(i18n.t("app.settings.starcraftLoadFailed"));
      });
    return () => {
      cancelled = true;
    };
  }, [settingsOpen]);

  const handleAppSettingsChange = useCallback(
    async (next: AppSettings) => {
      const previous = appSettings;
      setAppSettings(next);
      setAppSettingsBusy(true);
      try {
        setAppSettings(await appSettingsSave(next));
      } catch {
        setAppSettings(previous);
        toast.error(i18n.t("app.settings.saveFailed"));
      } finally {
        setAppSettingsBusy(false);
      }
    },
    [appSettings],
  );

  const handleOpenScmdraft = useCallback(async () => {
    try {
      const launch = await openScmdraft();
      if (launch.kind === "unconfigured") {
        setSettingsCategory("compile");
        setSettingsOpen(true);
        toast.info(i18n.t("app.settings.scmdraftSetFirst"));
      }
    } catch (reason) {
      toast.error(String(reason));
    }
  }, []);

  const handleOpenNewWindow = useCallback(async () => {
    try {
      const outcome = await projectOpenNewWindow();
      if (outcome.kind === "focused") toast.info(outcome.message);
    } catch (reason) {
      toast.error(projectOpenError(reason));
    }
  }, []);

  const handleProjectBuild = useCallback(async () => {
    setProjectBuilding(true);
    try {
      const report = await runProjectBuild();
      setBuildReport(report);
      setBuildError(null);
    } catch (reason) {
      setBuildReport(null);
      setBuildError(String(reason));
    } finally {
      setProjectBuilding(false);
      // The verdict is the dialog, so it opens on either outcome — a build that
      // never started still has to say why.
      setBuildResultOpen(true);
    }
  }, []);

  const handleScmdraftPick = useCallback(async () => {
    setScmdraftPickBusy(true);
    setScmdraftPickError(undefined);
    try {
      const picked = await pickScmdraftPath();
      if (picked !== null) {
        setAppSettings((current) =>
          current ? { ...current, scmdraftPath: picked } : current,
        );
      }
    } catch {
      setScmdraftPickError(
        i18n.t("app.settings.scmdraftPickFailed"),
      );
    } finally {
      setScmdraftPickBusy(false);
    }
  }, []);

  const handleStarcraftPick = useCallback(async () => {
    setStarcraftPickBusy(true);
    setStarcraftPickError(undefined);
    try {
      setStarcraftSettings((await pickStarcraftPath()).starcraft);
    } catch {
      setStarcraftPickError(
        i18n.t("app.settings.starcraftPickFailed"),
      );
    } finally {
      setStarcraftPickBusy(false);
    }
  }, []);

  const handleNotificationSoundPreview = useCallback(async () => {
    try {
      await notificationSoundPreview();
    } catch {
      toast.error(i18n.t("app.settings.soundFailed"));
    }
  }, []);

  useEffect(() => {
    bootstrapActiveRef.current = bootstrap.active;
  }, [bootstrap.active]);

  // Tick the RAG elapsed counter once a second while loading.
  useEffect(() => {
    if (ragState !== "loading") return;
    const id = setInterval(() => {
      if (ragStartRef.current !== null) {
        setRagElapsedSec((Date.now() - ragStartRef.current) / 1000);
      }
    }, 1000);
    return () => clearInterval(id);
  }, [ragState]);

  // Every error/warn log entry ALSO pops a toast so a problem is noticeable even
  // when the conversation is scrolled away or the user is on the input, unless
  // the row is `silent` (its folded detail would overrun the viewport). The log
  // Toast high-water marks are session-scoped so selecting an old conversation
  // neither replays its historical alerts nor suppresses a newer session's ids.
  useEffect(() => {
    const sessionId = selectedSlot?.id;
    if (!sessionId) return;
    let highWater = toastedLogBySessionRef.current.get(sessionId) ?? 0;
    for (const entry of state.log) {
      if (entry.id <= highWater) continue;
      if (!entry.silent) {
        if (entry.kind === "error") toast.error(entry.text);
        else if (entry.kind === "warn") toast.warning(entry.text);
      }
      highWater = Math.max(highWater, entry.id);
    }
    toastedLogBySessionRef.current.set(sessionId, highWater);
  }, [selectedSlot?.id, state.log]);

  // Global editor/project events fan out to every session store. Turn events
  // route to the backend execution owner, not whichever sidebar row is visible.
  // The root session that owns `sessionId`'s layout: the top of its worker
  // chain.
  const paneOwnerOf = useCallback((sessionId: string): string => {
    let id = sessionId;
    const seen = new Set<string>();
    while (!seen.has(id)) {
      seen.add(id);
      const parent = sessionsRef.current.get(id)?.meta.workerParent;
      if (parent === undefined || !sessionsRef.current.has(parent)) break;
      id = parent;
    }
    return id;
  }, []);

  // Change the layout holding `sessionId` (or `alsoShown`, a session whose
  // pane is affected): the one on screen when it shows either or the session
  // belongs to its root, else the root's saved layout, so a background
  // session's workers split its own layout, not the visible one.
  const updateSessionPanes = useCallback(
    (
      sessionId: string,
      update: (tree: PaneNode, focusedLeafId: string | null) => PaneNode,
      alsoShown?: string,
    ) => {
      const visible = paneTreeRef.current;
      if (
        visible &&
        (findPaneBySession(visible, sessionId) ||
          (alsoShown !== undefined && findPaneBySession(visible, alsoShown)) ||
          paneOwnerOf(sessionId) === paneOwnerRef.current)
      ) {
        setPaneTree((tree) => (tree ? update(tree, focusedLeafRef.current) : tree));
        return;
      }
      const projectPath = activeProjectPathRef.current;
      if (!projectPath) return;
      const owner = paneOwnerOf(sessionId);
      const stored = loadPaneLayout(projectPath, owner);
      const tree = stored?.tree ?? paneLeaf(owner);
      const next = update(tree, stored?.focusedLeafId ?? null);
      if (next !== tree) {
        savePaneLayout(projectPath, owner, {
          tree: next,
          focusedLeafId: stored?.focusedLeafId ?? null,
        });
      }
    },
    [paneOwnerOf],
  );

  const onMessage = useCallback(
    (msg: ServerMessage) => {
      const scopedId =
        "sessionId" in msg && typeof msg.sessionId === "string"
          ? msg.sessionId
          : null;
      const sessionStore = () =>
        scopedId ? (sessionsRef.current.get(scopedId)?.store ?? null) : null;
      const forEveryStore = (apply: (target: PanelStore) => void) => {
        apply(projectStore);
        for (const slot of sessionsRef.current.values()) apply(slot.store);
      };

      switch (msg.type) {
        case "status":
          forEveryStore((target) =>
            target.applyStatus({ compiling: msg.compiling, project: msg.project }),
          );
          break;
        case "list":
          forEveryStore((target) =>
            target.applyList({ files: msg.files, error: msg.error }),
          );
          break;
        case "wiki":
          forEveryStore((target) =>
            target.wikiReceived(msg.version, msg.entries),
          );
          break;
        case "setup":
          setupRevision.current += 1;
          const pendingE2Completion = pendingE2CompletionRef.current;
          const e2ProjectOpened =
            pendingE2Completion !== null &&
            msg.projectValid &&
            msg.projectPath === pendingE2Completion.projectPath;
          if (pendingE2Completion !== null) {
            pendingE2CompletionRef.current = null;
            if (!e2ProjectOpened) {
              setLauncherError(i18n.t("app.launcher.importStateFailed"));
            }
          }
          setSetup(msg);
          setProviderStatuses(msg.providers);
          if (msg.error?.startsWith("project_create_failed:")) {
            toast.error(i18n.t("app.launcher.createFailed"));
          } else if (msg.error?.startsWith("e3s_import_failed:")) {
            toast.error(i18n.t("app.launcher.e3sImportFailed"));
          }
          if (msg.projectOpened) commitOpenedProject(msg.projectPath, msg.importIssues);
          else if (e2ProjectOpened) commitOpenedProject(msg.projectPath);
          if (!msg.setupRequired) {
            bootstrapActiveRef.current = false;
            setBootstrap((prev) =>
              prev.active ? { ...prev, active: false } : prev,
            );
          }
          break;
        case "progress": {
          if (msg.stage === "bootstrap") {
            if (msg.detail === "done") {
              bootstrapActiveRef.current = false;
              setBootstrap((prev) => ({ ...prev, active: false, error: null }));
              void clientRef.current?.send({ type: "setup_status" });
              break;
            }
            if (msg.detail === "euddraft configured") {
              // The installer announces readiness before its caller persists
              // the selected path. Refresh only after this post-save marker.
              bootstrapActiveRef.current = false;
              setBootstrap((prev) => ({ ...prev, active: false, error: null }));
              void clientRef.current?.send({ type: "setup_status" });
              break;
            }
            const view = bootstrapView(msg.pct, msg.detail);
            bootstrapActiveRef.current = view.phase !== "error";
            setBootstrap({
              active: view.phase !== "error",
              view,
              error: view.phase === "error" ? view.label : null,
            });
            break;
          }
          if (msg.stage === "euddraft_update" || msg.stage === "map_test_install") {
            // Settings owns this invoke lifecycle and renders its progress
            // in-place; it must not enter setup or pollute a chat session.
            break;
          }
          if (bootstrapActiveRef.current) {
            bootstrapActiveRef.current = false;
            setBootstrap((prev) => ({ ...prev, active: false }));
          }
          if (msg.stage === "rag_warmup") {
            const previous = projectStore.getState().rag;
            const next =
              msg.detail === "done"
                ? "ready"
                : msg.detail?.startsWith("error")
                  ? "unavailable"
                  : "loading";
            forEveryStore((target) => target.ragWarmupChanged(next));
            if (next !== previous && next === "unavailable") {
              const { kind, text } = progressLabel(msg.stage, msg.detail);
              projectStore.log(kind, text, msg.stage);
            }
            if (next === "loading") {
              ragStartRef.current = Date.now();
              setRagElapsedSec(0);
            }
            setRagState(next);
            break;
          }
          const target = sessionStore();
          if (target) {
            target.progressReceived(msg.stage);
            const { kind, text } = progressLabel(msg.stage, msg.detail);
            target.log(kind, text, msg.stage);
          }
          break;
        }
        case "agent_event": {
          const target = sessionStore();
          if (target) {
            startTransition(() =>
              target.agentEvent(msg.kind, msg.detail, msg.data),
            );
          }
          break;
        }
        case "autonomous_run": {
          const targetSlot = sessionsRef.current.get(msg.sessionId);
          if (!targetSlot) break;
          const { type: _type, sessionId: _sessionId, ...run } = msg;
          targetSlot.autonomousRun = run;
          bumpSessions();
          break;
        }
        case "context_usage":
          sessionStore()?.contextUsageReceived(msg.tokenUsage);
          break;
        case "answer":
          sessionStore()?.answerReceived(msg.text, msg.buildWarning, msg.buildSummary);
          break;
        case "ask": {
          const targetSlot = sessionsRef.current.get(msg.sessionId);
          if (!targetSlot) break;
          if (msg.status === "expired") {
            targetSlot.store.askExpired(msg.requestId);
            break;
          }
          const priorRequestId = targetSlot.store.getState().ask?.requestId;
          if (priorRequestId !== msg.requestId) {
            void attentionNotify(
              "askResponseRequired",
              !document.hasFocus(),
              targetSlot.id,
            ).catch(() => {
              // Delivery is best-effort and must not disturb the pending ASK.
            });
          }
          targetSlot.store.askReceived(
            msg.requestId,
            msg.questions,
            msg.waitSeconds,
            msg.kind,
          );
          break;
        }
        case "team_task": {
          const targetSlot = sessionsRef.current.get(msg.sessionId);
          if (!targetSlot) break;
          const previous = targetSlot.store
            .getState()
            .teamTasks.find((task) => task.id === msg.task.id);
          targetSlot.store.teamTaskReceived(msg.task);
          if (previous?.status.kind !== msg.task.status.kind) {
            if (msg.task.status.kind === "candidate_ready") {
              targetSlot.store.log(
                "agent",
                i18n.t("app.mapTask.candidateReady", {
                  revision: msg.task.candidate?.revision ?? "?",
                }),
              );
              void attentionNotify(
                "reviewRequired",
                !document.hasFocus(),
                targetSlot.id,
              ).catch(() => {
                // Delivery is best-effort and must not disturb the task state.
              });
            } else if (msg.task.status.kind === "applied") {
              targetSlot.store.log("agent", i18n.t("app.mapTask.applied"));
            } else if (msg.task.status.kind === "failed") {
              targetSlot.store.log(
                "warn",
                i18n.t("app.mapTask.failed", { reason: msg.task.status.reason }),
              );
            }
          }
          if (msg.continuation) {
            targetSlot.store.chatSent();
          }
          break;
        }
        case "steer": {
          const targetSlot = sessionsRef.current.get(msg.sessionId);
          if (!targetSlot) break;
          if (msg.kind === "applied") {
            targetSlot.store.steerApplied(msg.steers);
          } else if (msg.kind === "turn") {
            targetSlot.store.steerTurnStarted(msg.steers, msg.clientTurnId);
          } else {
            // A cancelled turn hands what it never received back to the
            // composer of the window that sent it.
            const returned = targetSlot.store.steerTaken(
              msg.steers.map((steer) => steer.steerId),
            );
            if (returned.length > 0) restoreSteersRef.current(targetSlot, returned);
          }
          break;
        }
        case "worker": {
          const parentSlot = sessionsRef.current.get(msg.sessionId);
          const previousWorker = parentSlot?.meta.workers?.find(
            (worker) => worker.id === msg.worker.id,
          );
          const active = msg.worker.status.kind === "queued" || msg.worker.status.kind === "running";
          const justFinished = !active && (!previousWorker ||
            previousWorker.status.kind === "queued" || previousWorker.status.kind === "running");
          if (parentSlot) {
            parentSlot.meta = {
              ...parentSlot.meta,
              workers: [
                ...(parentSlot.meta.workers ?? []).filter(
                  (worker) => worker.id !== msg.worker.id,
                ),
                msg.worker,
              ],
            };
          }
          if (msg.session) {
            const known = sessionsRef.current.has(msg.session.id);
            const child = registerSession({
              ...msg.session,
              pendingRequestIds: [],
              panelLog: emptyPanelLog(),
            });
            if (!known && msg.text !== undefined) {
              // The engine started the worker's turn itself: record it as the
              // user turn it stands for, ahead of the turn's own stream.
              child.store.log("you", msg.text, undefined, [], [], msg.clientTurnId);
              child.store.chatSent();
            }
            const hostSessionId = msg.sessionId;
            if (active) updateSessionPanes(hostSessionId, (tree, focusedLeafId) =>
              showWorkerPane(tree, {
                parentSessionId: hostSessionId,
                childSessionId: child.id,
                focusedLeafId,
                workers: parentSlot?.meta.workers ?? [],
              }));
          }
          if (justFinished && parentSlot) {
            parentSlot.finishedWorkers = [
              msg.worker.id,
              ...(parentSlot.finishedWorkers ?? []).filter((id) => id !== msg.worker.id),
            ].slice(0, MAX_PANES - 1);
            updateSessionPanes(parentSlot.id, (tree) => closeWorkerPane(tree, {
              parentSessionId: parentSlot.id,
              childSessionId: msg.worker.childSessionId,
            }), msg.worker.childSessionId);
            if (selectedSessionIdRef.current === msg.worker.childSessionId) {
              selectedSessionIdRef.current = parentSlot.id;
              setSelectedSessionId(parentSlot.id);
              setEditDraft(null);
            }
          }
          if (msg.continuation && parentSlot) {
            parentSlot.store.chatSent();
          }
          bumpSessions();
          break;
        }
        case "plan": {
          const targetSlot = scopedId
            ? sessionsRef.current.get(scopedId)
            : undefined;
          if (!targetSlot) break;
          const target = targetSlot.store;
          const prior = target.getState().plan;
          if (prior === null || prior.revision !== msg.revision) {
            void attentionNotify(
              "planApproval",
              !document.hasFocus(),
              targetSlot.id,
            ).catch(() => {
              // Delivery is best-effort and must not disturb review state.
            });
          }
          if (prior !== null && prior.revision !== msg.revision) {
            target.log(
              "agent",
              i18n.t("app.plan.updated", { revision: prior.revision }),
            );
          }
          target.planReceived(msg.markdown, msg.revision);
          target.log(
            "agent",
            i18n.t("app.plan.arrived", { revision: msg.revision }),
          );
          break;
        }
        case "git": {
          const target = scopedId
            ? sessionsRef.current.get(scopedId)?.store
            : undefined;
          if (!target) break;
          target.gitCommitted(msg);
          // A commit moved the project's history, so the view must re-read it.
          if (msg.external || msg.turn) bumpHistory();
          break;
        }
        case "error": {
          const target = sessionStore();
          if (!target) break;
          target.errorReceived(msg.message);
          target.log(
            "error",
            i18n.t("app.chat.error", { message: providerChatErrorText(msg.message) }),
          );
          break;
        }
        case "session_activity": {
          const slot = sessionsRef.current.get(msg.sessionId);
          if (!slot) break;
          const previous = slot.activity;
          slot.activity = msg.activity;
          if (previous !== msg.activity && msg.activity === "running_write") {
            slot.store.log("ok", i18n.t("app.chat.isolatedStart"));
          }
          if (isAgentTurnEndTransition(previous, msg.activity)) {
            void attentionNotify(
              "agentTurnComplete",
              !document.hasFocus(),
              slot.id,
            ).catch(() => {
              // Delivery is best-effort and must not disturb settled turn state.
            });
          }
          bumpSessions();
          break;
        }
        default:
          break;
      }
    },
    [bumpHistory, bumpSessions, commitOpenedProject, projectStore, registerSession,
      updateSessionPanes],
  );

  const projectSwitchBlocked = useCallback(() => {
    if (projectCompilingRef.current) return i18n.t("app.switch.compiling");
    if (isBusyPhase(selectedPhaseRef.current) || selectedPhaseRef.current === "plan_review") {
      return i18n.t("app.switch.sessionBusy");
    }
    for (const slot of sessionsRef.current.values()) {
      if (slot.activity !== "idle" && slot.activity !== "error") {
        return i18n.t("app.switch.otherBusy");
      }
    }
    return null;
  }, []);

  const processLaunchQueue = useCallback(async () => {
    if (launchBusyRef.current) return;
    if (projectSetupBusyRef.current || projectDialogOpenRef.current) {
      setLauncherError(i18n.t("app.launcher.pendingRetry"));
      return;
    }
    launchBusyRef.current = true;
    setLauncherBusy(true);
    try {
      while (launchQueueRef.current.length > 0) {
        const path = launchQueueRef.current[0];
        setPendingLaunchPath(path);
        const blocked = projectSwitchBlocked();
        if (blocked) {
          setLauncherError(blocked);
          setLauncherVisible(true);
          break;
        }
        try {
          const response = await setupProjectOpen(path);
          if (!response.projectOpened) {
            throw new Error(response.error ?? i18n.t("app.launcher.checkLocations"));
          }
          onMessage(response);
          launchQueueRef.current.shift();
          setPendingLaunchPath(launchQueueRef.current[0] ?? null);
          setLauncherError(null);
        } catch (error) {
          setLauncherError(projectOpenError(error));
          setLauncherVisible(true);
          break;
        }
      }
    } finally {
      launchBusyRef.current = false;
      setLauncherBusy(false);
    }
  }, [onMessage, projectSwitchBlocked]);

  const enqueueLaunch = useCallback(
    (path: string) => {
      const trimmed = path.trim();
      if (!trimmed) return;
      if (!launchQueueRef.current.includes(trimmed)) launchQueueRef.current.push(trimmed);
      setPendingLaunchPath(launchQueueRef.current[0]);
      setLauncherVisible(true);
      void processLaunchQueue();
    },
    [processLaunchQueue],
  );

  // Boot the IPC client once. Project lifecycle state fans out to all session
  // stores; switching the visible row never reconnects the transport.
  useEffect(() => {
    projectStore.wsConnecting();
    const client = new IpcClient({
      onMessage,
      onLog: (kind, text) => {
        const id = selectedSessionIdRef.current;
        const target =
          (id ? sessionsRef.current.get(id)?.store : undefined) ?? projectStore;
        if (kind === "info") target.log("info", text);
        else target.log("warn", text);
      },
      onOpenChange: (open) => {
        if (open) projectStore.wsOpen();
        else projectStore.wsError();
        for (const slot of sessionsRef.current.values()) {
          if (open) {
            slot.store.wsOpen();
            void syncPendingAsk(slot);
          } else {
            slot.store.wsError();
          }
        }
      },
      onProjectAvailabilityChange: (available) => {
        projectStore.projectAvailabilityChanged(available);
        for (const slot of sessionsRef.current.values()) {
          slot.store.projectAvailabilityChanged(available);
        }
      },
    });
    clientRef.current = client;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    let draining = false;
    let drainRequested = false;
    const drainLaunchRequest = async () => {
      drainRequested = true;
      if (draining) return;
      draining = true;
      try {
        do {
          drainRequested = false;
          while (!cancelled) {
            const path = await projectTakeLaunchRequest();
            if (!path) break;
            enqueueLaunch(path);
          }
        } while (drainRequested && !cancelled);
      } catch (error) {
        if (!cancelled) setLauncherError(i18n.t("app.launcher.requestFailed", { error: String(error) }));
      } finally {
        draining = false;
      }
    };
    void client.connect().then(async () => {
      if (cancelled) return;
      try {
        unlisten = await listen("project-open-requested", drainLaunchRequest);
        if (cancelled) {
          unlisten();
          return;
        }
        const revision = setupRevision.current;
        void setupStatus()
          .then((status) => {
            if (!cancelled && revision === setupRevision.current) onMessage(status);
          })
          .catch((error) => {
            if (!cancelled && revision === setupRevision.current) {
              setLauncherError(i18n.t("app.launcher.startInfoFailed", { error: String(error) }));
            }
          });
        await drainLaunchRequest();
      } catch (error) {
        if (!cancelled) setLauncherError(i18n.t("app.launcher.startInfoFailed", { error: String(error) }));
      } finally {
        if (!cancelled) setLaunchInitializing(false);
      }
    });
    return () => {
      cancelled = true;
      unlisten?.();
      client.stop();
      clientRef.current = null;
    };
  }, [enqueueLaunch, onMessage, projectStore, syncPendingAsk]);
  useEffect(() => {
    // Retried on each project open; until it loads the composer keeps the
    // built-in luck-defense fallback so a persisted ON is still sent.
    if (!projectState.hasProject) return;
    let active = true;
    void skillList()
      .then((list) => {
        if (active) setSkills(list);
      })
      .catch((error: unknown) => {
        if (active) {
          projectStore.log(
            "warn",
            i18n.t("app.skills.loadFailed", { error: String(error) }),
          );
        }
      });
    return () => {
      active = false;
    };
    // The titles come in the app language, so a language change reloads them.
  }, [projectStore, projectState.hasProject, projectState.project, i18nHook.language]);
  useEffect(() => {
    let active = true;
    void projectRecentList()
      .then((projects) => {
        if (active) setRecentProjects(projects);
      })
      .catch(() => {
        if (active) setLauncherError(i18n.t("app.launcher.recentFailedRestart"));
      })
      .finally(() => {
        if (active) setRecentLoading(false);
      });
    return () => {
      active = false;
    };
  }, []);

  // after a session_open reconnect completes. The panel already hydrated from
  // the command result, so this only pulls a fresh native project snapshot.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void listen<unknown>("session_loaded", ({ payload }) => {
      if (isForeignProjectPayload(payload, clientRef.current?.currentProjectId())) return;
      if (activeProjectPath) void clientRef.current?.refresh();
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [activeProjectPath]);

  useEffect(() => {
    setProjectPollEnabled(activeProjectPath !== null && setup !== null && !setup.setupRequired);
  }, [activeProjectPath, setup]);

  // Read the project's repository once it is open. `consent: "pending"` means
  // the project was ALREADY a repository, so the app has not committed anything
  // yet and must ask first; a warning (git missing, a nested work tree) is told
  // once per opened project, not on every refresh.
  useEffect(() => {
    if (!projectPollEnabled || activeProjectPath === null) {
      setRepoState(null);
      return;
    }
    let cancelled = false;
    void gitState()
      .then((next) => {
        if (cancelled) return;
        setRepoState(next);
        if (next.warning) toast.warning(next.warning);
        setHistoryRevision((revision) => revision + 1);
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        setRepoState(null);
        toast.warning(i18n.t("app.git.statusFailed", { error: String(error) }));
      });
    return () => {
      cancelled = true;
    };
  }, [activeProjectPath, projectPollEnabled]);

  const currentProjectId = useCallback(() => clientRef.current?.currentProjectId(), []);
  const gamePlay = useGamePlay(projectPollEnabled ? activeProjectPath : null, currentProjectId);

  const handleGitConsent = useCallback(async (granted: boolean) => {
    const next = await gitConsentSet(granted);
    setRepoState(next);
    setHistoryRevision((revision) => revision + 1);
  }, []);

  // The history view owns its own loading state; these are only the commands.
  const loadGitLog = useCallback(() => gitLog(50), []);
  const loadGitCommitDetail = useCallback((sha: string) => gitCommitDetail(sha), []);
  const runGitRevert = useCallback((sha: string) => gitRevert(sha), []);

  // Refresh native project status after setup. The in-process transport remains
  // open if the project path disappears, and availability recovers automatically.
  useEffect(() => {
    if (!projectPollEnabled) return;
    const client = clientRef.current;
    if (!client) return;
    let cancelled = false;
    const probe = () => {
      if (!cancelled) void client.refresh();
    };
    probe();
    const id = window.setInterval(probe, PROJECT_REFRESH_MS);
    return () => {
      cancelled = true;
      window.clearInterval(id);
    };
  }, [projectPollEnabled, activeProjectPath]);

  // Populate the persistent left sidebar with sessions owned by the current
  // native project. Loading a row is read-only and never steals the execution lane.
  useEffect(() => {
    const project = projectState.project.trim();
    if (!projectPollEnabled || !projectState.hasProject || !project || loadedProjectRef.current === activeProjectPath) {
      return;
    }
    loadedProjectRef.current = activeProjectPath;
    let cancelled = false;
    void invoke<SessionMeta[]>("session_list")
      .then((rows) =>
        Promise.all(
          rows
            .filter((row) => row.project === project)
            .map((row) => invoke<SessionRecord>("session_load", { id: row.id })),
        ),
      )
      .then((records) => {
        if (cancelled) return;
        for (const slot of sessionsRef.current.values()) {
          slot.unsubscribe?.();
          if (slot.saveTimer !== undefined) window.clearTimeout(slot.saveTimer);
        }
        sessionsRef.current.clear();
        const slots = records.map(registerSession);
        for (const slot of slots) {
          if (slot.meta.pendingRequestIds.length === 0) continue;
          slot.activity = "review";
          void invoke<SessionRecord>("session_open", { id: slot.id })
            .then((record) => {
              slot.meta = record;
              bumpSessions();
              void syncPendingAsk(slot);
            })
            .catch((error) => {
              slot.activity = "error";
              slot.store.log(
                "error",
                i18n.t("app.session.recoverFailed", { error: String(error) }),
              );
              bumpSessions();
            });
        }
        for (const slot of slots) void syncPendingAsk(slot);
        const first = slots.find((slot) => slot.meta.workerParent === undefined) ?? createDraftSlot();
        setSelectedSessionId(first.id);
        selectedSessionIdRef.current = first.id;
        bumpSessions();
      })
      .catch((error) => {
        loadedProjectRef.current = null;
        const fallback =
          sessionsRef.current.get(selectedSessionIdRef.current ?? "") ??
          createDraftSlot();
        fallback.store.log(
          "error",
          i18n.t("app.session.loadFailed", { error: String(error) }),
        );
      });
    return () => {
      cancelled = true;
    };
  }, [
    activeProjectPath,
    projectPollEnabled,
    bumpSessions,
    createDraftSlot,
    projectState.hasProject,
    projectState.project,
    registerSession,
    syncPendingAsk,
  ]);

  // A blank euddraft path opts into the managed latest-release installer. A
  // non-empty invalid path is an explicit user choice and must never be
  // overwritten by this effect. It runs once the setup screen is shown, with
  // or without a project: euddraft and the assets are not project state.
  const setupNeedsEnvironment = setup !== null && setupEnvironmentRequired(setup);
  useEffect(() => {
    if (!setup || launcherVisible || !setupNeedsEnvironment) return;
    const euddraftMissing = setup.euddraftPath.trim().length === 0;
    if (!euddraftMissing && (!setup.euddraftValid || setup.assetsReady)) return;
    if (bootstrapRunningRef.current) return;
    const client = clientRef.current;
    if (!client) return;
    bootstrapRunningRef.current = true;
    void client
      .send({ type: "bootstrap_run" })
      .then((ok) => {
        if (!ok && !bootstrapActiveRef.current) {
          const view = bootstrapView(null, `error: ${i18n.t("app.setup.euddraftAutoInstallFailed")}`);
          setBootstrap({ active: false, view, error: view.label });
        }
      })
      .finally(() => {
        bootstrapRunningRef.current = false;
      });
  }, [
    launcherVisible,
    setupNeedsEnvironment,
    setup?.euddraftPath,
    setup?.euddraftValid,
    setup?.assetsReady,
  ]);

  // Once first-run setup is satisfied, check for an app self-update exactly once.
  // Non-blocking: an updater error (offline, no release yet) just leaves the banner
  // hidden — it never gates the panel.
  useEffect(() => {
    if (!setup || setup.setupRequired || launcherVisible) return;
    if (updateCheckedRef.current) return;
    updateCheckedRef.current = true;
    void updater
      .check()
      .then((found) => {
        if (found) setUpdate(found);
      })
      .catch(() => {
        /* no release / offline — no banner */
      });
  }, [setup, updater, launcherVisible]);
  const handleMentionSearch = useCallback(
    (request: MentionSearchRequest) => mentionSearch(request),
    [],
  );
  // Recreated per project so a switch never serves the previous tree.
  const projectFiles = useMemo(
    () =>
      createProjectFileSource(workspaceList, workspaceReadBytes, {
        directories: true,
      }),
    [projectState.project],
  );


  // ---- user intents ----
  // Every session invokes immediately. The backend serializes commands only
  // within that session and queues only declared project write transactions.
  /** Send one composed message on `target` (a new draft session when null);
   * `restore` receives it back, with the session it was meant for, when it
   * could not be sent. */
  const dispatchPayload = useCallback(
    async (
      target: SessionSlot | null,
      payload: ChatPayload,
      restore: (payload: ChatPayload, slot: SessionSlot) => void,
    ) => {
      const compactRequested =
        payload.text.trim() === "/compact" &&
        payload.attachments.length === 0 &&
        payload.mentions.length === 0;
      if (compactRequested) {
        const slot = target;
        if (!slot?.persisted) {
          toast.error(i18n.t("app.compact.nothing"));
          return;
        }
        const snapshot = slot.store.getState();
        if (
          messageActionBusyRef.current ||
          isBusyPhase(snapshot.phase) ||
          (slot.activity !== "idle" &&
            slot.activity !== "error" &&
            slot.activity !== "review")
        ) {
          slot.store.log("warn", i18n.t("app.compact.busy"));
          return;
        }

        messageActionBusyRef.current = true;
        setMessageActionBusy(true);
        slot.store.log("info", i18n.t("app.compact.running"));
        try {
          await compactSession(slot.id);
          slot.store.log("ok", i18n.t("app.compact.done"));
        } catch (error) {
          slot.store.log(
            "error",
            i18n.t("app.compact.failed", { error: String(error) }),
          );
        } finally {
          messageActionBusyRef.current = false;
          setMessageActionBusy(false);
        }
        return;
      }

      const slot = target ?? createDraftSlot();
      const clientTurnId = payload.clientTurnId ?? crypto.randomUUID();
      if (payload.skillSelections !== undefined) {
        skillSelectionsByTurnIdRef.current.set(
          clientTurnId,
          payload.skillSelections,
        );
      }
      const restoreThis = () =>
        restore({
          text: payload.text,
          attachments: [...payload.attachments],
          mentions: payload.mentions.map((mention) => ({ ...mention })),
          executionMode: payload.executionMode,
          clarify: payload.clarify,
          clientTurnId,
          ...(payload.skillSelections === undefined
            ? {}
            : { skillSelections: { ...payload.skillSelections } }),
        }, slot);

      try {
        if (!slot.persisted) {
          const oldId = slot.id;
          const seed =
            payload.text.trim() ||
            (payload.mentions.length > 0
              ? i18n.t("app.chat.seedMention")
              : i18n.t("app.chat.seedAttachment"));
          const record = await invoke<SessionRecord>("session_create", {
            firstText: seed,
          });
          sessionsRef.current.delete(oldId);
          slot.id = record.id;
          slot.meta = record;
          slot.persisted = true;
          sessionsRef.current.set(slot.id, slot);
          setPaneTree((tree) =>
            tree ? replacePaneSession(tree, oldId, record.id) : tree,
          );
          if (paneOwnerRef.current === oldId) {
            paneOwnerRef.current = record.id;
            setPaneOwner(record.id);
          }
          const toasted = toastedLogBySessionRef.current.get(oldId) ?? 0;
          toastedLogBySessionRef.current.delete(oldId);
          toastedLogBySessionRef.current.set(slot.id, toasted);
          if (tabGroupOwnerRef.current === oldId) tabGroupOwnerRef.current = record.id;
          if (oldId in tabGroupsRef.current) {
            tabGroupsRef.current[record.id] = tabGroupsRef.current[oldId];
            delete tabGroupsRef.current[oldId];
          }
          if (selectedSessionIdRef.current === oldId) {
            selectedSessionIdRef.current = slot.id;
            setSelectedSessionId(slot.id);
          }
          bumpSessions();
        }

        markConversationStarted(slot);

        if (slot.store.getState().phase === "plan_review") {
          slot.store.log(
            "you",
            payload.text,
            undefined,
            payload.attachments,
            payload.mentions,
            clientTurnId,
          );
          slot.store.log("agent", i18n.t("app.plan.revisionRequested"));
          slot.store.planFeedbackSent();
          const sent = await clientRef.current?.send({
            type: "plan_feedback",
            sessionId: slot.id,
            clientTurnId,
            text: withSketchNotes(payload.text, payload.attachments),
            attachments: payload.attachments.map((attachment) => attachment.id),
            mentions: payload.mentions,
          });
          if (!sent) {
            slot.store.errorReceived(i18n.t("app.plan.revisionFailed"));
            restoreThis();
          }
          return;
        }

        slot.store.log(
          "you",
          payload.text,
          undefined,
          payload.attachments,
          payload.mentions,
          clientTurnId,
        );
        slot.store.chatSent();
        const sent = await clientRef.current?.send({
          type: "chat",
          sessionId: slot.id,
          clientTurnId,
          text: withSketchNotes(payload.text, payload.attachments),
          attachments: payload.attachments.map((attachment) => attachment.id),
          mentions: payload.mentions,
          executionMode: payload.executionMode,
          clarify: payload.clarify,
          ...(payload.skillSelections === undefined
            ? {}
            : { skillSelections: { ...payload.skillSelections } }),
        });
        if (!sent) {
          slot.store.errorReceived(i18n.t("app.chat.requestFailed"));
          restoreThis();
        }
      } catch (error) {
        restoreThis();
        slot.store.errorReceived(String(error));
        slot.store.log(
            "error",
            i18n.t("app.chat.requestFailedWithError", { error: String(error) }),
          );
      }
    },
    [bumpSessions, createDraftSlot, markConversationStarted],
  );

  const handleSend = useCallback(
    (payload: ChatPayload) => {
      setEditDraft(null);
      // The composer is shared: a failed send fills it only while its own
      // session is selected, never over what the user types in another one.
      void dispatchPayload(selectedSlot, payload, (restored, slot) => {
        if (selectedSessionIdRef.current === slot.id) {
          setEditDraft(restored);
        } else {
          slot.restoreDraft = restored;
        }
      });
    },
    [dispatchPayload, selectedSlot],
  );

  // A failed send held for its session returns once that session is selected.
  useEffect(() => {
    if (!selectedSessionId) return;
    const slot = sessionsRef.current.get(selectedSessionId);
    const restored = slot?.restoreDraft;
    if (!slot || restored === undefined) return;
    slot.restoreDraft = undefined;
    setEditDraft(restored);
  }, [selectedSessionId]);

  /** Messages that came back from a turn return to their session's composer. */
  const restoreSteersRef = useRef<
    (slot: SessionSlot, steers: ReturnType<PanelStore["steerTaken"]>) => void
  >(() => undefined);
  restoreSteersRef.current = (slot, steers) => {
    const restored = steerDraft(steers);
    if (selectedSessionIdRef.current === slot.id) setEditDraft(restored);
    else slot.restoreDraft = restored;
  };

  /** Send a message composed while the selected session's turn runs to that
   * turn. Without a running turn it becomes an ordinary message, sent once
   * this panel has seen the previous turn end. */
  const handleSteer = useCallback(
    async (payload: SteerPayload) => {
      const slot = selectedSlot;
      if (!slot || !slot.persisted) {
        handleSend(steerAsChat(payload));
        return;
      }
      const steerId = crypto.randomUUID();
      slot.store.steerSent({ steerId, ...payload });
      try {
        const result = await invoke<SteerPushResult>("chat_steer", {
          sessionId: slot.id,
          steerId,
          text: withSketchNotes(payload.text, payload.attachments),
          attachments: payload.attachments.map((attachment) => attachment.id),
          mentions: payload.mentions,
        });
        if (result !== "no_turn") return;
        await whenTurnEnds(slot.store);
        const [unsent] = slot.store.steerTaken([steerId]);
        if (unsent === undefined) return;
        if (steerReturnsToComposer(slot.store.getState())) {
          restoreSteersRef.current(slot, [unsent]);
          return;
        }
        void dispatchPayload(slot, steerAsChat(unsent), (restored, owner) =>
          restoreSteersRef.current(owner, [
            { steerId, ...restored },
          ]),
        );
      } catch (error) {
        const returned = slot.store.steerTaken([steerId]);
        if (returned.length > 0) restoreSteersRef.current(slot, returned);
        slot.store.log(
          "error",
          i18n.t("app.chat.steerFailed", { error: String(error) }),
        );
      }
    },
    [dispatchPayload, handleSend, selectedSlot],
  );

  const cancelSession = useCallback(async (slot: SessionSlot | null) => {
    if (!slot || !slotCancellable(slot) || messageActionBusyRef.current) {
      return;
    }
    messageActionBusyRef.current = true;
    setMessageActionBusy(true);
    try {
      const sent = await clientRef.current?.send({
        type: "cancel",
        sessionId: slot.id,
      });
      if (sent) {
        slot.store.cancelSent();
      } else {
        slot.store.errorReceived(i18n.t("app.chat.stopFailed"));
        slot.store.log("error", i18n.t("app.chat.stopFailed"));
      }
    } finally {
      messageActionBusyRef.current = false;
      setMessageActionBusy(false);
    }
  }, []);

  const handleCancel = useCallback(
    () => cancelSession(selectedSlot),
    [cancelSession, selectedSlot],
  );

  const sendAutonomousControl = useCallback(
    (type: "autonomous_pause" | "autonomous_resume" | "autonomous_stop") => {
      const slot = selectedSlot;
      if (!slot?.persisted) return;
      void clientRef.current
        ?.send({ type, sessionId: slot.id })
        .then((sent) => {
          if (!sent) {
            slot.store.log(
              "error",
              type === "autonomous_pause"
                ? i18n.t("app.autonomous.pauseFailed")
                : type === "autonomous_resume"
                  ? i18n.t("app.autonomous.resumeFailed")
                  : i18n.t("app.autonomous.stopFailed"),
            );
          }
        });
    },
    [selectedSlot],
  );

  const handleAutonomousPause = useCallback(
    () => sendAutonomousControl("autonomous_pause"),
    [sendAutonomousControl],
  );
  const handleAutonomousResume = useCallback(
    () => sendAutonomousControl("autonomous_resume"),
    [sendAutonomousControl],
  );
  const handleAutonomousStop = useCallback(
    () => sendAutonomousControl("autonomous_stop"),
    [sendAutonomousControl],
  );

  const handleEditMessage = useCallback(
    async (entry: LogEntry) => {
      const slot = selectedSlot;
      if (
        !slot ||
        (slot.activity !== "idle" && slot.activity !== "error") ||
        entry.kind !== "you" ||
        messageActionBusyRef.current
      ) {
        return;
      }
      messageActionBusyRef.current = true;
      setMessageActionBusy(true);
      try {
        if (slot.store.getState().phase !== "ready") return;

        const currentLog = slot.store.getState().log;
        const selected = currentLog.find(
          (candidate) => candidate.id === entry.id && candidate.kind === "you",
        );
        if (selected === undefined) return;
        const prefix = currentLog.filter((candidate) => candidate.id < entry.id);
        const rewound = await clientRef.current?.send({
          type: "conversation_rewind",
          sessionId: slot.id,
          panelLog: serializePanelLog(prefix),
        });
        if (!rewound) {
          slot.store.log("error", i18n.t("app.chat.rewindFailed"));
          return;
        }

        const restored = slot.store.rewindTo(entry.id);
        if (restored !== null) {
          setEditDraft({
            text: restored.text,
            attachments: restored.attachments ?? [],
            mentions: restored.mentions ?? [],
            executionMode: "interactive",
            ...(restored.clientTurnId === undefined
              ? {}
              : { clientTurnId: restored.clientTurnId }),
            ...(restored.clientTurnId === undefined ||
            skillSelectionsByTurnIdRef.current.get(restored.clientTurnId) === undefined
              ? {}
              : {
                  skillSelections: {
                    ...skillSelectionsByTurnIdRef.current.get(restored.clientTurnId),
                  },
                }),
          });
        }
      } finally {
        messageActionBusyRef.current = false;
        setMessageActionBusy(false);
      }
    },
    [selectedSlot],
  );

  // Empty-conversation suggestion chip → the same chat path as the
  // InstructionBox (the chips render only in the ready phase, so this never
  // routes to plan_feedback). Guarded by canSend in case gating flipped
  // between render and click.
  const handleSuggestion = useCallback(
    (text: string) => {
      if (!store.getState().canSend) return;
      void handleSend({
        text,
        attachments: [],
        mentions: [],
        executionMode: "interactive",
      });
    },
    [store, handleSend],
  );

  const handleNewSession = useCallback(() => {
    createDraftSlot();
    setEditDraft(null);
  }, [createDraftSlot]);

  const handleSessionSelect = useCallback(
    (id: string) => {
      const slot = sessionsRef.current.get(id);
      if (!slot) return;
      setSelectedSessionId(id);
      selectedSessionIdRef.current = id;
      setEditDraft(null);
    },
    [],
  );

  // Panes follow the sessions: a deleted session's pane closes.
  useEffect(() => {
    setPaneTree((tree) => {
      if (!tree) return tree;
      const pruned = prunePanes(tree, new Set(sessionsRef.current.keys()));
      return pruned === tree ? tree : pruned;
    });
  }, [sessionRevision]);

  // The selected session is always on screen: its pane takes focus, or the
  // focused pane switches to it when it belongs to the root session on
  // screen. A session of another root brings up that root's saved layout; a
  // project's first selection restores the layout last on screen.
  useEffect(() => {
    if (!selectedSessionId) return;
    const show = (tree: PaneNode) => {
      paneTreeRef.current = tree;
      setPaneTree(tree);
    };
    if (paneTree) {
      const shown = findPaneBySession(paneTree, selectedSessionId);
      if (shown) {
        focusedLeafRef.current = shown.id;
        return;
      }
      if (paneOwnerOf(selectedSessionId) === paneOwnerRef.current) {
        const next = showSession(paneTree, focusedLeafRef.current, selectedSessionId);
        focusedLeafRef.current = next.leafId;
        show(next.tree);
        return;
      }
    }
    const existing = new Set(sessionsRef.current.keys());
    const restore = (owner: string, stored: StoredPaneLayout | null) => {
      const tree = stored ? prunePanes(stored.tree, existing) : null;
      return tree ? { owner, tree, focusedLeafId: stored?.focusedLeafId ?? null } : null;
    };
    let restored: ReturnType<typeof restore> = null;
    if (!paneTree && activeProjectPath) {
      const lastOwner = loadPaneOwner(activeProjectPath);
      if (lastOwner && existing.has(lastOwner)) {
        restored = restore(lastOwner, loadPaneLayout(activeProjectPath, lastOwner));
      } else if (!lastOwner) {
        const legacy = loadLegacyPaneLayout(activeProjectPath);
        const legacyTree = legacy ? prunePanes(legacy.tree, existing) : null;
        if (legacy && legacyTree) {
          const leaves = paneLeaves(legacyTree);
          const focus = leaves.find((leaf) => leaf.id === legacy.focusedLeafId) ?? leaves[0];
          restored = restore(paneOwnerOf(focus.sessionId), legacy);
        }
      }
    }
    const selectedOwner = paneOwnerOf(selectedSessionId);
    if (!restored && activeProjectPath) {
      restored = restore(selectedOwner, loadPaneLayout(activeProjectPath, selectedOwner));
    }
    if (!restored) {
      const leaf = paneLeaf(selectedSessionId);
      paneOwnerRef.current = selectedOwner;
      setPaneOwner(selectedOwner);
      focusedLeafRef.current = leaf.id;
      show(leaf);
      return;
    }
    paneOwnerRef.current = restored.owner;
    setPaneOwner(restored.owner);
    const leaves = paneLeaves(restored.tree);
    const storedFocus = leaves.find((leaf) => leaf.id === restored.focusedLeafId);
    if (!paneTree && !findPaneBySession(restored.tree, selectedSessionId)) {
      // The project's first selection follows the restored layout's focus.
      const focus = storedFocus ?? leaves[0];
      focusedLeafRef.current = focus.id;
      show(restored.tree);
      setSelectedSessionId(focus.sessionId);
      selectedSessionIdRef.current = focus.sessionId;
      return;
    }
    const next = showSession(restored.tree, storedFocus?.id ?? null, selectedSessionId);
    focusedLeafRef.current = next.leafId;
    show(next.tree);
  }, [activeProjectPath, paneOwnerOf, paneTree, selectedSessionId]);

  useEffect(() => {
    if (!paneTree || !activeProjectPath || !paneOwner) return;
    // Mid-switch the tree is still the previous owner's, saved already.
    if (paneOwnerRef.current !== paneOwner) return;
    const ownerSlot = sessionsRef.current.get(paneOwner);
    if (!ownerSlot) {
      // The owner was deleted: the remaining panes belong to the focused
      // pane's root from now on.
      const leaves = paneLeaves(paneTree);
      const focus = leaves.find((leaf) => leaf.id === focusedLeafRef.current) ?? leaves[0];
      const owner = paneOwnerOf(focus.sessionId);
      paneOwnerRef.current = owner;
      setPaneOwner(owner);
      return;
    }
    // A draft nobody sent has no id to come back to; its layout is not kept.
    if (!ownerSlot.persisted) return;
    savePaneLayout(activeProjectPath, paneOwner, {
      tree: paneTree,
      focusedLeafId: focusedLeafRef.current,
    });
    savePaneOwner(activeProjectPath, paneOwner);
  }, [activeProjectPath, paneOwner, paneOwnerOf, paneTree, selectedSessionId]);

  const handlePaneSplit = useCallback(
    (leafId: string, direction: PaneDirection) => {
      if (!paneTree || paneLeaves(paneTree).length >= MAX_PANES) return;
      const slot = createDraftSlot();
      setPaneTree((tree) => (tree ? splitPane(tree, leafId, direction, slot.id) : tree));
      setEditDraft(null);
    },
    [createDraftSlot, paneTree],
  );

  const handlePaneClose = useCallback(
    (leafId: string) => {
      if (!paneTree || paneTree.kind === "leaf") return;
      setMaximizedPane(null);
      const closing = paneLeaves(paneTree).find((leaf) => leaf.id === leafId);
      if (!closing) return;
      const next = closePane(paneTree, leafId);
      closeSessionGames(closing.sessionId);
      setPaneTree(next);
      if (focusedLeafRef.current === leafId) {
        const neighbor = paneSibling(paneTree, leafId) ?? paneLeaves(next)[0];
        focusedLeafRef.current = neighbor.id;
        handleSessionSelect(neighbor.sessionId);
      }
      // A draft nobody wrote in has nothing to keep once its pane closes.
      const slot = sessionsRef.current.get(closing.sessionId);
      if (slot && !slot.persisted && slot.store.getState().log.length === 0) {
        slot.unsubscribe?.();
        sessionsRef.current.delete(slot.id);
        bumpSessions();
      }
    },
    [bumpSessions, handleSessionSelect, paneTree],
  );

  // Alt+Arrow moves focus to the neighbouring pane.
  useEffect(() => {
    if (!paneTree || paneTree.kind === "leaf" || !chatVisible) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || !event.altKey) return;
      if (event.ctrlKey || event.metaKey || event.shiftKey) return;
      const direction = PANE_FOCUS_KEYS[event.key];
      if (!direction || !focusedLeafRef.current) return;
      const neighbor = focusNeighbor(paneTree, focusedLeafRef.current, direction);
      if (!neighbor) return;
      event.preventDefault();
      handleSessionSelect(neighbor.sessionId);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [chatVisible, handleSessionSelect, paneTree]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void listen<unknown>(REMOTE_PAIRING_EVENT, ({ payload }) => {
      const notice = toRemotePairingNotice(payload);
      if (notice) showPairingNotice(notice);
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void listen<unknown>("notification_activated", ({ payload }) => {
      const sessionId =
        typeof payload === "object" &&
        payload !== null &&
        "sessionId" in payload &&
        typeof payload.sessionId === "string"
          ? payload.sessionId
          : null;
      if (sessionId) handleSessionSelect(sessionId);
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [handleSessionSelect]);

  const handleSessionRename = useCallback(
    (id: string, name: string) => {
      const slot = sessionsRef.current.get(id);
      if (!slot) return;
      const previous = slot.meta.name;
      slot.meta = { ...slot.meta, name };
      bumpSessions();
      if (!slot.persisted) return;
      void invoke<void>("session_rename", { id, name }).catch((error) => {
        slot.meta = { ...slot.meta, name: previous };
        slot.store.log(
          "error",
          i18n.t("app.session.renameFailed", { error: String(error) }),
        );
        bumpSessions();
      });
    },
    [bumpSessions],
  );

  const handleSessionDelete = useCallback(
    (id: string) => {
      const slot = sessionsRef.current.get(id);
      if (
        !slot ||
        slot.activity === "running_read" ||
        slot.activity === "running_write" ||
        slot.activity === "waiting_input" ||
        slot.activity === "review"
      )
        return;
      const remove = () => {
        slot.unsubscribe?.();
        if (slot.saveTimer !== undefined) window.clearTimeout(slot.saveTimer);
        sessionsRef.current.delete(id);
        if (activeProjectPathRef.current) removePaneLayout(activeProjectPathRef.current, id);
        if (selectedSessionIdRef.current === id) {
          const next = sessionsRef.current.values().next().value as
            | SessionSlot
            | undefined;
          if (next) {
            setSelectedSessionId(next.id);
            selectedSessionIdRef.current = next.id;
          } else {
            createDraftSlot();
          }
        }
        bumpSessions();
      };
      if (!slot.persisted) {
        remove();
        return;
      }
      void invoke<void>("session_delete", { id })
        .then(remove)
        .catch((error) => {
          slot.store.log(
            "warn",
            i18n.t("app.session.deleteFailed", { error: String(error) }),
          );
        });
    },
    [bumpSessions, createDraftSlot],
  );

  const handleBootstrapRetry = useCallback(() => {
    if (bootstrapRunningRef.current) return;
    setBootstrap((prev) => ({
      ...prev,
      error: null,
      view: bootstrapView(null, undefined),
    }));
    const client = clientRef.current;
    if (!client) return;
    bootstrapRunningRef.current = true;
    void client
      .send({ type: "bootstrap_run" })
      .then((ok) => {
        if (!ok) {
          const view = bootstrapView(null, `error: ${i18n.t("app.setup.installFailed")}`);
          setBootstrap({ active: false, view, error: view.label });
        }
      })
      .finally(() => {
        bootstrapRunningRef.current = false;
      });
  }, []);


  const runProjectSetupAction = useCallback(
    (
      action: "open" | "create",
      command: "setup_pick_project_path" | "setup_create_project",
      directory = false,
    ) => {
      const blocked = projectSwitchBlocked();
      if (blocked) {
        toast.error(blocked);
        return;
      }
      if (projectSetupBusyRef.current || launchBusyRef.current) return;
      launchQueueRef.current = [];
      setPendingLaunchPath(null);
      setLauncherError(null);
      projectSetupBusyRef.current = true;
      setProjectSetupAction(action);
      const request =
        command === "setup_pick_project_path"
          ? setupPickProjectPath(directory)
          : setupCreateProject();
      void request
        .then((response) => {
          onMessage(response);
          if (!response.projectOpened && response.error) {
            setLauncherError(projectOpenError(response.error));
            setLauncherVisible(true);
          }
        })
        .catch((error) => {
          setLauncherError(projectOpenError(error));
          setLauncherVisible(true);
        })
        .finally(() => {
          projectSetupBusyRef.current = false;
          setProjectSetupAction(null);
          if (launchQueueRef.current.length > 0) void processLaunchQueue();
        });
    },
    [onMessage, processLaunchQueue, projectSwitchBlocked],
  );

  const openE3sImport = useCallback(() => {
    if (projectSetupBusyRef.current || launchBusyRef.current) return;
    const blocked = projectSwitchBlocked();
    if (blocked) {
      toast.error(blocked);
      return;
    }
    setSettingsOpen(false);
    setE3sImportOpen(true);
  }, [projectSwitchBlocked]);

  const openE2Import = useCallback(() => {
    if (projectSetupBusyRef.current || launchBusyRef.current) return;
    const blocked = projectSwitchBlocked();
    if (blocked) {
      toast.error(blocked);
      return;
    }
    setSettingsOpen(false);
    setE2ImportOpen(true);
  }, [projectSwitchBlocked]);

  const openNewMapWizard = useCallback(() => {
    if (projectSetupBusyRef.current || launchBusyRef.current) return;
    const blocked = projectSwitchBlocked();
    if (blocked) {
      toast.error(blocked);
      return;
    }
    setLauncherError(null);
    setNewMapWizardOpen(true);
  }, [projectSwitchBlocked]);

  const handleBlankProjectCreated = useCallback(
    (nextSetup: SetupMessage) => {
      if (!nextSetup.projectOpened) {
        setLauncherError(projectOpenError(nextSetup.error ?? i18n.t("app.launcher.createCancelled")));
        return;
      }
      onMessage(nextSetup);
    },
    [onMessage],
  );

  const handleE3sImported = useCallback(
    (nextSetup: SetupMessage) => {
      if (!nextSetup.projectOpened) {
        setLauncherError(projectOpenError(nextSetup.error ?? i18n.t("app.launcher.importCancelled")));

        return;
      }
      onMessage(nextSetup);
    },
    [onMessage],
  );

  const handleE2Imported = useCallback((completed: E2ImportCompleted) => {
    const client = clientRef.current;
    if (!client) {
      setLauncherError(i18n.t("app.launcher.importStateFailed"));
      return;
    }
    pendingE2CompletionRef.current = completed;
    void client.send({ type: "setup_status" }).then((ok) => {
      if (!ok && pendingE2CompletionRef.current === completed) {
        pendingE2CompletionRef.current = null;
        setLauncherError(i18n.t("app.launcher.importStateFailed"));
      }
    });
  }, []);

  const subscribeE2Import = useCallback(
    (onEvent: (message: E2ImportEventMessage) => void) =>
      listen("e2_import", ({ payload }) => {
        if (isE2ImportEventMessage(payload)) onEvent(payload);
      }),
    [],
  );
  const handleProjectSwitch = useCallback(() => {
    const blocked = projectSwitchBlocked();
    if (blocked) {
      toast.error(blocked);
      return;
    }
    setLauncherError(null);
    setLauncherVisible(true);
    setRecentLoading(true);
    void projectRecentList()
      .then(setRecentProjects)
      .catch(() => setLauncherError(i18n.t("app.launcher.recentFailed")))
      .finally(() => setRecentLoading(false));
  }, [projectSwitchBlocked]);

  const handleProjectExport = useCallback(() => {
    if (projectSetupBusyRef.current) return;
    projectSetupBusyRef.current = true;
    setProjectSetupAction("export");
    void projectExportE3s()
      .then((result) => {
        if (result) toast.success(i18n.t("app.e3s.exported", { path: result.path }));
      })
      .catch((error) => {
        const detail = String(error);
        toast.error(
          detail.includes("Python")
            ? i18n.t("app.e3s.pythonUnsupported")
            : i18n.t("app.e3s.exportFailed", { detail }),
        );
      })
      .finally(() => {
        projectSetupBusyRef.current = false;
        setProjectSetupAction(null);
      });
  }, []);

  const handlePickEuddraftPath = useCallback((directory = false) => {
    if (euddraftActionRef.current) return;
    const client = clientRef.current;
    if (!client) return;
    euddraftActionRef.current = true;
    setEuddraftAction(directory ? "folder" : "file");
    void client
      .send({ type: "setup_pick_euddraft_path", directory })
      .finally(() => {
        euddraftActionRef.current = false;
        setEuddraftAction(null);
      });
  }, []);

  const handleInstallEuddraft = useCallback(() => {
    if (euddraftActionRef.current || bootstrapRunningRef.current) return;
    const client = clientRef.current;
    if (!client) return;
    euddraftActionRef.current = true;
    setEuddraftAction("install");
    setBootstrap({ active: true, view: bootstrapView(null), error: null });
    void client
      .send({ type: "setup_install_euddraft" })
      .then((ok) => {
        if (!ok && !bootstrapActiveRef.current) {
          const view = bootstrapView(null, `error: ${i18n.t("app.setup.latestInstallFailed")}`);
          setBootstrap({ active: false, view, error: view.label });
        }
      })
      .finally(() => {
        euddraftActionRef.current = false;
        setEuddraftAction(null);
      });

  }, []);
  const refreshSetup = useCallback(() => {
    void clientRef.current?.send({ type: "setup_status" });
  }, []);
  const handleEuddraftCheck = useCallback(async () => {
    setEuddraftSettingsBusy("check");
    setEuddraftSettingsError(undefined);
    try {
      setEuddraftSettings(await euddraftCheckUpdate());
    } catch {
      setEuddraftSettingsError(
        i18n.t("app.euddraft.checkFailed"),
      );
    } finally {
      setEuddraftSettingsBusy(null);
    }
  }, []);

  const handleEuddraftUpdate = useCallback(async () => {
    setEuddraftSettingsBusy("update");
    setEuddraftSettingsError(undefined);
    try {
      const updated = await euddraftUpdate();
      setEuddraftSettings(updated);
      refreshSetup();
      toast.success(
        i18n.t("app.euddraft.updated", { version: updated.installedVersion ?? "" }),
      );
    } catch {
      setEuddraftSettingsError(
        i18n.t("app.euddraft.updateFailed"),
      );
    } finally {
      setEuddraftSettingsBusy(null);
    }
  }, [refreshSetup]);

  const stopProviderPoll = useCallback((provider: ProviderId) => {
    const timer = providerPollsRef.current.get(provider);
    if (timer !== undefined) {
      window.clearInterval(timer);
      providerPollsRef.current.delete(provider);
    }
  }, []);
  const clearProviderLogin = useCallback(
    (provider: ProviderId) => {
      stopProviderPoll(provider);
      delete providerAttemptsRef.current[provider];
      setProviderLoginPending((current) => {
        if (current[provider] === undefined) return current;
        const next = { ...current };
        delete next[provider];
        return next;
      });
      setProviderBusy((current) => (current === provider ? undefined : current));
    },
    [stopProviderPoll],
  );


  const setProviderError = useCallback(
    (provider: ProviderId, error: unknown) => {
      setProviderErrors((current) => ({
        ...current,
        [provider]: String(error),
      }));
    },
    [],
  );

  // The setup screen comes before any project is open, so `loadProviders`
  // has not run yet: load the chosen provider's catalog here, once per
  // provider (the card's refresh retries), or its model picker never shows.
  const setupCatalogRequested = useRef(new Set<ProviderId>());
  const setupProvider = setupNeedsEnvironment
    ? setup?.defaultProvider ?? undefined
    : undefined;
  const setupProviderReady =
    setupProvider !== undefined &&
    (setupProvider === "ollama" ||
      setup?.providers.find((status) => status.provider === setupProvider)
        ?.availability === "ready");
  const setupProviderModelsLoaded =
    setupProvider !== undefined && providerModels[setupProvider] !== undefined;
  useEffect(() => {
    if (!setupProvider || !setupProviderReady || setupProviderModelsLoaded) return;
    if (setupCatalogRequested.current.has(setupProvider)) return;
    setupCatalogRequested.current.add(setupProvider);
    loadProviderCatalog(setupProvider).catch((error: unknown) =>
      setProviderError(setupProvider, error),
    );
  }, [
    loadProviderCatalog,
    setProviderError,
    setupProvider,
    setupProviderModelsLoaded,
    setupProviderReady,
  ]);

  const updateProviderStatus = useCallback((status: ProviderStatus) => {
    setProviderStatuses((current) =>
      current.map((candidate) =>
        candidate.provider === status.provider ? status : candidate,
      ),
    );
  }, []);

  const handleProviderRefresh = useCallback(
    async (provider: ProviderId) => {
      setProviderBusy(provider);
      setProviderErrors((current) => ({ ...current, [provider]: undefined }));
      try {
        const status = await providerLoginStatus(provider);
        updateProviderStatus(status);
        if (status.availability === "ready") {
          await loadProviderCatalog(provider);
        }
        refreshSetup();
      } catch (error) {
        setProviderError(provider, error);
      } finally {
        setProviderBusy(undefined);
      }
    },
    [
      loadProviderCatalog,
      refreshSetup,
      setProviderError,
      updateProviderStatus,
    ],
  );

  useEffect(() => {
    const refresh = (event: Event) => {
      const provider = (event as CustomEvent<ProviderId>).detail;
      void loadProviderCatalog(provider).catch((error: unknown) => setProviderError(provider, error));
    };
    window.addEventListener("cli-updated", refresh);
    startCliUpdates();
    return () => window.removeEventListener("cli-updated", refresh);
  }, [loadProviderCatalog, setProviderError]);

  const handleProviderInstall = useCallback(
    async (provider: ProviderId) => {
      stopProviderPoll(provider);
      setProviderBusy(provider);
      setProviderErrors((current) => ({ ...current, [provider]: undefined }));
      try {
        updateProviderStatus(await providerInstall(provider));
        refreshSetup();
      } catch (error) {
        setProviderError(provider, error);
      } finally {
        setProviderBusy(undefined);
      }
    },
    [refreshSetup, setProviderError, stopProviderPoll, updateProviderStatus],
  );

  const handleProviderLogin = useCallback(
    async (provider: ProviderId) => {
      clearProviderLogin(provider);
      setProviderBusy(provider);
      setProviderErrors((current) => ({ ...current, [provider]: undefined }));
      try {
        const attemptId = await providerLoginStart(provider);
        providerAttemptsRef.current[provider] = attemptId;
        setProviderLoginPending((current) => ({ ...current, [provider]: true }));
        const startedAt = Date.now();
        const timer = window.setInterval(() => {
          void providerLoginStatus(provider)
            .then(async (status) => {
              updateProviderStatus(status);
              if (status.availability === "ready") {
                clearProviderLogin(provider);
                await loadProviderCatalog(provider);
                refreshSetup();
              } else if (
                Date.now() - startedAt >
                PROVIDER_POLL_TIMEOUT_MS
              ) {
                clearProviderLogin(provider);
                setProviderError(provider, "provider_cancelled");
              }
            })
            .catch((error) => {
              clearProviderLogin(provider);
              setProviderError(provider, error);
            });
        }, PROVIDER_POLL_MS);
        providerPollsRef.current.set(provider, timer);
      } catch (error) {
        clearProviderLogin(provider);
        setProviderError(provider, error);
      }
    },
    [
      clearProviderLogin,
      loadProviderCatalog,
      refreshSetup,
      setProviderError,
      updateProviderStatus,
    ],
  );
  const handleProviderLoginCancel = useCallback(
    async (provider: ProviderId) => {
      const attemptId = providerAttemptsRef.current[provider];
      let failure: unknown;
      if (attemptId !== undefined) {
        try {
          await providerLoginCancel(provider, attemptId);
        } catch (error) {
          if (String(error) !== "provider_cancelled") failure = error;
        }
      }
      clearProviderLogin(provider);
      setProviderError(provider, failure ?? "provider_cancelled");
      try {
        updateProviderStatus(await providerLoginStatus(provider));
      } catch {
        // Cancellation already completed locally; a status refresh remains optional.
      }
      refreshSetup();
    },
    [clearProviderLogin, refreshSetup, setProviderError, updateProviderStatus],
  );


  const handleProviderApiKey = useCallback(
    async (provider: ProviderId, key: string) => {
      setProviderBusy(provider);
      try {
        const status = await providerApiKeySave(provider, key);
        updateProviderStatus(status);
        if (status.availability === "ready") {
          await loadProviderCatalog(provider);
        }
        refreshSetup();
      } catch (error) {
        setProviderError(provider, error);
      } finally {
        setProviderBusy(undefined);
      }
    },
    [
      loadProviderCatalog,
      refreshSetup,
      setProviderError,
      updateProviderStatus,
    ],
  );

  const handleProviderBaseUrl = useCallback(
    async (provider: ProviderId, baseUrl: string) => {
      setProviderBusy(provider);
      setProviderErrors((current) => ({ ...current, [provider]: undefined }));
      try {
        const view = await providerBaseUrlSave(provider, baseUrl);
        updateProviderStatus(view.status);
        setProviderModels((current) => ({
          ...current,
          [provider]: view.models,
        }));
        setProviderSelectedModels((current) => ({
          ...current,
          [provider]: view.selectedModel ?? undefined,
        }));
        setProviderSelectedReasoning((current) => ({
          ...current,
          [provider]: view.selectedReasoning ?? undefined,
        }));
        setProviderBaseUrls((current) => ({
          ...current,
          [provider]: view.baseUrl ?? undefined,
        }));
        setProviderHasApiKeys((current) => ({
          ...current,
          [provider]: view.hasApiKey,
        }));
        refreshSetup();
      } catch (error) {
        setProviderError(provider, error);
      } finally {
        setProviderBusy(undefined);
      }
    },
    [refreshSetup, setProviderError, updateProviderStatus],
  );

  const handleProviderLogout = useCallback(
    async (provider: ProviderId) => {
      setProviderBusy(provider);
      try {
        const status = await providerLogout(provider);
        updateProviderStatus(status);
        setProviderHasApiKeys((current) => ({
          ...current,
          [provider]: false,
        }));
        if (status.availability === "ready") {
          await loadProviderCatalog(provider);
        } else {
          setProviderModels((current) => ({ ...current, [provider]: [] }));
        }
        refreshSetup();
      } catch (error) {
        setProviderError(provider, error);
      } finally {
        setProviderBusy(undefined);
      }
    },
    [loadProviderCatalog, refreshSetup, setProviderError, updateProviderStatus],
  );

  const handleProviderSelect = useCallback(
    async (provider: ProviderId) => {
      try {
        await setupProviderSelect(provider);
        setProviderStatuses((current) =>
          current.map((status) => ({
            ...status,
            selectedAsDefault: status.provider === provider,
          })),
        );
        if (provider === "ollama") {
          await loadProviderCatalog(provider);
        }
        refreshSetup();
      } catch (error) {
        setProviderError(provider, error);
      }
    },
    [loadProviderCatalog, refreshSetup, setProviderError],
  );

  const handleProviderModelChange = useCallback(
    async (
      provider: ProviderId,
      model: string,
      reasoning: ReasoningSelection | undefined,
    ) => {
      setProviderBusy(provider);
      try {
        const selectedAsDefault = providerStatuses.some(
          (status) =>
            status.provider === provider && status.selectedAsDefault,
        );
        const view = await providerDefaultsSave(
          provider,
          model,
          reasoning,
          selectedAsDefault,
        );

        applyProviderCatalog(view);
        setProviderSelectedModels((current) => ({
          ...current,
          [provider]: model,
        }));
        setProviderSelectedReasoning((current) => ({
          ...current,
          [provider]: reasoning,
        }));
        refreshSetup();
      } catch (error) {
        setProviderError(provider, error);
      } finally {
        setProviderBusy(undefined);
      }
    },
    [applyProviderCatalog, providerStatuses, refreshSetup, setProviderError],
  );
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void listen<ProviderProgressEvent>("provider_progress", ({ payload }) => {
      const currentAttempt = providerAttemptsRef.current[payload.provider];
      if (currentAttempt !== payload.attemptId) return;
      if (payload.detailCode) {
        clearProviderLogin(payload.provider);
        setProviderError(payload.provider, payload.detailCode);
      }
    }).then((dispose) => {
      unlisten = dispose;
    });
    return () => unlisten?.();
  }, [clearProviderLogin, setProviderError]);

  useEffect(
    () => () => {
      for (const timer of providerPollsRef.current.values()) {
        window.clearInterval(timer);
      }
      providerPollsRef.current.clear();
    },
    [],
  );

  const handlePlanApprove = useCallback(async () => {
    const slot = selectedSlot;
    if (!slot || slot.store.getState().phase !== "plan_review") return;
    const rev = slot.store.getState().plan?.revision;
    slot.store.log(
      "agent",
      rev !== undefined
        ? i18n.t("app.plan.approvedRev", { revision: rev })
        : i18n.t("app.plan.approved"),
    );
    slot.store.planApproveSent();
    const sent = await clientRef.current?.send({
      type: "plan_approve",
      sessionId: slot.id,
    });
    if (!sent) {
      slot.store.errorReceived(i18n.t("app.plan.approveFailed"));
    }
  }, [selectedSlot]);

  const handleAskSubmit = useCallback(
    async (answers: Record<string, AskAnswer>) => {
      const slot = selectedSlot;
      const ask = slot?.store.getState().ask;
      if (!slot || !ask || ask.submitting) return;
      slot.store.askSubmitStarted();
      const sent = await clientRef.current?.send({
        type: "ask_response",
        sessionId: slot.id,
        requestId: ask.requestId,
        answers,
      });
      if (sent) {
        slot.store.askAnswered();
      } else {
        slot.store.askSubmitFailed();
      }
    },
    [selectedSlot],
  );


  const loadDocumentTab = useCallback(
    async (workspaceId: string, path: string) => {
      setDocumentStates((current) => ({
        ...current,
        [path]: { content: null, loading: true, error: null, notice: null },
      }));
      try {
        const response = await workspaceRead(workspaceId, path);
        setDocumentStates((current) => ({
          ...current,
          [path]: {
            content: response.content,
            loading: false,
            error: null,
            notice:
              response.unreadable === undefined
                ? null
                : unreadableNotice(response.unreadable, response.size),
          },
        }));
      } catch (error) {
        setDocumentStates((current) => ({
          ...current,
          [path]: {
            content: null,
            loading: false,
            error: i18n.t("app.document.openFailed", { error: String(error) }),
            notice: null,
          },
        }));
      }
    },
    [],
  );

  // Opening a file activates its center tab; at the tab cap the active
  // document tab is replaced (editor-style preview reuse) rather than
  // silently dropping the request.
  const openDocumentTab = useCallback(
    (file: WorkspaceFileEntry, target?: FileLineTarget) => {
      const data = workspaceData;
      if (!data) return;
      setActiveCenterTab(file.path);
      setDocumentReveals((current) => {
        if (target) return { ...current, [file.path]: { line: target.line } };
        if (!(file.path in current)) return current;
        const rest = { ...current };
        delete rest[file.path];
        return rest;
      });
      setOpenDocumentTabs((current) => {
        if (current.includes(file.path)) return current;
        if (current.length < MAX_DOCUMENT_TABS) return [...current, file.path];
        const replaced = current.indexOf(activeCenterTab);
        const next = [...current];
        next[replaced === -1 ? 0 : replaced] = file.path;
        return next;
      });
      void loadDocumentTab(data.workspaceId, file.path);
    },
    [activeCenterTab, loadDocumentTab, workspaceData],
  );

  const openExternalLink = useCallback(
    (url: string) => {
      openExternalUrl(url).catch((error) =>
        store.log(
          "warn",
          i18n.t("app.reference.linkFailed", { url, error: String(error) }),
        ),
      );
    },
    [store],
  );

  const loadReferenceArticle = useCallback((id: string, hitId: string, title: string) => {
    setReferenceStates((current) => ({
      ...current,
      [id]: { hitId, title, article: null, loading: true, error: null },
    }));
    const settle = (patch: Partial<ReferenceTabState>) =>
      setReferenceStates((current) =>
        id in current ? { ...current, [id]: { ...current[id], ...patch, loading: false } } : current,
      );
    ragArticle(hitId).then(
      (article) => settle({ article, error: null }),
      (error) =>
        settle({
          error: i18n.t("app.reference.openFailed", { error: String(error) }),
        }),
    );
  }, []);

  // Every part of one split article opens the same tab (the backend joins them).
  const openReferenceTab = useCallback(
    (hit: RagSearchHit) => {
      const id = `${REFERENCE_TAB_PREFIX}${hit.part && hit.url ? hit.url : hit.id}`;
      setActiveCenterTab(id);
      setReferenceTabs((current) => {
        if (current.includes(id)) return current;
        if (current.length < MAX_DOCUMENT_TABS) return [...current, id];
        return [...current.slice(1), id];
      });
      const existing = referenceStates[id];
      if (existing && (existing.loading || existing.article)) return;
      loadReferenceArticle(id, hit.id, hit.title);
    },
    [loadReferenceArticle, referenceStates],
  );

  // Closes center tabs wherever they sit; their groups pick the neighbour
  // to show, and a group left empty closes (see reconcileCenterLayout).
  const closeCenterTabs = useCallback((ids: readonly DocumentTabId[]) => {
    const closing = new Set(ids.filter((id) => id !== "chat"));
    if (closing.size === 0) return;
    const omit = <T,>(current: Record<string, T>): Record<string, T> => {
      if (!Object.keys(current).some((key) => closing.has(key))) return current;
      const rest = { ...current };
      for (const key of closing) delete rest[key];
      return rest;
    };
    setOpenDocumentTabs((current) =>
      current.some((path) => closing.has(path)) ? current.filter((path) => !closing.has(path)) : current,
    );
    setDocumentStates(omit);
    setReferenceTabs((current) =>
      current.some((id) => closing.has(id)) ? current.filter((id) => !closing.has(id)) : current,
    );
    setReferenceStates(omit);
    if (closing.has(SOUND_TAB_ID)) setSoundTabOpen(false);
    if (closing.has(DAT_WIKI_TAB_ID)) setDatWikiTabOpen(false);
    if (closing.has(PLAN_TAB_ID)) {
      const sessionId = selectedSessionIdRef.current;
      if (sessionId !== null) {
        setPlanTabHidden((current) => new Set(current).add(sessionId));
      }
    }
  }, []);

  const closeDocumentTab = useCallback(
    (id: DocumentTabId) => closeCenterTabs([id]),
    [closeCenterTabs],
  );

  // Ctrl+W closes the active document tab (the pinned conversation tab stays).
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!(event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey)) return;
      if (event.key.toLowerCase() !== "w") return;
      if (activeCenterTab === "chat") return;
      event.preventDefault();
      closeDocumentTab(activeCenterTab);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [activeCenterTab, closeDocumentTab]);

  // Ctrl+P opens Quick Open over the listed project files.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return;
      if (event.ctrlKey && event.metaKey) return;
      // `code` is the physical key, so a Korean IME layout still opens it.
      if (event.code !== "KeyP" && event.key.toLowerCase() !== "p") return;
      if (!workspaceData) return;
      event.preventDefault();
      setQuickOpenOpen(true);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [workspaceData]);

  // Stable across file-list refreshes, so a refresh never repeats the
  // tree's pending search.
  const searchWorkspaceId = workspaceData?.workspaceId;
  const handleWorkspaceSearch = useCallback(
    async (query: string) => {
      if (!searchWorkspaceId) throw new Error(i18n.t("app.workspace.notLoaded"));
      return workspaceSearch(searchWorkspaceId, query);
    },
    [searchWorkspaceId],
  );

  // Refreshes the tree, drops tabs whose files disappeared, and reloads the
  // contents of the remaining open tabs so accepted agent writes show up.
  const handleWorkspaceRefresh = useCallback(async () => {
    setWorkspaceLoading(true);
    setWorkspaceError(null);
    try {
      const data = await workspaceList();
      setWorkspaceData(data);
      // The virtual plan tab is not a file at all, so it is never pruned here.
      const available = new Set(data.files.map((file) => file.path));
      const retained = (path: string) => available.has(path);
      const nextTabs = openDocumentTabs.filter(retained);
      if (nextTabs.length !== openDocumentTabs.length) {
        setOpenDocumentTabs(nextTabs);
      }
      for (const path of nextTabs) {
        void loadDocumentTab(data.workspaceId, path);
      }
    } catch (error) {
      setWorkspaceError(i18n.t("app.workspace.loadFailed", { error: String(error) }));
    } finally {
      setWorkspaceLoading(false);
    }
  }, [loadDocumentTab, openDocumentTabs]);

  // The live tab state as the selected session's group.
  const liveTabGroup = useCallback(
    (): CenterTabGroup => ({
      documents: openDocumentTabs,
      references: referenceTabs.flatMap((id) => {
        const reference = referenceStates[id];
        return reference ? [{ id, hitId: reference.hitId, title: reference.title }] : [];
      }),
      datWiki: datWikiTabOpen,
      sounds: soundTabOpen,
      active: activeCenterTab,
      layout: centerLayoutState,
    }),
    [
      activeCenterTab,
      centerLayoutState,
      datWikiTabOpen,
      openDocumentTabs,
      referenceStates,
      referenceTabs,
      soundTabOpen,
    ],
  );
  const liveTabGroupRef = useRef(liveTabGroup);
  liveTabGroupRef.current = liveTabGroup;

  // Selecting another session (a sidebar pick or a focused pane) stows the
  // current tab group and shows that session's own.
  useEffect(() => {
    const owner = tabGroupOwnerRef.current;
    if (owner === selectedSessionId) return;
    if (owner !== null) tabGroupsRef.current[owner] = liveTabGroupRef.current();
    tabGroupOwnerRef.current = selectedSessionId;
    tabGroupSwappedRef.current = liveTabGroupRef.current;
    const group =
      (selectedSessionId !== null ? tabGroupsRef.current[selectedSessionId] : undefined) ??
      emptyCenterTabGroup();
    const available = workspaceData ? new Set(workspaceData.files.map((file) => file.path)) : null;
    const documents = available
      ? group.documents.filter((path) => available.has(path))
      : group.documents;
    setOpenDocumentTabs(documents);
    setReferenceTabs(group.references.map((reference) => reference.id));
    setDatWikiTabOpen(group.datWiki);
    setSoundTabOpen(group.sounds);
    // A group stored before editor groups keeps the single strip's order.
    setCenterLayout(
      group.layout ??
        singleCenterLayout(group.active, [
          "chat",
          ...documents,
          ...group.references.map((reference) => reference.id),
          ...(group.datWiki ? [DAT_WIKI_TAB_ID] : []),
          ...(group.sounds ? [SOUND_TAB_ID] : []),
        ]),
    );
    for (const reference of group.references) {
      if (!referenceStates[reference.id]) {
        loadReferenceArticle(reference.id, reference.hitId, reference.title);
      }
    }
    // Contents load by the effect below; datWiki/sounds data is app-wide.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedSessionId, tabGroupsVersion]);

  // An open document whose contents were never read (a restored group, or
  // a group restored before the file list arrived) loads once the list is in.
  useEffect(() => {
    if (!workspaceData) return;
    for (const path of openDocumentTabs) {
      if (!(path in documentStates)) void loadDocumentTab(workspaceData.workspaceId, path);
    }
  }, [documentStates, loadDocumentTab, openDocumentTabs, workspaceData]);

  // Persist every change of the selected session's group, per project.
  useEffect(() => {
    if (tabGroupSwappedRef.current === liveTabGroup) return;
    tabGroupSwappedRef.current = null;
    const owner = tabGroupOwnerRef.current;
    if (owner === null || owner !== selectedSessionId || !activeProjectPath) return;
    tabGroupsRef.current[owner] = liveTabGroup();
    tabGroupsRef.current = pruneCenterTabGroups(
      tabGroupsRef.current,
      new Set(sessionsRef.current.keys()),
    );
    saveCenterTabGroups(activeProjectPath, tabGroupsRef.current);
  }, [activeProjectPath, liveTabGroup, selectedSessionId]);

  // A finished agent turn may have created the files its answer names; relist
  // so those paths resolve (chat links, tree) without a manual refresh.
  const workspaceRefreshRef = useRef(handleWorkspaceRefresh);
  workspaceRefreshRef.current = handleWorkspaceRefresh;
  const previousPhaseRef = useRef(state.phase);
  useEffect(() => {
    const wasBusy = isBusyPhase(previousPhaseRef.current);
    previousPhaseRef.current = state.phase;
    if (wasBusy && !isBusyPhase(state.phase) && workspaceData) {
      void workspaceRefreshRef.current();
    }
  }, [state.phase, workspaceData]);

  // Loaded once and kept: the catalog is the version-matched compatibility
  // assets, which do not change while the app runs. A failed load leaves the
  // error visible for the explicit retry rather than refetching on every open.
  // `force` is how the user recovers after pointing the app at a StarCraft
  // install: the catalog AND the cached sheet images are read again, so the
  // pictures appear without restarting the app.
  const loadDatWikiSchema = useCallback(async (force = false) => {
    if (datWikiLoadingRef.current) return;
    if (!force && datWikiRef.current !== null) return;
    if (force) {
      datWikiRef.current = null;
      resetDatWikiSheets();
    }
    datWikiLoadingRef.current = true;
    setDatWikiLoading(true);
    setDatWikiError(null);
    try {
      const schema = await datWikiSchema();
      datWikiRef.current = schema;
      setDatWiki(schema);
    } catch (error) {
      setDatWikiError(
        i18n.t("app.datWiki.loadFailed", { error: String(error) }),
      );
    } finally {
      datWikiLoadingRef.current = false;
      setDatWikiLoading(false);
    }
  }, []);

  // Table and field labels come from the app in its language, so a loaded
  // catalog is read again when the language changes (the sheets stay cached).
  useEffect(() => {
    const reload = () => {
      if (datWikiRef.current === null) return;
      datWikiRef.current = null;
      void loadDatWikiSchema();
    };
    i18n.on("languageChanged", reload);
    return () => {
      i18n.off("languageChanged", reload);
    };
  }, [loadDatWikiSchema]);

  // Open (or focus) the DAT wiki tab on one object.
  const openDatWikiTab = useCallback(
    (table: string, objectId: number) => {
      setDatWikiTabOpen(true);
      setActiveCenterTab(DAT_WIKI_TAB_ID);
      setDatWikiFocus((current) => ({
        table,
        objectId,
        nonce: (current?.nonce ?? 0) + 1,
      }));
      void loadDatWikiSchema();
    },
    [loadDatWikiSchema],
  );

  // The saved map's sounds. Read when the tab opens and again whenever the
  // map file changes while a sound list is on screen.
  const loadSounds = useCallback(async () => {
    if (soundsLoadingRef.current) return;
    soundsLoadingRef.current = true;
    setSoundsLoading(true);
    setSoundsError(null);
    try {
      setSounds(await soundPanelList());
    } catch (error) {
      setSoundsError(i18n.t("sound.loadFailed", { error: String(error) }));
    } finally {
      soundsLoadingRef.current = false;
      setSoundsLoading(false);
    }
  }, []);

  const openSoundTab = useCallback(
    (mpqPath: string) => {
      setSoundTabOpen(true);
      setActiveCenterTab(SOUND_TAB_ID);
      setSoundFocus((current) => ({ mpqPath, nonce: (current?.nonce ?? 0) + 1 }));
      if (sounds === null) void loadSounds();
    },
    [loadSounds, sounds],
  );

  const soundsVisible =
    (projectSidebarOpen && projectPanelTab === "sound") ||
    (soundTabOpen && visibleCenterTabs(centerLayoutState).has(SOUND_TAB_ID));
  const soundStamp = sounds?.stamp ?? null;
  useEffect(() => {
    if (!soundsVisible || soundStamp === null) return;
    let stopped = false;
    const timer = window.setInterval(() => {
      soundPanelStamp().then(
        (stamp) => {
          if (!stopped && stamp !== soundStamp) void loadSounds();
        },
        () => undefined,
      );
    }, SOUND_POLL_MS);
    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, [loadSounds, soundStamp, soundsVisible]);

  const handleProjectPanelTab = useCallback(
    async (tab: ProjectPanelTab) => {
      setProjectSidebarOpen(true);
      setProjectPanelTab(tab);
      if (tab === "workspace") {
        await handleWorkspaceRefresh();
        return;
      }
      if (tab === "sound") {
        await loadSounds();
        return;
      }
      if (tab === "wiki") await loadDatWikiSchema();
    },
    [handleWorkspaceRefresh, loadDatWikiSchema, loadSounds],
  );

  const handleProjectPanelToggle = useCallback(() => {
    setProjectSidebarOpen((open) => !open);
  }, []);

  useProjectIdentityEffect(
    projectState.hasProject ? activeProjectPath : null,
    (projectIdentity) => {
      setWorkspaceData(null);
      setWorkspaceError(null);
      setOpenDocumentTabs([]);
      setDocumentStates({});
      setReferenceTabs([]);
      setDatWikiTabOpen(false);
      setCenterLayout(singleCenterLayout());
      tabGroupsRef.current = projectIdentity ? loadCenterTabGroups(projectIdentity) : {};
      tabGroupOwnerRef.current = null;
      setTabGroupsVersion((version) => version + 1);
      setSounds(null);
      setSoundsError(null);
      setSoundTabOpen(false);
      if (!projectIdentity) return;
      // The file tree is the default project tab, so its data loads with the
      // project; the wiki ledger loads on first tab selection.
      void handleWorkspaceRefresh();
    },
  );

  useEffect(() => {
    const media = window.matchMedia("(max-width: 1040px)");
    const adaptSessionSidebar = () => {
      setSessionSidebarCollapsed(media.matches);
    };
    adaptSessionSidebar();
    media.addEventListener("change", adaptSessionSidebar);
    return () => media.removeEventListener("change", adaptSessionSidebar);
  }, []);

  const handleOpenMapAgent = useCallback((sessionId?: string) => {
    void invoke(
      "map_agent_open",
      typeof sessionId === "string" ? { sessionId } : {},
    ).catch(() => {
      toast.error(i18n.t("app.mapWindow.openFailed"));
    });
  }, []);

  const handleOpenMapProperties = useCallback(() => {
    void invoke("map_agent_open_properties").catch(() => {
      toast.error(i18n.t("app.mapWindow.propertiesFailed"));
    });
  }, []);

  const rag = ragState === "idle" ? undefined : { state: ragState, elapsedSec: ragElapsedSec };

  const sessionRows = useMemo<SessionSidebarRow[]>(
    () =>
      Array.from(sessionsRef.current.values())
        .filter((slot) => {
          if (slot.meta.workerParent === undefined) return true;
          const worker = sessionsRef.current.get(slot.meta.workerParent)?.meta.workers?.find(
            (candidate) => candidate.childSessionId === slot.id,
          );
          return worker?.status.kind === "queued" || worker?.status.kind === "running";
        })
        .sort((left, right) => {
          if (left.persisted !== right.persisted) return left.persisted ? 1 : -1;
          return (
            right.meta.lastConversationAt - left.meta.lastConversationAt ||
            right.meta.createdAt - left.meta.createdAt ||
            left.id.localeCompare(right.id)
          );
        })
        .map((slot) => ({
          id: slot.id,
          name: slot.meta.name,
          lastConversationAt: slot.meta.lastConversationAt,
          provider: slot.meta.provider,
          activity: slot.activity,
          persisted: slot.persisted,
          ...(slot.meta.workerParent !== undefined
            ? {
                workerParentId: slot.meta.workerParent,
                workerParentName:
                  sessionsRef.current.get(slot.meta.workerParent)?.meta.name ??
                  i18n.t("app.session.parent"),
              }
            : {}),
        })),
    [sessionRevision, i18nHook.language],
  );
  // Content search covers exactly the sidebar's sessions; read through a ref
  // so a row update does not restart the sidebar's pending search.
  const sessionRowIdsRef = useRef<string[]>([]);
  sessionRowIdsRef.current = sessionRows.map((row) => row.id);
  const handleSessionContentSearch = useCallback(
    async (query: string) => (await sessionSearch(query, sessionRowIdsRef.current)).matches,
    [],
  );
  const defaultProvider = providerStatuses.find(
    (status) => status.selectedAsDefault,
  )?.provider;
  const draftModels = defaultProvider ? providerModels[defaultProvider] ?? [] : [];
  const draftSelectedModel = defaultProvider
    ? providerSelectedModels[defaultProvider] ??
      draftModels.find((model) => model.isDefault)?.model
    : undefined;
  const boundSettings: SessionModelSettings | null =
    selectedSlot?.persisted
      ? sessionModelSettings
      : defaultProvider && draftSelectedModel
        ? {
            provider: defaultProvider,
            models: draftModels,
            catalogError: providerErrors[defaultProvider]?.startsWith("catalog:")
              ? providerErrors[defaultProvider]?.slice("catalog:".length)
              : undefined,
            selectedModel: draftSelectedModel,
            selectedReasoning: providerSelectedReasoning[defaultProvider],
          }
        : null;
  const availableModels = providerStatuses.flatMap((status) =>
    status.availability === "ready" ? providerModels[status.provider] ?? [] : [],
  );
  const promptModelSettings = boundSettings || availableModels.length
    ? {
        ...boundSettings,
        provider: boundSettings?.provider ?? selectedSlot?.meta.provider ?? defaultProvider ?? availableModels[0].provider,
        selectedModel: boundSettings?.selectedModel ?? selectedSlot?.meta.model ?? "",
        models: [
          ...(boundSettings?.models ?? []).filter((model) =>
            !providerStatuses.some((status) => status.provider === model.provider && status.availability !== "ready"),
          ),
          ...availableModels.filter((model) => model.provider !== boundSettings?.provider),
        ],
      }
    : null;
  // The selected session's plan is a virtual tab (no workspace fetch: the
  // markdown is store state) that stays open read-only after approval until
  // the next request clears the plan.
  const planTabVisible =
    state.plan !== null &&
    selectedSessionId !== null &&
    !planTabHidden.has(selectedSessionId);
  const planRevision = state.plan?.revision;
  const documentTabs = useMemo<DocumentTab[]>(
    () => [
      { id: "chat", label: i18n.t("app.tabs.chat") },
      ...openDocumentTabs.map((path) => ({
        id: path,
        ...documentTabPresentation(path),
      })),
      ...(planTabVisible && planRevision !== undefined
        ? [
            {
              id: PLAN_TAB_ID,
              label: i18n.t("app.tabs.plan", { revision: planRevision }),
              icon: ClipboardList,
            },
          ]
        : []),
      ...referenceTabs.map((id) => ({
        id,
        label: referenceStates[id]?.article?.title ?? referenceStates[id]?.title ??
          i18n.t("app.tabs.reference"),
        icon: Library,
      })),
      ...(datWikiTabOpen
        ? [
            {
              id: DAT_WIKI_TAB_ID,
              label: i18n.t("app.tabs.datWiki"),
              icon: Database,
            },
          ]
        : []),
      ...(soundTabOpen
        ? [
            {
              id: SOUND_TAB_ID,
              label: i18n.t("app.tabs.sounds"),
              icon: Music,
            },
          ]
        : []),
    ],
    [
      i18nHook.language,
      datWikiTabOpen,
      soundTabOpen,
      openDocumentTabs,
      planRevision,
      planTabVisible,
      referenceStates,
      referenceTabs,
    ],
  );
  // The layout fitted to the open tabs: closed tabs leave their groups,
  // new ones join the focused group, empty groups close. The fitted layout
  // is written back so the stored one never names a closed tab.
  const centerLayout = useMemo(
    () => reconcileCenterLayout(centerLayoutState, documentTabs.map((tab) => tab.id)),
    [centerLayoutState, documentTabs],
  );
  // Functional: a session swap in the same commit replaces the layout first,
  // and this render's fit of the previous one must not overwrite it.
  useEffect(() => {
    if (centerLayout === centerLayoutState) return;
    setCenterLayout((current) => (current === centerLayoutState ? centerLayout : current));
  }, [centerLayout, centerLayoutState]);
  // A dragged tab that closes mid-drag never fires its dragend.
  useEffect(() => {
    if (draggingCenterTab !== null && !documentTabs.some((tab) => tab.id === draggingCenterTab)) {
      setDraggingCenterTab(null);
    }
  }, [documentTabs, draggingCenterTab]);
  // A drag that ends anywhere (dropped outside, or Escape) ends the drop layers.
  useEffect(() => {
    if (draggingCenterTab === null) return;
    const end = () => setDraggingCenterTab(null);
    window.addEventListener("dragend", end);
    window.addEventListener("drop", end);
    return () => {
      window.removeEventListener("dragend", end);
      window.removeEventListener("drop", end);
    };
  }, [draggingCenterTab]);
  // Alt+1..8 / Alt+9 (last) pick a tab of the focused group;
  // Ctrl+PageUp/PageDown cycle it; Ctrl+Alt+Arrow focuses the next group.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const direction = centerFocusKey(event);
      if (direction !== null) {
        const neighbor = centerGroupNeighbor(centerLayout, direction);
        if (!neighbor) return;
        event.preventDefault();
        setCenterLayout((layout) => focusCenterGroup(layout, neighbor.id));
        return;
      }
      const next = centerTabForKey(
        event,
        focusedCenterGroup(centerLayout).tabs,
        activeCenterTab,
      );
      if (next === null) return;
      event.preventDefault();
      setActiveCenterTab(next);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [activeCenterTab, centerLayout, setActiveCenterTab]);
  const showPlanTab = useCallback(() => {
    const sessionId = selectedSessionIdRef.current;
    if (sessionId !== null) {
      setPlanTabHidden((current) => {
        if (!current.has(sessionId)) return current;
        const next = new Set(current);
        next.delete(sessionId);
        return next;
      });
    }
    setActiveCenterTab(PLAN_TAB_ID);
  }, []);

  // A plan the selected session has not shown yet opens (or reopens) the plan
  // tab and activates it; re-selecting the session later leaves the user's
  // tab choice alone. Identity, not revision: revisions restart at 1 for
  // every request, and the store creates one PlanState per `plan` event.
  const seenPlans = useRef(new WeakSet<PlanState>());
  const selectedPlan = state.plan;
  useEffect(() => {
    if (selectedSessionId === null || selectedPlan === null) return;
    if (seenPlans.current.has(selectedPlan)) return;
    seenPlans.current.add(selectedPlan);
    showPlanTab();
  }, [selectedPlan, selectedSessionId, showPlanTab]);

  // When the plan clears (the next request starts) its tab leaves its group,
  // which shows a neighbour (reconcileCenterLayout).
  // Without a project, the launcher is where one is chosen; the setup screen
  // only covers euddraft, assets and the provider.
  const launcherForced =
    setup !== null && !setup.projectValid && !setupNeedsEnvironment && !bootstrap.active;
  if (launcherVisible || launcherForced) {
    return (
      <>
        <ProjectLauncher
          recent={recentProjects}
          loading={recentLoading}
          busy={launchInitializing || launcherBusy || projectSetupAction !== null}
          busyLabel={
            launchInitializing
              ? i18n.t("app.launcher.checkingStart")
              : i18n.t("app.launcher.working")
          }
          pendingPath={pendingLaunchPath}
          onRetryPending={() => void processLaunchQueue()}
          onDismissPending={() => {
            launchQueueRef.current = [];
            setPendingLaunchPath(null);
            setLauncherError(null);
          }}
          error={launcherError}
          onOpenRecent={(path) => {
            launchQueueRef.current = [];
            enqueueLaunch(path);
          }}
          onOpenPicker={(directory = false) =>
            runProjectSetupAction("open", "setup_pick_project_path", directory)
          }
          onCreate={() => runProjectSetupAction("create", "setup_create_project")}
          onCreateBlank={openNewMapWizard}
          onImport={openE3sImport}
          onImportE2={openE2Import}
          onRemoveRecent={(path) => {
            if (projectSetupBusyRef.current || launchBusyRef.current) return;
            projectSetupBusyRef.current = true;
            setLauncherBusy(true);
            void projectRecentRemove(path)
              .then(setRecentProjects)
              .catch((error) =>
                setLauncherError(
                  i18n.t("app.launcher.removeRecentFailed", { error: String(error) }),
                ),
              )
              .finally(() => {
                projectSetupBusyRef.current = false;
                setLauncherBusy(false);
              });
          }}
          {...(setupNeedsEnvironment
            ? { onOpenSetup: () => setLauncherVisible(false) }
            : {})}
          onCancel={activeProjectPath ? () => setLauncherVisible(false) : undefined}
        />
        <Toaster position="bottom-right" richColors closeButton />
        <E3sImportDialog
          open={e3sImportOpen}
          onOpenChange={setE3sImportOpen}
          pickSource={pickE3sSource}
          pickDestination={pickE3sImportDestination}
          importProject={importE3sProject}
          onImported={handleE3sImported}
        />
        <E2ImportDialog
          open={e2ImportOpen}
          onOpenChange={setE2ImportOpen}
          pickSource={pickE2Source}
          pickDestination={pickE3sImportDestination}
          pickRelink={pickE2Relink}
          preflight={preflightE2Project}
          importProject={importE2Project}
          cancelImport={cancelE2Import}
          subscribe={subscribeE2Import}
          onImported={handleE2Imported}
        />
        <NewMapWizard
          open={newMapWizardOpen}
          onOpenChange={setNewMapWizardOpen}
          loadOptions={mapNewOptions}
          loadBrushes={mapNewBrushes}
          pickStarcraft={pickStarcraftPath}
          pickDestination={pickE3sImportDestination}
          create={createBlankProject}
          onCreated={handleBlankProjectCreated}
        />
      </>
    );
  }

  if (setupNeedsEnvironment || bootstrap.active) {

    return (
      <>
        <SetupScreen
          euddraftPath={setup?.euddraftPath ?? ""}
          euddraftValid={setup?.euddraftValid ?? true}
          pickError={setup?.error ?? null}
          {...(activeProjectPath === null
            ? { onBackToLauncher: () => setLauncherVisible(true) }
            : {})}
          onPickEuddraft={handlePickEuddraftPath}
          onInstallEuddraft={handleInstallEuddraft}
          euddraftAction={euddraftAction}
          bootstrapActive={bootstrap.active}
          view={bootstrap.view}
          error={bootstrap.error}
          onRetry={handleBootstrapRetry}
          assetsReady={setup?.assetsReady ?? false}
          defaultProvider={setup?.defaultProvider ?? undefined}
          providers={setup?.providers ?? providerStatuses}
          models={providerModels}
          selectedModels={providerSelectedModels}
          selectedReasoning={providerSelectedReasoning}
          versions={providerVersions}
          channels={providerChannels}
          baseUrls={providerBaseUrls}
          hasApiKeys={providerHasApiKeys}
          busyProvider={providerBusy}
          loginPending={providerLoginPending}
          providerErrors={providerErrors}
          onSelectProvider={handleProviderSelect}
          onProviderInstall={handleProviderInstall}
          onProviderLogin={handleProviderLogin}
          onProviderLoginCancel={handleProviderLoginCancel}
          onProviderApiKey={handleProviderApiKey}
          onProviderBaseUrl={handleProviderBaseUrl}
          onProviderLogout={handleProviderLogout}
          onProviderRefresh={handleProviderRefresh}
          onProviderModelChange={handleProviderModelChange}
        />
        <Toaster position="bottom-right" richColors closeButton />
        <E3sImportDialog
          open={e3sImportOpen}
          onOpenChange={setE3sImportOpen}
          pickSource={pickE3sSource}
          pickDestination={pickE3sImportDestination}
          importProject={importE3sProject}
          onImported={handleE3sImported}
        />
        <E2ImportDialog
          open={e2ImportOpen}
          onOpenChange={setE2ImportOpen}
          pickSource={pickE2Source}
          pickDestination={pickE3sImportDestination}
          pickRelink={pickE2Relink}
          preflight={preflightE2Project}
          importProject={importE2Project}
          cancelImport={cancelE2Import}
          subscribe={subscribeE2Import}
          onImported={handleE2Imported}
        />
      </>
    );
  }

  const leaves = paneTree ? paneLeaves(paneTree) : [];
  const paneCount = leaves.length;
  const targets = leaves.flatMap((leaf) => {
    const slot = sessionsRef.current.get(leaf.sessionId);
    return slot ? [{ leaf, name: slot.meta.name, worker: slot.meta.workerParent !== undefined }] : [];
  });
  const mainSlot = leaves.length ? sessionsRef.current.get(leaves[0].sessionId) : undefined;
  const workerLayout = mainSlot && paneCount > 1 && targets.length === paneCount &&
    leaves.slice(1).every((leaf) => sessionsRef.current.get(leaf.sessionId)?.meta.workerParent === mainSlot.id);
  const resultOwner = workerLayout ? mainSlot : selectedSlot;
  const results = (resultOwner?.finishedWorkers ?? []).flatMap((id) => {
    const worker = resultOwner?.meta.workers?.find((item) => item.id === id);
    if (!worker || worker.status.kind === "running" || worker.status.kind === "queued") return [];
    const child = sessionsRef.current.get(worker.childSessionId);
    return child ? [{ worker, store: child.store }] : [];
  });
  const resultRow = results.length ? <WorkerResults items={results} /> : null;
  const expanded = paneCount > 1 && selectedSessionId === maximizedPane
    ? leaves.find((leaf) => leaf.sessionId === maximizedPane)
    : undefined;
  // The surface of one center tab, shown while it is its group's active tab.
  const renderCenterPanel = (id: DocumentTabId, visible: boolean, groupActive: DocumentTabId): ReactNode => {
    const panelClass = visible ? "flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden" : "hidden";
    if (id === "chat") {
      return (
        <div
          key="chat"
          id="document-panel-chat"
          role="tabpanel"
          aria-labelledby="document-tab-chat"
          className={
            visible
              ? "flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden"
              : "hidden"
          }
        >
        <TooltipProvider delayDuration={300}>
        <WorkspacePathProvider
          files={workspaceData?.files ?? NO_WORKSPACE_FILES}
          projectRoot={activeProjectPath}
          onOpen={openDocumentTab}
        >
          {paneTree ? (
            <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
              {workerLayout && !expanded ? (
                <WorkerPaneLayout
                  targets={targets}
                  selected={selectedSessionId}
                  onSelect={handleSessionSelect}
                  renderPane={renderPaneNode}
                  results={resultRow}
                />
              ) : (
                <>
                  <div className="min-h-0 flex-1">{renderPaneNode(expanded ?? paneTree)}</div>
                  {resultRow}
                </>
              )}
            </div>
          ) : (
            <ConversationLog
              key={selectedSessionId ?? "no-session"}
              log={state.log}
              phase={state.phase}
              turn={state.turn}
              pendingSteers={state.pendingSteers}
              ragLoading={state.rag === "loading"}
              onSuggestion={handleSuggestion}
              suggestionsEnabled={state.canSend && !messageActionBusy && !savingModel}
            />
          )}
        </WorkspacePathProvider>
        </TooltipProvider>


        {selectedPlan && state.phase === "plan_review" && (
          <div
            data-testid="plan-review-notice"
            className="mx-auto flex w-full max-w-[824px] shrink-0 items-center gap-3 px-3 py-2 text-xs"
          >
            <ClipboardList
              className="size-4 shrink-0 text-primary"
              aria-hidden="true"
            />
            <span role="status" className="min-w-0 flex-1 text-foreground">
              {i18n.t("app.plan.awaiting", { revision: selectedPlan.revision })}
            </span>
            {!visibleTabs.has(PLAN_TAB_ID) && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8"
                onClick={showPlanTab}
              >
                {i18n.t("app.plan.show")}
              </Button>
            )}
          </div>
        )}

        </div>
      );
    }
    if (id === PLAN_TAB_ID) {
      if (!planTabVisible || !selectedPlan) return null;
      return (
        <div
          key={id}
          id={`document-panel-${PLAN_TAB_ID}`}
          role="tabpanel"
          aria-labelledby={`document-tab-${PLAN_TAB_ID}`}
          className={panelClass}
        >
          <PlanView
            plan={selectedPlan}
            reviewable={state.phase === "plan_review"}
            pending={messageActionBusy}
            onApprove={handlePlanApprove}
          />
        </div>
      );
    }
    if (id.startsWith(REFERENCE_TAB_PREFIX)) {
      const reference = referenceStates[id];
      return (
        <div
          key={id}
          id={`document-panel-${id}`}
          role="tabpanel"
          aria-labelledby={`document-tab-${id}`}
          className={panelClass}
        >
          <ReferenceDocument
            title={reference?.title ?? i18n.t("app.tabs.reference")}
            article={reference?.article ?? null}
            loading={reference?.loading ?? false}
            error={
              reference
                ? reference.error
                : i18n.t("app.reference.notFound")
            }
            onOpenLink={openExternalLink}
          />
        </div>
      );
    }
    if (id === SOUND_TAB_ID) {
      return (
        <div
          key={id}
          id={`document-panel-${SOUND_TAB_ID}`}
          role="tabpanel"
          aria-labelledby={`document-tab-${SOUND_TAB_ID}`}
          className={panelClass}
        >
          <SoundView
            list={sounds}
            loading={soundsLoading}
            error={soundsError}
            onRefresh={() => void loadSounds()}
            focus={soundFocus}
          />
        </div>
      );
    }
    if (id === DAT_WIKI_TAB_ID) {
      return (
        <div
          key={id}
          id={`document-panel-${DAT_WIKI_TAB_ID}`}
          role="tabpanel"
          aria-labelledby={`document-tab-${DAT_WIKI_TAB_ID}`}
          className={panelClass}
        >
          <DatWikiView
            schema={datWiki}
            loading={datWikiLoading}
            error={datWikiError}
            onRetry={() => void loadDatWikiSchema()}
            focus={datWikiFocus}
          />
        </div>
      );
    }
    // Documents mount only while their group shows something other than the
    // conversation, as the single strip did.
    if (!workspaceData || groupActive === "chat") return null;
    const documentState = documentStates[id] ?? {
      content: null,
      loading: false,
      error: i18n.t("app.document.notFound"),
      notice: null,
    };
    return (
      <div
        key={id}
        id={`document-panel-${id}`}
        role="tabpanel"
        aria-labelledby={`document-tab-${id}`}
        className={panelClass}
      >
        <WorkspaceDocument
          workspace={workspaceData}
          path={id}
          file={workspaceData.files.find((file) => file.path === id) ?? null}
          active={visible}
          content={documentState.content}
          loading={documentState.loading}
          error={documentState.error}
          notice={documentState.notice}
          revealLine={documentReveals[id] ?? null}
          onSelect={openDocumentTab}
          onOpenLink={openExternalLink}
        />
      </div>
    );
  };

  const visibleTabs = visibleCenterTabs(centerLayout);
  const centerTabsById = new Map(documentTabs.map((tab) => [tab.id, tab]));
  const centerGroupList = centerGroups(centerLayout.root);
  const renderCenterNode = (node: CenterNode): ReactNode => {
    if (node.kind === "split") {
      return <PaneSplitView key={node.id} split={node} renderNode={renderCenterNode} />;
    }
    const dropOn = (apply: (layout: CenterLayout, tab: DocumentTabId) => CenterLayout) => {
      const tab = draggingCenterTab;
      setDraggingCenterTab(null);
      if (tab !== null) setCenterLayout((layout) => apply(layout, tab));
    };
    return (
      <CenterGroupView
        key={node.id}
        groupId={node.id}
        index={centerGroupList.indexOf(node) + 1}
        focused={node.id === centerLayout.focused}
        tabs={node.tabs.flatMap((id) => centerTabsById.get(id) ?? [])}
        activeTab={node.active}
        onSelect={setActiveCenterTab}
        onClose={closeDocumentTab}
        onCloseAll={() => closeCenterTabs(node.tabs)}
        draggingTab={draggingCenterTab}
        onTabDragStart={setDraggingCenterTab}
        onTabDragEnd={() => setDraggingCenterTab(null)}
        onTabDrop={(_tab, index) =>
          dropOn((layout, tab) => moveCenterTab(layout, tab, node.id, "center", index))
        }
        canSplit={(tab) => canSplitWithCenterTab(centerLayout, tab, node.id)}
        onSplit={(tab, side) =>
          setCenterLayout((layout) =>
            moveCenterTab(layout, tab, node.id, side === "right" ? "right" : "bottom"),
          )
        }
        canSplitHere={
          draggingCenterTab !== null &&
          canSplitWithCenterTab(centerLayout, draggingCenterTab, node.id)
        }
        onFocus={() => setCenterLayout((layout) => focusCenterGroup(layout, node.id))}
        onZoneDrop={(zone) => dropOn((layout, tab) => moveCenterTab(layout, tab, node.id, zone))}
      >
        {node.tabs.map((id) => renderCenterPanel(id, id === node.active, node.active))}
      </CenterGroupView>
    );
  };

  const renderPaneNode = (node: PaneNode): ReactNode => {
    if (node.kind === "split") {
      return <PaneSplitView key={node.id} split={node} renderNode={renderPaneNode} />;
    }
    const slot = sessionsRef.current.get(node.sessionId);
    if (!slot) return null;
    const focused = slot.id === selectedSessionId;
    const workerParent =
      slot.meta.workerParent !== undefined
        ? sessionsRef.current.get(slot.meta.workerParent)
        : undefined;
    const worker = workerParent?.meta.workers?.find(
      (candidate) => candidate.childSessionId === slot.id,
    );
    const ask = focused ? state.ask : null;
    return (
      <SessionPane
        key={node.id}
        sessionId={slot.id}
        name={slot.meta.name}
        providerLabel={PROVIDER_LABELS[slot.meta.provider]}
        activity={slot.activity}
        store={slot.store}
        focused={focused}
        workerParentName={
          slot.meta.workerParent !== undefined
            ? (workerParent?.meta.name ?? i18n.t("app.session.parent"))
            : undefined
        }
        workerStatus={worker?.status.kind}
        workerProfile={worker?.profile}
        canSplit={paneCount < MAX_PANES}
        canClose={paneCount > 1}
        maximized={expanded?.id === node.id}
        onToggleMaximize={() => {
          if (!focused) handleSessionSelect(slot.id);
          setMaximizedPane(expanded ? null : slot.id);
        }}
        cancellable={slotCancellable(slot)}
        onFocus={() => handleSessionSelect(slot.id)}
        onSplit={(direction) => handlePaneSplit(node.id, direction)}
        onClose={() => handlePaneClose(node.id)}
        onCancel={() => void cancelSession(slot)}
        onSuggestion={handleSuggestion}
        suggestionsEnabled={state.canSend && !messageActionBusy && !savingModel}
        onEditMessage={handleEditMessage}
        editDisabled={
          messageActionBusy ||
          (slot.activity !== "idle" && slot.activity !== "error")
        }
      >
        {ask && (
          <AskCard
            key={ask.requestId}
            requestId={ask.requestId}
            questions={ask.questions}
            submitting={ask.submitting}
            kind={ask.kind}
            waitSeconds={ask.waitSeconds}
            receivedAt={ask.receivedAt}
            onSubmit={handleAskSubmit}
            onInteract={() =>
              invoke<number>("ask_touch", { sessionId: slot.id, requestId: ask.requestId })
            }
            draft={{
              value: ask.draft ?? EMPTY_ASK_DRAFT,
              onChange: (draft) => slot.store.askDraftChanged(ask.requestId, draft),
            }}
          />
        )}
      </SessionPane>
    );
  };

  return (
    <div className="flex h-screen min-w-0 overflow-hidden bg-background text-foreground">
      <Toaster position="bottom-right" richColors closeButton />
      <SessionSidebar
        project={projectState.project}
        rows={sessionRows}
        selectedId={selectedSessionId}
        collapsed={sessionSidebarCollapsed}
        onCollapsedChange={setSessionSidebarCollapsed}
        onNew={handleNewSession}
        onSelect={handleSessionSelect}
        onRename={handleSessionRename}
        onDelete={handleSessionDelete}
        onContentSearch={handleSessionContentSearch}
      />
      {workspaceData && (
        <QuickOpenDialog
          open={quickOpenOpen}
          onOpenChange={setQuickOpenOpen}
          workspace={workspaceData}
          onOpenFile={openDocumentTab}
        />
      )}

      <main className="flex min-w-[32rem] flex-1 flex-col overflow-hidden">
        <Header
          project={projectState.project}
          connected={projectState.connected}
          phase={state.phase}
          rag={rag}
          projectAvailable={projectState.projectAvailable}
          hasProject={projectState.hasProject}
          onProjectBuild={() => void handleProjectBuild()}
          projectBuilding={projectBuilding}
          // Play is disabled: uncomment the next line to show the Play button.
          // onPlay={gamePlay.view?.available ? gamePlay.open : undefined}
          playOpening={gamePlay.pending === "open" || gamePlay.view?.game?.state === "starting"}
          playDisabled={projectState.compiling || Boolean(gamePlay.view?.game)}
          onOpenMapAgent={() => handleOpenMapAgent()}
          onOpenMapProperties={handleOpenMapProperties}
          onOpenScmdraft={() => void handleOpenScmdraft()}
          projectPanelOpen={projectSidebarOpen}
          onProjectPanelToggle={handleProjectPanelToggle}
          onSettingsOpen={() => setSettingsOpen(true)}
          onProjectSwitch={handleProjectSwitch}
          onOpenNewWindow={() => void handleOpenNewWindow()}
          onPhoneConnect={() => setPhoneConnectOpen(true)}
        />
        {gamePlay.view?.game && (
          <GameBar
            game={gamePlay.view.game}
            pending={gamePlay.pending}
            onControl={gamePlay.control}
          />
        )}
        <PhoneConnectDialog
          open={phoneConnectOpen}
          onOpenChange={setPhoneConnectOpen}
          actions={REMOTE_SETTINGS_ACTIONS}
        />
        <BuildResultDialog
          open={buildResultOpen}
          report={buildReport}
          error={buildError}
          onOpenChange={setBuildResultOpen}
        />
        {pendingLaunchPath && (
          <div role="status" className="flex items-center gap-3 border-b border-border bg-card px-4 py-2 text-sm">
            <span className="min-w-0 flex-1 truncate" title={formatPathForDisplay(pendingLaunchPath)}>
              {i18n.t("app.launcher.pendingProject", {
                path: formatPathForDisplay(pendingLaunchPath),
              })}
            </span>
            <button
              type="button"
              className="shrink-0 rounded-md px-3 py-2 text-primary outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
              onClick={() => setLauncherVisible(true)}
            >
              {i18n.t("app.launcher.checkRequest")}
            </button>
          </div>
        )}
        <SettingsDialog
          open={settingsOpen}
          category={settingsCategory}
          settings={appSettings}
          providers={providerStatuses}
          providerModels={providerModels}
          selectedModels={providerSelectedModels}
          selectedReasoning={providerSelectedReasoning}
          versions={providerVersions}
          channels={providerChannels}
          baseUrls={providerBaseUrls}
          hasApiKeys={providerHasApiKeys}
          providerErrors={providerErrors}
          providerBusy={providerBusy}
          loginPending={providerLoginPending}
          busy={appSettingsBusy || providerSettingsBusy || savingModel}
          projectBusy={projectSetupAction}
          euddraft={euddraftSettings}
          euddraftBusy={euddraftSettingsBusy}
          euddraftError={euddraftSettingsError}
          scmdraftBusy={scmdraftPickBusy}
          scmdraftError={scmdraftPickError}
          starcraft={starcraftSettings}
          starcraftBusy={starcraftPickBusy}
          starcraftError={starcraftPickError}
          onOpenChange={setSettingsOpen}
          onSettingsChange={handleAppSettingsChange}
          onReload={loadAppSettings}
          onSelectProvider={handleProviderSelect}
          onProviderInstall={handleProviderInstall}
          onProviderLogin={handleProviderLogin}
          onProviderLoginCancel={handleProviderLoginCancel}
          onProviderApiKey={handleProviderApiKey}
          onProviderBaseUrl={handleProviderBaseUrl}
          onProviderLogout={handleProviderLogout}
          onProviderRefresh={handleProviderRefresh}
          onProviderModelChange={handleProviderModelChange}
          onPreviewSound={handleNotificationSoundPreview}
          onProjectOpen={() =>
            runProjectSetupAction("open", "setup_pick_project_path")
          }
          onProjectCreate={() =>
            runProjectSetupAction("create", "setup_create_project")
          }
          onProjectImport={openE3sImport}
          onProjectImportE2={openE2Import}
          onProjectExport={handleProjectExport}
          onEuddraftCheck={handleEuddraftCheck}
          onEuddraftUpdate={handleEuddraftUpdate}
          onScmdraftPick={handleScmdraftPick}
          onStarcraftPick={handleStarcraftPick}
          jev={JEV_SETTINGS_ACTIONS}
          mapTest={MAP_TEST_SETTINGS_ACTIONS}
          remote={REMOTE_SETTINGS_ACTIONS}
          browser={BROWSER_SETTINGS_ACTIONS}
          mapvault={MAPVAULT_SETTINGS_ACTIONS}
        />
        <E3sImportDialog
          open={e3sImportOpen}
          onOpenChange={setE3sImportOpen}
          pickSource={pickE3sSource}
          pickDestination={pickE3sImportDestination}
          importProject={importE3sProject}
          onImported={handleE3sImported}
        />
        <E2ImportDialog
          open={e2ImportOpen}
          onOpenChange={setE2ImportOpen}
          pickSource={pickE2Source}
          pickDestination={pickE3sImportDestination}
          pickRelink={pickE2Relink}
          preflight={preflightE2Project}
          importProject={importE2Project}
          cancelImport={cancelE2Import}
          subscribe={subscribeE2Import}
          onImported={handleE2Imported}
        />
        <GitConsentDialog
          open={
            repoState !== null &&
            repoState.available &&
            repoState.tracked &&
            repoState.consent === "pending"
          }
          onDecide={handleGitConsent}
        />

        {update && !updateDismissed && (
          <UpdateNotice
            update={update}
            relaunch={updater.relaunch}
            onLater={() => setUpdateDismissed(true)}
          />
        )}
        {!projectState.projectAvailable && <ConnectionNotice />}

        <div className="flex min-h-0 min-w-0 flex-1 overflow-hidden">
          {renderCenterNode(centerLayout.root)}
        </div>

        {/* The prompt is shared under every center tab: plan feedback, questions
            about an open report, and ordinary chat all enter here. */}
        <InstructionBox
          targetPicker={targets.length > 1 ? (
            <PaneTargetPicker targets={targets} selected={selectedSessionId} onSelect={handleSessionSelect} />
          ) : undefined}
          state={state}
          predictionSessionId={selectedSlot?.persisted ? selectedSlot.id : undefined}
          onSend={handleSend}
          onMentionSearch={handleMentionSearch}
          onProjectFileSearch={projectFiles.search}
          onReadProjectFile={projectFiles.read}
          projectIdentity={projectState.project}
          scopeIdentity={selectedSlot?.id ?? `draft:${projectState.project}`}
          onStageAttachment={stageAttachment}
          onDiscardAttachment={discardAttachment}
          onCancel={handleCancel}
          onSteer={(payload) => void handleSteer(payload)}
          autonomousRun={selectedSlot?.autonomousRun ?? null}
          onAutonomousPause={handleAutonomousPause}
          onAutonomousResume={handleAutonomousResume}
          onAutonomousStop={handleAutonomousStop}
          draft={editDraft}
          actionBusy={messageActionBusy}
          modelSettings={promptModelSettings}
          modelSettingsBusy={!projectPollEnabled || providerSettingsBusy || savingModel}
          savingModel={savingModel}
          onModelSettingsChange={handleSessionModelChange}
          skills={skills}
          skillsAvailable={
            selectedSlot == null ||
            ((selectedSlot.meta.kind ?? "eps") === "eps" &&
              selectedSlot.meta.workerParent === undefined)
          }
          onModelSettingsReload={() => {
            if (selectedSlot?.persisted) {
              void sessionModelSettingsGet(selectedSlot.id).then(
                setSessionModelSettings,
              );
            } else if (defaultProvider) {
              void loadProviderCatalog(defaultProvider);
            }
          }}
        />
      </main>

      <ProjectSidebar
        open={projectSidebarOpen}
        project={projectState.project}
        activeTab={projectPanelTab}
        history={projectState.hasProject && repoState?.tracked === true ? (
          <GitHistoryView
            key={activeProjectPath}
            revision={historyRevision}
            loadLog={loadGitLog}
            loadDetail={loadGitCommitDetail}
            revert={runGitRevert}
          />
        ) : null}
        datWiki={datWiki}
        datWikiLoading={datWikiLoading}
        datWikiError={datWikiError}
        sounds={sounds}
        soundsLoading={soundsLoading}
        soundsError={soundsError}
        workspace={workspaceData}
        workspaceSelectedPath={
          activeCenterTab !== "chat" &&
          activeCenterTab !== PLAN_TAB_ID &&
          !activeCenterTab.startsWith(REFERENCE_TAB_PREFIX)
            ? activeCenterTab
            : null
        }
        workspaceLoading={workspaceLoading}
        workspaceError={workspaceError}
        onTabChange={(tab) => void handleProjectPanelTab(tab)}
        onClose={() => setProjectSidebarOpen(false)}
        onDatWikiRetry={() => void loadDatWikiSchema(true)}
        onDatWikiOpen={openDatWikiTab}
        onSoundsRefresh={() => void loadSounds()}
        onSoundOpen={openSoundTab}
        onWorkspaceSelect={openDocumentTab}
        onWorkspaceSearch={handleWorkspaceSearch}
        onWorkspaceRefresh={handleWorkspaceRefresh}
        onRagSearch={(query) => ragSearch(query)}
        onRagOpen={openReferenceTab}
        activeRagId={
          activeCenterTab.startsWith(REFERENCE_TAB_PREFIX)
            ? (referenceStates[activeCenterTab]?.hitId ?? null)
            : null
        }
      />
    </div>
  );
}
