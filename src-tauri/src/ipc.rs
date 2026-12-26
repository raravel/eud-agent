//! Tauri IPC command and event payload schema.
//!
//! Panel-to-core commands use Tauri `invoke`; core-to-panel messages use typed
//! Tauri events. Native project, RAG, provider, and map services are wired
//! directly in-process.

use std::collections::BTreeSet;

use crate::config::{DataDirs, NotificationChannelSettings, NotificationSettings};
use crate::memory::ProjectMemory;
use serde::{Deserialize, Serialize};
use tauri::Emitter;

/// Managed application state shared by native-project IPC commands.
///
/// Commands reload `config.json` on every call so project/euddraft path edits
/// take effect without restarting the Tauri application.
#[derive(Debug, Clone)]
pub struct AppManaged {
    dirs: DataDirs,
}

impl AppManaged {
    pub fn new(dirs: DataDirs) -> Self {
        Self { dirs }
    }

    /// Resolved app data directories.
    pub fn dirs(&self) -> &DataDirs {
        &self.dirs
    }
}
/// App-owned settings exposed to the general settings dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub notifications: NotificationSettings,
    pub codex_large_context_models: BTreeSet<String>,
    /// "더 똑똑한 계획": planner + architect + critic consensus for staged requests.
    #[serde(default)]
    pub deep_planning: bool,
    /// SCMDraft 2 executable for the Map window's "SCMDraft 2로 열기".
    #[serde(default)]
    pub scmdraft_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AttentionNotificationKind {
    PlanApproval,
    ReviewRequired,
    AgentTurnComplete,
    AskResponseRequired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttentionNotificationText {
    title: String,
    body: String,
}

fn attention_notification_text(kind: AttentionNotificationKind) -> AttentionNotificationText {
    match kind {
        AttentionNotificationKind::PlanApproval => AttentionNotificationText {
            title: crate::tr!("notify.plan_approval_title"),
            body: crate::tr!("notify.plan_approval_body"),
        },
        AttentionNotificationKind::ReviewRequired => AttentionNotificationText {
            title: crate::tr!("notify.review_required_title"),
            body: crate::tr!("notify.review_required_body"),
        },
        AttentionNotificationKind::AgentTurnComplete => AttentionNotificationText {
            title: crate::tr!("notify.turn_complete_title"),
            body: crate::tr!("notify.turn_complete_body"),
        },
        AttentionNotificationKind::AskResponseRequired => AttentionNotificationText {
            title: crate::tr!("notify.ask_response_title"),
            body: crate::tr!("notify.ask_response_body"),
        },
    }
}

fn notification_channels(
    settings: NotificationSettings,
    kind: AttentionNotificationKind,
) -> NotificationChannelSettings {
    match kind {
        AttentionNotificationKind::PlanApproval => settings.plan_approval,
        AttentionNotificationKind::ReviewRequired => settings.review_required,
        AttentionNotificationKind::AgentTurnComplete => settings.agent_turn_complete,
        AttentionNotificationKind::AskResponseRequired => settings.ask_response_required,
    }
}

#[cfg(windows)]
fn play_notification_sound() -> Result<(), String> {
    use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;

    let played = unsafe { MessageBeep(MB_ICONASTERISK) };
    if played == 0 {
        Err("failed to play the Windows notification sound".to_string())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn play_notification_sound() -> Result<(), String> {
    spawn_detached(
        std::process::Command::new("/usr/bin/afplay").arg("/System/Library/Sounds/Glass.aiff"),
    )
    .map_err(|error| format!("failed to play the macOS notification sound: {error}"))
}

#[cfg(target_os = "macos")]
fn show_macos_notification(title: &str, body: &str) -> Result<(), String> {
    // Text is passed as argv, never interpolated into the AppleScript source.
    spawn_detached(
        std::process::Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
            ])
            .arg(title)
            .arg(body),
    )
    .map_err(|error| format!("failed to show the macOS notification: {error}"))
}

/// Start a short-lived helper and reap it off the async runtime.
#[cfg(target_os = "macos")]
fn spawn_detached(command: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn play_notification_sound() -> Result<(), String> {
    Err("notification sounds are only supported on Windows and macOS".to_string())
}

/// `chat` command input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatRequest {
    /// Stable panel-generated anchor shared with the durable user log entry.
    pub client_turn_id: String,
    /// User message from the panel. May be empty when an attachment or mention exists.
    pub text: String,
    /// Opaque app-owned attachment ids staged before this turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// Ordered backend-created resource snapshots echoed by the panel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<crate::mentions::MentionInstance>,
    /// Explicit execution mode. Existing clients remain interactive by default.
    #[serde(default)]
    pub execution_mode: crate::autonomous::ExecutionMode,
    /// Optional autonomous safety limits. Ignored for interactive execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomous_policy: Option<crate::autonomous::AutonomousRunPolicy>,
    /// The user turned on the requirements interview for this one message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clarify: bool,
    /// Skills the user turned on (`true`) for this one message, keyed by
    /// registry id. Only luck-defense keeps its ON/OFF for later messages.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub skill_selections: std::collections::BTreeMap<String, bool>,
}

/// `plan_feedback` command input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlanFeedbackRequest {
    /// Stable panel-generated anchor shared with the durable user log entry.
    pub client_turn_id: String,
    /// User feedback for the current plan.
    pub text: String,
    /// Opaque app-owned attachment ids staged before this turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// Ordered backend-created resource snapshots echoed by the panel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<crate::mentions::MentionInstance>,
}
/// One selectable answer exposed by the `ask` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskOption {
    /// Short choice label returned to the model when selected.
    pub label: String,
    /// Optional tradeoff/context shown below the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One related question in an `ask` tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskQuestion {
    /// Stable caller-provided answer key.
    pub id: String,
    /// Optional compact category label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// User-facing question text.
    pub question: String,
    /// Empty means direct text input; otherwise the panel also exposes "Other".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AskOption>,
    /// Whether more than one option/direct answer may be returned.
    #[serde(default)]
    pub multi: bool,
    /// What an app confirmation would do, shown verbatim under the question
    /// (an instruction write's content or edits, bounded). The model's own
    /// `ask` never carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Lifecycle of one `ask` request as seen by the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AskEventStatus {
    /// Waiting for `ask_response`; the card is actionable.
    #[default]
    Pending,
    /// The bounded wait elapsed; the model continues by restating the question
    /// as plain text and the user's next message is the answer.
    Expired,
}

/// What an `ask` card asks for, which decides what its expiry means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    /// The model's `ask` tool: an expiry hands the question over as text.
    #[default]
    Question,
    /// A built-in browser confirmation (허용/거부): an expiry is a refusal.
    BrowserConfirm,
    /// A write to an agent-instruction file (`AGENTS.md`, `.github/**`, ...)
    /// waiting for 허용/거부: an expiry is a refusal.
    InstructionWrite,
    /// A MapVault maker-API request that changes published state or player
    /// data, waiting for 허용/거부: an expiry is a refusal.
    MapvaultConfirm,
}

impl AskKind {
    fn is_question(&self) -> bool {
        *self == Self::Question
    }
}

