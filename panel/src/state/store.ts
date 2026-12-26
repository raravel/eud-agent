/**
 * Panel state machine + store v2 (framework-agnostic, plain TS).
 *
 * features/06_changeset-review-panel.md ## State machine (the spec mermaid):
 *
 *   [*] --> connecting
 *   connecting --> ready          : transport ready
 *   connecting --> retry          : transport unavailable
 *   retry      --> connecting
 *   ready      --> thinking       : chat sent
 *   thinking   --> ready          : answer (no edits)
 *   thinking   --> plan_review    : plan{}
 *   plan_review --> thinking      : plan_feedback / plan_approve
 *
 * A turn no longer stops for accept/reject: it applies its work and settles,
 * and the app commits the project at the turn boundary (`git{}`). The way back
 * is the history view's 되돌리기, not a phase.
 *
 * features/06 ## Behaviors (encoded here):
 *   - A transport re-open during thinking/plan_review resets to ready WITH a
 *     notice — the core cancels the thread turn.
 *   - Send gating v2: `connected && hasProject && !busy` — the settable-target
 *     requirement is GONE (the agent creates files itself). No `canSendSet` /
 *     `canSendNewEps`. `busy` = a turn is in flight (thinking) OR a plan awaits a
 *     decision (plan_review accepts only feedback/approve, not chat) OR the editor
 *     is compiling.
 *   - Plan revision replacement: a later `plan{revision+1}` replaces the active
 *     plan card.
 *   - Event log capped at 500 — drop oldest.
 *
 * Subscribe/listener pattern — no runtime dependency, no framework coupling.
 */

import i18n from "@/lib/i18n";
import type { AskDraft } from "@/state/askDraft";
import type {
  AskKind,
  AskQuestion,
  ChatAttachment,
  CommitRecord,
  ContextUsage,
  FileEntry,
  TeamTask,
  LedgerEntry,
  MemoryFile,
  PanelLog,
  MentionInstance,
  ProgressStage,
} from "@/lib/ipc";
/** Max conversation/event-log entries (features/06 ## Behaviors). */
export const MAX_LOG_ENTRIES = 500;

/** Phases of the v2 panel state machine. */
export type Phase =
  | "connecting"
  | "retry"
  | "ready"
  | "thinking"
  | "plan_review";

/**
 * RAG warmup gate state. The server replays the current `rag_warmup` progress
 * state to every newly connected client (broadcast alone misses late joiners);
 * while the model loads (~19s) sending is BLOCKED so a turn does not silently
 * park on the warmup lock. Fail-open everywhere else: "unknown" (no snapshot —
 * old server / tests) and "unavailable" (warmup error) never lock the panel.
 */
export type RagGateState = "unknown" | "loading" | "ready" | "unavailable";

/** Kind of a log line (drives styling in the UI layer). */
export type LogKind =
  | "info"
  | "you"
  | "agent"
  | "progress"
  | "ok"
  | "warn"
  | "error";

/** One event-log entry. */
export interface LogEntry {
  /** Monotonic id for keyed rendering. */
  id: number;
  kind: LogKind;
  text: string;
  /** Stable panel-generated user-turn anchor; absent on legacy hydrated rows. */
  clientTurnId?: string;
  /** Progress stage if this line is a live progress entry (spinner target). */
  stage?: ProgressStage;
  /**
   * Archived tool rows (EUD-069): when a turn ends, its tool rows move from the
   * live per-turn buffer into a compact log entry carrying the rows, so past
   * tool activity stays expandable in the conversation history instead of
   * occupying the live surface into the next phase.
   */
  tools?: AgentTool[];
  /** Files/images attached to this user message. */
  attachments?: ChatAttachment[];
  /** Ordered backend-created resource snapshots attached to this user message. */
  mentions?: MentionInstance[];
  /**
   * Long supporting text (a verifier verdict's unmet list, …) rendered behind
   * a "자세히" toggle so a muted row never overruns the viewport. While
   * folded, `text` is clamped to two lines; the toggle reveals both.
   */
  detail?: string;
  /** Never pop a toast for this row: the conversation row is the notice. */
  silent?: boolean;
}

/**
 * A message the user sent while a turn ran (`chat_steer`), shown as
 * "전달 대기" until the turn receives it (`steer` applied) or it comes back.
 */
export interface PendingSteer {
  steerId: string;
  text: string;
  attachments: ChatAttachment[];
  mentions: MentionInstance[];
}

/** One steer named by a `steer` event: its id and the text the user typed. */
export interface SteerItem {
  steerId: string;
  text: string;
}

/** Active plan card (from a `plan` event); replaced by a higher revision. */
export interface PlanState {
  markdown: string;
  revision: number;
}
/** One pending ASK tool call owned by this session. */
export interface AskState {
  requestId: string;
  questions: AskQuestion[];
  submitting: boolean;
  /** Absent means `question`; a browser confirmation that expires is refused. */
  kind?: AskKind;
  /** Bounded wait in seconds; the core closes the request when it elapses. */
  waitSeconds?: number;
  /** Local clock when the request was shown, for the remaining-time display. */
  receivedAt?: number;
  draft?: AskDraft;
}


/**
 * One tool-call row in the current turn (EUD-065). `tool_call` opens a `running`
 * row by name; the next `tool_result` flips the latest still-running row to
 * `done` (or `failed` when the server-reported status is not "completed",
 * EUD-068). `args` is the call's argument text (server-truncated JSON) and
 * `detail` the result text — both ride `agent_event.data` and render inside the
 * Tool card. The id is monotonic per turn (for stable React keys).
 */
export interface AgentTool {
  id: string;
  callId?: string;
  name: string;
  state: "running" | "done" | "failed";
  /** Tool-call argument text (agent_event.data.args, EUD-068). */
  args?: string;
  /** Tool-result text (agent_event.data.result, EUD-068). */
  detail?: string;
}

/** Optional payload on a streamed agent_event (EUD-068 tool args/result). */
export interface AgentEventData {
  callId?: string;
  args?: string;
  result?: string;
  status?: string;
}

