/**
 * Tauri IPC protocol client (typed v2 messages, invoke + events).
 *
 * The panel talks to the core in-process through Tauri IPC only:
 *   - panel -> core commands use `invoke(command, args)`;
 *   - core -> panel push messages use `listen(event, handler)`;
 *   - `status` and `list` are request/response commands whose resolved values
 *     are normalized into server messages and delivered through `onMessage`.
 *
 * The Tauri `invoke` and `listen` functions are injected (constructor seams) so
 * the client is unit-testable headless without a real Tauri runtime.
 */

import { invoke as tauriInvoke } from "@/lib/transport";
import { listenToCurrentWindow as tauriListen } from "./windowEvents";
import { providerChatErrorText } from "@/providers/providerCopy";
import i18n from "@/lib/i18n";
import {
  PROVIDER_IDS,
  isProviderId,
  isProviderModel,
  isProviderStatus,
  type ProviderId,
  type ProviderModel,
  type ProviderSettingsView,
  type ProviderStatus,
  type ReasoningSelection,
  type SessionModelSettings,
} from "@/providers/types";
export type {
  ProviderId,
  ProviderModel,
  ProviderSettingsView,
  ProviderProgressEvent,
  ProviderStatus,
  ReasoningSelection,
  SessionModelSettings,
} from "@/providers/types";

import {
  isServerMessage,
  isSetupMessage,
  type BuildDiagnostic,
  type ClientMessage,
  type CommitDetail,
  type CommitFile,
  type CommitRecord,
  type CommitSummary,
  type LedgerEntry,
  type RepoState,
  type BackendSessionActivity,
  type MentionSearchRequest,
  type MentionSearchResponse,
  type ProjectBuildReport,
  type RecentProject,
  type ServerMessage,
  type ServerMessageType,
  type SetupMessage,
  type WikiMessage,
  type WorkspaceFileEntry,
  type WorkspaceListResponse,
  type WorkspaceReadResponse,
  type WorkspaceSearchResponse,
  type SessionSearchResponse,
  type TextRange,
} from "./protocol";

export * from "./protocol";

/** Log kinds the client emits via {@link IpcClientOptions.onLog}. */
export type IpcLogKind =
  | "info" // ready / informational
  | "unknown" // an event payload of an unrecognized type/shape
  | "badjson"; // a payload that could not be treated as an object

/** Injectable Tauri invoke seam. */
export type InvokeFn = (
  cmd: string,
  args?: Record<string, unknown>,
) => Promise<unknown>;
export interface NotificationChannelSettings {
  sound: boolean;
  osNotification: boolean;
}

export type NotificationEvent =
  | "planApproval"
  | "reviewRequired"
  | "agentTurnComplete"
  | "askResponseRequired";

export interface NotificationSettings {
  planApproval: NotificationChannelSettings;
  reviewRequired: NotificationChannelSettings;
  agentTurnComplete: NotificationChannelSettings;
  askResponseRequired: NotificationChannelSettings;
}

export interface AppSettings {
  notifications: NotificationSettings;
  codexLargeContextModels: string[];
  /** Deep planning (planner → architect → critic loop); captured at triage. */
  deepPlanning: boolean;
  /** SCMDraft 2 executable used by the header's "SCMDraft 2로 열기"; empty when unset. */
  scmdraftPath: string;
}

/** Opt-in Jev rerank of `search_docs`; the API key itself never reaches the panel. */
export interface JevSettings {
  enabled: boolean;
  hasKey: boolean;
}

/**
 * Settings → MapVault (backend `mapvault.rs`): the site the MapVault tools
 * call; the API key itself never reaches the panel.
 */
export interface MapVaultSettings {
  /** The site's origin, e.g. `https://sc.mi3.dev`. */
  address: string;
  hasKey: boolean;
  /** Requests a MapVault 확인 card would ask about are sent without asking. */
  autoApprove: boolean;
  /** Whose key the site says it is; present after a save that checked a key. */
  owner?: MapVaultKeyOwner;
}

/** What the site's `GET /api/v1/me` says about the key (no secret in it). */
export interface MapVaultKeyOwner {
  username: string;
  nickname: string;
  keyName: string;
  /** A read-only key can only read: no SDK install, no change. */
  readOnly: boolean;
}

/** Stable error codes the MapVault settings commands reject with. */
export type MapVaultErrorCode =
  | "mapvault_address_invalid"
  | "mapvault_key_format"
  | "mapvault_key_store"
  | "mapvault_key_invalid"
  | "mapvault_unreachable"
  | "mapvault_unavailable";

/** Settings → 컴파일 → 맵 실행 테스트 (backend `map_test.rs`). */
export interface MapTestSettings {
  /** Windows only. */
  supported: boolean;
  enabled: boolean;
  installed: boolean;
  installing: boolean;
  /** Localized reason why the installed tests cannot run or why the download failed, or null. */
  problem: string | null;
  /** The pinned engine and mod release. */
  bundle: string;
  downloadBytes: number;
}

const GAME_PLAY_STATES = ["starting", "held", "running", "ended"] as const;

export type GamePlayState = (typeof GAME_PLAY_STATES)[number];

/** The game of the play window. */
export interface GamePlay {
  state: GamePlayState;
  tick: number;
  /** Tick of the saved state, or null without one. */
  savedTick: number | null;
  /** Localized reason why the game ended. */
  end: string | null;
}

export interface GamePlayView {
  /** Whether map runtime tests are turned on, installed and not known to fail on this PC. */
  available: boolean;
  game: GamePlay | null;
}

export type GamePlayAction = "hold" | "resume" | "advance" | "save" | "load" | "close";

/** Stable error codes the Jev settings commands reject with. */
export type JevErrorCode =
  | "jev_key_invalid"
  | "jev_unreachable"
  | "jev_unavailable"
  | "jev_key_missing"
  | "jev_key_store";

export interface EuddraftSettings {
  path: string;
  valid: boolean;
  managed: boolean;
  installedVersion?: string;
  latestVersion?: string;
  updateAvailable: boolean;
}

export type AttentionNotificationKind = NotificationEvent;



/** Unlisten callback returned by Tauri event registration. */
export type UnlistenFn = () => void;

/** Minimal Tauri event shape the client reads. */
export interface IpcEvent {
  payload: unknown;
}

/** Injectable Tauri listen seam. */
export type ListenFn = (
  event: string,
  handler: (event: IpcEvent) => void,
) => Promise<UnlistenFn>;

export interface IpcClientOptions {
  /** Tauri command invoker. Defaults to the transport's invoke (Tauri, or the remote page's HTTP API). */
  invoke?: InvokeFn;
  /** Tauri event listener. Defaults to `@tauri-apps/api/event` listen. */
  listen?: ListenFn;
  /** Called for every structurally-valid server message. */
  onMessage: (msg: ServerMessage) => void;
  /** Called for lifecycle + unknown/bad payloads (optional). */
  onLog?: (kind: IpcLogKind, text: string) => void;
  /**
   * Called when the in-process Tauri event transport becomes ready or closes.
   * Native project availability is reported separately.
   */
  onOpenChange?: (open: boolean) => void;
  /**
   * Called when the configured native project changes between readable and
   * unavailable. Fired only on transitions and the first refresh failure.
   */
  onProjectAvailabilityChange?: (available: boolean, detail?: string) => void;
}

const PUSH_EVENT_TYPES = [
  "agent_event",
  "context_usage",
  "answer",
  "plan",
  "ask",
  "team_task",
  "steer",
  "worker",
  "git",
  "progress",
  "error",
  "session_activity",
  "autonomous_run",
  "status",
  "wiki",
  "e2_import",
] as const satisfies readonly ServerMessageType[];

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/**
 * Whether an event belongs to another project than this window's. Events of
 * a project carry its `projectId`; the app sends them only to that project's
 * windows, and a window also drops any that are not its own.
 */
export function isForeignProjectPayload(
  payload: unknown,
  projectId: string | undefined,
): boolean {
  return (
    projectId !== undefined &&
    isObject(payload) &&
    typeof payload.projectId === "string" &&
    payload.projectId !== projectId
  );
}

