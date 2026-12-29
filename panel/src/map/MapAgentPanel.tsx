import type { SketchMap } from "@/sketch/model";
import { useTranslation } from "react-i18next";
import { History, RotateCcw, TriangleAlert } from "lucide-react";

import type { ProjectFileSuggestion } from "@/lib/projectFiles";
import { AskCard } from "@/components/AskCard";
import { ConversationLog } from "@/components/ConversationLog";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import type {
  ChatAttachment,
  ContextUsage,
  ReasoningSelection,
  SessionModelSettings,
} from "@/lib/ipc";
import type { AskAnswer, AskQuestion } from "@/lib/protocol";
import type { LogEntry, PendingSteer, TurnState } from "@/state/store";
import type {
  MapLocation,
  MapMentionSnapshot,
  MentionChip,
  MentionQualifiers,
  SavedSelection,
} from "./mapProtocol";
import { MentionTray } from "./MentionTray";
import { QualifierEditor } from "./QualifierEditor";
import { MapPromptInput, type MapPromptDraft } from "./MapPromptInput";

export interface MapConversationEntry extends LogEntry {
  mapMentions?: MapMentionSnapshot[];
  /** The Map request a "you" entry started; lets a re-opened window skip a run it already shows. */
  requestId?: string;
}

export interface MapAgentPanelProps {
  sketchMap?: SketchMap;
  sessionName: string;
  conversation: MapConversationEntry[];
  turn: TurnState;
  live: boolean;
  /** Messages sent to the running request that it has not received yet. */
  pendingSteers?: readonly PendingSteer[];
  actionBusy?: boolean;
  contextUsage?: ContextUsage | null;
  modelSettings?: SessionModelSettings | null;
  modelSettingsBusy?: boolean;
  mentions: MentionChip[];
  selectedMentionId?: string;
  ask?: {
    requestId: string;
    questions: AskQuestion[];
    submitting: boolean;
    waitSeconds?: number;
    receivedAt?: number;
  };
  selections: SavedSelection[];
  /** Candidate locations offered by the prompt's `@` completion. */
  locations?: MapLocation[];
  mapWidth: number;
  mapHeight: number;
  draftScope: string;
  /** Why the saved provider conversation could not be resumed; chat is blocked until reset. */
  conversationResumeError?: string | null;
  conversationResetBusy?: boolean;
  onConversationReset?(): void;
  /** Rewind from a user message and restore it into the prompt for editing. */
  onEditMessage?(entry: MapConversationEntry): void;
  /** Disable the edit actions while a rewind is settling in the core. */
  editDisabled?: boolean;
  /** A past user message restored for editing after a successful rewind. */
  editDraft?: MapPromptDraft | null;
  onSend(text: string, attachments: ChatAttachment[], imagePlacement: boolean): void;
  onCancel(): void;
  onStageAttachment?(file: File): Promise<ChatAttachment>;
  onProjectFileSearch?(query: string): Promise<ProjectFileSuggestion[]>;
  onReadProjectFile?(file: ProjectFileSuggestion): Promise<File>;
  onDiscardAttachment?(id: string): Promise<void>;
  onModelSettingsChange?(
    model: string,
    reasoning: ReasoningSelection | undefined,
    provider?: SessionModelSettings["provider"],
  ): void;
  onModelSettingsReload?(): void;
  onLocationMention?(location: MapLocation): void;
  onRegionMention?(selection: SavedSelection): void;
  onMentionSelect(id: string): void;
  onMentionRemove(id: string): void;
  onMentionFind(id: string): void;
  onMentionHighlight(id?: string): void;
  onQualifierChange(qualifiers: MentionQualifiers): void;
  onAskSubmit(requestId: string, answers: Record<string, AskAnswer>): void;
  /** The user typed or picked on a question card; resolves to the seconds left. */
  onAskTouch(requestId: string): Promise<number>;
  onHistory(): void;
}