/**
 * One chronological block of the current turn's activity. The codex turn is a
 * SEQUENCE of items (message → tool calls → message → …); bucketing the whole
 * turn into "one tools list + one answer string" lost that order (all tool
 * rows rendered above all prose). Blocks keep arrival order: a `delta` extends
 * the trailing text block (or opens one after a tool/item boundary), a
 * `tool_call` extends the trailing tools block (or opens one), and the
 * turn-end archive walks the blocks in order so the history reads exactly as
 * the live stream did.
 */
export type TurnBlock =
  | { id: number; type: "text"; text: string }
  | { id: number; type: "tools"; tools: AgentTool[] };

/**
 * Per-turn streaming buffers (EUD-065 / features/06 ## Behaviors → Agent stream).
 * The EUD-063 streamed `agent_event`s accumulate here so the AI-Elements surfaces
 * render live and reset per turn:
 *   - `reasoning` deltas → {@link TurnState.reasoning} (dim/collapsible Reasoning);
 *   - `delta` answer deltas → {@link TurnState.answer} (prominent Streamdown
 *     Message; `answerStarted` flips true on the first delta so the Reasoning
 *     block collapses when the answer begins);
 *   - `tool_call`/`tool_result` → {@link TurnState.tools} (Tool rows by name).
 * Raw internal kinds NEVER reach the log (no-raw-kind-leak contract).
 */
export interface TurnState {
  reasoning: string;
  answer: string;
  answerStarted: boolean;
  tools: AgentTool[];
  /** Chronological activity blocks (text/tools in arrival order). */
  blocks: TurnBlock[];
}

/** A fresh (empty) per-turn buffer. */
function emptyTurn(): TurnState {
  return { reasoning: "", answer: "", answerStarted: false, tools: [], blocks: [] };
}

/**
 * The dat-edit wiki ledger snapshot (last-value entries the agent applied and
 * the user accepted). Mirrors the Rust `WikiResponse` (`{version, entries}`);
 * `entries` is keyed by `"{table}:{dat}:{objId}:{property}"`. Pushed after every
 * accept that records >= 1 dat edit and on `wiki_get`/`wiki_save`.
 */
export interface WikiState {
  version: number;
  entries: Record<string, LedgerEntry>;
}

/** Editable project memory snapshot + per-tab draft state. */
export interface MemoryViewState {
  project: string;
  files: Record<MemoryFile, string>;
  activeTab: MemoryFile;
  drafts: Partial<Record<MemoryFile, string>>;
  dirty: Record<MemoryFile, boolean>;
}

const MEMORY_FILE_ORDER: readonly MemoryFile[] = [
  "resources",
  "structure",
  "conventions",
  "lessons",
];

function cleanMemoryDirty(): Record<MemoryFile, boolean> {
  return {
    resources: false,
    structure: false,
    conventions: false,
    lessons: false,
  };
}

/** Immutable snapshot the UI renders from. */
export interface PanelState {
  phase: Phase;
  /** Project open (LIST returned files, even if zero). */
  hasProject: boolean;
  files: FileEntry[];
  /** Native project name for the header. */
  project: string;
  /** Native euddraft build-in-progress flag, from the `status` event. */
  compiling: boolean;
  /**
   * Whether the configured native project can currently be read.
   * Setup normally guarantees this; runtime path removal or external project
   * damage flips it false and gates authoring until the next successful refresh.
   */
  projectAvailable: boolean;
  /** Active plan card (null until a `plan` event; replaced by higher revision). */
  plan: PlanState | null;
  /** Structured user input currently blocking the AI turn. */
  ask: AskState | null;
  /** Every EPS → Map team task of this session, as last announced. */
  teamTasks: TeamTask[];
  /** Whether the project-memory overlay is open. */
  memoryOpen: boolean;
  /** Project memory snapshot/drafts (null until `memory` arrives). */
  memory: MemoryViewState | null;
  /**
   * The dat-edit wiki ledger (null until the first `wiki` event / `wiki_get`).
   * Kept in sync by the server's push after every accept that records a dat edit.
   */
  wikiData: WikiState | null;
  /** Per-turn streaming buffers (reasoning / answer / tools); reset per turn. */
  turn: TurnState;
  /** Latest active-context and cumulative token snapshot for this session. */
  contextUsage: ContextUsage | null;
  /** RAG warmup gate — "loading" blocks {@link PanelState.canSend}. */
  rag: RagGateState;
  /** Capped event log (oldest dropped at {@link MAX_LOG_ENTRIES}). */
  log: LogEntry[];
  /** Live completion only. Restoring history must never trigger a model call. */
  predictionSource?: LogEntry;
  /** Messages sent to the running turn that it has not received yet. */
  pendingSteers: PendingSteer[];
  /** The last turn ended because the user cancelled it. */
  lastTurnCancelled: boolean;
  // ---- derived selectors (computed on every mutation) ----
  /** Whether the connection is currently open. */
  connected: boolean;
  /** Send gating v2: connected && hasProject && projectAvailable && !busy. */
  canSend: boolean;
}

/** Listener invoked after every state change. */
export type Listener = (state: PanelState) => void;

/** The store surface (actions + read/subscribe). */
export interface PanelStore {
  getState(): PanelState;
  subscribe(listener: Listener): () => void;

  // ---- connection lifecycle (transport client drives these) ----
  /** Transport started connecting. */
  wsConnecting(): void;
  /** Transport ready: reset any in-flight turn with a notice on re-open. */
  wsOpen(): void;
  /** Transport errored: enter retry. */
  wsError(): void;