function formatError(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

/**
 * Contractual no-project marker. A configured native root may be temporarily
 * unavailable or may not yet expose a source list. Treat that as project state,
 * not as a transport failure.
 */
// "no project" also covers the English "No project is open." (compared lowercased).
const NO_PROJECT_MARKERS = ["no project", "열린 프로젝트가 없습니다"];

/**
 * Stateful IPC client. Construct, then call {@link IpcClient.connect}. The
 * client owns listener registration; callers drive commands via
 * {@link IpcClient.send}.
 */
export class IpcClient {
  private readonly invoke: InvokeFn;
  private readonly listen: ListenFn;
  private readonly onMessage: (msg: ServerMessage) => void;
  private readonly onLog: (kind: IpcLogKind, text: string) => void;
  private readonly onOpenChange: (open: boolean) => void;
  private readonly onProjectAvailabilityChange: (
    available: boolean,
    detail?: string,
  ) => void;

  private unlisteners: UnlistenFn[] = [];
  private active = false;
  private connectionGeneration = 0;
  private open = false;
  // Native-project tracking for refresh(). The last project identity avoids
  // reloading the source list on every periodic status refresh.
  private projectUp = false;
  private projectProbed = false;
  private lastProject: string | undefined;
  /** The id of the project this window works on, from `status`. */
  private projectId: string | undefined;
  private projectGeneration = 0;

  constructor(options: IpcClientOptions) {
    this.invoke =
      options.invoke ??
      ((cmd, args) => tauriInvoke(cmd, args));
    this.listen =
      options.listen ??
      ((event, handler) => tauriListen(event, handler));
    this.onMessage = options.onMessage;
    this.onLog = options.onLog ?? (() => {});
    this.onOpenChange = options.onOpenChange ?? (() => {});
    this.onProjectAvailabilityChange =
      options.onProjectAvailabilityChange ?? (() => {});
  }

  /**
   * Register push-event listeners and mark the in-process transport open.
   * Bootstrap progress can flow before a native project has been configured;
   * project availability is resolved independently by {@link IpcClient.refresh}.
   */
  async connect(): Promise<void> {
    if (this.active) return;
    this.active = true;
    const generation = ++this.connectionGeneration;
    try {
      await this.registerListeners(generation);
      if (!this.active || generation !== this.connectionGeneration) return;
      this.open = true;
      this.onOpenChange(true);
    } catch (error) {
      if (!this.active || generation !== this.connectionGeneration) return;
      this.stop();
      this.onOpenChange(false);
      this.onLog("unknown", `IPC connect failed: ${formatError(error)}`);
    }
  }

  /**
   * Refresh the native project snapshot without changing transport state.
   * `status` validates the configured project and reports its build state;
   * `list` reloads only after recovery or a project identity change.
   */
  async refresh(): Promise<boolean> {
    if (!this.active) return false;
    const generation = this.projectGeneration;
    let status: unknown;
    try {
      status = await this.invoke("status");
    } catch (error) {
      if (generation !== this.projectGeneration) return false;
      if (!this.active) return false;
      const wasUp = this.projectUp;
      this.projectUp = false;
      this.lastProject = undefined;
      this.projectId = undefined;
      if (wasUp || !this.projectProbed) {
        this.projectProbed = true;
        this.onProjectAvailabilityChange(false, formatError(error));
      }
      return false;
    }
    if (!this.active) return false;
    if (generation !== this.projectGeneration) return false;
    this.projectId =
      isObject(status) && typeof status.projectId === "string"
        ? status.projectId
        : undefined;
    this.dispatchPayload("status", status);
    const project =
      isObject(status) && typeof status.project === "string"
        ? status.project
        : undefined;
    const wasUp = this.projectUp;
    const needList = !wasUp || project !== this.lastProject;
    this.projectUp = true;
    this.lastProject = project;
    if (needList) {
      try {
        const list = await this.invoke("list");
        if (generation !== this.projectGeneration) return false;
        if (this.active) this.dispatchPayload("list", list);
      } catch (error) {
        if (generation !== this.projectGeneration) return false;
        if (this.active) {
          const detail = formatError(error);
          if (NO_PROJECT_MARKERS.some((marker) => detail.toLowerCase().includes(marker))) {
            // No configured/open project: feed the store's no-project state
            // without treating it as an IPC transport failure.
            this.dispatchPayload("list", { error: detail });
          } else {
            this.onLog("unknown", `IPC command failed (list): ${detail}`);
          }
        }
      }
    }
    if (!wasUp) {
      this.projectProbed = true;
      this.onProjectAvailabilityChange(true);
    }
    return true;
  }

  private async registerListeners(generation: number): Promise<void> {
    const unlisteners: UnlistenFn[] = [];
    try {
      for (const type of PUSH_EVENT_TYPES) {
        const unlisten = await this.listen(type, (event) => {
          if (this.active && generation === this.connectionGeneration) {
            this.dispatchPayload(type, event.payload);
          }
        });
        unlisteners.push(unlisten);
        if (!this.active || generation !== this.connectionGeneration) {
          for (const dispose of unlisteners) dispose();
          return;
        }
      }
    } catch (error) {
      for (const unlisten of unlisteners) unlisten();
      throw error;
    }
    this.unlisteners.push(...unlisteners);
  }

  /** The id of the project this window works on, once `status` named it. */
  currentProjectId(): string | undefined {
    return this.projectId;
  }

  private dispatchPayload(type: ServerMessageType, payload: unknown): void {
    if (!isObject(payload)) {
      this.onLog("badjson", `Bad IPC payload for ${type}.`);
      return;
    }
    if (isForeignProjectPayload(payload, this.projectId)) return;
    const candidate = { ...payload, type };
    if (isServerMessage(candidate)) {
      this.onMessage(candidate);
      return;
    }
    this.onLog("unknown", `Unknown IPC message payload for ${type}.`);
  }

  private commandArgs(msg: ClientMessage): Record<string, unknown> {
    switch (msg.type) {
      case "chat":
        return {
          sessionId: msg.sessionId,
          clientTurnId: msg.clientTurnId,
          text: msg.text,
          attachments: msg.attachments,
          mentions: msg.mentions ?? [],
          executionMode: msg.executionMode ?? "interactive",
          ...(msg.autonomousPolicy
            ? { autonomousPolicy: msg.autonomousPolicy }
            : {}),
          ...(msg.clarify ? { clarify: true } : {}),
          ...(msg.skillSelections === undefined ||
          Object.keys(msg.skillSelections).length === 0
            ? {}
            : { skillSelections: msg.skillSelections }),
        };
      case "plan_feedback":
        return {
          sessionId: msg.sessionId,
          clientTurnId: msg.clientTurnId,
          text: msg.text,
          attachments: msg.attachments,
          mentions: msg.mentions ?? [],
        };
      case "plan_approve":
        return { sessionId: msg.sessionId };
      case "ask_response":
        return {
          sessionId: msg.sessionId,
          requestId: msg.requestId,
          answers: msg.answers,
        };
      case "cancel":
        return { sessionId: msg.sessionId };
      case "autonomous_pause":
      case "autonomous_resume":
      case "autonomous_stop":
        return { sessionId: msg.sessionId };
      case "conversation_rewind":
        return { sessionId: msg.sessionId, panelLog: msg.panelLog };
      case "status":
        return {};
      case "list":
        return {};
      case "setup_status":
        return {};
      case "setup_pick_project_path":
        return msg.directory === undefined ? {} : { directory: msg.directory };
      case "setup_create_project":
        return {};
      case "setup_import_e3s": {
        const request: Record<string, unknown> = {
          sourceE3s: msg.sourceE3s,
          destination: msg.destination,
        };
        if (msg.excludedImportItems !== undefined) {
          request.excludedImportItems = msg.excludedImportItems;
        }
        return { request };
      }
      case "setup_pick_e2_source":
        return {};
      case "setup_pick_e2_relink":
      case "setup_e2_preflight":
      case "setup_import_e2":
      case "setup_cancel_e2_import":
        return { request: msg.request };
      case "setup_pick_euddraft_path":
        return msg.directory === undefined ? {} : { directory: msg.directory };
      case "setup_install_euddraft":
        return {};
      case "bootstrap_run":
        return {};
      default: {
        const _exhaustive: never = msg;
        return _exhaustive;
      }
    }
  }

  /**
   * Send a client command. Returns true if the command resolved; false (no
   * throw) if the invocation failed. `status` and `list` responses are surfaced
   * to `onMessage` as normalized server messages.
   */
  async send(msg: ClientMessage): Promise<boolean> {
    try {
      const result = await this.invoke(msg.type, this.commandArgs(msg));
      if (msg.type === "status" || msg.type === "list") {
        this.dispatchPayload(msg.type, result);
      } else if (
        msg.type === "setup_status" ||
        msg.type === "setup_pick_project_path" ||
        msg.type === "setup_create_project" ||
        msg.type === "setup_import_e3s" ||
        msg.type === "setup_pick_euddraft_path" ||
        msg.type === "setup_install_euddraft"
      ) {
        this.dispatchPayload("setup", result);
      }
      return true;
    } catch (error) {
      const detail = formatError(error);
      const text =
        msg.type === "chat" || msg.type === "plan_feedback"
          ? i18n.t("messages.ipc.requestFailed", { detail: providerChatErrorText(detail) })
          : `IPC command failed (${msg.type}): ${detail}`;
      this.onLog("unknown", text);
      return false;
    }
  }

  /** True iff the transport is open (push listeners registered). */
  isOpen(): boolean {
    return this.open;
  }

  /**
   * Stop listening to Tauri events. Native project recovery is driven by the
   * App's periodic {@link IpcClient.refresh}; transport has no reconnect timer.
   */
  stop(): void {
    this.active = false;
    this.connectionGeneration += 1;
    this.open = false;
    this.projectUp = false;
    this.projectProbed = false;
    this.lastProject = undefined;
    const unlisteners = this.unlisteners.splice(0);
    for (const unlisten of unlisteners) {
      try {
        unlisten();
      } catch {
        // ignore - listener may already be removed
      }
    }
  }
  /** Force the next refresh to reload status and source data after a project switch. */
  invalidateProject(): void {
    this.projectGeneration += 1;
    this.projectUp = false;
    this.projectProbed = false;
    this.lastProject = undefined;
    // The window works on the project the next status names.
    this.projectId = undefined;
  }
}

function toMentionSearchResponse(value: unknown): MentionSearchResponse {
  if (
    !isObject(value) ||
    value.schema !== "eud-mention-search/1" ||
    !Array.isArray(value.results) ||
    typeof value.truncated !== "boolean"
  ) {
    throw new Error("invalid mention search response");
  }
  return value as unknown as MentionSearchResponse;
}

/** Search current backend-owned resources without exposing an unbounded catalog. */
export async function mentionSearch(
  request: MentionSearchRequest,
  invoke: InvokeFn = tauriInvoke,
): Promise<MentionSearchResponse> {
  return toMentionSearchResponse(await invoke("mention_search", { request }));
}

export type RagTier = "primary" | "lecture" | "general" | "qa";

/** One reference chunk from `rag_search` — the agent's `search_docs` hit with full text. */
export interface RagSearchHit {
  id: string;
  title: string;
  /** The citation link; null when the chunk has no http(s) source. */
  url: string | null;
  /** `[index, total]` when the chunk is one part of a split article. */
  part: [number, number] | null;
  tier: RagTier;
  matchKind: "lexical" | "semantic";
  score: number;
  text: string;
}

export interface RagSearchResponse {
  query: string;
  indexSize: number;
  semanticReady: boolean;
  /** The embedding runtime did not load: keyword matches only for this run. */
  semanticUnavailable: boolean;
  hits: RagSearchHit[];
}

function toRagSearchResponse(value: unknown): RagSearchResponse {
  if (
    !isObject(value) ||
    typeof value.query !== "string" ||
    typeof value.indexSize !== "number" ||
    typeof value.semanticReady !== "boolean" ||
    typeof value.semanticUnavailable !== "boolean" ||
    !Array.isArray(value.hits)
  ) {
    throw new Error("invalid reference search response");
  }
  return value as unknown as RagSearchResponse;
}

/** Search the reference (RAG) index exactly as the agent's `search_docs` does. */
export async function ragSearch(
  query: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<RagSearchResponse> {
  return toRagSearchResponse(await invoke("rag_search", { query }));
}

/** The whole article a search hit belongs to, its overlapping parts joined. */
export interface RagArticle {
  id: string;
  title: string;
  url: string | null;
  tier: RagTier;
  parts: number;
  /** False when the index holds the article's parts ambiguously; `text` is then one chunk. */
  complete: boolean;
  text: string;
}

function toRagArticle(value: unknown): RagArticle {
  if (
    !isObject(value) ||
    typeof value.id !== "string" ||
    typeof value.title !== "string" ||
    typeof value.text !== "string" ||
    typeof value.parts !== "number" ||
    typeof value.complete !== "boolean"
  ) {
    throw new Error("invalid reference document response");
  }
  return value as unknown as RagArticle;
}

/** Open the reference article a `rag_search` hit belongs to. */
export async function ragArticle(
  id: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<RagArticle> {
  return toRagArticle(await invoke("rag_article", { id }));
}

/**
 * The DAT wiki: the whole version-matched catalog, read-only.
 *
 * `reference` says what a number points at, so the panel can show the object's
 * name beside the id. `text` is a ONE-based `stat_txt` string id — its text is
 * the `tbl` table's object `value - 1`, a convention the Rust side documents
 * and the panel must not re-derive.
 */
export type DatReference =
  | { table: string }
  | "text"
  | "icon"
  | "iscript";

export type DatWikiKind = "dat" | "xdat" | "tbl" | "requirements" | "buttons";

/**
 * A sheet the wiki draws frames out of: a GRP (`cmdicons` and the three
 * wireframe sheets), or one graphic table's thumbnails, one cell per object
 * (`flingy`, `sprites`, `images`). Every one is read from the installed
 * StarCraft, so without one the schema reports `pictures: false` and the view
 * stays text-only.
 */
export type DatWikiSheet =
  | "cmdicons"
  | "wirefram"
  | "grpwire"
  | "tranwire"
  | "flingy"
  | "sprites"
  | "images";

/** One frame of one sheet: a row's thumbnail, or a field's inline picture. */
export interface DatWikiPicture {
  sheet: DatWikiSheet;
  frame: number;
}

/**
 * A whole sheet as a single grid image. The view slices it with
 * `background-position`, so hundreds of thumbnails cost one request.
 */
export interface DatWikiSheetImage {
  sheet: DatWikiSheet;
  /** A `data:image/png;base64,` URL of the grid. */
  png: string;
  frameWidth: number;
  frameHeight: number;
  columns: number;
  frames: number;
}

/** One frame of an animation held on screen. */
export interface DatWikiGraphicStep {
  /** The grid cell holding the frame. */
  cell: number;
  /** Game ticks the frame stays. */
  ticks: number;
  /** Whether the frame is drawn mirrored. */
  flip: boolean;
}

/**
 * One object's own graphic, resolved through the project's own values and
 * animated by one slot of its iscript. The frames travel as one grid image,
 * and `steps` says which cell shows for how long.
 */
export interface DatWikiGraphic {
  png: string;
  frameWidth: number;
  frameHeight: number;
  columns: number;
  frames: number;
  /** The GRP the chain ended at, as `arr\images.tbl` names it. */
  grp: string;
  imageId: number;
  iscriptId: number;
  /** Every animation slot the script has a body for, in slot order. */
  slots: string[];
  /** The slot `steps` plays; absent when the script could not be read. */
  slot?: string;
  steps: DatWikiGraphicStep[];
  /** The step the animation repeats from; absent when it ends. */
  loopStart?: number;
  /** Why the graphic is shown still, when its script could not be played. */
  notice?: string;
}

export interface DatWikiField {
  name: string;
  /** Inclusive object-id range; the field does not exist outside it. */
  varStart: number;
  varEnd: number;
  size: number;
  min: number;
  max: number;
  /** The runtime address the generator patches. */
  offset: number;
  reference?: DatReference;
  /** The sheet this field's value is a frame number in, when it is one. */
  sheet?: DatWikiSheet;
  /** One label per bit; absent when the field is not a flag field. */
  flags?: string[];
}

export interface DatWikiObject {
  id: number;
  name?: string;
  /** The list thumbnail, when this object has one. */
  picture?: DatWikiPicture;
}

export interface DatWikiTable {
  id: string;
  kind: DatWikiKind;
  label: string;
  objects: DatWikiObject[];
  fields: DatWikiField[];
  /** Whether `datWikiGraphic` can draw this table's objects. */
  graphic: boolean;
  /** Why some objects show no name, when that is the case. */
  notice?: string;
}

export interface DatWikiSchema {
  tables: DatWikiTable[];
  /** Whether any picture is available; false without a StarCraft install. */
  pictures: boolean;
  picturesNotice?: string;
}

export interface DatWikiValue {
  field: string;
  stock: number | string;
  /** Present only when `dat/*.json` overrides this field. */
  current?: number | string;
}

export interface DatWikiObjectValues {
  table: string;
  objectId: number;
  values: DatWikiValue[];
}

function toDatWikiSchema(value: unknown): DatWikiSchema {
  if (!isObject(value) || !Array.isArray(value.tables)) {
    throw new Error("invalid DAT wiki schema response");
  }
  return value as unknown as DatWikiSchema;
}

function toDatWikiObjectValues(value: unknown): DatWikiObjectValues {
  if (
    !isObject(value) ||
    typeof value.table !== "string" ||
    typeof value.objectId !== "number" ||
    !Array.isArray(value.values)
  ) {
    throw new Error("invalid DAT wiki object response");
  }
  return value as unknown as DatWikiObjectValues;
}

/** Every table, object name and field of the version-matched DAT catalog. */
export async function datWikiSchema(
  invoke: InvokeFn = tauriInvoke,
): Promise<DatWikiSchema> {
  return toDatWikiSchema(await invoke("dat_wiki_schema", {}));
}

/** One object's stock values plus whatever `dat/*.json` overrides. */
export async function datWikiObject(
  table: string,
  objectId: number,
  invoke: InvokeFn = tauriInvoke,
): Promise<DatWikiObjectValues> {
  return toDatWikiObjectValues(await invoke("dat_wiki_object", { table, objectId }));
}

function toDatWikiSheetImage(value: unknown): DatWikiSheetImage {
  if (
    !isObject(value) ||
    typeof value.png !== "string" ||
    typeof value.frameWidth !== "number" ||
    typeof value.frameHeight !== "number" ||
    typeof value.columns !== "number"
  ) {
    throw new Error("invalid DAT wiki sheet response");
  }
  return value as unknown as DatWikiSheetImage;
}

function toDatWikiGraphic(value: unknown): DatWikiGraphic {
  if (
    !isObject(value) ||
    typeof value.png !== "string" ||
    typeof value.frameWidth !== "number" ||
    typeof value.frameHeight !== "number" ||
    typeof value.columns !== "number" ||
    !Array.isArray(value.slots) ||
    !Array.isArray(value.steps) ||
    value.steps.length === 0
  ) {
    throw new Error("invalid DAT wiki graphic response");
  }
  return value as unknown as DatWikiGraphic;
}

/** One GRP sheet as a grid image plus the geometry needed to slice it. */
export async function datWikiSheet(
  sheet: DatWikiSheet,
  invoke: InvokeFn = tauriInvoke,
): Promise<DatWikiSheetImage> {
  return toDatWikiSheetImage(await invoke("dat_wiki_sheet", { sheet }));
}

/**
 * The unit or sprite graphic one object resolves to, animated by `slot` (an
 * iscript animation name such as "Walking"), or by Init when none is given.
 */
export async function datWikiGraphic(
  table: string,
  objectId: number,
  slot?: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<DatWikiGraphic> {
  return toDatWikiGraphic(
    await invoke("dat_wiki_graphic", { table, objectId, slot: slot ?? null }),
  );
}

/** Open an http(s) URL in the system browser through the shell plugin. */
export async function openExternalUrl(
  url: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<void> {
  await invoke("plugin:shell|open", { path: url });
}

/**
 * Normalize a `WikiResponse` (`{version, entries}`) into a `WikiMessage` (adds
 * the `type` discriminant). The Rust `wiki_get`/`wiki_save` commands and the
 * pushed `wiki` event carry the same shape; tagging it lets the App route it
 * through the same `onMessage`/store path as the push event.
 */
function toWikiMessage(value: unknown): WikiMessage {
  const obj = isObject(value) ? value : {};
  const version = typeof obj.version === "number" ? obj.version : 1;
  const entries =
    isObject(obj.entries) && obj.entries !== null
      ? (obj.entries as Record<string, LedgerEntry>)
      : {};
  return { type: "wiki", version, entries };
}

/**
 * `wiki_get` command: fetch the current dat-edit ledger for the open project.
 * Resolves to a `WikiMessage` (the App feeds it to `store.wikiReceived`). The
 * default `invoke` is used unless one is injected (tests).
 */
export async function wikiGet(invoke: InvokeFn = tauriInvoke): Promise<WikiMessage> {
  return toWikiMessage(await invoke("wiki_get"));
}

/**
 * `wiki_save` command: persist user-corrected ledger entries (the core flips
 * `editedByUser=true`) and resolve to the refreshed `WikiMessage`.
 */
export async function wikiSave(
  entries: Record<string, LedgerEntry>,
  invoke: InvokeFn = tauriInvoke,
): Promise<WikiMessage> {
  return toWikiMessage(await invoke("wiki_save", { entries }));
}

function toWorkspaceList(value: unknown): WorkspaceListResponse {
  if (
    !isObject(value) ||
    typeof value.project !== "string" ||
    typeof value.workspaceId !== "string" ||
    !Array.isArray(value.files)
  ) {
    throw new Error("invalid workspace list response");
  }
  const files = value.files.filter(
    (entry): entry is WorkspaceFileEntry =>
      isObject(entry) &&
      typeof entry.path === "string" &&
      typeof entry.size === "number" &&
      (entry.state === undefined || typeof entry.state === "string") &&
      (entry.revision === undefined || typeof entry.revision === "number") &&
      (entry.lines === undefined || typeof entry.lines === "number"),
  );
  if (files.length !== value.files.length) {
    throw new Error("invalid workspace file entry");
  }
  return {
    project: value.project,
    workspaceId: value.workspaceId,
    files,
  };
}

/** List the current project's accepted, project-local harness documents. */
export async function workspaceList(
  invoke: InvokeFn = tauriInvoke,
): Promise<WorkspaceListResponse> {
  return toWorkspaceList(await invoke("workspace_list"));
}

/** Read one confined project file for the viewer (text, or why it stays closed). */
export async function workspaceRead(
  workspaceId: string,
  path: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<WorkspaceReadResponse> {
  const value = await invoke("workspace_read", { workspaceId, path });
  if (
    !isObject(value) ||
    value.workspaceId !== workspaceId ||
    value.path !== path ||
    typeof value.size !== "number" ||
    !(typeof value.content === "string" || value.content === null) ||
    !(
      value.unreadable === undefined ||
      value.unreadable === "binary" ||
      value.unreadable === "too_large"
    ) ||
    (value.content === null) === (value.unreadable === undefined)
  ) {
    throw new Error("invalid workspace read response");
  }
  return value as unknown as WorkspaceReadResponse;
}

/** Raw bytes of one confined project file, for attaching it to a turn. */
export async function workspaceReadBytes(
  workspaceId: string,
  path: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<Uint8Array> {
  const value = await invoke("workspace_read_bytes", { workspaceId, path });
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  if (Array.isArray(value) && value.every((byte) => typeof byte === "number")) {
    return Uint8Array.from(value);
  }
  throw new Error("invalid workspace bytes response");
}

/** `[start, end)` UTF-16 offsets within a preview string. */
function isTextRanges(value: unknown): value is TextRange[] {
  return (
    Array.isArray(value) &&
    value.every(
      (range) =>
        Array.isArray(range) &&
        range.length === 2 &&
        range.every((offset) => Number.isInteger(offset) && offset >= 0) &&
        range[0] <= range[1],
    )
  );
}

/** Search the text content of viewable project files. */
export async function workspaceSearch(
  workspaceId: string,
  query: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<WorkspaceSearchResponse> {
  const value = await invoke("workspace_search", { workspaceId, query });
  if (
    !isObject(value) ||
    value.workspaceId !== workspaceId ||
    value.query !== query ||
    typeof value.truncated !== "boolean" ||
    !Array.isArray(value.files) ||
    !value.files.every(
      (file) =>
        isObject(file) &&
        typeof file.path === "string" &&
        Array.isArray(file.matches) &&
        file.matches.every(
          (match) =>
            isObject(match) &&
            Number.isInteger(match.line) &&
            (match.line as number) >= 1 &&
            typeof match.preview === "string" &&
            isTextRanges(match.ranges),
        ),
    )
  ) {
    throw new Error("invalid workspace search response");
  }
  return {
    workspaceId,
    query,
    files: value.files as WorkspaceSearchResponse["files"],
    truncated: value.truncated,
  };
}

/**
 * Search the user/agent messages of this project's sessions. `sessionIds`
 * narrows the search to those sessions.
 */
export async function sessionSearch(
  query: string,
  sessionIds: string[],
  invoke: InvokeFn = tauriInvoke,
): Promise<SessionSearchResponse> {
  const value = await invoke("session_search", { query, sessionIds });
  if (
    !isObject(value) ||
    value.query !== query ||
    !Array.isArray(value.matches) ||
    !value.matches.every(
      (match) =>
        isObject(match) &&
        typeof match.sessionId === "string" &&
        typeof match.preview === "string" &&
        isTextRanges(match.ranges),
    )
  ) {
    throw new Error("invalid session search response");
  }
  return { query, matches: value.matches as SessionSearchResponse["matches"] };
}

function toProviderStatus(value: unknown): ProviderStatus {
  if (!isProviderStatus(value)) {
    throw new Error("invalid provider status response");
  }
  return value;
}

function toProviderModels(value: unknown): ProviderModel[] {
  if (!Array.isArray(value) || !value.every(isProviderModel)) {
    throw new Error("invalid provider catalog response");
  }
  return value;
}

function toProviderSettingsView(value: unknown): ProviderSettingsView {
  if (
    !isObject(value) ||
    (value.catalogError !== undefined && typeof value.catalogError !== "string") ||
    !isProviderId(value.provider) ||
    !isProviderStatus(value.status) ||
    !Array.isArray(value.models) ||
    !value.models.every(isProviderModel) ||
    (value.selectedModel !== undefined &&
      value.selectedModel !== null &&
      typeof value.selectedModel !== "string") ||
    (value.selectedReasoning !== undefined &&
      value.selectedReasoning !== null &&
      (!isObject(value.selectedReasoning) ||
        typeof value.selectedReasoning.level !== "string")) ||
    (value.version !== undefined &&
      value.version !== null &&
      typeof value.version !== "string") ||
    (value.channel !== undefined &&
      value.channel !== null &&
      typeof value.channel !== "string") ||
    (value.baseUrl !== undefined &&
      value.baseUrl !== null &&
      typeof value.baseUrl !== "string") ||
    typeof value.hasApiKey !== "boolean"
  ) {
    throw new Error("invalid provider settings response");
  }
  return value as unknown as ProviderSettingsView;
}

function toSessionModelSettings(value: unknown): SessionModelSettings {
  if (
    !isObject(value) ||
    (value.catalogError !== undefined && typeof value.catalogError !== "string") ||
    !isProviderId(value.provider) ||
    !Array.isArray(value.models) ||
    !value.models.every(isProviderModel) ||
    typeof value.selectedModel !== "string" ||
    (value.selectedReasoning !== undefined &&
      value.selectedReasoning !== null &&
      (!isObject(value.selectedReasoning) ||
        typeof value.selectedReasoning.level !== "string"))
  ) {
    throw new Error("invalid session model settings response");
  }
  return {
    ...(value.catalogError ? { catalogError: value.catalogError } : {}),
    provider: value.provider,
    models: value.models as ProviderModel[],
    selectedModel: value.selectedModel,
    selectedReasoning:
      value.selectedReasoning === null ||
      value.selectedReasoning === undefined
        ? undefined
        : (value.selectedReasoning as unknown as ReasoningSelection),
  };
}

function parseSetupResponse(value: unknown, command: string): SetupMessage {
  if (isObject(value)) {
    const candidate = { ...value, type: "setup" };
    if (isSetupMessage(candidate)) return candidate;
  }
  throw new Error(`invalid response from ${command}`);
}

function parseRecentProject(value: unknown): RecentProject {
  if (
    !isObject(value) ||
    typeof value.name !== "string" ||
    typeof value.path !== "string" ||
    typeof value.lastOpenedAt !== "number" ||
    typeof value.available !== "boolean"
  ) {
    throw new Error("invalid response from project_recent_list");
  }
  return {
    name: value.name,
    path: value.path,
    lastOpenedAt: value.lastOpenedAt,
    available: value.available,
  };
}

export async function setupStatus(invoke: InvokeFn = tauriInvoke): Promise<SetupMessage> {
  return parseSetupResponse(await invoke("setup_status", {}), "setup_status");
}

export async function setupProjectOpen(
  path: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<SetupMessage> {
  return parseSetupResponse(await invoke("project_open", { path }), "project_open");
}

export async function setupPickProjectPath(
  directory = false,
  invoke: InvokeFn = tauriInvoke,
): Promise<SetupMessage> {
  return parseSetupResponse(
    await invoke("setup_pick_project_path", directory ? { directory: true } : {}),
    "setup_pick_project_path",
  );
}
export async function setupCreateProject(
  invoke: InvokeFn = tauriInvoke,
): Promise<SetupMessage> {
  return parseSetupResponse(await invoke("setup_create_project"), "setup_create_project");
}

/** One compiled skill offered by the composer's skill picker. */
export interface SkillSummary {
  id: string;
  title: string;
  description: string;
}

/** List the skills compiled into the app, in registry order. */
export async function skillList(
  invoke: InvokeFn = tauriInvoke,
): Promise<SkillSummary[]> {
  const value = await invoke("skill_list");
  if (
    !Array.isArray(value) ||
    !value.every(
      (entry) =>
        isObject(entry) &&
        typeof entry.id === "string" &&
        typeof entry.title === "string" &&
        typeof entry.description === "string",
    )
  ) {
    throw new Error("invalid response from skill_list");
  }
  return value.map(({ id, title, description }) => ({ id, title, description }));
}

export async function projectRecentList(
  invoke: InvokeFn = tauriInvoke,
): Promise<RecentProject[]> {
  const value = await invoke("project_recent_list");
  if (!Array.isArray(value)) throw new Error("invalid response from project_recent_list");
  return value.map(parseRecentProject);
}

export async function projectRecentRemove(
  path: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<RecentProject[]> {
  const value = await invoke("project_recent_remove", { path });
  if (!Array.isArray(value)) throw new Error("invalid response from project_recent_remove");
  return value.map(parseRecentProject);
}

export async function projectTakeLaunchRequest(
  invoke: InvokeFn = tauriInvoke,
): Promise<string | null> {
  const value = await invoke("project_take_launch_request");
  if (value === null) return null;
  if (isObject(value) && typeof value.path === "string" && value.path.trim() !== "") {
    return value.path;
  }
  throw new Error("invalid response from project_take_launch_request");
}



export interface E3sExportResponse {
  path: string;
}

export async function projectExportE3s(
  invoke: InvokeFn = tauriInvoke,
): Promise<E3sExportResponse | null> {
  const value = await invoke("project_export_e3s");
  if (value === null) return null;
  if (
    !isObject(value) ||
    typeof value.path !== "string" ||
    value.path.trim().length === 0
  ) {
    throw new Error("invalid E3S export response");
  }
  return { path: value.path };
}

export async function providerSettingsGet(
  provider: ProviderId,
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderSettingsView> {
  return toProviderSettingsView(
    await invoke("provider_settings", { provider }),
  );
}

export async function providerStatusList(
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderStatus[]> {
  const value = await invoke("provider_status_list");
  if (!Array.isArray(value) || value.length !== PROVIDER_IDS.length) {
    throw new Error("invalid provider status list response");
  }
  return value.map(toProviderStatus);
}

export async function providerInstall(
  provider: ProviderId,
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderStatus> {
  return toProviderStatus(await invoke("provider_install", { provider }));
}

export async function providerLoginStart(
  provider: ProviderId,
  invoke: InvokeFn = tauriInvoke,
): Promise<string> {
  const value = await invoke("provider_login_start", { provider });
  if (typeof value !== "string") throw new Error("invalid provider login attempt");
  return value;
}

export async function providerLoginCancel(
  provider: ProviderId,
  attemptId: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<void> {
  await invoke("provider_login_cancel", { provider, attemptId });
}

export async function providerLoginStatus(
  provider: ProviderId,
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderStatus> {
  return toProviderStatus(await invoke("provider_login_status", { provider }));
}

export async function providerApiKeySave(
  provider: ProviderId,
  key: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderStatus> {
  return toProviderStatus(
    await invoke("provider_api_key_save", { provider, key }),
  );
}

export async function providerBaseUrlSave(
  provider: ProviderId,
  baseUrl: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderSettingsView> {
  return toProviderSettingsView(
    await invoke("provider_base_url_save", { provider, baseUrl }),
  );
}

export async function providerLogout(
  provider: ProviderId,
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderStatus> {
  return toProviderStatus(await invoke("provider_logout", { provider }));
}

export async function providerCatalog(
  provider: ProviderId,
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderModel[]> {
  return toProviderModels(await invoke("provider_catalog", { provider }));
}

export async function providerDefaultsSave(
  provider: ProviderId,
  model: string,
  reasoning: ReasoningSelection | undefined,
  setDefaultProvider: boolean,
  invoke: InvokeFn = tauriInvoke,
): Promise<ProviderSettingsView> {
  return toProviderSettingsView(
    await invoke("provider_defaults_save", {
      provider,
      model,
      reasoning,
      setDefaultProvider,
    }),
  );
}

export async function sessionModelSettingsGet(
  sessionId: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<SessionModelSettings> {
  return toSessionModelSettings(
    await invoke("session_model_settings", { sessionId }),
  );
}

export async function sessionModelSettingsSave(
  sessionId: string,
  model: string,
  reasoning: ReasoningSelection | undefined,
  provider?: ProviderId,
  invoke: InvokeFn = tauriInvoke,
): Promise<SessionModelSettings> {
  return toSessionModelSettings(
    await invoke("session_model_settings_save", {
      sessionId,
      provider,
      model,
      reasoning,
    }),
  );
}

export async function setupProviderSelect(
  provider: ProviderId,
  invoke: InvokeFn = tauriInvoke,
): Promise<unknown> {
  return invoke("setup_provider_select", { provider });
}

/** Run native Codex compaction for one persisted session. */
export async function compactSession(
  sessionId: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<void> {
  await invoke("compact", { sessionId });
}

function isNotificationChannelSettings(
  value: unknown,
): value is NotificationChannelSettings {
  return (
    isObject(value) &&
    typeof value.sound === "boolean" &&
    typeof value.osNotification === "boolean"
  );
}

function toAppSettings(value: unknown): AppSettings {
  if (
    !isObject(value) ||
    !isObject(value.notifications) ||
    !isNotificationChannelSettings(value.notifications.planApproval) ||
    !isNotificationChannelSettings(value.notifications.reviewRequired) ||
    !isNotificationChannelSettings(value.notifications.agentTurnComplete) ||
    !isNotificationChannelSettings(value.notifications.askResponseRequired) ||
    !Array.isArray(value.codexLargeContextModels) ||
    !value.codexLargeContextModels.every(
      (model) => typeof model === "string" && model.trim().length > 0,
    ) ||
    typeof value.deepPlanning !== "boolean" ||
    (value.scmdraftPath !== undefined && typeof value.scmdraftPath !== "string")
  ) {
    throw new Error("invalid app settings response");
  }
  // Older backends omit the SCMDraft path; normalize so every save carries the field.
  return {
    ...(value as unknown as AppSettings),
    scmdraftPath: typeof value.scmdraftPath === "string" ? value.scmdraftPath : "",
  };
}

function toEuddraftSettings(value: unknown): EuddraftSettings {
  if (
    !isObject(value) ||
    typeof value.path !== "string" ||
    typeof value.valid !== "boolean" ||
    typeof value.managed !== "boolean" ||
    (value.installedVersion !== undefined &&
      (typeof value.installedVersion !== "string" ||
        value.installedVersion.trim().length === 0)) ||
    (value.latestVersion !== undefined &&
      (typeof value.latestVersion !== "string" ||
        value.latestVersion.trim().length === 0)) ||
    typeof value.updateAvailable !== "boolean" ||
    value.managed !== (typeof value.installedVersion === "string") ||
    (value.updateAvailable &&
      (typeof value.latestVersion !== "string" ||
        value.installedVersion === value.latestVersion))
  ) {
    throw new Error("invalid euddraft settings response");
  }
  return value as unknown as EuddraftSettings;
}

/** Read the configured euddraft path and managed-install version. */
export async function euddraftSettingsGet(
  invoke: InvokeFn = tauriInvoke,
): Promise<EuddraftSettings> {
  return toEuddraftSettings(await invoke("euddraft_settings"));
}

/** Fetch GitHub's latest official euddraft release and compare it locally. */
export async function euddraftCheckUpdate(
  invoke: InvokeFn = tauriInvoke,
): Promise<EuddraftSettings> {
  return toEuddraftSettings(await invoke("euddraft_check_update"));
}

/** Install and select GitHub's latest official managed euddraft release. */
export async function euddraftUpdate(
  invoke: InvokeFn = tauriInvoke,
): Promise<EuddraftSettings> {
  return toEuddraftSettings(await invoke("euddraft_update"));
}

/** Fetch app-owned preferences for the extensible settings dialog. */
export async function appSettingsGet(
  invoke: InvokeFn = tauriInvoke,
): Promise<AppSettings> {
  return toAppSettings(await invoke("app_settings"));
}

/** Persist app-owned preferences without replacing unrelated core config. */
export async function appSettingsSave(
  settings: AppSettings,
  invoke: InvokeFn = tauriInvoke,
): Promise<AppSettings> {
  return toAppSettings(await invoke("app_settings_save", { settings }));
}

function toMapTestSettings(value: unknown): MapTestSettings {
  if (
    !isObject(value) ||
    typeof value.supported !== "boolean" ||
    typeof value.enabled !== "boolean" ||
    typeof value.installed !== "boolean" ||
    typeof value.installing !== "boolean" ||
    !isNullableString(value.problem) ||
    typeof value.bundle !== "string" ||
    typeof value.downloadBytes !== "number"
  ) {
    throw new Error("invalid map test settings response");
  }
  return {
    supported: value.supported,
    enabled: value.enabled,
    installed: value.installed,
    installing: value.installing,
    problem: value.problem,
    bundle: value.bundle,
    downloadBytes: value.downloadBytes,
  };
}

/** Read the map runtime test switch and install state. */
export async function mapTestSettingsGet(
  invoke: InvokeFn = tauriInvoke,
): Promise<MapTestSettings> {
  return toMapTestSettings(await invoke("map_test_settings"));
}

/**
 * Turn map runtime tests on or off. Turning them on downloads the pinned
 * runtime first when it is missing (`progress` events of stage
 * `map_test_install`); a failed download rejects and leaves them off.
 */
export async function mapTestSettingsSave(
  enabled: boolean,
  invoke: InvokeFn = tauriInvoke,
): Promise<MapTestSettings> {
  return toMapTestSettings(await invoke("map_test_settings_save", { enabled }));
}

/** Turn map runtime tests off and delete the downloaded runtime. */
export async function mapTestRemove(
  invoke: InvokeFn = tauriInvoke,
): Promise<MapTestSettings> {
  return toMapTestSettings(await invoke("map_test_remove"));
}

/** Carries `{projectId, view}` whenever the game or its availability changes. */
export const GAME_PLAY_EVENT = "game-play";

function isGamePlay(value: unknown): value is GamePlay {
  return (
    isObject(value) &&
    GAME_PLAY_STATES.some((state) => state === value.state) &&
    typeof value.tick === "number" &&
    (value.savedTick === null || typeof value.savedTick === "number") &&
    isNullableString(value.end)
  );
}

function isGamePlayView(value: unknown): value is GamePlayView {
  return (
    isObject(value) &&
    typeof value.available === "boolean" &&
    (value.game === null || isGamePlay(value.game))
  );
}

function toGamePlayView(value: unknown): GamePlayView {
  if (!isGamePlayView(value)) throw new Error("invalid game play response");
  return value;
}

/** The view of a `game-play` payload, or null when it is not one. */
export function toGamePlayEventView(payload: unknown): GamePlayView | null {
  return isObject(payload) && isGamePlayView(payload.view) ? payload.view : null;
}

/** Read whether the play window is available and the game it shows. */
export async function gamePlayState(
  invoke: InvokeFn = tauriInvoke,
): Promise<GamePlayView> {
  return toGamePlayView(await invoke("game_play_state"));
}

/** Start the last built map in the play window; resolves once the game is loaded. */
export async function gamePlayOpen(
  invoke: InvokeFn = tauriInvoke,
): Promise<GamePlayView> {
  return toGamePlayView(await invoke("game_play_open"));
}

/** Control the game of the play window; `ticks` belongs to `advance`. */
export async function gamePlayControl(
  action: GamePlayAction,
  ticks?: number,
  invoke: InvokeFn = tauriInvoke,
): Promise<GamePlayView> {
  return toGamePlayView(
    await invoke("game_play_control", ticks === undefined ? { action } : { action, ticks }),
  );
}

function toJevSettings(value: unknown): JevSettings {
  if (
    !isObject(value) ||
    typeof value.enabled !== "boolean" ||
    typeof value.hasKey !== "boolean"
  ) {
    throw new Error("invalid jev settings response");
  }
  return { enabled: value.enabled, hasKey: value.hasKey };
}

/** Read the Jev rerank toggle and whether a key is stored (never the key). */
export async function jevSettingsGet(
  invoke: InvokeFn = tauriInvoke,
): Promise<JevSettings> {
  return toJevSettings(await invoke("jev_settings"));
}

/**
 * Save the Jev rerank toggle; a provided key is validated by the backend and
 * stored only when Jev accepts it. Rejects with a {@link JevErrorCode}.
 */
export async function jevSettingsSave(
  enabled: boolean,
  apiKey?: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<JevSettings> {
  return toJevSettings(
    await invoke("jev_settings_save", { enabled, apiKey: apiKey ?? null }),
  );
}

/** Delete the stored Jev key; the backend turns rerank off. */
export async function jevKeyClear(
  invoke: InvokeFn = tauriInvoke,
): Promise<JevSettings> {
  return toJevSettings(await invoke("jev_key_clear"));
}

function toMapVaultSettings(value: unknown): MapVaultSettings {
  if (
    !isObject(value) ||
    typeof value.address !== "string" ||
    typeof value.hasKey !== "boolean" ||
    typeof value.autoApprove !== "boolean"
  ) {
    throw new Error("invalid mapvault settings response");
  }
  const owner = value.owner;
  const base = {
    address: value.address,
    hasKey: value.hasKey,
    autoApprove: value.autoApprove,
  };
  if (owner === undefined) return base;
  if (
    !isObject(owner) ||
    typeof owner.username !== "string" ||
    typeof owner.nickname !== "string" ||
    typeof owner.keyName !== "string" ||
    typeof owner.readOnly !== "boolean"
  ) {
    throw new Error("invalid mapvault settings response");
  }
  return {
    ...base,
    owner: {
      username: owner.username,
      nickname: owner.nickname,
      keyName: owner.keyName,
      readOnly: owner.readOnly,
    },
  };
}

/** Read the MapVault site address and whether a key is stored (never the key). */
export async function mapVaultSettingsGet(
  invoke: InvokeFn = tauriInvoke,
): Promise<MapVaultSettings> {
  return toMapVaultSettings(await invoke("mapvault_settings"));
}

/**
 * Save the MapVault site address and, when given, a new key. Rejects with a
 * {@link MapVaultErrorCode}.
 */
export async function mapVaultSettingsSave(
  address: string,
  apiKey?: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<MapVaultSettings> {
  return toMapVaultSettings(
    await invoke("mapvault_settings_save", { address, apiKey: apiKey ?? null }),
  );
}

/** Turn on or off sending MapVault requests without the 확인 card. */
export async function mapVaultAutoApproveSet(
  enabled: boolean,
  invoke: InvokeFn = tauriInvoke,
): Promise<MapVaultSettings> {
  return toMapVaultSettings(await invoke("mapvault_auto_approve_set", { enabled }));
}

/** Delete the stored MapVault key. */
export async function mapVaultKeyClear(
  invoke: InvokeFn = tauriInvoke,
): Promise<MapVaultSettings> {
  return toMapVaultSettings(await invoke("mapvault_key_clear"));
}

/** Tailscale as the remote-access settings see it. */
export interface TailscaleStatus {
  installed: boolean;
  running: boolean;
  /** MagicDNS name without the trailing dot. */
  dnsName: string | null;
  /** `tailscale serve` already proxies to the app's port. */
  serveConfigured: boolean;
  /** Funnel publishes that address to the public internet. */
  funnel: boolean;
  serveCommand: string;
  /** `BackendState` (`NeedsLogin`, `Stopped`, `Running`, ...); null when the service did not answer. */
  backendState: string | null;
  /** The app can install Tailscale on this PC. */
  installSupported: boolean;
  /** The signed-in Tailscale account; null when signed out or unknown. */
  loginName: string | null;
}

/** Remote access (phone over Tailscale) settings and listener state. */
export interface RemoteStatus {
  enabled: boolean;
  port: number;
  listening: boolean;
  /** Why the server is not listening (e.g. the port is taken). */
  error: string | null;
  tailscale: TailscaleStatus;
}

/** A one-time pairing code; `url` is null until the MagicDNS name is known. */
export interface RemotePairing {
  code: string;
  expiresAt: number;
  url: string | null;
}

export interface RemoteDevice {
  id: string;
  name: string;
  createdAt: number;
  lastSeenAt: number | null;
  /** The Tailscale account that paired it, when paired through Tailscale. */
  ownerLogin: string | null;
  /** Unused for 30 days: it must pair again. */
  expired: boolean;
}

/** A pairing change, announced to every desktop window (`remote_pairing`). */
export type RemotePairingNotice =
  | { kind: "paired"; deviceId: string; name: string }
  | { kind: "codeLocked" }
  | { kind: "revoked"; deviceId: string };

export const REMOTE_PAIRING_EVENT = "remote_pairing";

/** A `remote_pairing` payload, or null when it is not one. */
export function toRemotePairingNotice(value: unknown): RemotePairingNotice | null {
  if (!isObject(value)) return null;
  if (value.kind === "paired" && typeof value.deviceId === "string" && typeof value.name === "string") {
    return { kind: "paired", deviceId: value.deviceId, name: value.name };
  }
  if (value.kind === "codeLocked") return { kind: "codeLocked" };
  if (value.kind === "revoked" && typeof value.deviceId === "string") {
    return { kind: "revoked", deviceId: value.deviceId };
  }
  return null;
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === "string";
}

function toRemoteStatus(value: unknown): RemoteStatus {
  const tailscale = isObject(value) ? value.tailscale : undefined;
  if (
    !isObject(value) ||
    typeof value.enabled !== "boolean" ||
    typeof value.port !== "number" ||
    typeof value.listening !== "boolean" ||
    !isNullableString(value.error) ||
    !isObject(tailscale) ||
    typeof tailscale.installed !== "boolean" ||
    typeof tailscale.running !== "boolean" ||
    !isNullableString(tailscale.dnsName) ||
    typeof tailscale.serveConfigured !== "boolean" ||
    typeof tailscale.serveCommand !== "string"
  ) {
    throw new Error("invalid remote status response");
  }
  return {
    enabled: value.enabled,
    port: value.port,
    listening: value.listening,
    error: value.error,
    tailscale: {
      installed: tailscale.installed,
      running: tailscale.running,
      dnsName: tailscale.dnsName,
      serveConfigured: tailscale.serveConfigured,
      funnel: tailscale.funnel === true,
      serveCommand: tailscale.serveCommand,
      backendState: typeof tailscale.backendState === "string" ? tailscale.backendState : null,
      installSupported: tailscale.installSupported === true,
      loginName: typeof tailscale.loginName === "string" ? tailscale.loginName : null,
    },
  };
}

function toRemoteDevices(value: unknown): RemoteDevice[] {
  if (!Array.isArray(value)) throw new Error("invalid remote device list");
  return value.map((device) => {
    if (
      !isObject(device) ||
      typeof device.id !== "string" ||
      typeof device.name !== "string" ||
      typeof device.createdAt !== "number" ||
      !(device.lastSeenAt === null || typeof device.lastSeenAt === "number")
    ) {
      throw new Error("invalid remote device");
    }
    return {
      id: device.id,
      name: device.name,
      createdAt: device.createdAt,
      lastSeenAt: device.lastSeenAt,
      ownerLogin: typeof device.ownerLogin === "string" ? device.ownerLogin : null,
      expired: device.expired === true,
    };
  });
}

/** Remote server, listener and Tailscale state. */
export async function remoteStatus(
  invoke: InvokeFn = tauriInvoke,
): Promise<RemoteStatus> {
  return toRemoteStatus(await invoke("remote_status"));
}

/** Save on/off and port; the backend starts, restarts or stops the server. */
export async function remoteSettingsSave(
  enabled: boolean,
  port: number,
  invoke: InvokeFn = tauriInvoke,
): Promise<RemoteStatus> {
  return toRemoteStatus(await invoke("remote_settings_save", { enabled, port }));
}

/** Issue a one-time pairing code (replacing any live one). */
export async function remotePairBegin(
  invoke: InvokeFn = tauriInvoke,
): Promise<RemotePairing> {
  const value = await invoke("remote_pair_begin");
  if (
    !isObject(value) ||
    typeof value.code !== "string" ||
    typeof value.expiresAt !== "number" ||
    !isNullableString(value.url)
  ) {
    throw new Error("invalid remote pairing response");
  }
  return { code: value.code, expiresAt: value.expiresAt, url: value.url };
}

export async function remoteDeviceList(
  invoke: InvokeFn = tauriInvoke,
): Promise<RemoteDevice[]> {
  return toRemoteDevices(await invoke("remote_device_list"));
}

/** Disconnect one device; resolves to the remaining devices. */
export async function remoteDeviceRevoke(
  id: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<RemoteDevice[]> {
  return toRemoteDevices(await invoke("remote_device_revoke", { id }));
}

/**
 * Run `tailscale serve` for the saved port. `url` is the page that enables
 * HTTPS on the tailnet when it is not on yet; serve then finishes by itself
 * once that is allowed.
 */
export async function remoteTailscaleServe(
  invoke: InvokeFn = tauriInvoke,
): Promise<{ url: string | null; status: RemoteStatus }> {
  const value = await invoke("remote_tailscale_serve");
  if (!isObject(value) || !isNullableString(value.url)) {
    throw new Error("invalid tailscale serve response");
  }
  return { url: value.url, status: toRemoteStatus(value.status) };
}

/** Progress of `remoteTailscaleInstall`, broadcast as `remote_tailscale_install`. */
export type TailscaleInstallProgress =
  | { phase: "download"; downloaded: number; total: number }
  | { phase: "install" };

export const TAILSCALE_INSTALL_EVENT = "remote_tailscale_install";

/** A `remote_tailscale_install` payload, or null when it is not one. */
export function toTailscaleInstallProgress(value: unknown): TailscaleInstallProgress | null {
  if (!isObject(value)) return null;
  if (
    value.phase === "download" &&
    typeof value.downloaded === "number" &&
    typeof value.total === "number"
  ) {
    return { phase: "download", downloaded: value.downloaded, total: value.total };
  }
  if (value.phase === "install") return { phase: "install" };
  return null;
}

/** Download, verify and install Tailscale on this PC (one UAC prompt). */
export async function remoteTailscaleInstall(
  invoke: InvokeFn = tauriInvoke,
): Promise<{ rebootRequired: boolean; status: RemoteStatus }> {
  const value = await invoke("remote_tailscale_install");
  if (!isObject(value) || typeof value.rebootRequired !== "boolean") {
    throw new Error("invalid tailscale install response");
  }
  return { rebootRequired: value.rebootRequired, status: toRemoteStatus(value.status) };
}

/** Run `tailscale up`; `url` is the browser sign-in page when one is needed. */
export async function remoteTailscaleLogin(
  invoke: InvokeFn = tauriInvoke,
): Promise<{ url: string | null; status: RemoteStatus }> {
  const value = await invoke("remote_tailscale_login");
  if (!isObject(value) || !isNullableString(value.url)) {
    throw new Error("invalid tailscale login response");
  }
  return { url: value.url, status: toRemoteStatus(value.status) };
}

/**
 * Delete the built-in browser's profile (every sign-in) and downloads. The
 * backend refuses while the 브라우저 window is open.
 */
export async function browserProfileReset(invoke: InvokeFn = tauriInvoke): Promise<void> {
  await invoke("browser_profile_reset");
}

/** Open the SCMDraft 2 executable picker; the backend persists the choice. Null when cancelled. */
export async function pickScmdraftPath(
  invoke: InvokeFn = tauriInvoke,
): Promise<string | null> {
  const value = await invoke("settings_pick_scmdraft_path");
  if (value === null || value === undefined) return null;
  if (typeof value !== "string") throw new Error("invalid scmdraft path response");
  return value;
}

/** Outcome of "SCMDraft 2로 열기": launched, or the executable is not configured yet. */
export type ScmdraftLaunch = { kind: "launched" } | { kind: "unconfigured" };

/** What "새 창에서 열기" did. */
export type NewWindowOutcome =
  | { kind: "cancelled" }
  | { kind: "opened" }
  | { kind: "focused"; message: string };

/** Pick a project and open it in its own window next to this one. */
export async function projectOpenNewWindow(
  invoke: InvokeFn = tauriInvoke,
): Promise<NewWindowOutcome> {
  const value = await invoke("project_open_new_window");
  if (isObject(value)) {
    if (value.kind === "cancelled" || value.kind === "opened") return { kind: value.kind };
    if (value.kind === "focused" && typeof value.message === "string") {
      return { kind: "focused", message: value.message };
    }
  }
  throw new Error("invalid response from project_open_new_window");
}

/** Launch the configured SCMDraft 2 on the current project's source map. */
export async function openScmdraft(invoke: InvokeFn = tauriInvoke): Promise<ScmdraftLaunch> {
  const value = await invoke("project_open_scmdraft");
  const kind = isObject(value) ? value.kind : undefined;
  if (kind !== "launched" && kind !== "unconfigured") {
    throw new Error("invalid scmdraft launch response");
  }
  return { kind };
}

function toBuildDiagnostic(value: unknown, label: string): BuildDiagnostic {
  if (
    !isObject(value) ||
    typeof value.source !== "string" ||
    typeof value.file !== "string" ||
    typeof value.line !== "number" ||
    typeof value.message !== "string" ||
    typeof value.count !== "number"
  ) {
    throw new Error(`invalid project build ${label}`);
  }
  const diagnostic: BuildDiagnostic = {
    source: value.source,
    file: value.file,
    line: value.line,
    message: value.message,
    count: value.count,
  };
  if (typeof value.raw === "string") diagnostic.raw = value.raw;
  return diagnostic;
}

/**
 * Build the open project on the user's own request. This is the header's
 * 프로젝트 빌드 button; the verdict goes to the 빌드 결과 dialog, and the
 * project-scoped build marker is what keeps it from overlapping an agent build.
 */
export async function runProjectBuild(
  invoke: InvokeFn = tauriInvoke,
): Promise<ProjectBuildReport> {
  const value = await invoke("project_build_run");
  if (
    !isObject(value) ||
    typeof value.ok !== "boolean" ||
    typeof value.rawStatus !== "number" ||
    typeof value.outputExcerpt !== "string" ||
    typeof value.outputMap !== "string" ||
    !Array.isArray(value.errors) ||
    !Array.isArray(value.warnings)
  ) {
    throw new Error("invalid project build response");
  }
  return {
    ok: value.ok,
    errors: value.errors.map((entry) => toBuildDiagnostic(entry, "error")),
    warnings: value.warnings.map((entry) => toBuildDiagnostic(entry, "warning")),
    rawStatus: value.rawStatus,
    outputExcerpt: value.outputExcerpt,
    outputMap: value.outputMap,
    deployedMap: typeof value.deployedMap === "string" ? value.deployedMap : null,
    deployment: !value.ok
      ? "notAttempted"
      : value.deployment === "failed" ||
          value.deployment === "pathUnavailable" ||
          value.deployment === "notAttempted"
        ? value.deployment
        : typeof value.deployedMap === "string" && value.deployedMap.length > 0
          ? "copied"
          : "unknown",
    logPath: typeof value.logPath === "string" ? value.logPath : null,
  };
}

/** Where the file tree's "..." menu opens the project root. */
export type ProjectOpenTarget = "vscode" | "fileManager";

/** Open the current project's root folder in VS Code or the OS file manager. */
export async function openProjectRootIn(
  target: ProjectOpenTarget,
  invoke: InvokeFn = tauriInvoke,
): Promise<void> {
  await invoke("project_open_root_in", { target });
}

/** Play the native OS sound used by attention notifications. */
export async function notificationSoundPreview(
  invoke: InvokeFn = tauriInvoke,
): Promise<void> {
  await invoke("notification_sound_preview");
}
/** True only when an active agent turn settles without entering a dedicated review state. */
export function isAgentTurnEndTransition(
  previous: BackendSessionActivity,
  current: BackendSessionActivity,
): boolean {
  const wasRunning =
    previous === "running_read" || previous === "running_write";
  return wasRunning && (current === "idle" || current === "error");
}


/** Deliver a user-attention event through the channels enabled in persisted settings. */
export async function attentionNotify(
  kind: AttentionNotificationKind,
  showOs: boolean,
  sessionId: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<void> {
  await invoke("attention_notify", { kind, showOs, sessionId });
}

// ---- project history (git) ---------------------------------------------
// The turn boundary commits the project; "되돌리기" is `git revert`. These act
// on the OPEN project, so none of them carries a session id. The backend owns
// the shapes; the panel validates only the fields it renders, so a field added
// core-side never breaks the view.

function toRepoState(value: unknown): RepoState {
  if (
    !isObject(value) ||
    typeof value.available !== "boolean" ||
    typeof value.tracked !== "boolean" ||
    typeof value.nested !== "boolean" ||
    (value.consent !== "pending" &&
      value.consent !== "granted" &&
      value.consent !== "declined")
  ) {
    throw new Error("invalid git state response");
  }
  const origin =
    value.origin === "app" || value.origin === "preexisting" ? value.origin : null;
  return {
    available: value.available,
    tracked: value.tracked,
    nested: value.nested,
    origin,
    consent: value.consent,
    warning: typeof value.warning === "string" ? value.warning : null,
  };
}

/** What the app knows about the open project's repository. */
export async function gitState(invoke: InvokeFn = tauriInvoke): Promise<RepoState> {
  return toRepoState(await invoke("git_state"));
}

/** Record whether the app may commit into a repository the user already had. */
export async function gitConsentSet(
  granted: boolean,
  invoke: InvokeFn = tauriInvoke,
): Promise<RepoState> {
  return toRepoState(await invoke("git_consent_set", { granted }));
}

/** The project's recent commits, newest first. */
export async function gitLog(
  limit?: number,
  invoke: InvokeFn = tauriInvoke,
): Promise<CommitSummary[]> {
  const value = await invoke("git_log", limit === undefined ? {} : { limit });
  if (!Array.isArray(value)) throw new Error("invalid git log response");
  return value.map((row) => {
    if (
      !isObject(row) ||
      typeof row.sha !== "string" ||
      typeof row.subject !== "string" ||
      typeof row.timestamp !== "number"
    ) {
      throw new Error("invalid git log response");
    }
    return { sha: row.sha, subject: row.subject, timestamp: row.timestamp };
  });
}

function toCommitFile(value: unknown): CommitFile {
  if (
    !isObject(value) ||
    typeof value.path !== "string" ||
    typeof value.insertions !== "number" ||
    typeof value.deletions !== "number" ||
    typeof value.binary !== "boolean"
  ) {
    throw new Error("invalid git commit detail response");
  }
  const file: CommitFile = {
    path: value.path,
    insertions: value.insertions,
    deletions: value.deletions,
    binary: value.binary,
  };
  if (typeof value.patch === "string") file.patch = value.patch;
  if (typeof value.omitted === "string") file.omitted = value.omitted;
  return file;
}

/** Everything one commit changed, with each file's patch bounded core-side. */
export async function gitCommitDetail(
  sha: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<CommitDetail> {
  const value = await invoke("git_commit_detail", { sha });
  if (
    !isObject(value) ||
    typeof value.sha !== "string" ||
    typeof value.subject !== "string" ||
    typeof value.body !== "string" ||
    typeof value.timestamp !== "number" ||
    !Array.isArray(value.files)
  ) {
    throw new Error("invalid git commit detail response");
  }
  return {
    sha: value.sha,
    subject: value.subject,
    body: value.body,
    timestamp: value.timestamp,
    files: value.files.map(toCommitFile),
  };
}

/** Undo one commit by recording its inverse. This is what replaced Reject. */
export async function gitRevert(
  sha: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<CommitRecord> {
  const value = await invoke("git_revert", { sha });
  if (
    !isObject(value) ||
    typeof value.sha !== "string" ||
    typeof value.subject !== "string" ||
    typeof value.files !== "number"
  ) {
    throw new Error("invalid git revert response");
  }
  return { sha: value.sha, subject: value.subject, files: value.files };
}

// ---------------------------------------------------------------------------
// Sounds tab: the saved map's WAV registrations and their kept originals.

export interface SoundAudioFacts {
  sha256: string;
  name: string;
  codec: string;
  durationMs: number;
  channels: number;
  sampleRate: number;
  bytes: number;
}

export interface SoundInMap {
  bytes: number;
  format: string;
  durationMs: number | null;
  channels: number | null;
  sampleRate: number | null;
}

export interface SoundPanelEntry {
  soundIndex: number;
  mpqPath: string;
  name: string;
  managed: boolean;
  inMap: SoundInMap | null;
  importedAs: SoundAudioFacts | null;
  originals: SoundAudioFacts[];
  volumePercent: number | null;
  fadeInMs: number | null;
  fadeOutMs: number | null;
}

export interface SoundPanelList {
  stamp: string;
  mapName: string;
  sounds: SoundPanelEntry[];
  totalBytes: number;
  omitted: number;
}

function toBytes(value: unknown, what: string): Uint8Array {
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  if (Array.isArray(value) && value.every((byte) => typeof byte === "number")) {
    return Uint8Array.from(value);
  }
  throw new Error(`invalid ${what} response`);
}

/** Every WAV registration of the saved source map, with its kept originals. */
export async function soundPanelList(
  invoke: InvokeFn = tauriInvoke,
): Promise<SoundPanelList> {
  return (await invoke("sound_panel_list", {})) as SoundPanelList;
}

/** Changes whenever the saved map file changes. */
export async function soundPanelStamp(invoke: InvokeFn = tauriInvoke): Promise<string> {
  return String(await invoke("sound_panel_stamp", {}));
}

/** The bytes one registration holds inside the saved map. */
export async function soundPanelMapAudio(
  mpqPath: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<Uint8Array> {
  return toBytes(await invoke("sound_panel_map_audio", { mpqPath }), "map audio");
}

/** The bytes of one original the project keeps. */
export async function soundPanelOriginalAudio(
  sha256: string,
  invoke: InvokeFn = tauriInvoke,
): Promise<Uint8Array> {
  return toBytes(await invoke("sound_panel_original_audio", { sha256 }), "original audio");
}