/// Core-to-panel `ask` event. A `pending` request stays answerable until
/// `ask_response` or until `wait_seconds` elapse, when an `expired` event with
/// the same `request_id` closes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskEvent {
    pub request_id: String,
    #[serde(default)]
    pub status: AskEventStatus,
    /// Absent means [`AskKind::Question`].
    #[serde(default, skip_serializing_if = "AskKind::is_question")]
    pub kind: AskKind,
    /// Bounded wait for the pending request, in whole seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_seconds: Option<u64>,
    pub questions: Vec<AskQuestion>,
}

/// Answers for one question. Multiple values are valid only for `multi`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskAnswer {
    pub answers: Vec<String>,
}

/// Panel-to-core response for one pending `ask` tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskResponseRequest {
    pub request_id: String,
    pub answers: std::collections::BTreeMap<String, AskAnswer>,
}

/// `changeset_decision.decision` wire values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Decision {
    /// Accept the targeted changeset items.
    #[serde(rename = "accept")]
    Accept,
    /// Reject and roll back the targeted changeset items.
    #[serde(rename = "reject")]
    Reject,
}

/// `status` command output and push event payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    /// True while the native project build marker is held.
    pub compiling: bool,
    /// Current native project name.
    pub project: String,
    /// The id of the project this window works on; a window drops events
    /// that carry another project's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// `list` command output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListResponse {
    /// Native EPS files in deterministic project order.
    pub files: Vec<FileEntry>,
}

/// `memory_get` command output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryGetResponse {
    /// Current native project name.
    pub project: String,
    /// Project memory markdown files.
    pub files: MemoryFiles,
}

/// Project memory markdown file payloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryFiles {
    /// Resource ledger.
    pub resources: String,
    /// Project/file structure notes.
    pub structure: String,
    /// Naming and trigger conventions.
    pub conventions: String,
    /// User corrections and durable lessons.
    pub lessons: String,
}

/// `memory_save` command input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySaveRequest {
    /// Memory file name (`resources`, `structure`, `conventions`, or `lessons`).
    pub file: String,
    /// Full replacement markdown content.
    pub content: String,
}

/// `memory_save` command output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySaveResponse {
    /// Saved memory file name.
    pub file: String,
}

/// `workspace_list` command output for the current native project.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListResponse {
    pub project: String,
    pub workspace_id: String,
    pub files: Vec<crate::workspace::WorkspaceFileEntry>,
}

/// `workspace_read` command output.
/// `workspace_read` command output. `content` is `None` when the file is
/// listed but not viewable as text; `unreadable` then says why.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReadResponse {
    pub workspace_id: String,
    pub path: String,
    pub size: u64,
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<crate::workspace::ProjectFileUnreadable>,
}

/// `workspace_search` command output: matching lines grouped by file, files
/// sorted by path; `truncated` when a match cap cut the result short.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSearchResponse {
    pub workspace_id: String,
    pub query: String,
    pub files: Vec<crate::workspace::ContentSearchFile>,
    pub truncated: bool,
}

/// `wiki` event payload AND the `wiki_get` command output: the dat-edit ledger.
///
/// `entries` is a key -> entry map mirroring the on-disk `ledger.json`
/// (`"{table}:{dat}:{objId}:{property}"` keys). The panel keeps its WikiView in sync
/// from this after every accept that changes the ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiResponse {
    /// Ledger schema version (currently 1).
    pub version: u32,
    /// Key -> ledger entry.
    pub entries: std::collections::BTreeMap<String, crate::wiki::LedgerEntry>,
}

impl From<&crate::wiki::Ledger> for WikiResponse {
    fn from(ledger: &crate::wiki::Ledger) -> Self {
        Self {
            version: ledger.version,
            entries: ledger.entries.clone(),
        }
    }
}

/// `wiki_save` command input: user-corrected ledger entries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSaveRequest {
    /// Key -> entry, as edited in the panel. Persisted with `editedByUser=true`.
    pub entries: std::collections::BTreeMap<String, crate::wiki::LedgerEntry>,
}

/// A file entry returned by `list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    /// Editor-relative path.
    pub path: String,
    /// File type label from the bridge.
    pub ftype: String,
    /// True when the file can be changed through SET/NEWEPS.
    pub settable: bool,
}

/// `agent_event.data` payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentEventData {
    /// Provider/run-scoped tool call identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Tool call argument text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// Tool result or error text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Tool result status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// `agent_event` payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEvent {
    /// Agent event kind; the panel must not render this raw string as user-facing text.
    pub kind: String,
    /// Short event detail or streamed delta text.
    pub detail: String,
    /// Optional tool call/result payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<AgentEventData>,
}

/// Token counts reported by one Codex model response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsageBreakdown {
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    #[serde(default)]
    pub cache_write_input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_output_tokens: i64,
    pub total_tokens: i64,
}

/// Latest active context and cumulative token usage for one Codex thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub last: TokenUsageBreakdown,
    pub total: TokenUsageBreakdown,
    #[serde(default)]
    pub model_context_window: Option<i64>,
}

/// `context_usage` event payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageEvent {
    pub turn_id: String,
    pub token_usage: ContextUsage,
}

/// `answer` event payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerEvent {
    /// Answer-only turn text.
    pub text: String,
    #[serde(
        default,
        rename = "buildWarning",
        skip_serializing_if = "Option::is_none"
    )]
    pub build_warning: Option<String>,
    #[serde(default, rename = "buildSummary", skip_serializing_if = "Option::is_none")]
    pub build_summary: Option<String>,
}

/// `plan` event payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanEvent {
    /// Proposed plan markdown.
    pub markdown: String,
    /// Plan revision number.
    pub revision: u32,
}

/// One changeset item emitted for user accept/reject.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangesetItem {
    /// Changeset category, such as `file`, `dat`, or a flat editor object type.
    pub category: String,
    /// Stable per-item id.
    pub id: String,
    /// Journal sequence number.
    pub seq: u32,
    /// Remaining core fields, preserved for panel rendering.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// `changeset` event payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangesetEvent {
    /// Request id shared by the emitted changeset.
    pub request_id: String,
    /// Journaled changeset items awaiting a decision.
    pub items: Vec<ChangesetItem>,
}

/// `session_loaded` event payload (session restore): a signal only. Carries the
/// loaded session id so the panel can correlate, never a rendered-raw kind string.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLoadedEvent {
    /// The id of the session that just finished loading.
    pub id: String,
}