  // ---- inbound server events ----
  applyStatus(msg: { compiling: boolean; project: string }): void;
  applyList(msg: { files?: FileEntry[]; error?: string }): void;
  /**
   * A streamed `agent_event` — accumulated into the per-turn {@link TurnState}
   * buffers (reasoning / answer / tools). Raw internal kind identifiers NEVER
   * reach the log (no-raw-kind-leak contract, features/06 / decision 06).
   * `data` is the optional EUD-068 payload (tool args / result / status).
   */
  agentEvent(kind: string, detail: string, data?: AgentEventData): void;
  /** `team_task` — replace or append the session's team map task by id. */
  teamTaskReceived(task: TeamTask): void;
  /** Hydrate the session's team map tasks from its record. */
  setTeamTasks(tasks: TeamTask[]): void;
  /** Replace this session's latest typed Codex context snapshot. */
  contextUsageReceived(usage: ContextUsage): void;
  /** `answer` — answer-only turn; back to ready. */
  answerReceived(text: string, buildWarning?: string, buildSummary?: string): void;
  /** `plan` — enter/refresh plan_review (revision replaces the active card). */
  planReceived(markdown: string, revision: number): void;
  /** Show a structured ASK card without ending the current turn. */
  askReceived(
    requestId: string,
    questions: AskQuestion[],
    waitSeconds?: number,
    kind?: AskKind,
  ): void;
  askDraftChanged(requestId: string, draft: AskDraft): void;
  /**
   * `ask` with status `expired` — the bounded wait elapsed; the card closes
   * and the agent restates the question as text for the next message.
   */
  askExpired(requestId: string): void;
  /** Disable the ASK form while its response command is in flight. */
  askSubmitStarted(): void;
  /** Re-enable the ASK form after a response command failed. */
  askSubmitFailed(): void;
  /** Remove the ASK card after the backend accepted its answers. */
  askAnswered(): void;
  /**
   * `git` — record what the turn boundary committed. The turn's own commit is
   * a quiet row; a commit of edits made OUTSIDE the app is announced, because a
   * commit the user did not ask for is surprising. A failure to record is a
   * warning: the work itself already happened.
   */
  gitCommitted(event: {
    external?: CommitRecord;
    turn?: CommitRecord;
    warning?: string;
  }): void;
  /** `error` — return the flow to ready (and detect the no-project signal). */
  errorReceived(message: string): void;
  /** `progress` — logged only; no phase change in v2. */
  progressReceived(stage: ProgressStage): void;
  /**
   * `progress {stage: rag_warmup}` mapped by the App layer — gates canSend
   * while "loading". "unknown" is the initial state only (never dispatched).
   */
  ragWarmupChanged(state: Exclude<RagGateState, "unknown">): void;
  /** Explicit native-project availability setter (App/backend can drive this). */
  projectAvailabilityChanged(available: boolean): void;
  /** `memory` - populate the memory view and clear local drafts. */
  memoryReceived(project: string, files: Record<MemoryFile, string>): void;
  /** `memory_saved` - commit the saved draft and clear that tab's dirty flag. */
  memorySaved(file: MemoryFile): void;
  /**
   * `wiki` (push event, or the resolved value of `wiki_get`/`wiki_save`) -
   * replace the dat-edit ledger snapshot.
   */
  wikiReceived(version: number, entries: Record<string, LedgerEntry>): void;

  // ---- user intents (UI drives these after a successful send) ----
  /** A chat was sent → thinking. */
  chatSent(): void;
  /** plan_feedback was sent → thinking. */
  planFeedbackSent(): void;
  /** plan_approve was sent → thinking. */
  planApproveSent(): void;
  /** cancel was sent — return to ready. */
  cancelSent(): void;
  /**
   * Remove the selected user message and every later row before re-submitting
   * an edited draft. Returns the removed user entry for input restoration.
   */
  rewindTo(logEntryId: number): LogEntry | null;
  /** Open the project-memory overlay. */
  memoryOpened(): void;
  /** Close the project-memory overlay. */
  memoryClosed(): void;
  /** Select a project-memory tab. */
  memoryTabSelected(file: MemoryFile): void;
  /** Update a memory tab draft and dirty flag. */
  memoryEdited(file: MemoryFile, content: string): void;
  /** A memory_save command was sent; await memory_saved. */
  memorySaveSent(file: MemoryFile): void;

  // ---- mid-turn steering ----
  /** A message was sent to the running turn; it waits as "전달 대기". */
  steerSent(steer: PendingSteer): void;
  /**
   * The running turn received these messages: what it streamed so far moves
   * into the log, then each becomes an ordinary user row at this point.
   */
  steerApplied(steers: readonly SteerItem[]): void;
  /**
   * The turn ended before receiving these messages, and an ordinary turn
   * (`clientTurnId`) starts with them now.
   */
  steerTurnStarted(steers: readonly SteerItem[], clientTurnId?: string): void;
  /** Remove these waiting messages and return them (sent elsewhere or back to the composer). */
  steerTaken(steerIds: readonly string[]): PendingSteer[];

  // ---- logging ----
  log(
    kind: LogKind,
    text: string,
    stage?: ProgressStage,
    attachments?: ChatAttachment[],
    mentions?: MentionInstance[],
    clientTurnId?: string,
  ): void;

  /**
   * Session restore: seed `core.log` from a saved {@link PanelLog} and ADVANCE
   * the closure-private id counters (`logSeq`/`toolSeq`/`blockSeq`) past every
   * restored id so freshly minted ids never collide with restored React keys.
   * Transient state (turn/plan/wiki + connection
   * flags) is left UNTOUCHED — it re-arrives from the core on reconnect; the
   * phase stays `connecting`. Returns the max restored log id (the App seeds
   * `lastToastedLogId` with it to avoid re-toasting historical warn/error rows).
   */
  hydrate(panelLog: PanelLog): number;
}

/**
 * Phases in which sending is blocked because a turn is in flight.
 * `plan_review` is NOT busy (EUD-074): the MAIN prompt input is the plan
 * feedback channel — typing there sends `plan_feedback{}` (App routes by
 * phase; the PlanView feedback textarea is removed). `compiling` is an
 * orthogonal busy signal layered on top in {@link PanelState.canSend}.
 */
const BUSY_PHASES: ReadonlySet<Phase> = new Set<Phase>(["thinking"]);

/** True when a turn is in flight in `phase` (send-gated; cancel available). */
export function isBusyPhase(phase: Phase): boolean {
  return BUSY_PHASES.has(phase);
}

/**
 * Contractual no-project marker. The bridge returns `ERROR: no project` when no
 * project is loaded; the server relays it as `error {message}` (there is NO
 * `list {error}` path). Matched as a case-insensitive substring (kept lowercase).
 */
const NO_PROJECT_MARKER = "no project";

/** Native project unavailable markers from the core. */
const PROJECT_UNAVAILABLE_MARKERS = [
  "native project path not configured",
  "열린 프로젝트가 없습니다",
  "프로젝트가 닫혔습니다",
  "no project is open",
  "the project was closed",
  "native project root",
  "native project unavailable",
];

