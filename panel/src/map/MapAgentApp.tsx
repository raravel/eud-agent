import i18n from "@/lib/i18n";
import { withSketchNotes } from "@/sketch/model";
import { openSketch } from "@/sketch/SketchButton";
import { useTranslation } from "react-i18next";
import {
  startTransition,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { invoke } from "@/lib/transport";
import { PhysicalPosition, PhysicalSize } from "@tauri-apps/api/dpi";
import type { UnlistenFn } from "@tauri-apps/api/event";
import { listenToCurrentWindow as listen } from "@/lib/windowEvents";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Box, Layers3, LocateFixed, RefreshCw, X } from "lucide-react";

import type {
  AgentEventData,
  PendingSteer,
  TurnState,
} from "@/state/store";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import type {
  AskAnswer,
  AskQuestion,
  BackendSessionActivity,
  SessionMeta,
} from "@/lib/protocol";
import { discardAttachment, isAudioPath, stageAttachment, stageOriginalAttachment } from "@/lib/attachments";
import { createProjectFileSource } from "@/lib/projectFiles";
import {
  attentionNotify,
  compactSession,
  isAgentTurnEndTransition,
  providerCatalog,
  providerStatusList,
  sessionModelSettingsGet,
  sessionModelSettingsSave,
  workspaceList,
  workspaceReadBytes,
  type ChatAttachment,
  type ContextUsage,
  type ReasoningSelection,
  type SessionModelSettings,
} from "@/lib/ipc";
import { createMapEventSubscriptions } from "./mapEventSubscriptions";
import {
  archiveMapTurn,
  steerRowsPlaceable,
  conversationFromSession,
  createMapTurn,
  createMapTurnCursor,
  panelLogFromConversation,
  reduceMapTurnEvent,
  type MapTurnCursor,
} from "./mapConversation";
import { MapAgentPanel, type MapConversationEntry } from "./MapAgentPanel";
import type { MapPromptDraft } from "./MapPromptInput";
import { MapCanvas } from "./MapCanvas";
import { MapMinimap } from "./MapMinimap";
import { MapPalette } from "./MapPalette";
import { MapToolbar } from "./MapToolbar";
import { MapWorkbench } from "./MapWorkbench";
import { MapPropertiesDialog } from "./MapPropertiesDialog";
import { MapSessionHistoryDialog } from "./MapSessionHistoryDialog";
import { SelectionToolbar } from "./SelectionToolbar";
import { ImagePlacementControls } from "./ImagePlacementControls";
import { StampPlacementControls } from "./StampPlacementControls";
import { CandidateControls } from "./CandidateControls";
import { buildSelectionMask, cellsToRows, rowsToCells } from "./selectionMask";
import {
  runAdoptionEntries,
  runAlreadyAdopted,
  runHasTerminalEvent,
  stampRunRequestId,
} from "./mapRunAdoption";
import {
  initialImagePlacement,
  sameImagePlacement,
} from "./imagePlacement";
import type { TileViewport } from "./canvasTransform";
import type { SpatialObject } from "./spatialIndex";
import { currentMapProjectKey, isOtherProjectEvent, readProjectState, writeProjectState } from "./mapStorage";
import {
  mapAgentImportOpen,
  mapImportStampDelete,
  mapImportStampList,
  type ImportedStampView,
} from "./importProtocol";
import {
  applyUndo,
  candidateMapRenderSource,
  candidateApply,
  candidateDiscard,
  candidateRevert,
  deleteSelection,
  mapBootstrap,
  mapSessionCreate,
  mapSessionDelete,
  mapConversationReset,
  mapConversationRewind,
  mapSessionList,
  mapSessionLoad,
  mapSessionRename,
  mapCancel,
  mapChat,
  mapDiffDetails,
  mapRunSnapshot,
  mapImageConfirm,
  mapImageCancel,
  mapImagePreview,
  mapStampConfirm,
  mapStampPreview,
  mapObjects,
  mapSourceState,
  mapCandidateState,
  MAP_SELECTION_PALETTE_EVENT,
  saveMapProperties,
  saveSelection,
  type CandidateStateView,
  type MapBootstrapResponse,
  type MapContextSnapshot,
  type MapDiffDetails,
  type MapLayer,
  type MapImageConversionReport,
  type MapImagePlacement,
  type MapMentionSnapshot,
  type MapLocation,
  type MapObjectItem,
  type MapPropertiesRequest,
  type MapRunEvent,
  type MapRunStartedPayload,
  type MapRunTranscript,
  type MapView,
  type MapStampSourceRef,
  type MapSourceProbe,
  type MentionChip,
  type MentionQualifiers,
  type PaletteEntry,
  type PaletteKind,
  type StampCollisionPolicy,
  type StampDestination,
  type StampLayerCounts,
  type StampPlacementReport,
  type SavedSelection,
  type SelectionOperation,
  type SelectionRole,
  type SelectionShape,
  mapChatSteer,
} from "./mapProtocol";

/** A message sent to the running Map request, with its map mentions. */
interface MapPendingSteer extends PendingSteer {
  mapMentions: MapMentionSnapshot[];
}

export {
  archiveMapTurn,
  conversationFromSession,
  createMapTurn,
  createMapTurnCursor,
  panelLogFromConversation,
  reduceMapTurnEvent,
  type MapTurnCursor,
};

const allLayers: MapLayer[] = [
  "terrain",
  "doodads",
  "sprites",
  "units",
  "buildings",
  "locations",
];
function stampLayerCountTotal(counts: StampLayerCounts): number {
  return counts.units + counts.buildings + counts.doodads + counts.sprites + counts.locations;
}


interface AskState {
  requestId: string;
  questions: AskQuestion[];
  submitting: boolean;
  waitSeconds?: number;
  receivedAt?: number;
}

interface DirectImagePlacement {
  attachment: ChatAttachment;
  sourceBitmap: ImageBitmap;
  resultBitmap: ImageBitmap | null;
  sourceDimensions: { width: number; height: number };
  placement: MapImagePlacement;
  previewMode: "original" | "result";
  report?: MapImageConversionReport;
  previewPlacement?: MapImagePlacement;
  previewRevisionKey?: string;
  requestedSequence: number;
  acceptedSequence: number;
  previewLoading: boolean;
  confirming: boolean;
  error?: string;
}
interface DirectStampPlacement {
  selection: SavedSelection;
  source: MapStampSourceRef;
  destination: StampDestination;
  report?: StampPlacementReport;
  requestedSequence: number;
  acceptedSequence: number;
  previewLoading: boolean;
  confirming: boolean;
  error?: string;
}


export function imagePlacementPreviewIsFresh(
  placement: Pick<
    DirectImagePlacement,
    | "placement"
    | "previewPlacement"
    | "previewRevisionKey"
    | "requestedSequence"
    | "acceptedSequence"
  >,
  revisionKey: string,
): boolean {
  return (
    placement.previewPlacement !== undefined &&
    sameImagePlacement(placement.placement, placement.previewPlacement) &&
    placement.previewRevisionKey === revisionKey &&
    placement.requestedSequence === placement.acceptedSequence
  );
}

export function imagePlacementPreviewResponseIsCurrent(
  responseSequence: number,
  latestSequence: number,
  responsePlacement: MapImagePlacement,
  currentPlacement: MapImagePlacement,
  responseRevisionKey: string,
  currentRevisionKey: string,
): boolean {
  return (
    responseSequence === latestSequence &&
    sameImagePlacement(responsePlacement, currentPlacement) &&
    responseRevisionKey === currentRevisionKey
  );
}

interface PendingAskSnapshot extends AskState {
  sessionId: string;
  candidateRevision?: string;
}

interface PersistedSurfaceState {
  view?: MapView;
  layers?: MapLayer[];
  interactionMode?: "select" | "inspect" | "pan";
  /** Saved selections keep their translucent fill (default) or show outlines only. */
  selectionFill?: boolean;
}

function loadSurfaceState(): PersistedSurfaceState {
  try {
    return JSON.parse(
      readProjectState("map-agent.surface", currentMapProjectKey()) ?? "{}",
    ) as PersistedSurfaceState;
  } catch {
    return {};
  }
}
interface WindowGeometry {
  width?: number;
  height?: number;
  x?: number;
  y?: number;
}

function loadWindowGeometry(): WindowGeometry {
  try {
    return JSON.parse(
      readProjectState("map-agent.window", currentMapProjectKey()) ?? "{}",
    ) as WindowGeometry;
  } catch {
    return {};
  }
}

export function mapSourceChanged(
  current: MapBootstrapResponse,
  next: MapBootstrapResponse,
): boolean {
  return (
    current.context.revision.projectId !== next.context.revision.projectId ||
    current.context.revision.sourcePath !== next.context.revision.sourcePath
  );
}

function sourceProbeFromContext(context: MapContextSnapshot): MapSourceProbe {
  return {
    projectId: context.revision.projectId,
    sourcePath: context.revision.sourcePath,
    mtimeNs: context.revision.mtimeNs,
    fileSize: context.sourceFileSize,
  };
}

function sameSourceProbe(left: MapSourceProbe, right: MapSourceProbe): boolean {
  return (
    left.projectId === right.projectId &&
    left.sourcePath === right.sourcePath &&
    left.mtimeNs === right.mtimeNs &&
    left.fileSize === right.fileSize
  );
}

export function mapSourceProbeChanged(
  context: MapContextSnapshot,
  current: MapSourceProbe,
): boolean {
  return !sameSourceProbe(sourceProbeFromContext(context), current);
}
function alphabeticLabel(index: number): string {
  let value = "";
  for (let remaining = index + 1; remaining > 0; remaining = Math.floor((remaining - 1) / 26)) {
    value = String.fromCharCode(65 + ((remaining - 1) % 26)) + value;
  }
  return i18n.t("map.areaLabel", { value });
}
export function nextSelectionLabel(
  selections: Array<Pick<SavedSelection, "label">>,
): string {
  const labels = new Set(selections.map((selection) => selection.label));
  for (let index = 0; ; index += 1) {
    const candidate = alphabeticLabel(index);
    if (!labels.has(candidate)) return candidate;
  }
}



async function loadAllObjects(
  sessionId: string,
  draft?: Pick<LiveDraftPreview, "requestId" | "generation">,
): Promise<MapObjectItem[]> {
  const layers = ["units", "buildings", "doodads", "sprites", "locations"];
  const pages = await Promise.all(
    layers.map(async (layer) => {
      const items: MapObjectItem[] = [];
      let offset = 0;
      while (true) {
        const page = await mapObjects({
          sessionId,
          layer,
          offset,
          limit: 500,
          ...(draft
            ? {
                view: "draft" as const,
                requestId: draft.requestId,
                draftGeneration: draft.generation,
              }
            : {}),
        });
        items.push(...page.items);
        offset += page.items.length;
        if (offset >= page.total || page.items.length === 0) break;
      }
      return items;
    }),
  );
  return pages.flat();
}

/**
 * Re-evaluate tray chips against the candidate. A chip whose saved selection no
 * longer exists has nothing left to point at, so it is dropped instead of kept
 * as a stale chip the user would have to remove by hand; a chip whose target
 * still exists but changed stays as a stale chip.
 */
export function staleMentions(chips: MentionChip[], candidate: CandidateStateView): MentionChip[] {
  return chips.flatMap((chip) => {
    let stale = false;
    const mention = chip.mention;
    if (mention.kind === "region") {
      const selection = candidate.selections.find(
        (item) => item.id === mention.selectionId,
      );
      if (!selection) return [];
      stale =
        selection.snapshotHash !== mention.snapshotHash ||
        selection.sourceRevision !== candidate.revisionKey;
      return {
        ...chip,
        stale,
        mention: stale
          ? mention
          : { ...mention, sourceRevision: selection.sourceRevision },
      };
    } else if (mention.kind === "stamp") {
      const selection = candidate.selections.find(
        (item) => item.id === mention.selectionId,
      );
      if (!selection) return [];
      return {
        ...chip,
        stale: false,
        mention: { ...mention, snapshotHash: selection.snapshotHash },
      };
    } else if (mention.kind === "object") {
      stale =
        mention.objectRef.revisionKey !== candidate.revisionKey ||
        mention.objectRef.baselineHash !== candidate.baseline.fileSha256;
    } else if (mention.kind === "location") {
      stale =
        mention.revisionKey !== candidate.revisionKey ||
        mention.baselineHash !== candidate.baseline.fileSha256;
    }
    return { ...chip, stale };
  });
}

export function staleImportedMentions(
  chips: MentionChip[],
  imported: ImportedStampView[],
): MentionChip[] {
  return chips.flatMap((chip) => {
    const mention = chip.mention;
    if (mention.kind !== "importedStamp") return chip;
    const stamp = imported.find((entry) => entry.id === mention.importId);
    if (!stamp) return [];
    return {
      ...chip,
      stale:
        stamp.snapshotHash !== mention.snapshotHash ||
        !stamp.available ||
        !stamp.compatible,
    };
  });
}

/**
 * Rebuild tray chips from the mention snapshots a persisted "you" row kept, so
 * an edited message returns with the mentions it was sent with. Labels follow
 * the live chip builders when the referenced item still exists and fall back
 * to the snapshot's own identity; `staleMentions`/`staleImportedMentions`
 * decide afterwards whether each chip still matches the candidate.
 */