/// `git` event payload: what this turn put into the project's history.
///
/// `external` is the separate commit that captured what changed outside the app
/// before the turn ran — the user's own SCMDraft or editor edit. The panel says
/// so, because a commit the user did not expect is worth a sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTurnEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external: Option<crate::git::CommitRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<crate::git::CommitRecord>,
    /// Why nothing was recorded, in Korean, when something went wrong.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// `progress` event payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEvent {
    /// Current orchestration stage.
    pub stage: ProgressStage,
    /// Human-readable progress detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<crate::provider::ProviderId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// `progress.stage` wire values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ProgressStage {
    /// RAG lookup.
    #[serde(rename = "rag")]
    Rag,
    /// Background RAG/model warmup.
    #[serde(rename = "rag_warmup")]
    RagWarmup,
    /// Codex subprocess execution.
    #[serde(rename = "codex")]
    Codex,
    /// Non-Codex provider turn execution.
    #[serde(rename = "provider")]
    Provider,
    /// Native automatic conversation compaction.
    #[serde(rename = "compaction")]
    Compaction,
    /// Active-task compiler failed without invalidating the foreground result.
    #[serde(rename = "task_state_warning")]
    TaskStateWarning,
    /// Selected model requested 1M context but Codex reported a smaller effective window.
    #[serde(rename = "large_context_fallback")]
    LargeContextFallback,
    /// Per-project filesystem + exact-root Windows sandbox setup.
    #[serde(rename = "workspace")]
    Workspace,
    /// Advisory epscript-lsp diagnostics.
    #[serde(rename = "lsp")]
    Lsp,
    /// Waiting for a native euddraft build to finish.
    #[serde(rename = "waiting_build")]
    WaitingBuild,
    /// Isolated StarCraft runtime trace test.
    #[serde(rename = "trace_test")]
    TraceTest,
    /// Bootstrap asset setup.
    #[serde(rename = "bootstrap")]
    Bootstrap,
    /// Validating an attached audio stream with managed FFprobe.
    #[serde(rename = "audio_probe")]
    AudioProbe,
    /// Encoding canonical OGG Vorbis with managed FFmpeg.
    #[serde(rename = "audio_transcode")]
    AudioTranscode,
    /// Re-probing and hashing the canonical OGG.
    #[serde(rename = "audio_validate")]
    AudioValidate,
    /// Waiting for the source map to be closed by SCMDraft.
    #[serde(rename = "waiting_map_close")]
    WaitingMapClose,
    /// Writing the verified OGG, game string, and WAV slot.
    #[serde(rename = "map_sound_write")]
    MapSoundWrite,
    /// Reopening and verifying the sound-bearing SCX.
    #[serde(rename = "map_sound_verify")]
    MapSoundVerify,
}

/// `error` event payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorEvent {
    /// User-facing error message.
    pub message: String,
}

pub fn new_client_turn_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Start a chat turn.
///
/// The engine task replaces this placeholder body with the real orchestration.
#[tauri::command]
pub async fn chat(text: String, attachments: Vec<String>) -> Result<(), String> {
    let _request = ChatRequest {
        client_turn_id: new_client_turn_id(),
        text,
        attachments,
        mentions: Vec::new(),
        execution_mode: crate::autonomous::ExecutionMode::Interactive,
        autonomous_policy: None,
        clarify: false,
        skill_selections: Default::default(),
    };
    Ok(())
}

/// Send feedback for the current plan.
///
/// The engine task replaces this placeholder body with the real orchestration.
#[tauri::command]
pub async fn plan_feedback(text: String, attachments: Vec<String>) -> Result<(), String> {
    let _request = PlanFeedbackRequest {
        client_turn_id: new_client_turn_id(),
        text,
        attachments,
        mentions: Vec::new(),
    };
    Ok(())
}

/// Approve the current plan.
///
/// The engine task replaces this placeholder body with the real orchestration.
#[tauri::command]
pub async fn plan_approve() -> Result<(), String> {
    Ok(())
}

/// Accept or reject pending changeset items.
///
/// The engine task replaces this placeholder body with the real orchestration.
/// Cancel the in-flight turn.
///
/// The engine task replaces this placeholder body with the real orchestration.
#[tauri::command]
pub async fn cancel() -> Result<(), String> {
    Ok(())
}

/// Reset the conversation.
///
/// The engine task replaces this placeholder body with the real orchestration.
#[tauri::command]
pub async fn reset() -> Result<(), String> {
    Ok(())
}

pub fn app_settings_payload(dirs: &DataDirs) -> Result<AppSettings, String> {
    let config = dirs.load_config().map_err(|error| error.to_string())?;
    Ok(AppSettings {
        notifications: config.notifications,
        codex_large_context_models: config.providers.codex.large_context_models,
        deep_planning: config.deep_planning,
        scmdraft_path: config.scmdraft_path,
    })
}

pub fn app_settings_save_payload(
    dirs: &DataDirs,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    let mut config = dirs.load_config().map_err(|error| error.to_string())?;
    config.notifications = settings.notifications;
    config.providers.codex.large_context_models = settings.codex_large_context_models.clone();
    config.deep_planning = settings.deep_planning;
    config.scmdraft_path = settings.scmdraft_path.clone();
    dirs.save_config(&config)
        .map_err(|error| error.to_string())?;
    Ok(settings)
}

/// Read app-owned settings for the extensible settings dialog.
#[tauri::command]
pub async fn app_settings(state: tauri::State<'_, AppManaged>) -> Result<AppSettings, String> {
    app_settings_payload(state.dirs())
}

/// Persist app-owned settings without replacing unrelated config fields.
#[tauri::command]
pub async fn app_settings_save(
    state: tauri::State<'_, AppManaged>,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    app_settings_save_payload(state.dirs(), settings)
}

/// Play the same Windows sound used by attention events.
#[tauri::command]
pub async fn notification_sound_preview() -> Result<(), String> {
    play_notification_sound()
}