export function MapAgentPanel({
  sessionName,
  conversation,
  turn,
  live,
  pendingSteers,
  actionBusy = false,
  contextUsage,
  modelSettings,
  modelSettingsBusy,
  mentions,
  selectedMentionId,
  ask,
  selections,
  locations = [],
  mapWidth,
  mapHeight,
  draftScope,
  conversationResumeError,
  conversationResetBusy = false,
  onConversationReset,
  onEditMessage,
  editDisabled = false,
  editDraft,
  onSend,
  onCancel,
  onStageAttachment,
  sketchMap,
  onProjectFileSearch,
  onReadProjectFile,
  onDiscardAttachment,
  onModelSettingsChange,
  onModelSettingsReload,
  onLocationMention,
  onRegionMention,
  onMentionSelect,
  onMentionRemove,
  onMentionFind,
  onMentionHighlight,
  onQualifierChange,
  onAskSubmit,
  onAskTouch,
  onHistory,
}: MapAgentPanelProps) {
  const { t } = useTranslation();
  const selected = mentions.find((chip) => chip.id === selectedMentionId);
  return (
    <aside className="flex h-full min-h-0 min-w-0 flex-col border-l border-border bg-card/60">
      <div className="flex min-h-14 items-center gap-2 border-b border-border px-3 py-2">
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-sm font-semibold" title={sessionName}>
            {sessionName}
          </h2>
          <p className="truncate text-[11px] text-muted-foreground">
            {t("map.panel.subtitle")}
          </p>
        </div>
        <Button
          type="button"
          size="icon"
          variant="ghost"
          className="size-11 shrink-0"
          aria-label={t("map.panel.openHistory")}
          onClick={onHistory}
        >
          <History className="size-4" aria-hidden="true" />
        </Button>
      </div>
      <ConversationLog
        log={conversation}
        phase={live ? "thinking" : "ready"}
        turn={turn}
        pendingSteers={pendingSteers}
        emptyTitle={t("map.panel.emptyTitle")}
        emptyDescription={t("map.panel.emptyDescription")}
        onEditMessage={
          onEditMessage
            ? (entry) => onEditMessage(entry as MapConversationEntry)
            : undefined
        }
        editDisabled={editDisabled}
        renderUserMeta={(entry) => {
          const count =
            (entry as MapConversationEntry).mapMentions?.length ?? 0;
          return count > 0 ? (
            <span className="text-[11px] text-primary">
              {t("map.panel.mentionCount", { count })}
            </span>
          ) : null;
        }}
        tail={
          ask ? (
            <AskCard
              requestId={ask.requestId}
              questions={ask.questions}
              submitting={ask.submitting}
              waitSeconds={ask.waitSeconds}
              receivedAt={ask.receivedAt}
              onSubmit={(answers) => onAskSubmit(ask.requestId, answers)}
              onInteract={() => onAskTouch(ask.requestId)}
            />
          ) : undefined
        }
      />

      {conversationResumeError && (
        <Alert variant="destructive" className="mx-3 mb-2">
          <TriangleAlert aria-hidden="true" />
          <AlertTitle>{t("map.panel.resumeFailedTitle")}</AlertTitle>
          <AlertDescription>
            <p>{conversationResumeError}</p>
            <p>{t("map.panel.resumeFailedBody")}</p>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="min-h-11"
              disabled={conversationResetBusy || !onConversationReset}
              aria-busy={conversationResetBusy || undefined}
              onClick={() => onConversationReset?.()}
            >
              <RotateCcw className="size-4" aria-hidden="true" />
              {conversationResetBusy ? t("map.panel.resetting") : t("map.panel.reset")}
            </Button>
          </AlertDescription>
        </Alert>
      )}

      <div className="mx-auto max-h-[42%] w-full max-w-[824px] space-y-2 overflow-y-auto px-3 py-2">
        <MentionTray
          chips={mentions}
          selectedId={selectedMentionId}
          onSelect={onMentionSelect}
          onRemove={onMentionRemove}
          onFind={onMentionFind}
          onHighlight={onMentionHighlight}
        />
        <QualifierEditor
          chip={selected}
          onChange={onQualifierChange}
          selections={selections}
          mapWidth={mapWidth}
          mapHeight={mapHeight}
        />
      </div>

      <MapPromptInput
        turn={turn}
        live={live}
        askPending={ask !== undefined}
        actionBusy={actionBusy}
        mentionCount={mentions.length}
        hasStaleMentions={mentions.some((chip) => chip.stale)}
        draftScope={draftScope}
        draft={editDraft}
        contextUsage={contextUsage}
        modelSettings={modelSettings}
        modelSettingsBusy={modelSettingsBusy}
        locations={locations}
        selections={selections}
        onLocationMention={onLocationMention}
        onRegionMention={onRegionMention}
        onSend={onSend}
        onCancel={onCancel}
        onStageAttachment={onStageAttachment}
        sketchMap={sketchMap}
        onProjectFileSearch={onProjectFileSearch}
        onReadProjectFile={onReadProjectFile}
        onDiscardAttachment={onDiscardAttachment}
        onModelSettingsChange={onModelSettingsChange}
        onModelSettingsReload={onModelSettingsReload}
      />
    </aside>
  );
}