/** Notice shown when a reconnect cancels an in-flight turn (features/06 line 52). */
const reconnectTurnNotice = () => i18n.t("app.store.reconnectTurnNotice");

/** Create a fresh panel store. */
export function createPanelStore(): PanelStore {
  let logSeq = 0;
  let toolSeq = 0;
  let blockSeq = 0;
  // True when the next answer delta belongs to a NEW message item — set on an
  // item boundary (`item_started` of any non-tool item, or a tool call). codex
  // sends each agent message as a separate thread item; without the boundary
  // its prose would glue onto the previous message with no break.
  let nextTextBlockBreak = false;
  // True once this turn's streamed prose moved into the log at a steer: the
  // final `answer{}` text then is no unstreamed answer to log again.
  let turnTextArchived = false;
  // Steers the turn received while one of its tools still ran: their rows
  // wait until no tool of the turn runs (a native provider can take a steer
  // mid-tool), so a tool card is never archived while it still runs.
  let deferredSteers: SteerItem[] = [];

  // ---- mutable core (selectors are recomputed into the snapshot) ----
  const core = {
    phase: "connecting" as Phase,
    hasProject: false,
    files: [] as FileEntry[],
    project: "",
    compiling: false,
    projectAvailable: true,
    plan: null as PlanState | null,
    ask: null as AskState | null,
    teamTasks: [] as TeamTask[],
    memoryOpen: false,
    memory: null as MemoryViewState | null,
    // The dat-edit wiki ledger snapshot (null until the first `wiki` event /
    // wiki_get). Replaced wholesale by wikiReceived.
    wikiData: null as WikiState | null,
    // Per-turn streaming buffers (reasoning / answer / tools). Reset whenever a
    // new turn starts (chat / plan_feedback / plan_approve / reset).
    turn: emptyTurn(),
    contextUsage: null as ContextUsage | null,
    // RAG warmup gate (server snapshot + broadcasts). "unknown" until the first
    // rag_warmup progress arrives — fail-open (no snapshot = no blocking).
    rag: "unknown" as RagGateState,
    log: [] as LogEntry[],
    predictionSource: undefined as LogEntry | undefined,
    pendingSteers: [] as PendingSteer[],
    lastTurnCancelled: false,
    connected: false,
    // A turn is in flight (chat/plan_feedback/plan_approve sent, no turn-end event
    // yet). Tracked SEPARATELY from `phase` because a transport re-open drives
    // wsConnecting() -> wsOpen(): by the time wsOpen runs, `phase` has already left
    // thinking/plan_review for connecting. The server cancels the thread turn on
    // disconnect/cancel, so wsOpen uses this flag (not the transient phase) to
    // decide whether to emit the re-open notice (features/06 line 52).
    turnInFlight: false,
  };

  let snapshot: PanelState = computeSnapshot();
  const listeners = new Set<Listener>();

  function computeSnapshot(): PanelState {
    const busy = BUSY_PHASES.has(core.phase) || core.compiling;
    // RAG gate: ONLY "loading" blocks (fail-open for unknown/unavailable).
    const canSend =
      core.connected &&
      core.hasProject &&
      core.projectAvailable &&
      !busy &&
      core.rag !== "loading";
    return {
      phase: core.phase,
      hasProject: core.hasProject,
      files: core.files,
      project: core.project,
      compiling: core.compiling,
      projectAvailable: core.projectAvailable,
      plan: core.plan,
      ask: core.ask,
      teamTasks: core.teamTasks,
      memoryOpen: core.memoryOpen,
      memory: core.memory,
      wikiData: core.wikiData,
      turn: core.turn,
      contextUsage: core.contextUsage,
      rag: core.rag,
      log: core.log,
      predictionSource: core.predictionSource,
      pendingSteers: core.pendingSteers,
      lastTurnCancelled: core.lastTurnCancelled,
      connected: core.connected,
      canSend,
    };
  }

  function emit(): void {
    if (core.phase !== "ready" || (core.predictionSource && !core.log.includes(core.predictionSource))) {
      core.predictionSource = undefined;
    }
    snapshot = computeSnapshot();
    for (const listener of listeners) listener(snapshot);
  }

  function pushLog(
    kind: LogKind,
    text: string,
    stage?: ProgressStage,
    tools?: AgentTool[],
    attachments?: ChatAttachment[],
    mentions?: MentionInstance[],
    clientTurnId?: string,
    extra?: Pick<LogEntry, "detail" | "silent">,
  ): void {
    logSeq += 1;
    const entry: LogEntry = { id: logSeq, kind, text };
    if (clientTurnId) entry.clientTurnId = clientTurnId;
    if (stage) entry.stage = stage;
    if (tools) entry.tools = tools;
    if (extra?.detail) entry.detail = extra.detail;
    if (extra?.silent) entry.silent = true;
    if (attachments && attachments.length > 0) entry.attachments = attachments;
    if (mentions && mentions.length > 0) {
      entry.mentions = mentions.map((mention) => ({ ...mention }));
    }
    // Drop oldest beyond the cap (features/06 ## Behaviors).
    const next =
      core.log.length >= MAX_LOG_ENTRIES ? core.log.slice(1) : core.log.slice();
    next.push(entry);
    core.log = next;
  }

  /**
   * Place the rows of steers the turn received: what it streamed so far moves
   * into the log, then each steer becomes a user row there. Waits while a tool
   * of the turn still runs unless `force` (the turn is ending).
   */
  function flushDeferredSteers(force: boolean): void {
    if (deferredSteers.length === 0) return;
    if (!force && core.turn.tools.some((tool) => tool.state === "running")) return;
    const steers = deferredSteers;
    deferredSteers = [];
    if (turnHasStreamedText()) turnTextArchived = true;
    archiveTurnBlocks();
    for (const steer of steers) {
      const pending = core.pendingSteers.find(
        (candidate) => candidate.steerId === steer.steerId,
      );
      pushLog(
        "you",
        pending?.text ?? steer.text,
        undefined,
        undefined,
        pending?.attachments,
        pending?.mentions,
      );
    }
    const applied = new Set(steers.map((steer) => steer.steerId));
    core.pendingSteers = core.pendingSteers.filter(
      (pending) => !applied.has(pending.steerId),
    );
  }

  /**
   * EUD-069 (+ blocks): archive the live turn activity into the log when a
   * turn ends, walking the blocks timeline IN ORDER so the history reads
   * exactly as the live stream did (tools and prose interleaved
   * chronologically — not all tools above all prose). Tools blocks become a
   * compact entry carrying the rows (expandable history); text blocks become
   * prominent agent entries (skipping whitespace-only ones). The buffers clear
   * so stale rows never occupy the live surface into the next phase (the
   * live-E2E layout crush: 14 leftover rows squeezed the plan card to 33px).
   */
  function archiveTurnBlocks(): void {
    for (const block of core.turn.blocks) {
      if (block.type === "tools") {
        const counts = new Map<string, number>();
        for (const t of block.tools) {
          counts.set(t.name, (counts.get(t.name) ?? 0) + 1);
        }
        const parts = [...counts].map(([name, c]) =>
          c > 1 ? `${name}×${c}` : name,
        );
        pushLog(
          "info",
          i18n.t("app.store.toolCallsSummary", {
            count: block.tools.length,
            names: parts.join(", "),
          }),
          undefined,
          block.tools,
        );
      } else if (block.text.trim().length > 0) {
        pushLog("agent", block.text);
      }
    }
    core.turn = {
      ...core.turn,
      tools: [],
      blocks: [],
      answer: "",
      answerStarted: false,
    };
    nextTextBlockBreak = false;
  }

  /**
   * Drop live progress rows (kind "progress") when a turn ends. They are
   * transient in-flight indicators ("codex 실행 중…", "RAG 컨텍스트 검색 중…"),
   * not history — leaving them after the answer reads as a still-running stage.
   * Stages with a meaningful completion log their own ok/warn line instead
   * (e.g. rag_warmup → "RAG 모델 준비 완료"), which this never touches.
   */
  function clearLiveProgress(): void {
    if (core.log.some((entry) => entry.kind === "progress")) {
      core.log = core.log.filter((entry) => entry.kind !== "progress");
    }
  }

  /**
   * True when the blocks timeline carries any non-whitespace streamed prose.
   * Decides whether `answerReceived` archives the streamed blocks as-is or
   * falls back to logging the final `answer{}` text (answer-only turns whose
   * prose was never streamed via deltas).
   */
  function turnHasStreamedText(): boolean {
    return core.turn.blocks.some(
      (block) => block.type === "text" && block.text.trim().length > 0,
    );
  }

  return {
    getState() {
      return snapshot;
    },

    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },

    // ---- connection lifecycle ----
    wsConnecting() {
      core.phase = "connecting";
      core.connected = false;
      emit();
    },

    wsOpen() {
      core.connected = true;
      // A transport re-open cancels any in-flight TURN (the core cancels the
      // thread on disconnect): a re-open mid thinking/plan_review resets the
      // turn WITH a notice, dropping the in-flight plan card. `turnInFlight` survives the
      // intervening wsConnecting() so the notice fires even though `phase` already
      // moved to connecting.
      if (core.turnInFlight) {
        core.turnInFlight = false;
        core.plan = null;
        core.ask = null;
        pushLog("warn", reconnectTurnNotice());
      }
      // A plan awaiting a decision is durable across a transport re-open: keep
      // it under review instead of dropping it. Otherwise land on ready.
      if (core.plan !== null) {
        core.phase = "plan_review";
      } else {
        core.phase = "ready";
      }
      emit();
    },

    wsError() {
      core.phase = "retry";
      core.connected = false;
      emit();
    },

    // ---- inbound server events ----
    applyStatus(msg) {
      // A status response proves the configured native project is readable.
      // Avoid publishing an identical snapshot on each periodic refresh.
      const project = msg.project ?? "";
      const compiling = msg.compiling ?? false;
      if (
        core.projectAvailable &&
        core.project === project &&
        core.compiling === compiling
      ) {
        return;
      }
      core.projectAvailable = true;
      core.project = project;
      core.compiling = compiling;
      emit();
    },

    applyList(msg) {
      if (msg.error !== undefined || msg.files === undefined) {
        // No project open (or list error): clear, gate send off.
        core.hasProject = false;
        core.files = [];
      } else {
        core.hasProject = true;
        core.files = msg.files;
      }
      emit();
    },


    contextUsageReceived(usage) {
      core.contextUsage = usage;
      emit();
    },
    agentEvent(kind, detail, data) {
      // A cancel request marks the turn inactive before app-server's final
      // interrupted-turn events drain. Ignore those trailing deltas/results so
      // stopped work cannot reappear after the UI returns to ready.
      if (!core.turnInFlight) return;
      // Accumulate the streamed agent_event into the per-turn buffers (EUD-065 /
      // decision 06). Raw internal kind identifiers (delta/answer/token_usage/
      // turn_done/item_started/item_completed/event) MUST NEVER reach the log —
      // they drive the Reasoning / Response / Tool surfaces, not a text line.
      switch (kind) {
        case "reasoning":
          core.turn = {
            ...core.turn,
            reasoning: core.turn.reasoning + detail,
          };
          break;
        case "delta": {
          // The first answer delta marks the answer as started (so the Reasoning
          // block collapses); subsequent deltas grow the live answer text. The
          // blocks timeline extends the trailing text block, or opens a new one
          // after an item boundary (new message item) or a tools block.
          const blocks = core.turn.blocks.slice();
          const last = blocks[blocks.length - 1];
          if (last !== undefined && last.type === "text" && !nextTextBlockBreak) {
            blocks[blocks.length - 1] = { ...last, text: last.text + detail };
          } else {
            blockSeq += 1;
            blocks.push({ id: blockSeq, type: "text", text: detail });
          }
          nextTextBlockBreak = false;
          core.turn = {
            ...core.turn,
            answer: core.turn.answer + detail,
            answerStarted: true,
            blocks,
          };
          break;
        }
        case "tool_call": {
          const callId =
            data?.callId !== undefined && data.callId.trim().length > 0
              ? data.callId
              : undefined;
          if (callId === undefined) {
            const name = detail || "tool";
            pushLog(
              "info",
              data?.args
                ? `${i18n.t("app.store.toolCallStart", { name })}\n${data.args}`
                : i18n.t("app.store.toolCallStart", { name }),
            );
            break;
          }
          if (core.turn.tools.some((tool) => tool.callId === callId)) break;
          toolSeq += 1;
          const tool: AgentTool = {
            id: `tool-${toolSeq}`,
            callId,
            name: detail || "tool",
            state: "running",
          };
          if (data?.args) tool.args = data.args;
          const blocks = core.turn.blocks.slice();
          const last = blocks[blocks.length - 1];
          if (last !== undefined && last.type === "tools") {
            blocks[blocks.length - 1] = { ...last, tools: [...last.tools, tool] };
          } else {
            blockSeq += 1;
            blocks.push({ id: blockSeq, type: "tools", tools: [tool] });
          }
          // Prose after a tool call belongs to a NEW message item.
          nextTextBlockBreak = true;
          core.turn = { ...core.turn, tools: [...core.turn.tools, tool], blocks };
          break;
        }
        case "tool_result": {
          const failed =
            data?.status !== undefined && data.status !== "completed";
          const callId =
            data?.callId !== undefined && data.callId.trim().length > 0
              ? data.callId
              : undefined;
          const flip = (tool: AgentTool): AgentTool => ({
            ...tool,
            state: failed ? "failed" : "done",
            ...(data?.result ? { detail: data.result } : {}),
          });
          const matchingIndex =
            callId === undefined
              ? -1
              : core.turn.tools.findIndex(
                  (tool) =>
                    tool.callId === callId && tool.state === "running",
                );
          if (
            matchingIndex < 0 &&
            callId !== undefined &&
            core.turn.tools.some((tool) => tool.callId === callId)
          ) {
            break;
          }
          if (matchingIndex < 0) {
            toolSeq += 1;
            const terminal: AgentTool = {
              id: `tool-${toolSeq}`,
              ...(callId !== undefined ? { callId } : {}),
              name: detail || "tool",
              state: failed ? "failed" : "done",
              ...(data?.result ? { detail: data.result } : {}),
            };
            const blocks = core.turn.blocks.slice();
            const last = blocks[blocks.length - 1];
            if (last !== undefined && last.type === "tools") {
              blocks[blocks.length - 1] = {
                ...last,
                tools: [...last.tools, terminal],
              };
            } else {
              blockSeq += 1;
              blocks.push({ id: blockSeq, type: "tools", tools: [terminal] });
            }
            core.turn = {
              ...core.turn,
              tools: [...core.turn.tools, terminal],
              blocks,
            };
            break;
          }
          const tools = core.turn.tools.slice();
          const matchingTool = tools[matchingIndex];
          tools[matchingIndex] = flip(matchingTool);
          const blocks = core.turn.blocks.slice();
          let flipped = false;
          for (let b = blocks.length - 1; b >= 0 && !flipped; b -= 1) {
            const block = blocks[b];
            if (block.type !== "tools") continue;
            for (let i = block.tools.length - 1; i >= 0; i -= 1) {
              if (block.tools[i].id === matchingTool.id) {
                const blockTools = block.tools.slice();
                blockTools[i] = flip(blockTools[i]);
                blocks[b] = { ...block, tools: blockTools };
                flipped = true;
                break;
              }
            }
          }
          core.turn = { ...core.turn, tools, blocks };
          break;
        }
        case "item_started":
          // A new thread item begins (codex items are sequential): any answer
          // delta that follows belongs to a different message item, so the next
          // text starts its own block. No user-facing text (no log leak).
          nextTextBlockBreak = true;
          break;
        default:
          // thinking / answer / token_usage / turn_done / item_completed /
          // event and any other kind: no user-facing text. Swallow (no log leak).
          break;
      }
      // A steer received mid-tool takes its place once the tool finished.
      if (kind === "tool_result") flushDeferredSteers(false);
      emit();
    },

    answerReceived(text, buildWarning, buildSummary) {
      // answer-only turn (no edits): thinking --> ready. The store archives the
      // turn itself, walking the blocks IN ORDER (tools/prose interleaved as
      // streamed). When prose streamed via deltas, the blocks ARE the answer
      // (the final answer{} text is the same deltas concatenated) — logging
      // `text` again would duplicate it; with no streamed prose (answer-only
      // turn without deltas) the final text is logged as the single bubble.
      clearLiveProgress();
      flushDeferredSteers(true);
      const streamed = turnHasStreamedText() || turnTextArchived;
      turnTextArchived = false;
      archiveTurnBlocks();
      if (!streamed && typeof text === "string" && text.trim().length > 0) {
        pushLog("agent", text);
      }
      if (streamed && buildWarning) pushLog("warn", buildWarning);
      const last = core.log.at(-1);
      core.predictionSource = last?.kind === "agent" && last.text.trim() ? last : undefined;
      if (streamed && buildSummary) pushLog("info", buildSummary);
      core.turnInFlight = false;
      core.phase = "ready";
      core.ask = null;
      emit();
    },

    askReceived(requestId, questions, waitSeconds, kind) {
      if (core.ask?.requestId === requestId) return;
      core.turnInFlight = true;
      core.phase = "thinking";
      core.ask = {
        requestId,
        questions,
        submitting: false,
        ...(kind === undefined || kind === "question" ? {} : { kind }),
        ...(waitSeconds === undefined
          ? {}
          : { waitSeconds, receivedAt: Date.now() }),
      };
      emit();
    },

    askDraftChanged(requestId, draft) {
      if (core.ask?.requestId !== requestId) return;
      core.ask = { ...core.ask, draft };
      emit();
    },

    askExpired(requestId) {
      if (core.ask?.requestId !== requestId) return;
      const waited = core.ask.waitSeconds;
      const kind = core.ask.kind;
      core.ask = null;
      pushLog(
        "info",
        kind === "browser_confirm"
          ? i18n.t("app.store.browserConfirmExpired")
          : kind === "instruction_write"
          ? i18n.t("app.store.instructionWriteExpired")
          : kind === "mapvault_confirm"
          ? i18n.t("app.store.mapvaultConfirmExpired")
          : waited === undefined
          ? i18n.t("app.store.askExpired")
          : i18n.t("app.store.askExpiredWaited", { waited }),
      );
      emit();
    },

    askSubmitStarted() {
      if (core.ask === null) return;
      core.ask = { ...core.ask, submitting: true };
      emit();
    },

    askSubmitFailed() {
      if (core.ask === null) return;
      core.ask = { ...core.ask, submitting: false };
      emit();
    },

    askAnswered() {
      core.ask = null;
      emit();
    },

    planReceived(markdown, revision) {
      // propose_plan ENDS the codex turn (the turn is no longer in flight); the
      // panel now awaits feedback/approve. thinking --> plan_review; a higher
      // revision REPLACES the active card.
      // EUD-069 + F2: archive the turn blocks in stream order (tools + prose).
      clearLiveProgress();
      flushDeferredSteers(true);
      archiveTurnBlocks();
      core.turnInFlight = false;
      core.plan = { markdown, revision };
      core.phase = "plan_review";
      core.ask = null;
      emit();
    },

    gitCommitted({ external, turn, warning }) {
      // An external commit is the one the user did not ask for — the app found
      // edits made outside it and recorded them before the turn ran — so it gets
      // a visible row. The turn's own commit is bookkeeping: a muted row, and
      // silent so it never pops a toast on every single turn.
      if (external) {
        pushLog(
          "ok",
          i18n.t("app.store.externalCommit", {
            count: external.files,
            subject: external.subject,
          }),
        );
      }
      if (turn) {
        pushLog(
          "info",
          i18n.t("app.store.turnCommit", {
            subject: turn.subject,
            count: turn.files,
          }),
          undefined,
          undefined,
          undefined,
          undefined,
          undefined,
          { silent: true },
        );
      }
      if (warning) pushLog("warn", warning);
      emit();
    },

    errorReceived(message) {
      // A turn error returns the flow to ready (thinking/plan_review --> ready).
      // EUD-069 + F2: archive the turn blocks in stream order (tools + prose).
      clearLiveProgress();
      flushDeferredSteers(true);
      archiveTurnBlocks();
      core.ask = null;
      core.turnInFlight = false;
      core.phase = "ready";
      core.plan = null;
      // No-project signal: the server has NO list{error} path — the bridge's
      // "ERROR: no project" surfaces as an error{message}. Treat the contractual
      // literal as the project-closed signal so the placeholder + send gating
      // engage. Case-insensitive substring.
      if (
        typeof message === "string" &&
        message.toLowerCase().includes(NO_PROJECT_MARKER)
      ) {
        core.hasProject = false;
        core.files = [];
      }
      if (
        typeof message === "string" &&
        PROJECT_UNAVAILABLE_MARKERS.some((marker) =>
          message.toLowerCase().includes(marker),
        )
      ) {
        core.projectAvailable = false;
      }
      emit();
    },

    progressReceived(_stage) {
      // v2 has no progress-driven phase (no waiting/applying). Progress is logged
      // by the App layer via the labeller; this hook is kept for symmetry + future
      // use and intentionally does not change phase.
      emit();
    },

    ragWarmupChanged(state) {
      core.rag = state;
      emit();
    },

    projectAvailabilityChanged(available) {
      core.projectAvailable = available;
      emit();
    },

    memoryReceived(project, files) {
      core.memory = {
        project,
        files,
        activeTab:
          core.memory?.activeTab && MEMORY_FILE_ORDER.includes(core.memory.activeTab)
            ? core.memory.activeTab
            : "resources",
        drafts: {},
        dirty: cleanMemoryDirty(),
      };
      emit();
    },

    memorySaved(file) {
      if (core.memory === null) {
        emit();
        return;
      }
      const draft = core.memory.drafts[file];
      const files =
        draft === undefined
          ? core.memory.files
          : { ...core.memory.files, [file]: draft };
      const drafts = { ...core.memory.drafts };
      delete drafts[file];
      core.memory = {
        ...core.memory,
        files,
        drafts,
        dirty: { ...core.memory.dirty, [file]: false },
      };
      emit();
    },

    wikiReceived(version, entries) {
      core.wikiData = { version, entries };
      emit();
    },

    // ---- user intents ----
    chatSent() {
      // ready --> thinking. Starting a new turn clears the prior plan card and
      // the per-turn streaming buffers.
      turnTextArchived = false;
      deferredSteers = [];
      core.lastTurnCancelled = false;
      core.turnInFlight = true;
      core.plan = null;
      core.ask = null;
      core.turn = emptyTurn();
      nextTextBlockBreak = false;
      core.phase = "thinking";
      emit();
    },

    teamTaskReceived(task) {
      const index = core.teamTasks.findIndex((existing) => existing.id === task.id);
      const next = core.teamTasks.slice();
      if (index >= 0) next[index] = task;
      else next.push(task);
      core.teamTasks = next;
      emit();
    },

    setTeamTasks(tasks) {
      core.teamTasks = tasks.slice();
      emit();
    },

    planFeedbackSent() {
      core.lastTurnCancelled = false;
      // plan_review --> thinking (iterate; next plan{revision+1} replaces card).
      // A new turn — reset the per-turn streaming buffers.
      core.turnInFlight = true;
      core.turn = emptyTurn();
      core.ask = null;
      nextTextBlockBreak = false;
      core.phase = "thinking";
      emit();
    },

    planApproveSent() {
      core.lastTurnCancelled = false;
      // plan_review --> thinking (apply the approved plan). A new turn — reset the
      // per-turn streaming buffers.
      core.turnInFlight = true;
      core.turn = emptyTurn();
      core.ask = null;
      nextTextBlockBreak = false;
      core.phase = "thinking";
      emit();
    },

    cancelSent() {
      clearLiveProgress();
      flushDeferredSteers(true);
      core.ask = null;
      core.turnInFlight = false;
      core.lastTurnCancelled = true;
      archiveTurnBlocks();
      pushLog("info", i18n.t("app.store.turnCancelled"));
      core.phase = "ready";
      core.plan = null;
      emit();
    },

    rewindTo(logEntryId) {
      const index = core.log.findIndex(
        (entry) => entry.id === logEntryId && entry.kind === "you",
      );
      if (index < 0) return null;

      const entry = core.log[index];
      core.log = core.log.slice(0, index);
      core.pendingSteers = [];
      core.turnInFlight = false;
      core.plan = null;
      core.turn = emptyTurn();
      core.contextUsage = null;
      nextTextBlockBreak = false;
      core.phase = "ready";
      emit();
      return entry;
    },


    memoryOpened() {
      core.memoryOpen = true;
      emit();
    },

    memoryClosed() {
      core.memoryOpen = false;
      emit();
    },

    memoryTabSelected(file) {
      if (core.memory !== null) {
        core.memory = { ...core.memory, activeTab: file };
      }
      emit();
    },

    memoryEdited(file, content) {
      if (core.memory === null) {
        emit();
        return;
      }
      core.memory = {
        ...core.memory,
        drafts: { ...core.memory.drafts, [file]: content },
        dirty: {
          ...core.memory.dirty,
          [file]: content !== core.memory.files[file],
        },
      };
      emit();
    },

    memorySaveSent(_file) {
      emit();
    },

    // ---- mid-turn steering ----
    steerSent(steer) {
      core.pendingSteers = [
        ...core.pendingSteers.filter((pending) => pending.steerId !== steer.steerId),
        {
          ...steer,
          attachments: [...steer.attachments],
          mentions: steer.mentions.map((mention) => ({ ...mention })),
        },
      ];
      emit();
    },

    steerApplied(steers) {
      if (steers.length === 0) return;
      deferredSteers = [...deferredSteers, ...steers];
      flushDeferredSteers(false);
      emit();
    },

    steerTurnStarted(steers, clientTurnId) {
      for (const steer of steers) {
        const pending = core.pendingSteers.find(
          (candidate) => candidate.steerId === steer.steerId,
        );
        pushLog(
          "you",
          pending?.text ?? steer.text,
          undefined,
          undefined,
          pending?.attachments,
          pending?.mentions,
          clientTurnId,
        );
      }
      const started = new Set(steers.map((steer) => steer.steerId));
      core.pendingSteers = core.pendingSteers.filter(
        (pending) => !started.has(pending.steerId),
      );
      // ready --> thinking, as chatSent: the engine started this turn itself.
      turnTextArchived = false;
      deferredSteers = [];
      core.lastTurnCancelled = false;
      core.turnInFlight = true;
      core.plan = null;
      core.ask = null;
      core.turn = emptyTurn();
      nextTextBlockBreak = false;
      core.phase = "thinking";
      emit();
    },

    steerTaken(steerIds) {
      const ids = new Set(steerIds);
      const taken = core.pendingSteers.filter((pending) => ids.has(pending.steerId));
      if (taken.length === 0) return [];
      core.pendingSteers = core.pendingSteers.filter(
        (pending) => !ids.has(pending.steerId),
      );
      emit();
      return taken;
    },

    // ---- logging ----
    log(kind, text, stage, attachments, mentions, clientTurnId) {
      pushLog(kind, text, stage, undefined, attachments, mentions, clientTurnId);
      emit();
    },

    hydrate(panelLog) {
      // Rebuild durable conversation rows only. Legacy records may contain
      // transient progress rows from an interrupted panel; dropping them prevents
      // a restored session from rendering a provider spinner with no live turn.
      const restored: LogEntry[] = [];
      for (const entry of panelLog.log) {
        if (entry.kind === "progress") continue;
        const next: LogEntry = {
          id: entry.id,
          kind: entry.kind as LogKind,
          text: entry.text,
        };
        if (entry.clientTurnId) next.clientTurnId = entry.clientTurnId;
        if (entry.stage) next.stage = entry.stage;
        if (entry.tools) {
          next.tools = entry.tools.map((tool) => {
            const t: AgentTool = {
              id: tool.id,
              name: tool.name,
              state: tool.state as AgentTool["state"],
            };
            if (tool.args !== undefined) t.args = tool.args;
            if (tool.detail !== undefined) t.detail = tool.detail;
            return t;
          });
        }
        if (entry.attachments) {
          next.attachments = entry.attachments.map((attachment) => ({
            id: attachment.id,
            name: attachment.name,
            mime: attachment.mime,
            kind: attachment.kind,
            size: attachment.size,
            ...(attachment.sketchNote ? { sketchNote: attachment.sketchNote } : {}),
            ...(attachment.kind === "image" &&
            attachment.previewUrl?.startsWith("data:image/") === true
              ? { previewUrl: attachment.previewUrl }
              : {}),
          }));
        }
        if (entry.mentions) {
          next.mentions = entry.mentions.map((mention) => ({ ...mention }));
        }
        if (entry.detail) next.detail = entry.detail;
        restored.push(next);
      }
      // Cap to the same MAX_LOG_ENTRIES bound the live log obeys (keep the tail).
      core.log =
        restored.length > MAX_LOG_ENTRIES
          ? restored.slice(restored.length - MAX_LOG_ENTRIES)
          : restored;

      // Advance the closure-private id counters PAST every restored id so the
      // next pushLog/tool_call/delta never reuses a key React already rendered.
      // logSeq: honor the saved high-water mark AND the max entry id (defensive
      // against a stale logSeq); toolSeq: max numeric suffix of any "tool-N" id;
      // blockSeq: past the restored tools-blocks so a hydrate-then-stream turn
      // cannot collide (restored entries live in the log, not turn.blocks, but
      // the contract advances it for safety).
      let maxLogId = panelLog.logSeq ?? 0;
      let maxTool = 0;
      let restoredToolBlocks = 0;
      for (const entry of restored) {
        if (entry.id > maxLogId) maxLogId = entry.id;
        if (entry.tools) {
          restoredToolBlocks += 1;
          for (const tool of entry.tools) {
            const m = /^tool-(\d+)$/.exec(tool.id);
            if (m) {
              const n = Number(m[1]);
              if (n > maxTool) maxTool = n;
            }
          }
        }
      }
      if (maxLogId > logSeq) logSeq = maxLogId;
      if (maxTool > toolSeq) toolSeq = maxTool;
      blockSeq += restoredToolBlocks;

      // Transient state (turn/plan/wiki + connection
      // flags) is deliberately untouched — it re-arrives from the core; phase
      // stays connecting (the connect flow drives it onward).
      emit();
      return maxLogId;
    },
  };
}