/// Deliver one attention event according to persisted settings.
///
/// The panel supplies `show_os=false` while its document has focus. The native toast is
/// intentionally silent; the independently configurable Windows sound is played here.
#[tauri::command]
pub async fn attention_notify(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppManaged>,
    kind: AttentionNotificationKind,
    show_os: bool,
    session_id: String,
) -> Result<(), String> {
    let settings = app_settings_payload(state.dirs())?.notifications;
    let channels = notification_channels(settings, kind);
    let sound_error = channels
        .sound
        .then(play_notification_sound)
        .transpose()
        .err();

    let os_error = if channels.os_notification && show_os {
        let text = attention_notification_text(kind);
        #[cfg(windows)]
        {
            crate::windows_notification::show(&app, &text.title, &text.body, &session_id).err()
        }
        #[cfg(target_os = "macos")]
        {
            let _ = (app, session_id);
            show_macos_notification(&text.title, &text.body).err()
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (app, text, session_id);
            Some("OS notifications are only supported on Windows and macOS".to_string())
        }
    } else {
        None
    };

    match sound_error.or(os_error) {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Read native project status.
#[tauri::command]
pub async fn status(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
) -> Result<StatusResponse, String> {
    status_inner(&registry, window.label()).await
}

/// `status` of the project window (or remote connection) `label` works on.
pub async fn status_inner(
    registry: &crate::project_registry::ProjectRegistry,
    label: &str,
) -> Result<StatusResponse, String> {
    let handle = registry.for_window(label)?;
    let manager = handle.native()?;
    let status = tauri::async_runtime::spawn_blocking(move || manager.status())
        .await
        .map_err(|error| error.to_string())??;
    Ok(StatusResponse {
        compiling: false,
        project: status.name,
        project_id: Some(handle.id().as_str().to_string()),
    })
}

/// List native project files.
#[tauri::command]
pub async fn list(
    _app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
) -> Result<ListResponse, String> {
    list_inner(&registry, window.label()).await
}

/// `list` of the project window (or remote connection) `label` works on.
pub async fn list_inner(
    registry: &crate::project_registry::ProjectRegistry,
    label: &str,
) -> Result<ListResponse, String> {
    let manager = registry.for_window(label)?.native()?;
    let files = tauri::async_runtime::spawn_blocking(move || manager.list_files())
        .await
        .map_err(|error| error.to_string())??
        .into_iter()
        .map(|entry| FileEntry {
            path: entry.path,
            ftype: entry.file_type,
            settable: entry.settable,
        })
        .collect();
    Ok(ListResponse { files })
}

/// Build the `memory_get` payload for the validated current native project.
pub fn memory_get_payload(
    handle: &crate::project_registry::ProjectHandle,
    project: &str,
) -> Result<MemoryGetResponse, String> {
    let memory = current_memory_for_project(handle, project)?;
    Ok(MemoryGetResponse {
        project: memory.project_name().to_string(),
        files: MemoryFiles {
            resources: memory.read("resources"),
            structure: memory.read("structure"),
            conventions: memory.read("conventions"),
            lessons: memory.read("lessons"),
        },
    })
}

/// Save one project memory file in the validated current native project.
pub fn memory_save_payload(
    handle: &crate::project_registry::ProjectHandle,
    project: &str,
    file: &str,
    content: &str,
) -> Result<MemorySaveResponse, String> {
    let memory = current_memory_for_project(handle, project)?;
    let result = memory.write(file, content);
    if !result.ok {
        return Err(result.reason);
    }

    Ok(MemorySaveResponse {
        file: file.to_string(),
    })
}

/// Read project memory for the current native project.
#[tauri::command]
pub async fn memory_get(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
) -> Result<MemoryGetResponse, String> {
    let handle = registry.for_window(window.label())?;
    let project = current_project_from_status(&handle)?;
    memory_get_payload(&handle, &project)
}

/// Save one memory file for the current native project.
#[tauri::command]
pub(crate) async fn memory_save(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
    engines: tauri::State<'_, crate::engine::SessionEngineManager>,
    file: String,
    content: String,
) -> Result<MemorySaveResponse, String> {
    let request = MemorySaveRequest { file, content };
    let handle = registry.for_window(window.label())?;
    let admission = handle.clone();
    let _admitted = admission.admit()?;
    let project = current_project_from_status(&handle)?;
    let project_for_write = project.clone();
    let key = handle.id().clone();
    engines
        .direct_project_write(&key, move || {
            memory_save_payload(&handle, &project_for_write, &request.file, &request.content)
        })
        .await
}

/// Build the `wiki_get` payload for the validated current native project.
pub fn wiki_get_payload(
    handle: &crate::project_registry::ProjectHandle,
    project: &str,
) -> Result<WikiResponse, String> {
    let memory = current_memory_for_project(handle, project)?;
    let store = crate::wiki::WikiStore::load(memory.store_dir().map(|dir| dir.join("wiki")));
    if !store.enabled() {
        return Err("no project is open; the wiki is disabled".to_string());
    }
    Ok(WikiResponse::from(store.ledger()))
}

/// Persist user-corrected ledger entries for the validated current project.
pub fn wiki_save_payload(
    handle: &crate::project_registry::ProjectHandle,
    project: &str,
    entries: std::collections::BTreeMap<String, crate::wiki::LedgerEntry>,
) -> Result<WikiResponse, String> {
    let memory = current_memory_for_project(handle, project)?;
    let mut store = crate::wiki::WikiStore::load(memory.store_dir().map(|dir| dir.join("wiki")));
    if !store.enabled() {
        return Err("no project is open; the wiki is disabled".to_string());
    }
    for mut entry in entries.into_values() {
        if entry.value.is_null() {
            continue;
        }
        entry.edited_by_user = true;
        store.upsert(entry);
    }
    store.save().map_err(|error| error.to_string())?;
    Ok(WikiResponse::from(store.ledger()))
}

/// Read the wiki ledger for the current native project.
#[tauri::command]
pub async fn wiki_get(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
) -> Result<WikiResponse, String> {
    let handle = registry.for_window(window.label())?;
    let project = current_project_from_status(&handle)?;
    wiki_get_payload(&handle, &project)
}

/// Save user-corrected wiki entries for the current native project.
#[tauri::command]
pub(crate) async fn wiki_save(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
    engines: tauri::State<'_, crate::engine::SessionEngineManager>,
    entries: std::collections::BTreeMap<String, crate::wiki::LedgerEntry>,
) -> Result<WikiResponse, String> {
    let request = WikiSaveRequest { entries };
    let handle = registry.for_window(window.label())?;
    let admission = handle.clone();
    let _admitted = admission.admit()?;
    let project = current_project_from_status(&handle)?;
    let project_for_write = project.clone();
    let key = handle.id().clone();
    engines
        .direct_project_write(&key, move || {
            wiki_save_payload(&handle, &project_for_write, request.entries)
        })
        .await
}

/// List every file below the current project root for the panel's file tree.
#[tauri::command]
pub async fn workspace_list(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
) -> Result<WorkspaceListResponse, String> {
    let handle = registry.for_window(window.label())?;
    let manager =
        crate::workspace::WorkspaceManager::for_root(registry.dirs().clone(), handle.root());
    tauri::async_runtime::spawn_blocking(move || {
        let workspace = manager.prepare_current()?;
        let files = manager
            .list_files(&workspace)
            .map_err(|error| error.to_string())?;
        Ok(WorkspaceListResponse {
            project: workspace.project,
            workspace_id: workspace.id,
            files,
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Read one project file for the viewer by opaque workspace id + confined
/// project-root-relative path.
#[tauri::command]
pub async fn workspace_read(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
    workspace_id: String,
    path: String,
) -> Result<WorkspaceReadResponse, String> {
    let handle = registry.for_window(window.label())?;
    let manager =
        crate::workspace::WorkspaceManager::for_root(registry.dirs().clone(), handle.root());
    tauri::async_runtime::spawn_blocking(move || {
        let file = manager
            .read_file(&workspace_id, &path)
            .map_err(|error| error.to_string())?;
        Ok(WorkspaceReadResponse {
            workspace_id,
            path,
            size: file.size,
            content: file.content,
            unreadable: file.unreadable,
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Raw bytes of one confined project file, so the composer can attach it
/// through the ordinary attachment staging path.
#[tauri::command]
pub async fn workspace_read_bytes(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
    workspace_id: String,
    path: String,
) -> Result<tauri::ipc::Response, String> {
    let handle = registry.for_window(window.label())?;
    let manager =
        crate::workspace::WorkspaceManager::for_root(registry.dirs().clone(), handle.root());
    tauri::async_runtime::spawn_blocking(move || {
        manager
            .read_file_bytes(
                &workspace_id,
                &path,
                crate::attachment::MAX_AUDIO_BYTES as u64,
            )
            .map(tauri::ipc::Response::new)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Search the content of viewable project text files. A newer search of the
/// same workspace supersedes a running one, which then fails as stale.
#[tauri::command]
pub async fn workspace_search(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
    workspace_id: String,
    query: String,
) -> Result<WorkspaceSearchResponse, String> {
    let handle = registry.for_window(window.label())?;
    let manager =
        crate::workspace::WorkspaceManager::for_root(registry.dirs().clone(), handle.root());
    tauri::async_runtime::spawn_blocking(move || {
        let result = manager
            .search_contents(&workspace_id, &query)
            .map_err(|error| error.to_string())?;
        Ok(WorkspaceSearchResponse {
            workspace_id,
            query,
            files: result.files,
            truncated: result.truncated,
        })
    })
    .await
    .map_err(|error| error.to_string())?
}
fn current_memory_for_project(
    handle: &crate::project_registry::ProjectHandle,
    project: &str,
) -> Result<ProjectMemory, String> {
    let memory = handle.memory()?;
    if memory.project_name() != project {
        return Err("the requested project is not the validated current project".to_string());
    }
    Ok(memory)
}

fn current_project_from_status(
    handle: &crate::project_registry::ProjectHandle,
) -> Result<String, String> {
    handle.native()?.status().map(|status| status.name)
}

/// Emit an `agent_event` event.
pub fn emit_agent_event<R: tauri::Runtime>(
    emitter: &impl Emitter<R>,
    payload: AgentEvent,
) -> tauri::Result<()> {
    emitter.emit("agent_event", payload)
}

/// Emit an `answer` event.
pub fn emit_answer<R: tauri::Runtime>(
    emitter: &impl Emitter<R>,
    payload: AnswerEvent,
) -> tauri::Result<()> {
    emitter.emit("answer", payload)
}

/// Emit a `plan` event.
pub fn emit_plan<R: tauri::Runtime>(
    emitter: &impl Emitter<R>,
    payload: PlanEvent,
) -> tauri::Result<()> {
    emitter.emit("plan", payload)
}

/// Emit a `changeset` event.
pub fn emit_changeset<R: tauri::Runtime>(
    emitter: &impl Emitter<R>,
    payload: ChangesetEvent,
) -> tauri::Result<()> {
    emitter.emit("changeset", payload)
}

/// Emit a `progress` event.
pub fn emit_progress<R: tauri::Runtime>(
    emitter: &impl Emitter<R>,
    payload: ProgressEvent,
) -> tauri::Result<()> {
    emitter.emit("progress", payload)
}

#[cfg(test)]
mod tests {
    use crate::config::{Config, DataDirs, NotificationChannelSettings, NotificationSettings};
    use crate::ipc;
    use crate::memory::CONTENT_CAP_BYTES;
    use serde_json::json;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    #[test]
    fn chat_request_preserves_per_skill_tristate() {
        let omitted: ipc::ChatRequest = serde_json::from_value(json!({
            "clientTurnId": "11111111-1111-4111-8111-111111111111",
            "text": "continue",
        }))
        .unwrap();
        assert!(omitted.skill_selections.is_empty());
        let selected: ipc::ChatRequest = serde_json::from_value(json!({
            "clientTurnId": "11111111-1111-4111-8111-111111111111",
            "text": "continue",
            "skillSelections": {"luck-defense": false, "map-capacity": true},
        }))
        .unwrap();
        assert_eq!(selected.skill_selections.get("luck-defense"), Some(&false));
        assert_eq!(selected.skill_selections.get("map-capacity"), Some(&true));
        assert!(serde_json::from_value::<ipc::ChatRequest>(json!({
            "clientTurnId": "11111111-1111-4111-8111-111111111111",
            "text": "continue",
            "skillSelections": {"map-capacity": "true"},
        }))
        .is_err());
        assert!(serde_json::to_value(omitted)
            .unwrap()
            .get("skillSelections")
            .is_none());
    }

    /// Unique temp base dir for a test, avoiding a `tempfile` dev-dependency.
    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("eud-agent-ipc-test-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn current_project_dirs(
        base: &Path,
        name: &str,
    ) -> (DataDirs, crate::native_project::NativeProject) {
        use crate::native_project::{
            NativeProject, ProjectManifest, ProjectSettings, PROJECT_SCHEMA_VERSION,
        };
        let dirs = DataDirs::from_bases(&base.join("roaming"), &base.join("local"));
        let project = NativeProject::create(
            &base.join("project"),
            ProjectManifest {
                schema_version: PROJECT_SCHEMA_VERSION,
                name: name.to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: ProjectSettings::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        fs::write(project.root().join("maps/source.scx"), b"map").unwrap();
        let config = Config {
            project_path: project.root().to_string_lossy().into_owned(),
            ..Config::default()
        };
        dirs.save_config(&config).unwrap();
        (dirs, project)
    }

    /// A native project opened the way the launcher opens one: registered,
    /// with its handle.
    fn current_project_handle(
        base: &Path,
        name: &str,
    ) -> (
        DataDirs,
        std::sync::Arc<crate::project_registry::ProjectHandle>,
    ) {
        let (dirs, project) = current_project_dirs(base, name);
        let handle = crate::project_registry::ProjectRegistry::new(dirs.clone())
            .register(&project)
            .unwrap();
        (dirs, handle)
    }

    fn assert_json<T: serde::Serialize>(value: &T, expected: serde_json::Value) {
        assert_eq!(serde_json::to_value(value).unwrap(), expected);
    }

    #[test]
    fn command_inputs_serialize_to_v2_wire_schema() {
        let chat: ipc::ChatRequest = serde_json::from_value(json!({
            "clientTurnId": "11111111-1111-4111-8111-111111111111",
            "text": "hi",
            "attachments": ["d61bb417-728e-4db9-8d81-2b366201aa89"]
        }))
        .unwrap();
        assert_json(
            &chat,
            json!({
                "clientTurnId": "11111111-1111-4111-8111-111111111111",
                "text": "hi",
                "attachments": ["d61bb417-728e-4db9-8d81-2b366201aa89"],
                "executionMode": "interactive"
            }),
        );
        assert!(!chat.clarify);
        let interview: ipc::ChatRequest = serde_json::from_value(json!({
            "clientTurnId": "11111111-1111-4111-8111-111111111111",
            "text": "디펜스 맵 만들어줘",
            "clarify": true
        }))
        .unwrap();
        assert!(interview.clarify);
        assert_json(
            &interview,
            json!({
                "clientTurnId": "11111111-1111-4111-8111-111111111111",
                "text": "디펜스 맵 만들어줘",
                "executionMode": "interactive",
                "clarify": true
            }),
        );

        let feedback: ipc::PlanFeedbackRequest = serde_json::from_value(json!({
            "clientTurnId": "22222222-2222-4222-8222-222222222222",
            "text": "Please revise it.",
            "attachments": ["bf93c8d0-76de-45bd-b118-2d004d71126e"]
        }))
        .unwrap();
        assert_json(
            &feedback,
            json!({
                "clientTurnId": "22222222-2222-4222-8222-222222222222",
                "text": "Please revise it.",
                "attachments": ["bf93c8d0-76de-45bd-b118-2d004d71126e"]
            }),
        );

        let ask_event = ipc::AskEvent {
            request_id: "ask-1".to_string(),
            status: ipc::AskEventStatus::Pending,
            kind: ipc::AskKind::Question,
            wait_seconds: Some(240),
            questions: vec![ipc::AskQuestion {
                id: "mode".to_string(),
                header: Some("방식".to_string()),
                question: "어떤 방식을 사용할까요?".to_string(),
                options: vec![
                    ipc::AskOption {
                        label: "A".to_string(),
                        description: Some("첫 번째".to_string()),
                    },
                    ipc::AskOption {
                        label: "B".to_string(),
                        description: None,
                    },
                ],
                multi: false,
                preview: None,
            }],
        };
        assert_json(
            &ask_event,
            json!({
                "requestId": "ask-1",
                "status": "pending",
                "waitSeconds": 240,
                "questions": [{
                    "id": "mode",
                    "header": "방식",
                    "question": "어떤 방식을 사용할까요?",
                    "options": [
                        {"label": "A", "description": "첫 번째"},
                        {"label": "B"}
                    ],
                    "multi": false
                }]
            }),
        );

        let browser_confirm = ipc::AskEvent {
            kind: ipc::AskKind::BrowserConfirm,
            ..ask_event.clone()
        };
        let value = serde_json::to_value(&browser_confirm).unwrap();
        assert_eq!(value["kind"], "browser_confirm");
        assert_eq!(
            serde_json::from_value::<ipc::AskEvent>(value).unwrap(),
            browser_confirm
        );
        let instruction_write = ipc::AskEvent {
            kind: ipc::AskKind::InstructionWrite,
            ..ask_event.clone()
        };
        let value = serde_json::to_value(&instruction_write).unwrap();
        assert_eq!(value["kind"], "instruction_write");
        assert_eq!(
            serde_json::from_value::<ipc::AskEvent>(value).unwrap(),
            instruction_write
        );
        let mapvault_confirm = ipc::AskEvent {
            kind: ipc::AskKind::MapvaultConfirm,
            ..ask_event.clone()
        };
        let value = serde_json::to_value(&mapvault_confirm).unwrap();
        assert_eq!(value["kind"], "mapvault_confirm");
        assert_eq!(
            serde_json::from_value::<ipc::AskEvent>(value).unwrap(),
            mapvault_confirm
        );

        let ask_response: ipc::AskResponseRequest = serde_json::from_value(json!({
            "requestId": "ask-1",
            "answers": {
                "mode": {"answers": ["A"]}
            }
        }))
        .unwrap();
        assert_json(
            &ask_response,
            json!({
                "requestId": "ask-1",
                "answers": {
                    "mode": {"answers": ["A"]}
                }
            }),
        );

        assert_json(&ipc::Decision::Accept, json!("accept"));
        assert_json(&ipc::Decision::Reject, json!("reject"));
    }

    #[test]
    fn status_and_list_outputs_match_v2_wire_schema() {
        let status: ipc::StatusResponse =
            serde_json::from_value(json!({ "compiling": false, "project": "ExampleProject" }))
                .unwrap();
        assert_json(
            &status,
            json!({
                "compiling": false,
                "project": "ExampleProject"
            }),
        );

        let list: ipc::ListResponse = serde_json::from_value(json!({
            "files": [
                { "path": "triggers/main.eps", "ftype": "eps", "settable": true },
                { "path": "ui/layout.cui", "ftype": "cui", "settable": true }
            ]
        }))
        .unwrap();
        assert_json(
            &list,
            json!({
                "files": [
                    { "path": "triggers/main.eps", "ftype": "eps", "settable": true },
                    { "path": "ui/layout.cui", "ftype": "cui", "settable": true }
                ]
            }),
        );
    }

    #[test]
    fn progress_events_serialize_stages_and_skip_absent_detail() {
        let with_detail = ipc::ProgressEvent {
            stage: ipc::ProgressStage::RagWarmup,
            detail: Some("Loading embeddings".to_string()),
            provider: None,
            model: None,
        };
        assert_json(
            &with_detail,
            json!({
                "stage": "rag_warmup",
                "detail": "Loading embeddings"
            }),
        );

        let without_detail = ipc::ProgressEvent {
            stage: ipc::ProgressStage::WaitingBuild,
            detail: None,
            provider: None,
            model: None,
        };
        assert_json(
            &without_detail,
            json!({
                "stage": "waiting_build"
            }),
        );

        assert_json(&ipc::ProgressStage::Rag, json!("rag"));
        assert_json(&ipc::ProgressStage::Codex, json!("codex"));
        assert_json(&ipc::ProgressStage::Provider, json!("provider"));
        assert_json(&ipc::ProgressStage::Compaction, json!("compaction"));
        assert_json(
            &ipc::ProgressStage::LargeContextFallback,
            json!("large_context_fallback"),
        );
        assert_json(&ipc::ProgressStage::Lsp, json!("lsp"));
        assert_json(&ipc::ProgressStage::TraceTest, json!("trace_test"));
        assert_json(&ipc::ProgressStage::Bootstrap, json!("bootstrap"));
    }

    #[test]
    fn error_events_match_v2_wire_schema() {
        let error: ipc::ErrorEvent =
            serde_json::from_value(json!({ "message": "native project unavailable" })).unwrap();
        assert_json(
            &error,
            json!({
                "message": "native project unavailable"
            }),
        );
    }

    #[test]
    fn memory_payloads_match_panel_wire_schema() {
        let memory: ipc::MemoryGetResponse = serde_json::from_value(json!({
            "project": "ExampleProject",
            "files": {
                "resources": "Switch 1 = boss phase",
                "structure": "main.eps: entry point",
                "conventions": "Use dc_ prefix for counters",
                "lessons": "Build after eps edits"
            },
        }))
        .unwrap();
        assert_json(
            &memory,
            json!({
                "project": "ExampleProject",
                "files": {
                    "resources": "Switch 1 = boss phase",
                    "structure": "main.eps: entry point",
                    "conventions": "Use dc_ prefix for counters",
                    "lessons": "Build after eps edits"
                },
            }),
        );

        let save: ipc::MemorySaveRequest =
            serde_json::from_value(json!({ "file": "resources", "content": "Switch 2" })).unwrap();
        assert_json(
            &save,
            json!({
                "file": "resources",
                "content": "Switch 2"
            }),
        );

        let saved: ipc::MemorySaveResponse =
            serde_json::from_value(json!({ "file": "resources" })).unwrap();
        assert_json(&saved, json!({ "file": "resources" }));
    }

    #[test]
    fn memory_get_payload_reads_all_files() {
        let base = unique_temp_dir("memory-get");
        let (_dirs, handle) = current_project_handle(&base, "ExampleProject");
        let memory = handle.memory().unwrap();
        assert!(memory.write("resources", "Switch 1 = boss phase").ok);
        assert!(memory.write("structure", "main.eps: entry point").ok);
        assert!(
            memory
                .write("conventions", "Use dc_ prefix for counters")
                .ok
        );
        assert!(memory.write("lessons", "Build after eps edits").ok);

        let payload = ipc::memory_get_payload(&handle, "ExampleProject")
            .expect("memory_get should return the open project's memory");

        assert_eq!(payload.project, "ExampleProject");
        assert_eq!(payload.files.resources, "Switch 1 = boss phase");
        assert_eq!(payload.files.structure, "main.eps: entry point");
        assert_eq!(payload.files.conventions, "Use dc_ prefix for counters");
        assert_eq!(payload.files.lessons, "Build after eps edits");

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn memory_save_payload_round_trips_without_journal_and_rejects_invalid_requests() {
        let base = unique_temp_dir("memory-save");
        let (dirs, handle) = current_project_handle(&base, "ExampleProject");
        let memory = handle.memory().unwrap();
        assert!(memory.write("resources", "prior").ok);

        let saved = ipc::memory_save_payload(
            &handle,
            "ExampleProject",
            "resources",
            "Switch 1 = boss phase",
        )
        .expect("memory_save should write a known file for the open project");
        assert_json(&saved, json!({ "file": "resources" }));
        assert_eq!(memory.read("resources"), "Switch 1 = boss phase");
        assert!(
            fs::read_dir(dirs.journal_dir()).unwrap().next().is_none(),
            "panel memory_save writes directly and must not create a journal entry"
        );

        assert!(ipc::memory_get_payload(&handle, "   ").is_err());
        assert!(ipc::memory_save_payload(&handle, "   ", "resources", "new").is_err());
        assert!(ipc::memory_save_payload(&handle, "ExampleProject", "unknown", "new").is_err());
        assert_eq!(memory.read("resources"), "Switch 1 = boss phase");

        let oversize = "x".repeat(CONTENT_CAP_BYTES + 1);
        assert!(
            ipc::memory_save_payload(&handle, "ExampleProject", "resources", &oversize).is_err()
        );
        assert_eq!(memory.read("resources"), "Switch 1 = boss phase");

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn wiki_get_and_save_payloads_round_trip_and_mark_user_edits() {
        use crate::wiki::{LedgerEntry, WikiStore};
        use std::collections::BTreeMap;

        let base = unique_temp_dir("wiki-payload");
        let (_dirs, handle) = current_project_handle(&base, "ExampleProject");

        // Seed a ledger via the store (as the accept-hook would).
        let mut store = WikiStore::load(
            handle
                .memory()
                .unwrap()
                .store_dir()
                .map(|dir| dir.join("wiki")),
        );
        store.upsert(LedgerEntry {
            table: "dat".to_string(),
            dat: "units".to_string(),
            obj_id: 0,
            property: "HP".to_string(),
            value: json!(80),
            item_name: Some("Terran Marine".to_string()),
            applied_at: 1_718_000_000,
            edited_by_user: false,
        });
        store.save().unwrap();

        let got = ipc::wiki_get_payload(&handle, "ExampleProject").expect("wiki_get");
        assert_eq!(got.version, 1);
        assert_eq!(got.entries["dat:units:0:HP"].value, json!(80));
        assert!(!got.entries["dat:units:0:HP"].edited_by_user);

        // wiki_save flips editedByUser=true and persists the correction.
        let mut entries: BTreeMap<String, LedgerEntry> = BTreeMap::new();
        let mut corrected = got.entries["dat:units:0:HP"].clone();
        corrected.value = json!(100);
        entries.insert(corrected.key(), corrected);

        let saved = ipc::wiki_save_payload(&handle, "ExampleProject", entries).expect("wiki_save");
        assert_eq!(saved.entries["dat:units:0:HP"].value, json!(100));
        assert!(saved.entries["dat:units:0:HP"].edited_by_user);

        // Persisted to disk.
        let reloaded = WikiStore::load(
            handle
                .memory()
                .unwrap()
                .store_dir()
                .map(|dir| dir.join("wiki")),
        );
        assert_eq!(
            reloaded.ledger().entries["dat:units:0:HP"].value,
            json!(100)
        );

        // A stale project key cannot read or overwrite the current ledger.
        assert!(ipc::wiki_get_payload(&handle, "   ").is_err());
        assert!(ipc::wiki_save_payload(&handle, "   ", BTreeMap::new()).is_err());
        assert_eq!(
            ipc::wiki_get_payload(&handle, "ExampleProject")
                .unwrap()
                .entries["dat:units:0:HP"]
                .value,
            json!(100)
        );

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn wiki_response_serializes_with_camelcase_entry_fields() {
        use crate::wiki::{Ledger, LedgerEntry};

        let mut ledger = Ledger::default();
        ledger.upsert(LedgerEntry {
            table: "dat".to_string(),
            dat: "units".to_string(),
            obj_id: 0,
            property: "HP".to_string(),
            value: json!(80),
            item_name: Some("Terran Marine".to_string()),
            applied_at: 1_718_000_000,
            edited_by_user: false,
        });
        let response = ipc::WikiResponse::from(&ledger);
        assert_json(
            &response,
            json!({
                "version": 1,
                "entries": {
                    "dat:units:0:HP": {
                        "table": "dat",
                        "dat": "units",
                        "objId": 0,
                        "property": "HP",
                        "value": 80,
                        "itemName": "Terran Marine",
                        "appliedAt": 1_718_000_000,
                        "editedByUser": false
                    }
                }
            }),
        );
    }

    #[test]
    fn generic_mentions_round_trip_in_order_and_requests_reject_unknown_fields() {
        let value = json!({
            "clientTurnId": "33333333-3333-4333-8333-333333333333",
            "text": "mixed",
            "attachments": [],
            "mentions": [
                {
                    "id": "location",
                    "label": "회복 지점",
                    "mention": {
                        "kind": "map.location",
                        "version": 1,
                        "projectId": "project-a",
                        "sourceFileSha256": "a",
                        "locationId": 17,
                        "locationFingerprint": "b"
                    }
                },
                {
                    "id": "region",
                    "label": "영역 A",
                    "mention": {
                        "kind": "map.region",
                        "version": 1,
                        "projectId": "project-a",
                        "sourceFileSha256": "a",
                        "mapWidth": 64,
                        "mapHeight": 64,
                        "selectionId": "region-a",
                        "selectionSnapshotHash": "c"
                    }
                }
            ]
        });
        let chat: ipc::ChatRequest = serde_json::from_value(value.clone()).unwrap();
        assert!(matches!(
            chat.mentions[0].mention,
            crate::mentions::MentionSnapshot::MapLocation(_)
        ));
        assert!(matches!(
            chat.mentions[1].mention,
            crate::mentions::MentionSnapshot::MapRegion(_)
        ));
        let mut expected = value;
        expected.as_object_mut().unwrap().remove("attachments");
        expected["executionMode"] = json!("interactive");
        assert_json(&chat, expected);

        assert!(serde_json::from_value::<ipc::ChatRequest>(json!({
            "clientTurnId": "44444444-4444-4444-8444-444444444444",
            "text": "hi",
            "unknown": true
        }))
        .is_err());
        assert!(serde_json::from_value::<ipc::PlanFeedbackRequest>(json!({
            "clientTurnId": "55555555-5555-4555-8555-555555555555",
            "text": "revise",
            "unknown": true
        }))
        .is_err());
    }

    #[test]
    fn v2_payloads_match_panel_wire_schema() {
        let chat: ipc::ChatRequest = serde_json::from_value(json!({
            "clientTurnId": "66666666-6666-4666-8666-666666666666",
            "text": "hi"
        }))
        .unwrap();
        assert_json(
            &chat,
            json!({
                "clientTurnId": "66666666-6666-4666-8666-666666666666",
                "text": "hi",
                "executionMode": "interactive"
            }),
        );

        assert_json(&ipc::Decision::Accept, json!("accept"));
        assert_json(&ipc::Decision::Reject, json!("reject"));

        let agent_event_without_data = ipc::AgentEvent {
            kind: "thinking".to_string(),
            detail: "Checking context".to_string(),
            data: None,
        };
        assert_json(
            &agent_event_without_data,
            json!({
                "kind": "thinking",
                "detail": "Checking context"
            }),
        );

        let agent_event_with_args = ipc::AgentEvent {
            kind: "tool_call".to_string(),
            detail: "search_docs".to_string(),
            data: Some(ipc::AgentEventData {
                call_id: Some("call-search-docs".to_string()),
                args: Some("{\"query\":\"countdown\"}".to_string()),
                result: None,
                status: None,
            }),
        };
        assert_json(
            &agent_event_with_args,
            json!({
                "kind": "tool_call",
                "detail": "search_docs",
                "data": {
                    "callId": "call-search-docs",
                    "args": "{\"query\":\"countdown\"}"
                }
            }),
        );

        let agent_event_with_result = ipc::AgentEvent {
            kind: "tool_result".to_string(),
            detail: "search_docs".to_string(),
            data: Some(ipc::AgentEventData {
                call_id: Some("call-search-docs".to_string()),
                args: None,
                result: Some("2 hits".to_string()),
                status: Some("completed".to_string()),
            }),
        };
        assert_json(
            &agent_event_with_result,
            json!({
                "kind": "tool_result",
                "detail": "search_docs",
                "data": {
                    "callId": "call-search-docs",
                    "result": "2 hits",
                    "status": "completed"
                }
            }),
        );

        let context_usage = ipc::ContextUsageEvent {
            turn_id: "turn-2".to_string(),
            token_usage: ipc::ContextUsage {
                last: ipc::TokenUsageBreakdown {
                    input_tokens: 31_000,
                    cached_input_tokens: 24_000,
                    cache_write_input_tokens: 0,
                    output_tokens: 1_200,
                    reasoning_output_tokens: 800,
                    total_tokens: 32_200,
                },
                total: ipc::TokenUsageBreakdown {
                    input_tokens: 52_000,
                    cached_input_tokens: 40_000,
                    cache_write_input_tokens: 600,
                    output_tokens: 2_100,
                    reasoning_output_tokens: 1_300,
                    total_tokens: 54_100,
                },
                model_context_window: Some(128_000),
            },
        };
        assert_json(
            &context_usage,
            json!({
                "turnId": "turn-2",
                "tokenUsage": {
                    "last": {
                        "inputTokens": 31_000,
                        "cachedInputTokens": 24_000,
                        "cacheWriteInputTokens": 0,
                        "outputTokens": 1_200,
                        "reasoningOutputTokens": 800,
                        "totalTokens": 32_200
                    },
                    "total": {
                        "inputTokens": 52_000,
                        "cachedInputTokens": 40_000,
                        "cacheWriteInputTokens": 600,
                        "outputTokens": 2_100,
                        "reasoningOutputTokens": 1_300,
                        "totalTokens": 54_100
                    },
                    "modelContextWindow": 128_000
                }
            }),
        );

        let answer = ipc::AnswerEvent {
            text: "No edits are needed.".to_string(),
            build_warning: None,
            build_summary: None,
        };
        assert_json(
            &answer,
            json!({
                "text": "No edits are needed."
            }),
        );

        let plan = ipc::PlanEvent {
            markdown: "- Update the trigger\n- Verify compile".to_string(),
            revision: 2,
        };
        assert_json(
            &plan,
            json!({
                "markdown": "- Update the trigger\n- Verify compile",
                "revision": 2
            }),
        );

        let changeset = ipc::ChangesetEvent {
            request_id: "req-1".to_string(),
            items: vec![ipc::ChangesetItem {
                category: "file".to_string(),
                id: "a".to_string(),
                seq: 1,
                extra: [("path".to_string(), json!("triggers/main.eps"))]
                    .into_iter()
                    .collect(),
            }],
        };
        assert_json(
            &changeset,
            json!({
                "request_id": "req-1",
                "items": [
                    {
                        "category": "file",
                        "id": "a",
                        "seq": 1,
                        "path": "triggers/main.eps"
                    }
                ]
            }),
        );

        let progress_with_detail = ipc::ProgressEvent {
            stage: ipc::ProgressStage::Codex,
            detail: Some("Generating patch".to_string()),
            provider: Some(crate::provider::ProviderId::Codex),
            model: Some("gpt-test".to_string()),
        };
        assert_json(
            &progress_with_detail,
            json!({
                "stage": "codex",
                "detail": "Generating patch",
                "provider": "codex",
                "model": "gpt-test"
            }),
        );

        let progress_without_detail = ipc::ProgressEvent {
            stage: ipc::ProgressStage::Bootstrap,
            detail: None,
            provider: None,
            model: None,
        };
        assert_json(
            &progress_without_detail,
            json!({
                "stage": "bootstrap"
            }),
        );
    }

    #[test]
    fn app_settings_round_trip_preserves_unrelated_config_fields() {
        let base = unique_temp_dir("app-settings");
        let dirs = DataDirs::from_bases(&base.join("roaming"), &base.join("local"));
        dirs.save_config(&Config {
            project_path: "C:\\Maps\\NativeProject".to_string(),
            euddraft_path: "C:\\Tools\\euddraft.exe".to_string(),
            providers: crate::provider::ProviderSettings {
                codex: crate::provider::CodexProviderSettings {
                    default_model: Some("gpt-test".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();

        let settings = ipc::AppSettings {
            notifications: NotificationSettings {
                plan_approval: NotificationChannelSettings {
                    sound: false,
                    os_notification: true,
                },
                review_required: NotificationChannelSettings::default(),
                agent_turn_complete: NotificationChannelSettings {
                    sound: false,
                    os_notification: false,
                },
                ask_response_required: NotificationChannelSettings {
                    sound: true,
                    os_notification: false,
                },
            },
            codex_large_context_models: BTreeSet::from(["gpt-test".to_string()]),
            deep_planning: true,
            scmdraft_path: "C:\\Tools\\ScmDraft 2\\ScmDraft 2.exe".to_string(),
        };
        let saved = ipc::app_settings_save_payload(&dirs, settings.clone()).unwrap();
        assert_eq!(saved, settings);
        assert_eq!(ipc::app_settings_payload(&dirs).unwrap(), settings);
        assert_json(
            &saved,
            json!({
                "notifications": {
                    "planApproval": {"sound": false, "osNotification": true},
                    "reviewRequired": {"sound": true, "osNotification": true},
                    "agentTurnComplete": {"sound": false, "osNotification": false},
                    "askResponseRequired": {"sound": true, "osNotification": false}
                },
                "codexLargeContextModels": ["gpt-test"],
                "deepPlanning": true,
                "scmdraftPath": "C:\\Tools\\ScmDraft 2\\ScmDraft 2.exe"
            }),
        );

        let config = dirs.load_config().unwrap();
        assert!(config.deep_planning);
        assert_eq!(
            config.scmdraft_path,
            "C:\\Tools\\ScmDraft 2\\ScmDraft 2.exe"
        );
        assert_eq!(config.project_path, "C:\\Maps\\NativeProject");
        assert_eq!(config.euddraft_path, "C:\\Tools\\euddraft.exe");
        assert_eq!(
            config.providers.codex.default_model.as_deref(),
            Some("gpt-test")
        );
        assert_eq!(
            config.providers.codex.large_context_models,
            BTreeSet::from(["gpt-test".to_string()])
        );
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn attention_notification_copy_matches_each_event() {
        let plan = ipc::attention_notification_text(ipc::AttentionNotificationKind::PlanApproval);
        assert_eq!(plan.title, "계획 승인이 필요합니다");
        assert_eq!(plan.body, "새 계획안을 검토하고 승인해 주세요.");

        // A harness document review is not a plan, and must not say it is.
        let review =
            ipc::attention_notification_text(ipc::AttentionNotificationKind::ReviewRequired);
        assert_eq!(review.title, "검토할 변경이 있습니다");
        assert!(!review.body.contains("계획"));

        let turn_complete =
            ipc::attention_notification_text(ipc::AttentionNotificationKind::AgentTurnComplete);
        assert_eq!(turn_complete.title, "에이전트 턴이 종료되었습니다");
        assert_eq!(turn_complete.body, "에이전트의 응답을 확인해 주세요.");

        let ask =
            ipc::attention_notification_text(ipc::AttentionNotificationKind::AskResponseRequired);
        assert_eq!(ask.title, "에이전트가 응답을 기다리고 있습니다");
        assert_eq!(ask.body, "질문을 확인하고 답변해 주세요.");
    }
}