export function restoreMentionChips(
  snapshots: readonly MapMentionSnapshot[],
  context: {
    selections: readonly SavedSelection[];
    locations: readonly MapLocation[];
    imported: readonly ImportedStampView[];
  },
): MentionChip[] {
  return snapshots.map((mention) => {
    let label: string;
    switch (mention.kind) {
      case "region": {
        const selection = context.selections.find(
          (item) => item.id === mention.selectionId,
        );
        label = selection
          ? `${selection.role}:${selection.label}`
          : `region:${mention.selectionId.slice(0, 8)}`;
        break;
      }
      case "stamp": {
        const selection = context.selections.find(
          (item) => item.id === mention.selectionId,
        );
        label = `stamp:${selection?.label ?? mention.selectionId.slice(0, 8)}`;
        break;
      }
      case "importedStamp": {
        const stamp = context.imported.find((item) => item.id === mention.importId);
        label = `imported:${stamp?.label ?? mention.importId.slice(0, 8)}`;
        break;
      }
      case "object":
        label = `instance:${mention.objectRef.kind} #${mention.objectRef.ordinal}`;
        break;
      case "palette":
        label =
          mention.entry.kind === "newLocation"
            ? i18n.t("map.newLocationChip")
            : `type:${mention.entry.kind} #${mention.entry.entryId}`;
        break;
      case "location": {
        const location = context.locations.find(
          (item) => item.id === mention.locationId,
        );
        label = location
          ? `location:#${location.id} ${location.name}`
          : `location:#${mention.locationId}`;
        break;
      }
    }
    return { id: crypto.randomUUID(), label, mention: { ...mention } };
  });
}

function importedSelection(stamp: ImportedStampView): SavedSelection {
  return {
    id: stamp.id,
    label: stamp.label,
    sourceRevision: `imported:${stamp.snapshotHash}`,
    role: "reference",
    layers: stamp.layers,
    bounds: stamp.bounds,
    selectedCells: stamp.selectedCells,
    rows: stamp.rows,
    snapshotHash: stamp.snapshotHash,
  };
}

export interface LiveDraftPreview {
  requestId: string;
  candidateRevision: string;
  generation: number;
}

interface LiveDraftEvent {
  kind: string;
  detail: string;
  status?: string;
  requestId?: string;
  candidateRevision?: string;
}
const LIVE_DRAFT_MUTATION_TOOLS: Record<string, true> = {
  map_draft_patch: true,
  map_image_place: true,
  map_stamp_place: true,
  map_draft_reset: true,
};

export function advanceLiveDraftPreview(
  current: LiveDraftPreview | null,
  event: LiveDraftEvent,
): LiveDraftPreview | null {
  if (
    event.kind !== "tool_result" ||
    event.status !== "completed" ||
    !Object.prototype.hasOwnProperty.call(LIVE_DRAFT_MUTATION_TOOLS, event.detail) ||
    !event.requestId ||
    !event.candidateRevision
  ) {
    return current;
  }
  return {
    requestId: event.requestId,
    candidateRevision: event.candidateRevision,
    generation:
      current?.requestId === event.requestId &&
      current.candidateRevision === event.candidateRevision
        ? current.generation + 1
        : 1,
  };
}

export default function MapAgentApp() {
  const { t } = useTranslation();
  const persisted = useMemo(loadSurfaceState, []);
  const projectFiles = useMemo(() => {
    const source = createProjectFileSource(workspaceList, workspaceReadBytes);
    // The Map prompt takes images and text only, like its file picker.
    return {
      search: async (query: string) =>
        (await source.search(query)).filter((file) => !isAudioPath(file.path)),
      read: source.read,
    };
  }, []);
  const [bootstrap, setBootstrap] = useState<MapBootstrapResponse | null>(null);
  const [candidate, setCandidate] = useState<CandidateStateView | null>(null);
  const [draftObjects, setDraftObjects] = useState<MapObjectItem[]>([]);
  const [objects, setObjects] = useState<MapObjectItem[]>([]);
  const [diffDetails, setDiffDetails] = useState<MapDiffDetails>({
    terrainRows: [],
    markers: [],
  });
  const [importedEntries, setImportedEntries] = useState<ImportedStampView[]>([]);
  const [error, setError] = useState("");
  const [conversationResumeError, setConversationResumeError] = useState<string | null>(null);
  const [conversationResetBusy, setConversationResetBusy] = useState(false);
  // Message edit flow: the core must finish the rewind before the prompt
  // unlocks. `editDraft` is applied by MapPromptInput once per object.
  const [editDraft, setEditDraft] = useState<MapPromptDraft | null>(null);
  const [messageActionBusy, setMessageActionBusy] = useState(false);
  const messageActionBusyRef = useRef(false);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [sessionHistoryOpen, setSessionHistoryOpen] = useState(false);
  const [propertiesOpen, setPropertiesOpen] = useState(false);
  const [sessionHistoryLoading, setSessionHistoryLoading] = useState(false);
  const [sessionActionBusy, setSessionActionBusy] = useState(false);
  const [mapSessions, setMapSessions] = useState<SessionMeta[]>([]);
  const [modelSettings, setModelSettings] =
    useState<SessionModelSettings | null>(null);
  const [modelSettingsBusy, setModelSettingsBusy] = useState(false);
  const [readyModels, setReadyModels] = useState<SessionModelSettings["models"]>([]);
  const [contextUsage, setContextUsage] = useState<ContextUsage | null>(null);
  const [view, setView] = useState<MapView>(persisted.view ?? "candidate");
  const [layers, setLayers] = useState<MapLayer[]>(persisted.layers ?? allLayers);
  const [selectionFill, setSelectionFill] = useState(persisted.selectionFill ?? true);
  const [interactionMode, setInteractionMode] = useState<"select" | "inspect" | "pan">(
    persisted.interactionMode ?? "select",
  );
  const [activeCells, setActiveCells] = useState(new Set<string>());
  const [selectionShape, setSelectionShape] = useState<SelectionShape>("rectangle");
  const [selectionOperation, setSelectionOperation] = useState<SelectionOperation>("replace");
  const [selectionRole, setSelectionRole] = useState<SelectionRole>("target");
  const [selectionLayers, setSelectionLayers] = useState<MapLayer[]>(allLayers);
  const [selectionLabel, setSelectionLabel] = useState(() => alphabeticLabel(0));
  const [cursor, setCursor] = useState<{ x: number; y: number } | null>(null);
  const [zoom, setZoom] = useState(0.25);
  const [selectedObject, setSelectedObject] = useState<SpatialObject | null>(null);
  const [highlightedObjectId, setHighlightedObjectId] = useState<string>();
  const [highlightedSelectionId, setHighlightedSelectionId] = useState<string>();
  const [focusTarget, setFocusTarget] = useState<{
    bounds?: SavedSelection["bounds"];
    objectId?: string;
    sequence: number;
  }>();
  const [selectionAnchor, setSelectionAnchor] = useState<{ x: number; y: number } | null>(null);
  const [mapViewport, setMapViewport] = useState<TileViewport | null>(null);
  const [viewportTarget, setViewportTarget] = useState<{
    x: number;
    y: number;
    sequence: number;
  }>();
  const [mentions, setMentions] = useState<MentionChip[]>([]);
  const [selectedMentionId, setSelectedMentionId] = useState<string>();
  const [conversation, setConversation] = useState<MapConversationEntry[]>([]);
  const [turn, setTurn] = useState<TurnState>(createMapTurn);
  const [turnInFlight, setTurnInFlight] = useState(false);
  const [pendingSteers, setPendingSteers] = useState<MapPendingSteer[]>([]);
  const pendingSteersRef = useRef<MapPendingSteer[]>([]);
  // Steers that found no running request, sent once this window's turn ended.
  const [unsentSteers, setUnsentSteers] = useState<string[]>([]);
  // The turn's streamed prose moved into the conversation at a steer, so the
  // final answer text is not an unstreamed answer to add again.
  const turnTextArchivedRef = useRef(false);
  // The user stopped the last request: a message that found no running
  // request goes back to the composer instead of starting one.
  const lastRunCancelledRef = useRef(false);
  // Rows of steers the request received while one of its tools still ran:
  // placed once no tool runs, so a tool card is never archived running.
  const deferredSteerRowsRef = useRef<Omit<MapConversationEntry, "id">[]>([]);
  const [ask, setAsk] = useState<AskState>();
  const [liveDraft, setLiveDraft] = useState<LiveDraftPreview | null>(null);
  const [imagePlacement, setImagePlacement] = useState<DirectImagePlacement | null>(null);
  const [stampPlacement, setStampPlacement] = useState<DirectStampPlacement | null>(null);
  const minimapActiveRows = useMemo(() => cellsToRows(activeCells), [activeCells]);
  const logSequenceRef = useRef(0);
  const sessionIdRef = useRef("");
  const bootstrapRef = useRef<MapBootstrapResponse | null>(null);
  const candidateRef = useRef<CandidateStateView | null>(null);
  const imagePlacementRef = useRef<DirectImagePlacement | null>(null);
  const stampPlacementRef = useRef<DirectStampPlacement | null>(null);
  const imageFileInputRef = useRef<HTMLInputElement>(null);
  const imagePreviewSequenceRef = useRef(0);
  const stampPreviewSequenceRef = useRef(0);
  const draftOverlayRefreshRef = useRef(0);
  const overlayRefreshRef = useRef(0);
  const sourceProbeInFlightRef = useRef(false);
  const failedSourceProbeRef = useRef<MapSourceProbe | null>(null);
  const eventRevisionRef = useRef("");
  const turnRef = useRef(turn);
  const turnCursorRef = useRef<MapTurnCursor>(createMapTurnCursor());
  const turnInFlightRef = useRef(false);
  const turnEndedRef = useRef(false);
  const recoveredTurnRef = useRef(false);
  const notificationActivityRef = useRef<BackendSessionActivity>("idle");
  const notifiedAskRequestRef = useRef<string | undefined>(undefined);
  // The conversation as the listeners see it: run adoption decides on the
  // entries already shown, outside React's render cycle.
  const conversationRef = useRef<MapConversationEntry[]>([]);
  useEffect(() => {
    conversationRef.current = conversation;
  }, [conversation]);

  const updatePendingSteers = useCallback(
    (update: (current: MapPendingSteer[]) => MapPendingSteer[]) => {
      pendingSteersRef.current = update(pendingSteersRef.current);
      setPendingSteers(pendingSteersRef.current);
    },
    [],
  );

  const markTurnInFlight = useCallback((active: boolean) => {
    turnInFlightRef.current = active;
    setTurnInFlight(active);
  }, []);

  const resetTurn = useCallback(() => {
    const next = createMapTurn();
    turnRef.current = next;
    turnCursorRef.current = createMapTurnCursor();
    setTurn(next);
  }, []);

  const archiveCurrentTurn = useCallback(
    (fallbackText = "") => {
      const archived = archiveMapTurn(
        turnRef.current,
        fallbackText,
        logSequenceRef.current,
      );
      logSequenceRef.current = archived.logSequence;
      if (archived.entries.length > 0) {
        setConversation((entries) => [...entries, ...archived.entries]);
      }
      resetTurn();
    },
    [resetTurn],
  );

  // What the request streamed so far moves into the conversation, then the
  // steers it received become user rows there; waits while a tool still runs
  // unless the request is ending (answer, error, failure, cancel).
  const placeSteerRows = useCallback(
    (force: boolean) => {
      const rows = deferredSteerRowsRef.current;
      if (!steerRowsPlaceable(turnRef.current, rows.length, force)) return;
      deferredSteerRowsRef.current = [];
      if (
        turnRef.current.blocks.some(
          (block) => block.type === "text" && block.text.trim().length > 0,
        )
      ) {
        turnTextArchivedRef.current = true;
      }
      archiveCurrentTurn();
      const placed = rows.map((row) => {
        logSequenceRef.current += 1;
        return { ...row, id: logSequenceRef.current };
      });
      setConversation((entries) => [...entries, ...placed]);
    },
    [archiveCurrentTurn],
  );

  const refreshImportedEntries = useCallback(async () => {
    const next = await mapImportStampList();
    setImportedEntries(next);
    setMentions((chips) => staleImportedMentions(chips, next));
  }, []);

  useEffect(() => {
    if (!bootstrap) return;
    void refreshImportedEntries().catch((reason) => setError(String(reason)));
  }, [
    bootstrap?.context.revision.fileSha256,
    bootstrap?.context.revision.projectId,
    refreshImportedEntries,
  ]);

  // An agent's map_selection_write changed the saved selections. Only the
  // palette is taken from the fresh state, so a running turn's candidate and
  // draft preview stay untouched.
  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    void listen<unknown>(MAP_SELECTION_PALETTE_EVENT, ({ payload }) => {
      if (isOtherProjectEvent(payload, bootstrapRef.current?.context.revision.projectId)) return;
      const sessionId = sessionIdRef.current;
      if (!sessionId) return;
      void mapCandidateState(sessionId)
        .then((next) => {
          const current = candidateRef.current;
          if (
            !current ||
            current.sessionId !== next.sessionId ||
            current.revisionKey !== next.revisionKey
          ) {
            return;
          }
          const merged = { ...current, selections: next.selections };
          candidateRef.current = merged;
          setCandidate(merged);
          setMentions((chips) => staleMentions(chips, merged));
        })
        .catch((reason) => setError(String(reason)));
    }).then((dispose) => {
      unlisten = dispose;
    });
    return () => unlisten?.();
  }, []);

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    void listen<unknown>("map-import-palette-changed", ({ payload }) => {
      if (isOtherProjectEvent(payload, bootstrapRef.current?.context.revision.projectId)) return;
      void refreshImportedEntries().catch((reason) => setError(String(reason)));
    }).then((dispose) => {
      unlisten = dispose;
    });
    return () => unlisten?.();
  }, [refreshImportedEntries]);

  useEffect(() => {
    bootstrapRef.current = bootstrap;
  }, [bootstrap]);

  useEffect(() => {
    candidateRef.current = candidate;
  }, [candidate]);

  useEffect(() => {
    imagePlacementRef.current = imagePlacement;
  }, [imagePlacement]);
  useEffect(() => {
    stampPlacementRef.current = stampPlacement;
  }, [stampPlacement]);


  const clearImagePlacement = useCallback((discardStaged: boolean) => {
    imagePreviewSequenceRef.current += 1;
    const current = imagePlacementRef.current;
    imagePlacementRef.current = null;
    setImagePlacement(null);
    if (!current) return;
    const sessionId = bootstrapRef.current?.session.id;
    if (sessionId) {
      void mapImageCancel(sessionId).catch(() => undefined);
    }
    current.sourceBitmap.close();
    current.resultBitmap?.close();
    if (discardStaged) {
      void discardAttachment(current.attachment.id).catch(() => {
        // A preview binds the attachment to this session; session cleanup owns it then.
      });
    }
  }, []);
  const clearStampPlacement = useCallback(() => {
    stampPreviewSequenceRef.current += 1;
    stampPlacementRef.current = null;
    setStampPlacement(null);
  }, []);


  useEffect(
    () => () => {
      const current = imagePlacementRef.current;
      current?.sourceBitmap.close();
      current?.resultBitmap?.close();
      const sessionId = bootstrapRef.current?.session.id;
      if (current && sessionId) {
        void mapImageCancel(sessionId).catch(() => undefined);
      }
    },
    [],
  );

  const refreshObjects = useCallback(async (sessionId: string) => {
    const refresh = ++overlayRefreshRef.current;
    setObjects([]);
    setDiffDetails({ terrainRows: [], markers: [] });
    setSelectedObject(null);
    setHighlightedObjectId(undefined);
    const [nextObjects, nextDiff] = await Promise.all([
      loadAllObjects(sessionId),
      mapDiffDetails(sessionId),
    ]);
    if (sessionIdRef.current === sessionId && overlayRefreshRef.current === refresh) {
      setObjects(nextObjects);
      setDiffDetails(nextDiff);
    }
  }, []);

  const clearLiveDraftPreview = useCallback(() => {
    draftOverlayRefreshRef.current += 1;
    setLiveDraft(null);
    setDraftObjects([]);
  }, []);

  const refreshDraftObjects = useCallback(
    async (sessionId: string, draft: LiveDraftPreview) => {
      const refresh = ++draftOverlayRefreshRef.current;
      setDraftObjects([]);
      try {
        const nextObjects = await loadAllObjects(sessionId, draft);
        if (
          sessionIdRef.current === sessionId &&
          draftOverlayRefreshRef.current === refresh
        ) {
          setDraftObjects(nextObjects);
        }
      } catch {
        if (draftOverlayRefreshRef.current === refresh) {
          setDraftObjects([]);
        }
      }
    },
    [],
  );

  useEffect(() => {
    if (!liveDraft) return;
    const sessionId = sessionIdRef.current;
    if (!sessionId) return;
    setSelectedObject(null);
    setHighlightedObjectId(undefined);
    void refreshDraftObjects(sessionId, liveDraft);
  }, [liveDraft, refreshDraftObjects]);

  const loadModelSettings = useCallback(async (sessionId?: string) => {
    const target = sessionId ?? sessionIdRef.current;
    if (!target) {
      setModelSettings(null);
      return;
    }
    setModelSettingsBusy(true);
    void providerStatusList().then(async (statuses) => {
      const catalogs = await Promise.all(statuses
        .filter((status) => status.availability === "ready")
        .map((status) => providerCatalog(status.provider).catch(() => [])));
      if (sessionIdRef.current === target) setReadyModels(catalogs.flat());
    }).catch(() => setReadyModels([]));
    try {
      const settings = await sessionModelSettingsGet(target);
      if (sessionIdRef.current === target) setModelSettings(settings);
    } catch {
      if (sessionIdRef.current !== target) return;
      setModelSettings(null);
      setError(i18n.t("map.app.modelListFailed"));
    } finally {
      if (sessionIdRef.current === target) setModelSettingsBusy(false);
    }
  }, []);

  const handleModelSettingsChange = useCallback(
    async (model: string, reasoning: ReasoningSelection | undefined, provider?: SessionModelSettings["provider"]) => {
      const sessionId = sessionIdRef.current;
      if (!sessionId) return;
      setModelSettingsBusy(true);
      try {
        const saved = await sessionModelSettingsSave(sessionId, model, reasoning, provider);
        if (sessionIdRef.current === sessionId) {
          if (modelSettings?.provider !== saved.provider) setContextUsage(null);
          setModelSettings(saved);
        }
      } catch {
        setError(i18n.t("map.app.modelSaveFailed"));
      } finally {
        setModelSettingsBusy(false);
      }
    },
    [modelSettings?.provider],
  );

  useEffect(() => {
    if (bootstrap?.session.id) void loadModelSettings(bootstrap.session.id);
  }, [bootstrap?.session.id, loadModelSettings]);

  const applyBootstrap = useCallback(
    async (next: MapBootstrapResponse) => {
      const currentBootstrap = bootstrapRef.current;
      const currentCandidate = candidateRef.current;
      const sourceChanged = Boolean(
        currentBootstrap && mapSourceChanged(currentBootstrap, next),
      );
      const sessionChanged =
        currentBootstrap?.session.id !== undefined &&
        currentBootstrap.session.id !== next.session.id;
      if (
        currentBootstrap &&
        sourceChanged &&
        currentCandidate &&
        currentCandidate.currentRevision > 0
      ) {
        const discard = window.confirm(
          i18n.t("map.app.discardForNewMap"),
        );
        if (!discard) {
          throw new Error(
            i18n.t("map.app.switchCancelled"),
          );
        }
        await candidateDiscard(currentCandidate.sessionId);
      }
      if (
        imagePlacementRef.current &&
        (sessionChanged ||
          sourceChanged ||
          currentCandidate?.revisionKey !== next.candidate.revisionKey)
      ) {
        clearImagePlacement(true);
      }
      if (
        sessionChanged ||
        sourceChanged ||
        (currentCandidate !== null &&
          currentCandidate.revisionKey !== next.candidate.revisionKey)
      ) {
        clearLiveDraftPreview();
      }
      const restoredConversation = conversationFromSession(next);
      sessionIdRef.current = next.session.id;
      bootstrapRef.current = next;
      candidateRef.current = next.candidate;
      setBootstrap(next);
      setCandidate(next.candidate);
      setConversationResumeError(next.conversationResumeError ?? null);
      setContextUsage(next.session.contextUsage ?? null);
      setConversation(restoredConversation);
      logSequenceRef.current = Math.max(
        0,
        ...restoredConversation.map((entry) => entry.id),
      );
      setMapSessions((sessions) =>
        [next.session, ...sessions.filter((item) => item.id !== next.session.id)].sort(
          (left, right) =>
            right.lastConversationAt - left.lastConversationAt ||
            right.createdAt - left.createdAt,
        ),
      );
      if (sessionChanged || sourceChanged) {
        setMentions([]);
        setSelectedMentionId(undefined);
        resetTurn();
        markTurnInFlight(false);
        setAsk(undefined);
        setActiveCells(new Set());
        setSelectedObject(null);
        setHighlightedObjectId(undefined);
        setHighlightedSelectionId(undefined);
        setMapViewport(null);
        setViewportTarget(undefined);
      } else {
        setMentions((chips) => staleMentions(chips, next.candidate));
      }
      await refreshObjects(next.session.id);
    },
    [
      clearImagePlacement,
      clearLiveDraftPreview,
      markTurnInFlight,
      refreshObjects,
      resetTurn,
    ],
  );

  const reload = useCallback(async () => {
    setLoading(true);
    try {
      let next: MapBootstrapResponse;
      if (sessionIdRef.current) {
        try {
          next = await mapSessionLoad(sessionIdRef.current);
        } catch {
          next = await mapBootstrap();
        }
      } else {
        next = await mapBootstrap();
      }
      await applyBootstrap(next);
      if (next.openProperties === true) setPropertiesOpen(true);
      setError("");
    } catch (reason) {
      overlayRefreshRef.current += 1;
      sessionIdRef.current = "";
      bootstrapRef.current = null;
      candidateRef.current = null;
      setBootstrap(null);
      setCandidate(null);
      setObjects([]);
      clearLiveDraftPreview();
      setContextUsage(null);
      setDiffDetails({ terrainRows: [], markers: [] });
      setError(String(reason));
    } finally {
      setLoading(false);
    }
  }, [applyBootstrap, clearLiveDraftPreview]);

  useEffect(() => {
    void reload();
  }, [reload]);

  useEffect(() => {
    writeProjectState(
      "map-agent.surface",
      currentMapProjectKey(),
      JSON.stringify({ view, layers, interactionMode, selectionFill }),
    );
  }, [interactionMode, layers, selectionFill, view]);

  useEffect(() => {
    if (!bootstrap || conversation.length === 0) return;
    const panelLog = panelLogFromConversation(
      conversation,
      logSequenceRef.current,
    );
    const timer = window.setTimeout(() => {
      void invoke("session_update_log", { id: bootstrap.session.id, panelLog });
    }, 120);
    return () => window.clearTimeout(timer);
  }, [bootstrap, conversation]);

  const refreshSessionHistory = useCallback(async () => {
    setSessionHistoryLoading(true);
    try {
      setMapSessions(await mapSessionList());
    } catch (reason) {
      setError(i18n.t("map.app.historyLoadFailed", { reason: String(reason) }));
    } finally {
      setSessionHistoryLoading(false);
    }
  }, []);

  const persistCurrentConversation = useCallback(async () => {
    const current = bootstrapRef.current;
    if (!current) return;
    await invoke("session_update_log", {
      id: current.session.id,
      panelLog: panelLogFromConversation(conversation, logSequenceRef.current),
    });
  }, [conversation]);

  const createSession = useCallback(async () => {
    if (busy || turnInFlight || sessionActionBusy) return;
    setSessionActionBusy(true);
    try {
      await persistCurrentConversation();
      await applyBootstrap(await mapSessionCreate());
      setSessionHistoryOpen(false);
      await refreshSessionHistory();
      setError("");
    } catch (reason) {
      setError(i18n.t("map.app.createFailed", { reason: String(reason) }));
    } finally {
      setSessionActionBusy(false);
    }
  }, [
    applyBootstrap,
    busy,
    turnInFlight,
    persistCurrentConversation,
    refreshSessionHistory,
    sessionActionBusy,
  ]);

  const loadSession = useCallback(
    async (sessionId: string) => {
      if (
        busy ||
        turnInFlight ||
        sessionActionBusy ||
        sessionId === sessionIdRef.current
      ) {
        return;
      }
      setSessionActionBusy(true);
      try {
        await persistCurrentConversation();
        await applyBootstrap(await mapSessionLoad(sessionId));
        setSessionHistoryOpen(false);
        await refreshSessionHistory();
        setError("");
      } catch (reason) {
        setError(i18n.t("map.app.loadFailed", { reason: String(reason) }));
      } finally {
        setSessionActionBusy(false);
      }
    },
    [
      applyBootstrap,
      busy,
      turnInFlight,
      persistCurrentConversation,
      refreshSessionHistory,
      sessionActionBusy,
    ],
  );

  // The EPS session asked this open window to show another session, e.g.
  // the team session whose candidate is ready.
  useEffect(() => {
    const subscriptions = createMapEventSubscriptions();
    void subscriptions.listen<{ sessionId: string }>(
      "map-agent-open-session",
      ({ payload }) => {
        if (typeof payload?.sessionId !== "string") return;
        if (isOtherProjectEvent(payload, bootstrapRef.current?.context.revision.projectId)) return;
        void loadSession(payload.sessionId);
      },
    ).catch((reason) => setError(String(reason)));
    return () => subscriptions.dispose();
  }, [loadSession]);

  // The main window's header asked this already-open window for 맵 속성.
  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    void listen<unknown>("map-agent-open-properties", ({ payload }) => {
      if (isOtherProjectEvent(payload, bootstrapRef.current?.context.revision.projectId)) return;
      setPropertiesOpen(true);
    }).then((dispose) => {
      unlisten = dispose;
    });
    return () => unlisten?.();
  }, []);

  const renameSession = useCallback(async (sessionId: string, name: string) => {
    try {
      const meta = await mapSessionRename(sessionId, name);
      setMapSessions((sessions) =>
        sessions.map((session) => (session.id === sessionId ? meta : session)),
      );
      if (bootstrapRef.current?.session.id === sessionId) {
        const next = {
          ...bootstrapRef.current,
          session: { ...bootstrapRef.current.session, ...meta },
        };
        bootstrapRef.current = next;
        setBootstrap(next);
      }
    } catch (reason) {
      setError(i18n.t("map.app.renameFailed", { reason: String(reason) }));
    }
  }, []);

  const resetConversation = useCallback(async () => {
    const sessionId = sessionIdRef.current;
    if (!sessionId) return;
    setConversationResetBusy(true);
    try {
      await mapConversationReset(sessionId);
      setConversationResumeError(null);
      setError("");
    } catch (reason) {
      setError(i18n.t("map.app.resetFailed", { reason: String(reason) }));
    } finally {
      setConversationResetBusy(false);
    }
  }, []);

  const editMessage = useCallback(
    async (entry: MapConversationEntry) => {
      const current = bootstrapRef.current;
      const candidateState = candidateRef.current;
      if (
        !current ||
        !candidateState ||
        entry.kind !== "you" ||
        busy ||
        turnInFlightRef.current ||
        messageActionBusyRef.current
      ) {
        return;
      }
      messageActionBusyRef.current = true;
      setMessageActionBusy(true);
      try {
        const currentLog = conversationRef.current;
        const selected = currentLog.find(
          (candidate) => candidate.id === entry.id && candidate.kind === "you",
        );
        if (selected === undefined) return;
        const prefix = currentLog.filter((candidate) => candidate.id < entry.id);
        await mapConversationRewind(
          current.session.id,
          panelLogFromConversation(prefix, logSequenceRef.current),
        );
        setConversation(prefix);
        setConversationResumeError(null);
        resetTurn();
        setAsk(undefined);
        const restoredChips = restoreMentionChips(selected.mapMentions ?? [], {
          selections: candidateState.selections,
          locations: objects.flatMap((item) =>
            item.location ? [item.location] : [],
          ),
          imported: importedEntries,
        });
        setMentions(
          staleImportedMentions(
            staleMentions(restoredChips, candidateState),
            importedEntries,
          ),
        );
        setSelectedMentionId(undefined);
        setEditDraft({
          text: selected.text,
          attachments: selected.attachments ?? [],
        });
        setError("");
      } catch (reason) {
        setError(i18n.t("map.app.rewindFailed", { reason: String(reason) }));
      } finally {
        messageActionBusyRef.current = false;
        setMessageActionBusy(false);
      }
    },
    [busy, importedEntries, objects, resetTurn],
  );

  const deleteSession = useCallback(async (sessionId: string) => {
    if (sessionId === sessionIdRef.current) return;
    try {
      await mapSessionDelete(sessionId);
      setMapSessions((sessions) =>
        sessions.filter((session) => session.id !== sessionId),
      );
    } catch (reason) {
      setError(i18n.t("map.app.deleteFailed", { reason: String(reason) }));
    }
  }, []);

  useEffect(() => {
    if (!bootstrap) return;
    const sessionId = bootstrap.session.id;
    const subscriptions = createMapEventSubscriptions();
    let disposed = false;
    notificationActivityRef.current = "idle";
    notifiedAskRequestRef.current = undefined;
    // Live delivery and transcript replay share these handlers, so a run this
    // window adopts mid-way renders exactly like one it watched from the start.
    const applyAgentEvent = (payload: Record<string, unknown>) => {
      if (payload.sessionId !== sessionId) return;
      if (payload.candidateRevision !== eventRevisionRef.current) return;
      if (!turnInFlightRef.current || turnEndedRef.current) return;
      const kind = String(payload.kind ?? "");
      const detail = String(payload.detail ?? "");
      const rawData = (payload.data ?? {}) as Record<string, unknown>;
      const data: AgentEventData = {
        ...(typeof rawData.callId === "string"
          ? { callId: rawData.callId }
          : {}),
        ...(typeof rawData.args === "string"
          ? { args: rawData.args }
          : {}),
        ...(typeof rawData.result === "string"
          ? { result: rawData.result }
          : {}),
        ...(typeof rawData.status === "string"
          ? { status: rawData.status }
          : {}),
      };
      const next = reduceMapTurnEvent(
        turnRef.current,
        turnCursorRef.current,
        kind,
        detail,
        data,
      );
      if (next.unpairedToolStart !== undefined) {
        logSequenceRef.current += 1;
        const { name, args } = next.unpairedToolStart;
        setConversation((entries) => [
          ...entries,
          {
            id: logSequenceRef.current,
            kind: "info",
            text: args
              ? i18n.t("map.app.toolStartArgs", { name, args })
              : i18n.t("map.app.toolStart", { name }),
          },
        ]);
      }
      turnRef.current = next.turn;
      if (kind === "tool_result") placeSteerRows(false);
      turnCursorRef.current = next.cursor;
      startTransition(() => {
        setLiveDraft((current) =>
          advanceLiveDraftPreview(current, {
            kind,
            detail,
            status: data.status,
            requestId:
              typeof payload.requestId === "string"
                ? payload.requestId
                : undefined,
            candidateRevision:
              typeof payload.candidateRevision === "string"
                ? payload.candidateRevision
                : undefined,
          }),
        );
        setTurn(next.turn);
      });
    };
    const applyContextUsage = (payload: Record<string, unknown>) => {
      if (payload.sessionId !== sessionId) return;
      if (payload.candidateRevision !== eventRevisionRef.current) return;
      setContextUsage((payload.tokenUsage ?? null) as ContextUsage | null);
    };
    const applyAnswer = (payload: Record<string, unknown>) => {
      if (payload.sessionId !== sessionId) return;
      if (payload.candidateRevision !== eventRevisionRef.current) return;
      if (turnEndedRef.current) return;
      turnEndedRef.current = true;
      placeSteerRows(true);
      archiveCurrentTurn(
        turnTextArchivedRef.current ? "" : String(payload.text ?? ""),
      );
      turnTextArchivedRef.current = false;
      setAsk(undefined);
      if (recoveredTurnRef.current) {
        recoveredTurnRef.current = false;
        eventRevisionRef.current = "";
        markTurnInFlight(false);
      }
    };
    const applyAsk = (payload: Record<string, unknown>) => {
      if (payload.sessionId !== sessionId) return;
      if (payload.candidateRevision !== eventRevisionRef.current) return;
      if (!turnInFlightRef.current || turnEndedRef.current) return;
      const requestId = String(payload.requestId);
      if (payload.status === "expired") {
        setAsk((current) =>
          current?.requestId === requestId ? undefined : current,
        );
        return;
      }
      if (notifiedAskRequestRef.current !== requestId) {
        notifiedAskRequestRef.current = requestId;
        void attentionNotify(
          "askResponseRequired",
          !document.hasFocus(),
          sessionId,
        ).catch(() => {
          // Delivery is best-effort and must not disturb the pending ASK.
        });
      }
      const waitSeconds =
        typeof payload.waitSeconds === "number" ? payload.waitSeconds : undefined;
      setAsk({
        requestId,
        questions: (payload.questions ?? []) as AskQuestion[],
        submitting: false,
        ...(waitSeconds === undefined
          ? {}
          : { waitSeconds, receivedAt: Date.now() }),
      });
    };
    const applyError = (payload: Record<string, unknown>) => {
      if (payload.sessionId !== sessionId) return;
      if (payload.candidateRevision !== eventRevisionRef.current) return;
      if (turnEndedRef.current) return;
      turnEndedRef.current = true;
      placeSteerRows(true);
      archiveCurrentTurn();
      logSequenceRef.current += 1;
      setConversation((entries) => [
        ...entries,
        {
          id: logSequenceRef.current,
          kind: "error",
          text: String(
            payload.message ?? i18n.t("map.app.requestFailed"),
          ),
        },
      ]);
      setAsk(undefined);
      if (recoveredTurnRef.current) {
        recoveredTurnRef.current = false;
        eventRevisionRef.current = "";
        markTurnInFlight(false);
      }
    };
    // What became of messages sent while a request ran (`steer`): received
    // by it (a user row at this point of the stream), started as the next
    // request (rows before its run), or handed back to the composer.
    const applySteer = (payload: Record<string, unknown>) => {
      if (payload.sessionId !== sessionId) return;
      const steers = Array.isArray(payload.steers)
        ? (payload.steers as { steerId: string; text: string }[])
        : [];
      const ids = new Set(steers.map((steer) => steer.steerId));
      const known = pendingSteersRef.current.filter((pending) =>
        ids.has(pending.steerId),
      );
      updatePendingSteers((current) =>
        current.filter((pending) => !ids.has(pending.steerId)),
      );
      const userRows = () =>
        steers.map((steer) => {
          const pending = known.find(
            (candidate) => candidate.steerId === steer.steerId,
          );
          logSequenceRef.current += 1;
          return {
            id: logSequenceRef.current,
            kind: "you" as const,
            text: pending?.text ?? steer.text,
            ...(pending && pending.mapMentions.length > 0
              ? { mapMentions: pending.mapMentions }
              : {}),
            ...(pending && pending.attachments.length > 0
              ? { attachments: pending.attachments }
              : {}),
          };
        });
      if (payload.kind === "applied") {
        if (!turnInFlightRef.current || turnEndedRef.current) return;
        deferredSteerRowsRef.current = [
          ...deferredSteerRowsRef.current,
          ...userRows().map(({ id: _id, ...row }) => row),
        ];
        placeSteerRows(false);
      } else if (payload.kind === "turn") {
        // A window that did not send the request adopts the next run from
        // its transcript, request bubble included.
        if (!turnInFlightRef.current) return;
        const rows = userRows();
        setConversation((entries) => [...entries, ...rows]);
        resetTurn();
        turnTextArchivedRef.current = false;
        turnEndedRef.current = false;
      } else if (known.length > 0) {
        setEditDraft({
          text: known
            .map((pending) => pending.text)
            .filter((text) => text.length > 0)
            .join("\n\n"),
          attachments: known.flatMap((pending) => pending.attachments),
        });
      }
    };
    // ASK state is not replayed from the transcript: `ask_pending` is the
    // authority on whether a question is still open.
    const replayRunEvent = (event: MapRunEvent) => {
      switch (event.name) {
        case "steer":
          applySteer(event.payload);
          break;
        case "agent_event":
          applyAgentEvent(event.payload);
          break;
        case "context_usage":
          applyContextUsage(event.payload);
          break;
        case "answer":
          applyAnswer(event.payload);
          break;
        case "error":
          applyError(event.payload);
          break;
        default:
          break;
      }
    };
    // Show a run this window did not start (a team task, or a request that
    // outlived the previous window) exactly like one typed here: request
    // bubble, then every recorded event through the live handlers.
    const adoptRun = (run: MapRunTranscript) => {
      if (runAlreadyAdopted(conversationRef.current, run.requestId)) return;
      const adoption = runAdoptionEntries(run, logSequenceRef.current);
      logSequenceRef.current = adoption.logSequence;
      conversationRef.current = [...conversationRef.current, ...adoption.entries];
      setConversation((entries) => [...entries, ...adoption.entries]);
      resetTurn();
      clearLiveDraftPreview();
      eventRevisionRef.current = run.candidateRevision;
      turnEndedRef.current = false;
      recoveredTurnRef.current = true;
      markTurnInFlight(true);
      setAsk(undefined);
      for (const event of run.events) replayRunEvent(event);
      if (run.inFlight) return;
      // The run ended before this window saw it: its answer or error already
      // closed the turn above; otherwise close it now. Its draft is gone.
      if (!runHasTerminalEvent(run)) {
        turnEndedRef.current = true;
        placeSteerRows(true);
        archiveCurrentTurn();
        recoveredTurnRef.current = false;
        eventRevisionRef.current = "";
        markTurnInFlight(false);
      }
      clearLiveDraftPreview();
    };
    const restorePendingAsk = async () => {
      const pending = await invoke<PendingAskSnapshot | null>("ask_pending", {
        sessionId,
      });
      if (disposed || pending === null || pending.sessionId !== sessionId) return;
      const candidateRevision =
        pending.candidateRevision ?? bootstrap.candidate.revisionKey;
      if (candidateRevision !== bootstrap.candidate.revisionKey) return;
      eventRevisionRef.current = candidateRevision;
      turnEndedRef.current = false;
      recoveredTurnRef.current = true;
      notifiedAskRequestRef.current = pending.requestId;
      markTurnInFlight(true);
      setAsk({
        requestId: pending.requestId,
        questions: pending.questions,
        submitting: false,
        ...(typeof pending.waitSeconds === "number"
          ? { waitSeconds: pending.waitSeconds, receivedAt: Date.now() }
          : {}),
      });
    };
    const register = async () => {
      await subscriptions.listen<Record<string, unknown>>(
        "session_activity",
        ({ payload }) => {
          if (payload.sessionId !== sessionId) return;
          const activity = payload.activity;
          if (
            activity !== "idle" &&
            activity !== "running_read" &&
            activity !== "waiting_input" &&
            activity !== "running_write" &&
            activity !== "review" &&
            activity !== "error"
          ) {
            return;
          }
          const previous = notificationActivityRef.current;
          notificationActivityRef.current = activity;
          if (isAgentTurnEndTransition(previous, activity)) {
            void attentionNotify(
              "agentTurnComplete",
              !document.hasFocus(),
              sessionId,
            ).catch(() => {
              // Delivery is best-effort and must not disturb settled turn state.
            });
          }
        },
      );
      await subscriptions.listen<Record<string, unknown>>(
        "notification_activated",
        ({ payload }) => {
          if (payload.sessionId !== sessionId) return;
          const windowHandle = getCurrentWindow();
          void windowHandle
            .show()
            .then(() => windowHandle.setFocus())
            .catch(() => {
              // Activation focus is best-effort; notification delivery already succeeded.
            });
        },
      );
      await subscriptions.listen<Record<string, unknown>>("agent_event", ({ payload }) =>
        applyAgentEvent(payload),
      );
      await subscriptions.listen<Record<string, unknown>>("context_usage", ({ payload }) =>
        applyContextUsage(payload),
      );
      await subscriptions.listen<Record<string, unknown>>("answer", ({ payload }) =>
        applyAnswer(payload),
      );
      await subscriptions.listen<Record<string, unknown>>("ask", ({ payload }) =>
        applyAsk(payload),
      );
      await subscriptions.listen<Record<string, unknown>>("error", ({ payload }) =>
        applyError(payload),
      );
      await subscriptions.listen<Record<string, unknown>>("steer", ({ payload }) =>
        applySteer(payload),
      );
      await subscriptions.listen<MapRunStartedPayload>("map_run_started", ({ payload }) => {
        if (payload.sessionId !== sessionId) return;
        if (turnInFlightRef.current) {
          // This window sent the request: remember its id for later
          // bootstraps, and follow the revision the run actually started
          // on — the backend may have moved the candidate onto a source
          // saved elsewhere while the prompt was being sent.
          eventRevisionRef.current = payload.candidateRevision;
          setConversation((entries) =>
            stampRunRequestId(entries, payload.requestId),
          );
          return;
        }
        // A run started elsewhere (an EPS team task): adopt it from the
        // transcript rather than from this header alone, so the events
        // emitted before this listener ran are not lost.
        void mapRunSnapshot(sessionId)
          .then(async (run) => {
            if (disposed || !run || run.requestId !== payload.requestId) return;
            if (turnInFlightRef.current) return;
            adoptRun(run);
            await restorePendingAsk();
          })
          .catch((reason) => {
            if (!disposed) setError(String(reason));
          });
      });
      await subscriptions.listen<CandidateStateView>("map_candidate_state", ({ payload }) => {
        if (payload.sessionId !== sessionId) return;
        if (isOtherProjectEvent(payload, bootstrap.context.revision.projectId)) return;
        candidateRef.current = payload;
        clearLiveDraftPreview();
        setCandidate(payload);
        setMentions((chips) => staleMentions(chips, payload));
        void refreshObjects(sessionId);
      });
      if (disposed) return;
      if (bootstrap.pendingRun) adoptRun(bootstrap.pendingRun);
      await restorePendingAsk();
    };
    void register().catch((reason) => {
      if (!disposed) setError(String(reason));
    });
    return () => {
      disposed = true;
      subscriptions.dispose();
    };
  }, [
    archiveCurrentTurn,
    bootstrap,
    clearLiveDraftPreview,
    markTurnInFlight,
    placeSteerRows,
    refreshObjects,
    resetTurn,
  ]);

  useEffect(() => {
    const windowHandle = getCurrentWindow();
    const saved = loadWindowGeometry();
    if (saved.width && saved.height) {
      void windowHandle.setSize(new PhysicalSize(saved.width, saved.height));
    }
    if (saved.x !== undefined && saved.y !== undefined) {
      void windowHandle.setPosition(new PhysicalPosition(saved.x, saved.y));
    }
    const unlisteners: UnlistenFn[] = [];
    void windowHandle.onResized(({ payload }) => {
      const current = loadWindowGeometry();
      writeProjectState(
        "map-agent.window",
        currentMapProjectKey(),
        JSON.stringify({ ...current, width: payload.width, height: payload.height }),
      );
    }).then((unlisten) => unlisteners.push(unlisten));
    void windowHandle.onMoved(({ payload }) => {
      const current = loadWindowGeometry();
      writeProjectState(
        "map-agent.window",
        currentMapProjectKey(),
        JSON.stringify({ ...current, x: payload.x, y: payload.y }),
      );
    }).then((unlisten) => unlisteners.push(unlisten));
    return () => {
      for (const unlisten of unlisteners) unlisten();
    };
  }, []);

  // The saved source is the authority. When it changes, reopen the session so
  // the backend moves the candidate onto it; a live turn keeps its parent (the
  // backend defers too) and the next idle probe picks the change up.
  const probeSource = useCallback(async () => {
    const context = bootstrapRef.current?.context;
    const sessionId = sessionIdRef.current;
    if (!context || !sessionId || sourceProbeInFlightRef.current) return;
    if (busy || turnInFlight || loading || sessionActionBusy) return;
    sourceProbeInFlightRef.current = true;
    try {
      const current = await mapSourceState();
      if (
        bootstrapRef.current?.context !== context ||
        !mapSourceProbeChanged(context, current)
      ) {
        return;
      }
      const failed = failedSourceProbeRef.current;
      if (failed && sameSourceProbe(failed, current)) return;
      try {
        await persistCurrentConversation();
        await applyBootstrap(await mapSessionLoad(sessionId));
        failedSourceProbeRef.current = null;
      } catch (reason) {
        // Remember this save so the probe does not retry it every 2 seconds;
        // the next save (or a manual reload) tries again.
        failedSourceProbeRef.current = current;
        setError(i18n.t("map.app.sourceReflectFailed", { reason: String(reason) }));
      }
    } catch {
      // A transient bridge failure must not tear down the usable workbench.
      // Original-file writes still verify the full source hash in the backend.
    } finally {
      sourceProbeInFlightRef.current = false;
    }
  }, [
    applyBootstrap,
    busy,
    loading,
    persistCurrentConversation,
    sessionActionBusy,
    turnInFlight,
  ]);

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    void getCurrentWindow()
      .onFocusChanged(({ payload }) => {
        if (payload) void probeSource();
      })
      .then((dispose) => {
        unlisten = dispose;
      });
    return () => unlisten?.();
  }, [probeSource]);

  useEffect(() => {
    if (!bootstrap) return;
    const timer = window.setInterval(() => void probeSource(), 2_000);
    return () => window.clearInterval(timer);
  }, [bootstrap, probeSource]);

  const saveActiveSelection = useCallback(async (): Promise<SavedSelection> => {
    if (!bootstrap || !candidate) throw new Error(i18n.t("map.app.notReady"));
    const id = crypto.randomUUID();
    const selection = buildSelectionMask({
      id,
      label: selectionLabel,
      sourceRevision: candidate.revisionKey,
      role: selectionRole,
      layers: selectionLayers,
      cells: activeCells,
      width: candidate.baseline.width,
      height: candidate.baseline.height,
    });
    const next = await saveSelection(bootstrap.session.id, selection);
    setCandidate(next);
    setSelectionLabel(nextSelectionLabel(next.selections));
    const saved = next.selections.find((item) => item.id === id);
    if (!saved) throw new Error(i18n.t("map.app.snapshotMissing"));
    return saved;
  }, [
    activeCells,
    bootstrap,
    candidate,
    selectionLabel,
    selectionLayers,
    selectionRole,
  ]);

  /** Enter a saved selection's edit mode: its mask becomes the active selection with its label/role/layers. */
  const loadSelection = useCallback((selection: SavedSelection) => {
    setActiveCells(rowsToCells(selection.rows));
    setSelectionLabel(selection.label);
    setSelectionRole(selection.role);
    setSelectionLayers(selection.layers);
  }, []);

  const addRegionMention = useCallback((selection: SavedSelection) => {
    const chip: MentionChip = {
      id: crypto.randomUUID(),
      label: `${selection.role}:${selection.label}`,
      mention: {
        kind: "region",
        selectionId: selection.id,
        snapshotHash: selection.snapshotHash,
        sourceRevision: selection.sourceRevision,
      },
    };
    setMentions((chips) => [...chips, chip]);
    setSelectedMentionId(chip.id);
  }, []);

  const addStampMention = useCallback((selection: SavedSelection) => {
    const chip: MentionChip = {
      id: crypto.randomUUID(),
      label: `stamp:${selection.label}`,
      mention: {
        kind: "stamp",
        selectionId: selection.id,
        snapshotHash: selection.snapshotHash,
      },
    };
    setMentions((chips) => [...chips, chip]);
    setSelectedMentionId(chip.id);
  }, []);

  const addImportedStampMention = useCallback((stamp: ImportedStampView) => {
    const chip: MentionChip = {
      id: crypto.randomUUID(),
      label: `imported:${stamp.label}`,
      mention: {
        kind: "importedStamp",
        importId: stamp.id,
        snapshotHash: stamp.snapshotHash,
      },
    };
    setMentions((chips) => [...chips, chip]);
    setSelectedMentionId(chip.id);
  }, []);

  const handlePaletteMention = useCallback(
    (entry: PaletteEntry, layer: MapLayer, kind: PaletteKind) => {
      if (!bootstrap) return;
      const chip: MentionChip = {
        id: crypto.randomUUID(),
        label: `type:${entry.name}`,
        mention: {
          kind: "palette",
          entry: {
            layer,
            kind,
            entryId: entry.id,
            tileset: bootstrap.context.revision.tileset,
            fingerprint: entry.fingerprint,
          },
          qualifiers: {},
        },
      };
      setMentions((chips) => [...chips, chip]);
      setSelectedMentionId(chip.id);
    },
    [bootstrap],
  );

  const handleLocationMention = useCallback(
    (location: MapLocation) => {
      if (!candidate) return;
      const chip: MentionChip = {
        id: crypto.randomUUID(),
        label: `location:#${location.id} ${location.name}`,
        mention: {
          kind: "location",
          locationId: location.id,
          revisionKey: candidate.revisionKey,
          baselineHash: candidate.baseline.fileSha256,
        },
      };
      setMentions((chips) => [...chips, chip]);
      setSelectedMentionId(chip.id);
    },
    [candidate],
  );

  const handleNewLocation = useCallback(() => {
    if (!bootstrap) return;
    const chip: MentionChip = {
      id: crypto.randomUUID(),
      label: i18n.t("map.newLocationChip"),
      mention: {
        kind: "palette",
        entry: {
          layer: "locations",
          kind: "newLocation",
          entryId: 0,
          tileset: bootstrap.context.revision.tileset,
          fingerprint: "new-location/1",
        },
        qualifiers: {},
      },
    };
    setMentions((chips) => [...chips, chip]);
    setSelectedMentionId(chip.id);
  }, [bootstrap]);

  const addSelectedObjectMention = useCallback(() => {
    if (!selectedObject || !candidate) return;
    const item = selectedObject.item;
    let chip: MentionChip | null = null;
    if (item.objectRef) {
      chip = {
        id: crypto.randomUUID(),
        label: `instance:${selectedObject.kind} #${item.objectRef.ordinal}`,
        mention: { kind: "object", objectRef: item.objectRef, role: "subject" },
      };
    } else if (item.location) {
      chip = {
        id: crypto.randomUUID(),
        label: `location:#${item.location.id} ${item.location.name}`,
        mention: {
          kind: "location",
          locationId: item.location.id,
          revisionKey: candidate.revisionKey,
          baselineHash: candidate.baseline.fileSha256,
        },
      };
    }
    if (!chip) return;
    setMentions((chips) => [...chips, chip!]);
    setSelectedMentionId(chip.id);
  }, [candidate, selectedObject]);

  const requestImagePlacementPreview = useCallback(
    async (placement: MapImagePlacement) => {
      const current = imagePlacementRef.current;
      const currentBootstrap = bootstrapRef.current;
      const currentCandidate = candidateRef.current;
      if (!current || !currentBootstrap || !currentCandidate) return;
      const sequence = ++imagePreviewSequenceRef.current;
      const pending: DirectImagePlacement = {
        ...current,
        placement,
        requestedSequence: sequence,
        previewLoading: true,
        error: undefined,
      };
      imagePlacementRef.current = pending;
      setImagePlacement(pending);
      try {
        const result = await mapImagePreview({
          sessionId: currentBootstrap.session.id,
          attachmentId: current.attachment.id,
          revisionKey: currentCandidate.revisionKey,
          placement,
          previewSequence: sequence,
        });
        if (
          !imagePlacementPreviewResponseIsCurrent(
            result.header.previewSequence,
            imagePreviewSequenceRef.current,
            placement,
            imagePlacementRef.current?.placement ?? placement,
            currentCandidate.revisionKey,
            candidateRef.current?.revisionKey ?? "",
          )
        ) {
          return;
        }
        const bitmap = await createImageBitmap(result.preview);
        const latest = imagePlacementRef.current;
        const latestCandidate = candidateRef.current;
        if (
          !latest ||
          latest.attachment.id !== current.attachment.id ||
          !imagePlacementPreviewResponseIsCurrent(
            sequence,
            imagePreviewSequenceRef.current,
            placement,
            latest.placement,
            currentCandidate.revisionKey,
            latestCandidate?.revisionKey ?? "",
          )
        ) {
          bitmap.close();
          return;
        }
        latest.resultBitmap?.close();
        const accepted: DirectImagePlacement = {
          ...latest,
          resultBitmap: bitmap,
          report: result.header.report,
          previewPlacement: placement,
          previewRevisionKey: currentCandidate.revisionKey,
          acceptedSequence: sequence,
          previewLoading: false,
          error: undefined,
        };
        imagePlacementRef.current = accepted;
        setImagePlacement(accepted);
      } catch (reason) {
        const latest = imagePlacementRef.current;
        if (
          latest &&
          latest.attachment.id === current.attachment.id &&
          imagePreviewSequenceRef.current === sequence
        ) {
          const failed = {
            ...latest,
            previewLoading: false,
            error: String(reason),
          };
          imagePlacementRef.current = failed;
          setImagePlacement(failed);
        }
      }
    },
    [],
  );

  const beginImagePlacement = useCallback(
    async (file: File) => {
      const currentBootstrap = bootstrapRef.current;
      const currentCandidate = candidateRef.current;
      if (
        !currentBootstrap ||
        !currentCandidate ||
        currentCandidate.stale ||
        busy ||
        turnInFlightRef.current ||
        loading
      ) {
        return;
      }
      clearImagePlacement(true);
      let sourceBitmap: ImageBitmap | null = null;
      let attachment: ChatAttachment | null = null;
      try {
        sourceBitmap = await createImageBitmap(file);
        attachment = await stageOriginalAttachment(file);
        if (attachment.kind !== "image") {
          throw new Error(i18n.t("map.app.imageType"));
        }
        const sourceDimensions = {
          width: sourceBitmap.width,
          height: sourceBitmap.height,
        };
        const placement = initialImagePlacement(
          sourceDimensions,
          currentCandidate.baseline.width,
          currentCandidate.baseline.height,
        );
        const next: DirectImagePlacement = {
          attachment,
          sourceBitmap,
          resultBitmap: null,
          sourceDimensions,
          placement,
          previewMode: "original",
          requestedSequence: 0,
          acceptedSequence: -1,
          previewLoading: false,
          confirming: false,
        };
        imagePlacementRef.current = next;
        setImagePlacement(next);
        setActiveCells(new Set());
        setSelectedObject(null);
        setView("candidate");
        if (!layers.includes("terrain")) {
          setLayers((current) => [...current, "terrain"]);
        }
        await requestImagePlacementPreview(placement);
      } catch (reason) {
        sourceBitmap?.close();
        if (attachment) {
          void discardAttachment(attachment.id).catch(() => undefined);
        }
        imagePlacementRef.current = null;
        setImagePlacement(null);
        setError(i18n.t("map.app.imagePlacementFailed", { reason: String(reason) }));
      } finally {
        if (imageFileInputRef.current) imageFileInputRef.current.value = "";
      }
    },
    [busy, clearImagePlacement, layers, loading, requestImagePlacementPreview],
  );

  const updateImagePlacement = useCallback(
    (placement: MapImagePlacement, settled: boolean) => {
      const current = imagePlacementRef.current;
      if (!current || current.confirming) return;
      const next = { ...current, placement, error: undefined };
      imagePlacementRef.current = next;
      setImagePlacement(next);
      if (settled) void requestImagePlacementPreview(placement);
    },
    [requestImagePlacementPreview],
  );

  const confirmImagePlacement = useCallback(async () => {
    const current = imagePlacementRef.current;
    const currentBootstrap = bootstrapRef.current;
    const currentCandidate = candidateRef.current;
    if (
      !current ||
      !currentBootstrap ||
      !currentCandidate ||
      current.confirming ||
      !current.report ||
      current.report.protectedConflicts > 0 ||
      !imagePlacementPreviewIsFresh(current, currentCandidate.revisionKey)
    ) {
      return;
    }
    const confirming = { ...current, confirming: true, error: undefined };
    imagePlacementRef.current = confirming;
    setImagePlacement(confirming);
    try {
      const response = await mapImageConfirm({
        sessionId: currentBootstrap.session.id,
        attachmentId: current.attachment.id,
        revisionKey: currentCandidate.revisionKey,
        placement: current.placement,
        previewDigest: current.report.tileGridSha256,
        previewSequence: current.acceptedSequence,
      });
      if (response.previewSequence !== current.acceptedSequence) {
        throw new Error(i18n.t("map.app.previewSequence"));
      }
      candidateRef.current = response.candidate;
      setCandidate(response.candidate);
      setMentions((chips) => staleMentions(chips, response.candidate));
      setView("candidate");
      clearImagePlacement(false);
      await refreshObjects(currentBootstrap.session.id);
    } catch (reason) {
      const latest = imagePlacementRef.current;
      if (latest?.attachment.id === current.attachment.id) {
        const failed = {
          ...latest,
          confirming: false,
          error: String(reason),
        };
        imagePlacementRef.current = failed;
        setImagePlacement(failed);
      }
    }
  }, [clearImagePlacement, refreshObjects]);

  const requestStampPlacementPreview = useCallback(
    async (destination: StampDestination) => {
      const current = stampPlacementRef.current;
      const currentBootstrap = bootstrapRef.current;
      const currentCandidate = candidateRef.current;
      if (!current || !currentBootstrap || !currentCandidate) return;
      const sequence = ++stampPreviewSequenceRef.current;
      const pending: DirectStampPlacement = {
        ...current,
        destination,
        requestedSequence: sequence,
        previewLoading: true,
        error: undefined,
      };
      stampPlacementRef.current = pending;
      setStampPlacement(pending);
      try {
        const report = await mapStampPreview({
          sessionId: currentBootstrap.session.id,
          revisionKey: currentCandidate.revisionKey,
          source: current.source,
          destinations: [destination],
        });
        const latest = stampPlacementRef.current;
        if (
          !latest ||
          latest.selection.id !== current.selection.id ||
          stampPreviewSequenceRef.current !== sequence ||
          latest.destination.x !== destination.x ||
          latest.destination.y !== destination.y ||
          candidateRef.current?.revisionKey !== currentCandidate.revisionKey
        ) {
          return;
        }
        const accepted: DirectStampPlacement = {
          ...latest,
          report,
          acceptedSequence: sequence,
          previewLoading: false,
          error: undefined,
        };
        stampPlacementRef.current = accepted;
        setStampPlacement(accepted);
      } catch (reason) {
        const latest = stampPlacementRef.current;
        if (
          latest?.selection.id === current.selection.id &&
          stampPreviewSequenceRef.current === sequence
        ) {
          const failed = {
            ...latest,
            previewLoading: false,
            error: String(reason),
          };
          stampPlacementRef.current = failed;
          setStampPlacement(failed);
        }
      }
    },
    [],
  );

  const beginStampPlacement = useCallback(
    (
      selection: SavedSelection,
      source: MapStampSourceRef = {
        kind: "candidateSelection",
        selectionId: selection.id,
        snapshotHash: selection.snapshotHash,
      },
    ) => {
      const currentCandidate = candidateRef.current;
      if (
        !currentCandidate ||
        currentCandidate.stale ||
        busy ||
        turnInFlightRef.current ||
        loading
      ) {
        return;
      }
      clearImagePlacement(true);
      clearStampPlacement();
      const width = selection.bounds.right - selection.bounds.left;
      const height = selection.bounds.bottom - selection.bounds.top;
      const destination = {
        x: Math.min(
          selection.bounds.right,
          Math.max(0, currentCandidate.baseline.width - width),
        ),
        y: Math.min(
          selection.bounds.top,
          Math.max(0, currentCandidate.baseline.height - height),
        ),
      };
      const next: DirectStampPlacement = {
        selection,
        source,
        destination,
        requestedSequence: 0,
        acceptedSequence: -1,
        previewLoading: false,
        confirming: false,
      };
      stampPlacementRef.current = next;
      setStampPlacement(next);
      setActiveCells(new Set());
      setSelectedObject(null);
      setView("candidate");
      const stampLayers =
        selection.layers.length === 0 ? allLayers : selection.layers;
      setLayers((current) => Array.from(new Set([...current, ...stampLayers])));
      void requestStampPlacementPreview(destination);
    },
    [
      busy,
      clearImagePlacement,
      clearStampPlacement,
      loading,
      requestStampPlacementPreview,
    ],
  );

  const updateStampPlacement = useCallback(
    (destination: StampDestination, settled: boolean) => {
      const current = stampPlacementRef.current;
      if (!current || current.confirming) return;
      const next = { ...current, destination, error: undefined };
      stampPlacementRef.current = next;
      setStampPlacement(next);
      if (settled) void requestStampPlacementPreview(destination);
    },
    [requestStampPlacementPreview],
  );

  const confirmStampPlacement = useCallback(
    async (collisionPolicy: StampCollisionPolicy) => {
      const current = stampPlacementRef.current;
      const currentBootstrap = bootstrapRef.current;
      const currentCandidate = candidateRef.current;
      if (
        !current ||
        !currentBootstrap ||
        !currentCandidate ||
        current.confirming ||
        !current.report ||
        current.previewLoading ||
        current.requestedSequence !== current.acceptedSequence ||
        current.report.outsideAuthorityCells > 0 ||
        current.report.protectedCells > 0
      ) {
        return;
      }
      const confirming = { ...current, confirming: true, error: undefined };
      stampPlacementRef.current = confirming;
      setStampPlacement(confirming);
      try {
        const response = await mapStampConfirm({
          sessionId: currentBootstrap.session.id,
          revisionKey: currentCandidate.revisionKey,
          source: current.source,
          destinations: [current.destination],
          collisionPolicy,
        });
        candidateRef.current = response.candidate;
        setCandidate(response.candidate);
        setMentions((chips) => staleMentions(chips, response.candidate));
        setView("candidate");
        clearStampPlacement();
        await refreshObjects(currentBootstrap.session.id);
      } catch (reason) {
        const latest = stampPlacementRef.current;
        if (latest?.selection.id === current.selection.id) {
          const failed = {
            ...latest,
            confirming: false,
            error: String(reason),
          };
          stampPlacementRef.current = failed;
          setStampPlacement(failed);
        }
      }
    },
    [clearStampPlacement, refreshObjects],
  );

  const beginImportedStampPlacement = useCallback(
    (stamp: ImportedStampView) => {
      beginStampPlacement(importedSelection(stamp), {
        kind: "imported",
        importId: stamp.id,
        snapshotHash: stamp.snapshotHash,
      });
    },
    [beginStampPlacement],
  );

  const deleteImportedStamp = useCallback(
    async (stamp: ImportedStampView) => {
      if (!window.confirm(i18n.t("map.app.deleteImportedConfirm", { label: stamp.label }))) return;
      try {
        await mapImportStampDelete(stamp.id);
        await refreshImportedEntries();
      } catch (reason) {
        setError(String(reason));
      }
    },
    [refreshImportedEntries],
  );

  /** Send a message composed while a request runs to that request. */
  const steer = useCallback(
    async (text: string, attachments: ChatAttachment[]) => {
      if (!bootstrap) return;
      if (mentions.some((chip) => chip.stale)) {
        setError(
          i18n.t("map.app.staleMentions"),
        );
        return;
      }
      const steerId = crypto.randomUUID();
      const mapMentions = mentions.map((chip) => chip.mention);
      updatePendingSteers((current) => [
        ...current,
        { steerId, text: text.trim(), attachments, mentions: [], mapMentions },
      ]);
      try {
        const result = await mapChatSteer({
          sessionId: bootstrap.session.id,
          steerId,
          text: withSketchNotes(text, attachments),
          attachments: attachments.map((attachment) => attachment.id),
          mentions: mapMentions,
        });
        if (result === "no_turn") {
          setUnsentSteers((current) => [...current, steerId]);
        }
      } catch (reason) {
        updatePendingSteers((current) =>
          current.filter((pending) => pending.steerId !== steerId),
        );
        setEditDraft({ text, attachments });
        setError(i18n.t("map.app.steerFailed", { reason: String(reason) }));
      }
    },
    [bootstrap, mentions, updatePendingSteers],
  );

  const send = useCallback(
    async (text: string, attachments: ChatAttachment[], imagePlacement = false) => {
      if (!bootstrap || !candidate || busy) return;
      if (turnInFlight) {
        await steer(text, attachments);
        return;
      }
      const compactRequested =
        text.trim() === "/compact" &&
        mentions.length === 0 &&
        attachments.length === 0;
      if (compactRequested) {
        setBusy(true);
        logSequenceRef.current += 1;
        setConversation((entries) => [
          ...entries,
          {
            id: logSequenceRef.current,
            kind: "info",
            text: i18n.t("map.app.compacting"),
          },
        ]);
        try {
          await compactSession(bootstrap.session.id);
          logSequenceRef.current += 1;
          setConversation((entries) => [
            ...entries,
            {
              id: logSequenceRef.current,
              kind: "ok",
              text: i18n.t("map.app.compacted"),
            },
          ]);
        } catch (reason) {
          logSequenceRef.current += 1;
          setConversation((entries) => [
            ...entries,
            {
              id: logSequenceRef.current,
              kind: "error",
              text: i18n.t("map.app.compactFailed", { reason: String(reason) }),
            },
          ]);
        } finally {
          setBusy(false);
        }
        return;
      }

      if (mentions.some((chip) => chip.stale)) {
        setError(
          i18n.t("map.app.staleMentions"),
        );
        return;
      }
      const activeMentions = mentions;
      if (
        !text.trim() &&
        activeMentions.length === 0 &&
        attachments.length === 0
      ) {
        return;
      }
      recoveredTurnRef.current = false;
      turnTextArchivedRef.current = false;
      lastRunCancelledRef.current = false;
      deferredSteerRowsRef.current = [];
      eventRevisionRef.current = candidate.revisionKey;
      clearLiveDraftPreview();
      logSequenceRef.current += 1;
      setConversation((entries) => [
        ...entries,
        {
          id: logSequenceRef.current,
          kind: "you",
          text:
            text.trim() ||
            (activeMentions.length > 0
              ? i18n.t("map.runAdoption.mentions")
              : i18n.t("map.runAdoption.attachments")),
          mapMentions: activeMentions.map((chip) => chip.mention),
          attachments,
        },
      ]);
      resetTurn();
      turnEndedRef.current = false;
      markTurnInFlight(true);
      setAsk(undefined);
      try {
        const next = await mapChat({
          sessionId: bootstrap.session.id,
          text: withSketchNotes(text, attachments),
          attachments: attachments.map((attachment) => attachment.id),
          candidateRevision: candidate.currentRevision,
          mentions: activeMentions.map((chip) => chip.mention),
          ...(imagePlacement ? { imagePlacement: true } : {}),
        });
        setCandidate(next);
        candidateRef.current = next;
        setMentions((chips) => staleMentions(chips, next));
        await refreshObjects(bootstrap.session.id);
      } catch (reason) {
        if (!turnEndedRef.current) {
          turnEndedRef.current = true;
          placeSteerRows(true);
          archiveCurrentTurn();
          logSequenceRef.current += 1;
          setConversation((entries) => [
            ...entries,
            {
              id: logSequenceRef.current,
              kind: "error",
              text: String(reason),
            },
          ]);
        }
      } finally {
        if (!turnEndedRef.current) {
          turnEndedRef.current = true;
          placeSteerRows(true);
          archiveCurrentTurn();
        }
        clearLiveDraftPreview();
        eventRevisionRef.current = "";
        markTurnInFlight(false);
      }
    },
    [
      archiveCurrentTurn,
      clearLiveDraftPreview,
      bootstrap,
      busy,
      candidate,
      markTurnInFlight,
      mentions,
      placeSteerRows,
      refreshObjects,
      resetTurn,
      steer,
      turnInFlight,
    ],
  );

  // A steer that found no running request is sent as an ordinary request once
  // this window's turn has ended; one that carries map mentions goes back to
  // the composer, since its snapshots name the revision that request replaced.
  useEffect(() => {
    if (turnInFlight || busy || unsentSteers.length === 0) return;
    const [steerId, ...rest] = unsentSteers;
    setUnsentSteers(rest);
    const unsent = pendingSteersRef.current.find(
      (pending) => pending.steerId === steerId,
    );
    if (unsent === undefined) return;
    updatePendingSteers((current) =>
      current.filter((pending) => pending.steerId !== steerId),
    );
    if (unsent.mapMentions.length > 0 || lastRunCancelledRef.current) {
      setEditDraft({ text: unsent.text, attachments: unsent.attachments });
      return;
    }
    void send(unsent.text, unsent.attachments);
  }, [busy, send, turnInFlight, unsentSteers, updatePendingSteers]);

  const cancelTurn = useCallback(async () => {
    if (!bootstrap || !turnInFlightRef.current || busy) return;
    turnEndedRef.current = true;
    lastRunCancelledRef.current = true;
    recoveredTurnRef.current = false;
    eventRevisionRef.current = "";
    clearLiveDraftPreview();
    placeSteerRows(true);
    archiveCurrentTurn();
    setAsk(undefined);
    markTurnInFlight(false);
    setBusy(true);
    try {
      await mapCancel(bootstrap.session.id);
      logSequenceRef.current += 1;
      setConversation((entries) => [
        ...entries,
        {
          id: logSequenceRef.current,
          kind: "info",
          text: i18n.t("map.app.cancelled"),
        },
      ]);
    } catch (reason) {
      setError(i18n.t("map.app.cancelFailed", { reason: String(reason) }));
    } finally {
      setBusy(false);
    }
  }, [
    archiveCurrentTurn,
    placeSteerRows,
    bootstrap,
    busy,
    clearLiveDraftPreview,
    markTurnInFlight,
  ]);

  const updateCandidate = useCallback(
    async (operation: () => Promise<CandidateStateView>) => {
      setBusy(true);
      try {
        const next = await operation();
        candidateRef.current = next;
        setCandidate(next);
        setMentions((chips) => staleMentions(chips, next));
        if (bootstrap) await refreshObjects(bootstrap.session.id);
      } catch (reason) {
        setError(String(reason));
      } finally {
        setBusy(false);
      }
    },
    [bootstrap, refreshObjects],
  );

  const mutateSourceAndReload = useCallback(
    async (operation: () => Promise<CandidateStateView>) => {
      setBusy(true);
      try {
        await operation();
        await reload();
      } catch (reason) {
        setError(String(reason));
      } finally {
        setBusy(false);
      }
    },
    [reload],
  );

  // Save errors stay inside the properties dialog; `reload` reports its own failures.
  const savePropertiesAndReload = useCallback(
    async (properties: MapPropertiesRequest) => {
      const sessionId = bootstrapRef.current?.session.id;
      if (!sessionId) throw new Error(i18n.t("map.app.sessionNotOpen"));
      setBusy(true);
      try {
        await saveMapProperties({ sessionId, properties });
      } finally {
        setBusy(false);
      }
      await reload();
    },
    [reload],
  );
  const renderedMapSource = useMemo(() => {
    if (!bootstrap || !candidate) return null;
    const draftVisible =
      liveDraft !== null &&
      liveDraft.candidateRevision === candidate.revisionKey &&
      view === "candidate";
    const renderedMapView: MapView = draftVisible ? "draft" : view;
    const revisionKey = draftVisible
      ? `${candidate.revisionKey}|draft:${liveDraft.requestId}:${liveDraft.generation}`
      : candidate.revisionKey;
    return candidateMapRenderSource({
      sessionId: bootstrap.session.id,
      revisionKey,
      view: renderedMapView,
      requestId: draftVisible ? liveDraft.requestId : undefined,
    });
  }, [bootstrap, candidate, liveDraft, view]);


  if (loading && !bootstrap) {
    return <div className="flex h-dvh items-center justify-center bg-background text-sm text-muted-foreground">{t("map.app.loading")}</div>;
  }
  if (!bootstrap || !candidate) {
    return (
      <main className="flex h-dvh items-center justify-center bg-background p-6 text-foreground">
        <section className="max-w-lg rounded-xl border border-border bg-card p-6 text-center shadow-xl">
          <Layers3 className="mx-auto size-10 text-muted-foreground" aria-hidden="true" />
          <h1 className="mt-3 text-lg font-semibold">{t("map.app.cannotOpen")}</h1>
          <p className="mt-2 text-sm text-muted-foreground">{error || t("map.app.noOpenMapName")}</p>
          <div className="mt-4 flex justify-center gap-2">
            <Button type="button" onClick={() => void reload()}><RefreshCw className="size-4" />{t("map.app.retry")}</Button>
            <Button
              type="button"
              variant="outline"
              onClick={() => {
                void invoke("map_agent_focus_main");
                void getCurrentWindow().close();
              }}
            >
              {t("map.app.toMain")}
            </Button>
          </div>
        </section>
      </main>
    );
  }

  const locations = objects.flatMap((item) => (item.location ? [item.location] : []));
  const selectedMention = mentions.find((chip) => chip.id === selectedMentionId);
  const latestDiff = candidate.revisions.find(
    (revision) => revision.revision === candidate.currentRevision,
  )?.diff;
  const liveDraftVisible =
    liveDraft !== null &&
    liveDraft.candidateRevision === candidate.revisionKey &&
    view === "candidate";
  const renderedView: MapView = liveDraftVisible ? "draft" : view;
  const renderedObjects = liveDraftVisible ? draftObjects : objects;
  const imagePreviewFresh =
    imagePlacement !== null &&
    imagePlacementPreviewIsFresh(imagePlacement, candidate.revisionKey);
  const imageCanConfirm =
    imagePreviewFresh &&
    imagePlacement.report !== undefined &&
    imagePlacement.report.protectedConflicts === 0 &&
    !imagePlacement.previewLoading &&
    !imagePlacement.confirming;
  const stampPreviewFresh =
    stampPlacement !== null &&
    stampPlacement.requestedSequence === stampPlacement.acceptedSequence;
  const stampCanConfirm =
    stampPreviewFresh &&
    stampPlacement.report !== undefined &&
    stampPlacement.report.outsideAuthorityCells === 0 &&
    stampPlacement.report.protectedCells === 0 &&
    stampPlacement.report.requiredLocationSlots <=
      stampPlacement.report.availableLocationSlots &&
    !stampPlacement.previewLoading &&
    !stampPlacement.confirming;
  const stampCollisionTotal = stampPlacement?.report
    ? stampLayerCountTotal(stampPlacement.report.collisions)
    : 0;



  return (
    <>
      <input
        ref={imageFileInputRef}
        type="file"
        accept="image/png,image/jpeg,image/webp,image/gif"
        className="sr-only"
        tabIndex={-1}
        aria-label={t("map.app.pickPhotoAria")}
        onChange={(event) => {
          const file = event.target.files?.[0];
          if (file) void beginImagePlacement(file);
        }}
      />
    <MapWorkbench
      selectionAnchor={imagePlacement ? null : selectionAnchor}
      toolbar={
        <MapToolbar
          candidate={candidate}
          view={view}
          busy={
            busy ||
            turnInFlight ||
            loading ||
            sessionActionBusy ||
            imagePlacement !== null ||
            stampPlacement !== null
          }
          imagePlacementActive={imagePlacement !== null}
          liveDraftActive={liveDraft !== null}
          draftRequestId={
            liveDraft !== null &&
            liveDraft.candidateRevision === candidate.revisionKey &&
            view === "candidate"
              ? liveDraft.requestId
              : undefined
          }
          onImagePlace={() => imageFileInputRef.current?.click()}
          onMapImport={() => {
            void mapAgentImportOpen().catch((reason) => setError(String(reason)));
          }}
          onProperties={() => setPropertiesOpen(true)}
          onView={setView}
          onRevert={(revision) =>
            void updateCandidate(() => candidateRevert(bootstrap.session.id, revision))
          }
          onDiscard={() => {
            if (!window.confirm(i18n.t("map.app.discardConfirm"))) return;
            setBusy(true);
            void candidateDiscard(bootstrap.session.id)
              .then(() => reload())
              .finally(() => setBusy(false));
          }}
          onApply={() => {
            const question = candidate.sourceDiverged
              ? i18n.t("map.app.applyDivergedConfirm")
              : i18n.t("map.app.applyConfirm");
            if (!window.confirm(question)) return;
            void mutateSourceAndReload(() => candidateApply(bootstrap.session.id));
          }}
          onUndo={() => {
            if (!window.confirm(i18n.t("map.app.undoConfirm"))) return;
            void mutateSourceAndReload(() => applyUndo(bootstrap.session.id));
          }}
        />
      }
      palette={
        <MapPalette
          key={bootstrap.session.id}
          sessionId={bootstrap.session.id}
          tileset={bootstrap.context.revision.tileset}
          locations={locations}
          selections={candidate.selections}
          importedEntries={importedEntries}
          onMention={handlePaletteMention}
          onStampMention={addStampMention}
          onStampPlace={beginStampPlacement}
          onImportedMention={addImportedStampMention}
          onImportedPlace={beginImportedStampPlacement}
          onImportedDelete={(stamp) => void deleteImportedStamp(stamp)}
          onLocation={handleLocationMention}
          onNewLocation={handleNewLocation}
        />
      }
      minimap={
        <MapMinimap
          renderSource={renderedMapSource!}
          width={candidate.baseline.width}
          height={candidate.baseline.height}
          view={renderedView}
          layers={layers}
          selections={candidate.selections}
          selectionFill={selectionFill}
          activeRows={minimapActiveRows}
          objects={renderedObjects}
          diffRows={diffDetails.terrainRows}
          diffMarkers={diffDetails.markers}
          viewport={mapViewport}
          onNavigate={(x, y) =>
            setViewportTarget((current) => ({
              x,
              y,
              sequence: (current?.sequence ?? 0) + 1,
            }))
          }
        />
      }
      canvas={
        <MapCanvas
          onSketchSelection={() => openSketch({ editor: true })}
          renderSource={renderedMapSource!}
          ariaLabel={t("map.app.canvasAria")}
          width={candidate.baseline.width}
          height={candidate.baseline.height}
          view={renderedView}
          layers={layers}
          selections={candidate.selections}
          selectionFill={selectionFill}
          activeCells={activeCells}
          selectionShape={selectionShape}
          selectionOperation={selectionOperation}
          interactionMode={interactionMode}
          objects={renderedObjects}
          diffRows={diffDetails.terrainRows}
          diffMarkers={diffDetails.markers}
          highlightedObjectId={highlightedObjectId}
          highlightedSelectionId={highlightedSelectionId}
          focusTarget={focusTarget}
          viewportTarget={viewportTarget}
          imagePlacement={
            imagePlacement
              ? {
                  placement: imagePlacement.placement,
                  sourceDimensions: imagePlacement.sourceDimensions,
                  bitmap:
                    imagePlacement.previewMode === "original"
                      ? imagePlacement.sourceBitmap
                      : imagePlacement.resultBitmap,
                  previewMode: imagePlacement.previewMode,
                  canConfirm: imageCanConfirm,
                }
              : undefined
          }
          stampPlacement={
            stampPlacement
              ? {
                  destination: stampPlacement.destination,
                  sourceBounds: stampPlacement.selection.bounds,
                  rows: stampPlacement.selection.rows,
                  canConfirm: stampCanConfirm,
                }
              : undefined
          }
          onActiveCells={setActiveCells}
          onCursor={setCursor}
          onObjectSelect={(object) => {
            setSelectedObject(object);
            setHighlightedObjectId(object?.id);
          }}
          onZoom={setZoom}
          onSelectionAnchor={setSelectionAnchor}
          onViewportChange={setMapViewport}
          onImagePlacement={updateImagePlacement}
          onImageConfirm={() => void confirmImagePlacement()}
          onImageCancel={() => clearImagePlacement(true)}
          onStampPlacement={updateStampPlacement}
          onStampConfirm={() => {
            if (stampCanConfirm && stampCollisionTotal === 0) {
              void confirmStampPlacement("merge");
            }
          }}
          onStampCancel={clearStampPlacement}
        />
      }
      selectionToolbar={
        <div className="space-y-2">
          {error && (
            <div role="alert" className="mx-auto flex max-w-xl items-center gap-2 rounded-lg border border-destructive/50 bg-destructive/90 px-3 py-2 text-xs text-white shadow-xl">
              <span className="min-w-0 flex-1">{error}</span>
              <Button type="button" size="icon" variant="ghost" className="min-h-11 min-w-11" aria-label={t("map.dismissError")} onClick={() => setError("")}>
                <X className="size-4" aria-hidden="true" />
              </Button>
            </div>
          )}
          {imagePlacement ? (
            <ImagePlacementControls
              fileName={imagePlacement.attachment.name}
              sourceDimensions={imagePlacement.sourceDimensions}
              placement={imagePlacement.placement}
              mapWidth={candidate.baseline.width}
              mapHeight={candidate.baseline.height}
              previewMode={imagePlacement.previewMode}
              report={imagePlacement.report}
              previewFresh={imagePreviewFresh}
              previewLoading={imagePlacement.previewLoading}
              confirming={imagePlacement.confirming}
              error={imagePlacement.error}
              onPlacement={updateImagePlacement}
              onPreviewMode={(previewMode) => {
                const current = imagePlacementRef.current;
                if (!current) return;
                const next = { ...current, previewMode };
                imagePlacementRef.current = next;
                setImagePlacement(next);
              }}
              onConfirm={() => void confirmImagePlacement()}
              onCancel={() => clearImagePlacement(true)}
            />
          ) : stampPlacement ? (
            <StampPlacementControls
              selection={stampPlacement.selection}
              sourceKind={stampPlacement.source.kind}
              destination={stampPlacement.destination}
              mapWidth={candidate.baseline.width}
              mapHeight={candidate.baseline.height}
              report={stampPlacement.report}
              previewFresh={stampPreviewFresh}
              previewLoading={stampPlacement.previewLoading}
              confirming={stampPlacement.confirming}
              error={stampPlacement.error}
              onDestination={(destination) => updateStampPlacement(destination, true)}
              onConfirm={(policy) => void confirmStampPlacement(policy)}
              onCancel={clearStampPlacement}
            />
          ) : (
            <>
          <SelectionToolbar
            onSketch={() => openSketch({ editor: true })}
            activeCells={activeCells}
            shape={selectionShape}
            operation={selectionOperation}
            role={selectionRole}
            allowedLayers={selectionLayers}
            label={selectionLabel}
            interactionMode={interactionMode}
            savedSelections={candidate.selections}
            onShape={setSelectionShape}
            onOperation={(operation) => {
              setSelectionOperation(operation);
              if (operation === "clear") setActiveCells(new Set());
            }}
            onRole={setSelectionRole}
            onLayers={setSelectionLayers}
            onLabel={setSelectionLabel}
            onInteractionMode={setInteractionMode}
            onCells={setActiveCells}
            onSave={() => void saveActiveSelection().then(() => setActiveCells(new Set())).catch((reason) => setError(String(reason)))}
            onMention={() => void saveActiveSelection().then((selection) => {
              addRegionMention(selection);
              setActiveCells(new Set());
            }).catch((reason) => setError(String(reason)))}
            onClear={() => setActiveCells(new Set())}
            onLoadSelection={loadSelection}
            onDeleteSelection={(selection) => {
              if (stampPlacementRef.current?.selection.id === selection.id) {
                clearStampPlacement();
              }
              void deleteSelection(bootstrap.session.id, selection.id)
                .then((next) => {
                  setCandidate(next);
                  setMentions((chips) => staleMentions(chips, next));
                })
                .catch((reason) => setError(String(reason)));
            }}
          />
          {selectedObject && interactionMode === "inspect" && (
            <div className="mx-auto flex w-fit items-center gap-2 rounded-lg border border-border bg-card/95 p-2 shadow-xl">
              <Box className="size-4" aria-hidden="true" />
              <span className="text-xs">{t("map.app.objectHit", { kind: selectedObject.kind })}</span>
              <Button
                type="button"
                size="sm"
                disabled={liveDraftVisible}
                title={
                  liveDraftVisible
                    ? t("map.app.draftObjectBlocked")
                    : undefined
                }
                onClick={addSelectedObjectMention}
              >
                {t("map.selection.addToPrompt")}
              </Button>
              <Button type="button" size="icon" variant="ghost" className="min-h-11 min-w-11" aria-label={t("map.app.deselectObject")} onClick={() => {
                setSelectedObject(null);
                setHighlightedObjectId(undefined);
              }}>
                <X className="size-4" />
              </Button>
            </div>
          )}
            </>
          )}
        </div>
      }
      agent={
        <MapAgentPanel
          sketchMap={{
            ...renderedMapSource!, width: candidate.baseline.width, height: candidate.baseline.height,
            cells: activeCells, locations, viewport: mapViewport, layers,
          }}
          sessionName={bootstrap.session.name}
          conversation={conversation}
          turn={turn}
          pendingSteers={pendingSteers}
          live={turnInFlight}
          actionBusy={
            busy ||
            messageActionBusy ||
            imagePlacement !== null ||
            stampPlacement !== null
          }
          contextUsage={contextUsage}
          modelSettings={modelSettings && {
            ...modelSettings,
            models: [...modelSettings.models, ...readyModels.filter((model) => model.provider !== modelSettings.provider)],
          }}
          modelSettingsBusy={modelSettingsBusy}
          mentions={mentions}
          selectedMentionId={selectedMentionId}
          ask={ask}
          selections={candidate.selections}
          locations={locations}
          mapWidth={candidate.baseline.width}
          mapHeight={candidate.baseline.height}
          draftScope={`${bootstrap.session.id}|${bootstrap.context.revision.projectId}|${bootstrap.context.revision.fileSha256}`}
          conversationResumeError={conversationResumeError}
          conversationResetBusy={conversationResetBusy}
          onConversationReset={() => void resetConversation()}
          onEditMessage={(entry) => void editMessage(entry)}
          editDisabled={busy || turnInFlight || messageActionBusy}
          editDraft={editDraft}
          onSend={(text, attachments, imagePlacement) =>
            void send(text, attachments, imagePlacement)
          }
          onCancel={() => void cancelTurn()}
          onStageAttachment={stageAttachment}
          onProjectFileSearch={projectFiles.search}
          onReadProjectFile={projectFiles.read}
          onDiscardAttachment={discardAttachment}
          onModelSettingsChange={handleModelSettingsChange}
          onModelSettingsReload={() => void loadModelSettings()}
          onLocationMention={handleLocationMention}
          onRegionMention={addRegionMention}
          onMentionSelect={(id) => {
            setSelectedMentionId(id);
            const chip = mentions.find((item) => item.id === id);
            if (chip?.mention.kind === "region" || chip?.mention.kind === "stamp") {
              const selectionId = chip.mention.selectionId;
              const selection = candidate.selections.find(
                (item) => item.id === selectionId,
              );
              if (selection) loadSelection(selection);
            }
          }}
          onMentionRemove={(id) => {
            setMentions((chips) => chips.filter((chip) => chip.id !== id));
            if (selectedMentionId === id) setSelectedMentionId(undefined);
          }}
          onMentionFind={(id) => {
            const chip = mentions.find((item) => item.id === id);
            if (!chip) return;
            if (chip.mention.kind === "region" || chip.mention.kind === "stamp") {
              const selectionId = chip.mention.selectionId;
              const selection = candidate.selections.find(
                (item) => item.id === selectionId,
              );
              if (!selection) return;
              setActiveCells(rowsToCells(selection.rows));
              setHighlightedSelectionId(selection.id);
              setFocusTarget((current) => ({
                bounds: selection.bounds,
                sequence: (current?.sequence ?? 0) + 1,
              }));
            } else if (chip.mention.kind === "object") {
              const objectId =
                `${chip.mention.objectRef.kind}:${chip.mention.objectRef.ordinal}:${chip.mention.objectRef.semanticFingerprint}`;
              setHighlightedObjectId(objectId);
              setFocusTarget((current) => ({
                objectId,
                sequence: (current?.sequence ?? 0) + 1,
              }));
            } else if (chip.mention.kind === "location") {
              const objectId = `location:${chip.mention.locationId}`;
              setHighlightedObjectId(objectId);
              setFocusTarget((current) => ({
                objectId,
                sequence: (current?.sequence ?? 0) + 1,
              }));
            }
          }}
          onMentionHighlight={(id) => {
            const chip = mentions.find((item) => item.id === id);
            setHighlightedSelectionId(
              chip?.mention.kind === "region" || chip?.mention.kind === "stamp"
                ? chip.mention.selectionId
                : undefined,
            );
            if (chip?.mention.kind === "object") {
              setHighlightedObjectId(
                `${chip.mention.objectRef.kind}:${chip.mention.objectRef.ordinal}:${chip.mention.objectRef.semanticFingerprint}`,
              );
            } else if (chip?.mention.kind === "location") {
              setHighlightedObjectId(`location:${chip.mention.locationId}`);
            } else {
              setHighlightedObjectId(undefined);
            }
          }}
          onQualifierChange={(qualifiers: MentionQualifiers) => {
            if (!selectedMention || selectedMention.mention.kind !== "palette") return;
            setMentions((chips) =>
              chips.map((chip) =>
                chip.id === selectedMention.id && chip.mention.kind === "palette"
                  ? { ...chip, mention: { ...chip.mention, qualifiers } }
                  : chip,
              ),
            );
          }}
          onAskTouch={(requestId) =>
            invoke<number>("ask_touch", { sessionId: bootstrap.session.id, requestId })
          }
          onAskSubmit={(requestId, answers: Record<string, AskAnswer>) => {
            setAsk((current) => current ? { ...current, submitting: true } : current);
            void invoke("ask_response", {
              sessionId: bootstrap.session.id,
              requestId,
              answers,
            })
              .then(() => setAsk(undefined))
              .catch((reason) => {
                setError(String(reason));
                setAsk((current) => current ? { ...current, submitting: false } : current);
              });
          }}
          onHistory={() => {
            setSessionHistoryOpen(true);
            void refreshSessionHistory();
          }}
        />
      }
      status={
        <div className="flex min-w-0 flex-1 items-center gap-3 overflow-hidden">
          <span className="shrink-0 font-mono text-[11px] text-cyan-300">
            {cursor ? `tile ${cursor.x},${cursor.y} · px ${cursor.x * 32},${cursor.y * 32}` : "cursor —"}
          </span>
          <span className="shrink-0 text-[11px] text-muted-foreground">zoom {(zoom * 100).toFixed(0)}%</span>
          <span className="shrink-0 text-[11px] text-muted-foreground">{t("map.app.status", { cells: activeCells.size.toLocaleString(), objects: objects.length.toLocaleString() })}</span>
          <div className="flex shrink-0 gap-1" aria-label={t("map.app.visibleLayers")}>
            {allLayers.map((layer) => (
              <button
                key={layer}
                type="button"
                className={`min-h-7 rounded-md px-2 text-[11px] font-medium transition-colors ${layers.includes(layer) ? "bg-primary/15 text-primary" : "text-muted-foreground hover:bg-muted hover:text-foreground"}`}
                aria-pressed={layers.includes(layer)}
                onClick={() => setLayers((visible) => visible.includes(layer) ? visible.filter((item) => item !== layer) : [...visible, layer])}
              >
                {layer}
              </button>
            ))}
          </div>
          <label
            className="flex shrink-0 cursor-pointer items-center gap-1.5 text-[11px] text-muted-foreground"
            title={t("map.app.outlineOnlyTitle")}
          >
            <Switch
              checked={!selectionFill}
              aria-label={t("map.app.outlineOnly")}
              className="scale-90"
              onCheckedChange={(checked) => setSelectionFill(!checked)}
            />
            {t("map.app.outlineOnly")}
          </label>
          <div className="min-w-0 flex-1 overflow-hidden">
            <CandidateControls candidate={candidate} details={diffDetails} />
          </div>
          {latestDiff && (latestDiff.outsideTarget > 0 || latestDiff.protected > 0) && (
            <span className="shrink-0 text-[11px] text-destructive">{t("map.app.authorityViolation")}</span>
          )}
          <LocateFixed className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        </div>
      }
      />
      <MapPropertiesDialog
        open={propertiesOpen}
        context={bootstrap.context}
        candidate={candidate}
        busy={busy || turnInFlight || sessionActionBusy}
        onOpenChange={setPropertiesOpen}
        onSave={savePropertiesAndReload}
      />
      <MapSessionHistoryDialog
        open={sessionHistoryOpen}
        sessions={mapSessions}
        activeId={bootstrap.session.id}
        loading={sessionHistoryLoading}
        busy={busy || turnInFlight || sessionActionBusy}
        onOpenChange={(open) => {
          setSessionHistoryOpen(open);
          if (open) void refreshSessionHistory();
        }}
        onReload={() => void refreshSessionHistory()}
        onCreate={() => void createSession()}
        onLoad={(sessionId) => void loadSession(sessionId)}
        onRename={(sessionId, name) => void renameSession(sessionId, name)}
        onDelete={(sessionId) => void deleteSession(sessionId)}
      />
    </>
  );
}
