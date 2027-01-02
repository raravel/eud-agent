//! Shared tool services and one request runtime per conversation session.
//!
//! [`ToolServices`] owns app-wide immutable/shared services. Each
//! [`SessionToolRuntime`] is cloned only by one session engine and its MCP handler,
//! so request ids, evidence/plan/budget gates, and write tickets cannot overwrite another session.
//!
//! [`SessionToolRuntime::execute`] is the single tool entry point. It verifies
//! concurrent write registration, serializes each shared-state operation, applies
//! validation and safety gates, and journals every project write for review.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use crate::bootstrap::process_tree::ProcessCancellation;
use crate::config::DataDirs;
use crate::journal::{DatTable, JournalEntry, JournalStore, JournalTarget, Snapshot, WriteTool};
use crate::mapsafe::{CompilingStatus, IsomEngine, MapSafe, WindowsLockProbe};
use crate::native_project::{DatScalar, DatTarget, NativeDatChange, NativeDatPatch};
use crate::rag::Rag;
use crate::tools::{self, RequestState};
use crate::workspace::{apply_exact_text_edits, ExactTextEdit};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowProgressRequest {
    pub expected_task_revision: u64,
    pub mode: crate::task_state::WorkflowMode,
    pub phase: crate::task_state::WorkflowPhase,
    #[serde(default)]
    pub last_completed: Option<crate::task_state::WorkflowPhase>,
    #[serde(default)]
    pub prerequisites: Vec<String>,
    pub next_action: String,
    #[serde(default)]
    pub pending_playtests: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingWorkflowProgress {
    pub session_id: String,
    pub request_id: String,
    pub client_turn_id: String,
    pub request: WorkflowProgressRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildEvidence {
    pub ok: bool,
    pub error_count: usize,
}

/// Total bytes one `audio_from_project` call may copy into the request temp.
const MAX_PROJECT_AUDIO_TOTAL_BYTES: u64 = 512 * 1024 * 1024;

struct ProcessCancellationBridge {
    token: ProcessCancellation,
    stop: mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl ProcessCancellationBridge {
    fn new(mut receiver: tokio::sync::watch::Receiver<u64>) -> Self {
        let generation = *receiver.borrow_and_update();
        let token = ProcessCancellation::default();
        let watched = token.clone();
        let (stop, stopped) = mpsc::channel();
        let worker = std::thread::spawn(move || loop {
            match stopped.recv_timeout(Duration::from_millis(10)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if *receiver.borrow() != generation {
                        watched.cancel();
                        break;
                    }
                }
            }
        });
        Self {
            token,
            stop,
            worker: Some(worker),
        }
    }

    fn token(&self) -> &ProcessCancellation {
        &self.token
    }
}

impl Drop for ProcessCancellationBridge {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Maximum `search_docs` top-k (mirrors the registry/feature 11 clamp).
const SEARCH_DOCS_MAX_K: i64 = 10;
const SEARCH_DOCS_DEFAULT_K: i64 = 5;
const SEARCH_DOCS_PREVIEW_CHARS: usize = 480;
const DOCS_GET_MAX_IDS: usize = 10;
const READ_FILE_DEFAULT_LINES: usize = 400;
const BUILD_LOG_DEFAULT_LINES: usize = 200;
const BUILD_LOG_MAX_LINES: usize = 400;
const BUILD_LOG_MAX_MATCHES: usize = 200;
/// A euddraft log line can list every map tile; a page never carries more than this per line.
const BUILD_LOG_LINE_CHARS: usize = 1000;
/// Budget for one build_log_read page, measured as the Claude adapter measures a native tool
/// result: compact JSON embedded again as a JSON string (every `\` and `"` doubles).
const BUILD_LOG_PAGE_BYTES: usize = 40 * 1024;
/// Same double-escaped measure for the whole build_run observation; diagnostics beyond it are
/// counted, not sent, and remain in the build log.
const BUILD_RUN_OBSERVATION_BYTES: usize = 40 * 1024;
const MAP_PALETTE_QUERY_MAX_MATCHES: usize = 256;
/// images.dat field selecting an EXISTING iscript (`images.def` parameter 7).
const IMAGE_ISCRIPT_FIELD: &str = "Iscript ID";
/// images.dat field holding the 1-based images.tbl index of the image's GRP.
const IMAGE_GRP_FIELD: &str = "GRP File";

/// Native euddraft build-state probe used by map-write safety rails: the
/// build marker of the open project that holds the map being written. A map
/// no open project holds is refused while any build runs.
#[derive(Clone)]
pub struct NativeCompilingStatus {
    registry: crate::project_registry::ProjectRegistry,
}

impl NativeCompilingStatus {
    pub fn new(registry: crate::project_registry::ProjectRegistry) -> Self {
        Self { registry }
    }
}

impl CompilingStatus for NativeCompilingStatus {
    fn is_compiling(&self, map_path: &Path) -> bool {
        match self.registry.owner_of(map_path) {
            Some(handle) => handle.is_building(),
            None => self.registry.any_building(),
        }
    }
}

/// Production map-write service: native build guard, Windows share probe, and
/// the isom static-library engine.
pub type ProductionMapSafe = MapSafe<NativeCompilingStatus, WindowsLockProbe, IsomEngine>;

/// Shared, immutable production services. Session workers clone these handles,
/// while every request gate, plan, and write ticket remains inside a
/// [`SessionToolRuntime`].
#[derive(Clone)]
pub struct ToolServices {
    dirs: DataDirs,
    journal: JournalStore,
    rag: Arc<Rag>,
    map_safe: Arc<ProductionMapSafe>,
    writes: crate::write_coordinator::ProjectWriteCoordinator,
    map_candidates: crate::map_candidate::CandidateStore,
    map_images: crate::map_image::MapImageService,
    audio: crate::audio::AudioService,
    mentions: crate::mentions::MentionService,
    /// The project these services act on. The process-wide services are
    /// bound to no project; `for_project` gives a session the services of
    /// its project's handle, and nothing rebinds them afterwards.
    native: Arc<parking_lot::RwLock<crate::native_runtime::NativeProjectManager>>,
    registry: crate::project_registry::ProjectRegistry,
    /// Opt-in `search_docs` rerank (transport + key source; tests inject one).
    jev: crate::jev::Reranker,
    /// Where the MapVault tools read the API key (the OS store; tests use memory).
    mapvault_key: crate::mapvault::KeySource,
}

impl ToolServices {
    pub fn new(
        dirs: DataDirs,
        map_candidates: crate::map_candidate::CandidateStore,
        writes: crate::write_coordinator::ProjectWriteCoordinator,
        registry: crate::project_registry::ProjectRegistry,
    ) -> Self {
        let journal = JournalStore::new(dirs.app_data());
        let rag = Arc::new(load_rag(&dirs));
        let map_safe = Arc::new(MapSafe::new(
            dirs.app_data().to_path_buf(),
            NativeCompilingStatus::new(registry.clone()),
            WindowsLockProbe,
            IsomEngine,
        ));
        let mentions = crate::mentions::MentionService::new(map_candidates.clone());
        let audio = crate::audio::AudioService::new(dirs.clone());
        let native = Arc::new(parking_lot::RwLock::new(
            crate::native_runtime::NativeProjectManager::unbound(dirs.clone()),
        ));
        Self {
            dirs,
            journal,
            rag,
            map_safe,
            map_candidates,
            audio,
            map_images: crate::map_image::MapImageService::new(),
            mentions,
            native,
            registry,
            writes,
            jev: crate::jev::Reranker::production(),
            mapvault_key: crate::mapvault::production_key_source(),
        }
    }

    /// These services bound to `handle`'s project: its root-bound native
    /// manager, and so its root, build marker, and transaction mutex.
    pub fn for_project(
        &self,
        handle: &crate::project_registry::ProjectHandle,
    ) -> Result<Self, String> {
        let mut services = self.clone();
        services.native = Arc::new(parking_lot::RwLock::new(handle.native()?));
        Ok(services)
    }

    pub fn registry(&self) -> &crate::project_registry::ProjectRegistry {
        &self.registry
    }

    pub fn session(&self, session_id: impl Into<String>) -> SessionToolRuntime {
        SessionToolRuntime::new(self.clone(), session_id.into())
    }
    pub fn map_session(&self, session_id: impl Into<String>) -> SessionToolRuntime {
        SessionToolRuntime::new_kind(
            self.clone(),
            session_id.into(),
            crate::session::SessionKind::Map,
        )
    }

    pub fn map_candidates(&self) -> crate::map_candidate::CandidateStore {
        self.map_candidates.clone()
    }

    pub fn mentions(&self) -> crate::mentions::MentionService {
        self.mentions.clone()
    }

    pub fn rag(&self) -> Arc<Rag> {
        Arc::clone(&self.rag)
    }

    pub fn journal(&self) -> &JournalStore {
        &self.journal
    }

    pub fn writes(&self) -> &crate::write_coordinator::ProjectWriteCoordinator {
        &self.writes
    }

    /// The key every git mutation serializes under and every path claim is
    /// kept under: `eps:<id>` of the open project. EPS sessions key their
    /// project transactions by it too, while a Map session keys its own work
    /// by `map:<id>`, so this is what lets an EPS commit, a Map commit, and a
    /// history revert see one another.
    ///
    /// It is derived from the bound root, never from opening the manifest:
    /// a `project.eap` broken mid-turn must not move an allowed instruction
    /// write's record (or a commit) to another key than the one the turn-end
    /// sweep reads.
    pub fn git_scope(&self) -> Option<String> {
        self.native().project_root().ok().map(|root| {
            crate::write_coordinator::TxnKey::git(&crate::project_id::ProjectId::of_root(&root))
        })
    }
    pub fn native(&self) -> crate::native_runtime::NativeProjectManager {
        self.native.read().clone()
    }
}

#[derive(Debug, Clone)]
struct SessionRequest {
    report_only: bool,
    request_id: String,
    project_id: String,
    source_baseline_root: Option<PathBuf>,
    image_refs: BTreeMap<String, crate::map_image::MapImageBinding>,
    /// The user turned on "사진 배치": every bound image must be placed with
    /// `map_image_place` on the draft before the request may finalize.
    image_placement_required: bool,
    /// imageRefs placed on the current draft; a draft reset forgets them.
    placed_images: BTreeSet<String>,
    sound_results: usize,
    audio_refs: BTreeMap<String, crate::audio::AudioBinding>,
    audio_temp: Option<Arc<crate::audio::RequestAudioTemp>>,
    client_turn_id: Option<String>,
}

#[derive(Debug, Default)]
struct SessionWriteState {
    ticket: Option<crate::write_coordinator::WriteTicket>,
    reason: Option<String>,
    hazard: Option<String>,
}
type AskEmitter = Arc<dyn Fn(crate::ipc::AskEvent) -> Result<(), String> + Send + Sync>;
type ProgressEmitter = Arc<dyn Fn(crate::ipc::ProgressEvent) -> Result<(), String> + Send + Sync>;
type AutonomousEmitter =
    Arc<dyn Fn(crate::autonomous::AutonomousRunState) -> Result<(), String> + Send + Sync>;
pub type TeamTaskFuture = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<crate::team::TeamTask, String>> + Send>,
>;
/// Runs one `map_task_request` for the tool runtime: creates the team Map
/// session and task record, submits the Map request, and returns the task
/// once its candidate is ready or the bounded wait elapses. Injected by the
/// session manager, which owns the Map service and the engines.
type TeamExecutor = Arc<dyn Fn(TeamTaskRequest) -> TeamTaskFuture + Send + Sync>;
pub type BrowserFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, String>> + Send>>;
/// Runs one admitted browser tool call on the app's browser window. Injected
/// by the session manager for EPS sessions, which owns the app handle.
type BrowserExecutor = Arc<dyn Fn(crate::browser::BrowserCall) -> BrowserFuture + Send + Sync>;

/// One admitted `map_task_request` call.
#[derive(Debug, Clone)]
pub struct TeamTaskRequest {
    pub identity: crate::provider_runtime::RunIdentity,
    pub goal: String,
    pub layers: Vec<crate::map_model::MapLayer>,
    pub selection_ids: Vec<String>,
    pub location_ids: Vec<u16>,
    /// The earlier task whose result this request edits: its team session
    /// continues instead of a fresh one.
    pub revises_task_id: Option<String>,
    /// Tile rectangles the Map Agent may change (none: the whole map).
    pub target: Vec<crate::team::TeamTileRect>,
    /// Tile rectangles removed from the target.
    pub protect: Vec<crate::team::TeamTileRect>,
}

/// What `map_task_apply` / `map_task_discard` do with a ready candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamTaskActionKind {
    Apply,
    Discard,
}

/// One admitted `map_task_apply` or `map_task_discard` call. The executor
/// re-validates the task against the team session's live candidate.
#[derive(Debug, Clone)]
pub struct TeamTaskAction {
    pub session_id: String,
    pub request_id: String,
    pub task_id: String,
    pub kind: TeamTaskActionKind,
}

/// What `worker_start` / `worker_cancel` ask the session manager to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerAction {
    /// Create the worker session and queue its turn; never waits for it.
    Start {
        parent_request_id: String,
        goal: String,
        title: String,
        profile: crate::worker::WorkerProfile,
    },
    /// Stop a queued or running worker.
    Cancel { worker_id: String },
}

/// Starts or cancels workers for the tool runtime; injected by the session
/// manager, which owns the sessions and the engines. Synchronous: starting
/// only persists the records and queues the worker's turn on the dispatcher.
type WorkerExecutor =
    Arc<dyn Fn(WorkerAction) -> Result<crate::worker::WorkerRecord, String> + Send + Sync>;
type WorkflowProgressExecutor =
    Arc<dyn Fn(PendingWorkflowProgress) -> Result<Value, String> + Send + Sync>;

/// Applies or discards one team candidate for the tool runtime; injected by
/// the session manager, which owns the Map service. Synchronous: the Map
/// service's apply/discard are ordinary blocking file operations.
/// Tells open windows that the project's selection palette changed.
type PaletteNotifier = Arc<dyn Fn() + Send + Sync>;
type TeamActionExecutor =
    Arc<dyn Fn(TeamTaskAction) -> Result<crate::team::TeamTask, String> + Send + Sync>;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MapTaskRequestToolInput {
    goal: String,
    #[serde(default)]
    layers: Vec<crate::map_model::MapLayer>,
    #[serde(default)]
    selection_ids: Vec<String>,
    #[serde(default)]
    location_ids: Vec<u16>,
    #[serde(default)]
    revises_task_id: Option<String>,
    #[serde(default)]
    target: Vec<crate::team::TeamTileRect>,
    #[serde(default)]
    protect: Vec<crate::team::TeamTileRect>,
}

struct PendingAsk {
    owner_request_id: String,
    questions: Vec<crate::ipc::AskQuestion>,
    /// When the wait now ends; [`SessionToolRuntime::touch_ask`] moves it
    /// for a question card, never past `deadline_limit`.
    deadline: tokio::time::Instant,
    /// The latest `deadline` may become (equal to the first deadline for an
    /// app confirmation, which never extends).
    deadline_limit: tokio::time::Instant,
    kind: crate::ipc::AskKind,
    response: tokio::sync::oneshot::Sender<Result<BTreeMap<String, crate::ipc::AskAnswer>, String>>,
}

/// The one ask of the current foreground run whose bounded wait elapsed.
struct ExpiredAsk {
    ask_request_id: String,
    owner_request_id: String,
}

struct AskState {
    next_id: u64,
    emitter: Option<AskEmitter>,
    pending: HashMap<String, PendingAsk>,
    /// Bounded wait before a pending ask expires; tests inject shorter values.
    wait_timeout: Duration,
    /// The most a question ask may wait in all while the user's typing keeps
    /// restarting `wait_timeout`; tests inject shorter values.
    total_limit: Duration,
    expired: Option<ExpiredAsk>,
}

impl Default for AskState {
    fn default() -> Self {
        Self {
            next_id: 0,
            emitter: None,
            pending: HashMap::new(),
            wait_timeout: tools::ASK_WAIT_TIMEOUT,
            total_limit: tools::ASK_TOTAL_WAIT_LIMIT,
            expired: None,
        }
    }
}

#[derive(serde::Deserialize)]
struct AskToolInput {
    questions: Vec<crate::ipc::AskQuestion>,
}

/// How one shown ask ended.
enum AskWaitOutcome {
    Answered(BTreeMap<String, crate::ipc::AskAnswer>),
    /// Nobody answered within the bounded wait.
    Expired {
        wait_seconds: u64,
    },
}

/// The question id, header and options of a browser confirmation card.
const BROWSER_CONFIRM_QUESTION_ID: &str = "browser_confirm";
/// The question id and header of an agent-instruction write confirmation.
const INSTRUCTION_WRITE_QUESTION_ID: &str = "instruction_write";
/// How long an agent-instruction write waits for 허용/거부 (the same bound a
/// browser confirmation keeps, inside the 240 s of one tool call).
const INSTRUCTION_WRITE_WAIT: Duration = crate::browser::CONFIRM_WAIT;
/// The question id of a MapVault request confirmation.
const MAPVAULT_CONFIRM_QUESTION_ID: &str = "mapvault_confirm";
/// One MapVault tool call (its card wait and its requests) ends within this,
/// inside the 240 s of one tool call.
const MAPVAULT_CALL_BOUND: Duration = Duration::from_secs(230);
/// What a MapVault request keeps for itself after its card (an upload keeps
/// [`crate::mapvault::upload_send_time`] of its file).
const MAPVAULT_MIN_SEND: Duration = Duration::from_secs(25);
/// The least time a card is shown for; an upload that would leave less is
/// refused before it asks.
const MAPVAULT_MIN_CARD_WAIT: Duration = Duration::from_secs(30);
/// How much of a `mapvault_request` answer comes back to the model.
const MAPVAULT_ANSWER_MAX: usize = 20 * 1024;
const MAPVAULT_KEY_MISSING: &str = "No MapVault API key is set. Ask the user to create a key on the MapVault site and enter it in Settings → MapVault in this app. Never ask the user to paste the key into the chat.";
const MAPVAULT_SDK_REFUSED: &str = "mapvault_request does not download SDK files (…/sdk/<file>): mapvault.eps holds the version's secret key. Use mapvault_sdk_install {map, version}, which writes src/mapvault.eps and returns its accessors and plugin text.";
/// A confirmation left less than this after waiting for another card to
/// settle is not shown.
const MIN_CONFIRM_WAIT: Duration = Duration::from_secs(1);
const ANOTHER_ASK_PENDING: &str = "another ask request is already waiting for this session";

/// How much of an instruction write's content its card shows from each end
/// (the start and the end, so neither padding nor a long harmless start can
/// push what it writes out of view), and as much of each edit's old and new
/// text.
const INSTRUCTION_PREVIEW_CONTENT_END: usize = 700;
const INSTRUCTION_PREVIEW_EDIT_END: usize = 80;
/// The most an app confirmation's preview may hold.
const ASK_PREVIEW_MAX: usize = 2_000;

/// The one agent-instruction write the user allowed: its request, tool,
/// project-relative path and the SHA-256 of its exact arguments, so only
/// that call runs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InstructionWriteApproval {
    request_id: String,
    tool: String,
    path: String,
    args_sha256: String,
}

fn tool_args_sha256(args: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(args).unwrap_or_default())
    )
}

/// The longest prefix of `text` within `max` bytes, on a char boundary,
/// and whether anything was cut.
fn bounded_prefix(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// Whether `ch` can hide or reorder what a card shows: a control character
/// other than a line break or tab, any format character (general category
/// `Cf`: bidirectional overrides, isolates and marks, zero-width joiners,
/// tag characters `U+E0000`..`U+E007F`), any `Default_Ignorable_Code_Point`
/// (variation selectors, the soft hyphen, Hangul fillers, `U+034F`, ...),
/// which renderers draw as nothing, or a line/paragraph separator. The two
/// properties come from the Unicode tables the `regex` crate ships.
fn hides_text(ch: char) -> bool {
    static INVISIBLE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    if ch.is_control() {
        return !matches!(ch, '\n' | '\r' | '\t');
    }
    let invisible = INVISIBLE.get_or_init(|| {
        regex::Regex::new(r"^[\p{Cf}\p{Default_Ignorable_Code_Point}\u{2028}\u{2029}]$")
            .expect("the invisible-character class is a valid pattern")
    });
    let mut buffer = [0u8; 4];
    invisible.is_match(ch.encode_utf8(&mut buffer))
}

/// `text` with every [`hides_text`] character written out as `\u{XXXX}`.
pub(crate) fn visible_text(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for ch in text.chars() {
        if hides_text(ch) {
            shown.push_str(&format!("\\u{{{:04X}}}", ch as u32));
        } else {
            shown.push(ch);
        }
    }
    shown
}

/// A MapVault change being sent. Dropped before it settled (the turn's
/// tool gate closed mid-send), it records the request for the next run's
/// note.
struct MapvaultInFlight {
    runtime: SessionToolRuntime,
    request_line: String,
    settled: bool,
}

impl Drop for MapvaultInFlight {
    fn drop(&mut self) {
        if !self.settled {
            self.runtime
                .mapvault_interrupted
                .lock()
                .push(format!("`{}`", self.request_line));
        }
    }
}

/// The project's output map, checked for a MapVault upload.
struct MapUpload {
    relative: String,
    absolute: PathBuf,
    /// The file name the site records (`?filename=`).
    name: String,
    len: u64,
    sha256: String,
}

/// Why an upload of `len` bytes is refused before anything is sent.
fn mapvault_upload_too_large(len: u64) -> String {
    format!(
        "This map file ({len} bytes) is too large to upload within one tool call: it needs about {} s at the {} MiB/s this tool plans for, and one call takes files up to about {} MB. Nothing was sent. Ask the user to upload it on the MapVault version page, or to put it on scmscx.com and link it with PUT /maps/<slug>/versions/<id>/file {{\"address\": \"<scmscx id>\"}}.",
        crate::mapvault::upload_send_time(len).as_secs(),
        crate::mapvault::UPLOAD_PLAN_RATE / (1024 * 1024),
        crate::mapvault::practical_upload_limit(MAPVAULT_CALL_BOUND, MAPVAULT_MIN_CARD_WAIT)
            / 1_000_000
    )
}

/// The model-facing reason a MapVault request got no answer. A change that
/// timed out or lost its connection may still have been applied.
fn mapvault_send_error(error: &crate::mapvault::SendError, origin: &str, changes: bool) -> String {
    let maybe_applied = if changes {
        " It may still have been applied: check with a GET (for an upload, GET the version and look at `file`) before sending it again."
    } else {
        ""
    };
    match error {
        crate::mapvault::SendError::Timeout => {
            format!("MapVault at {origin} did not answer within this tool call's time.{maybe_applied}")
        }
        crate::mapvault::SendError::Unreachable => format!(
            "MapVault at {origin} could not be reached. Check the network, or ask the user to check the site address in Settings → MapVault.{maybe_applied}"
        ),
        crate::mapvault::SendError::File => {
            "The map file could not be opened for the upload; nothing was sent.".to_string()
        }
    }
}

/// A `mapvault_request` result: the status and the JSON answer, or its text
/// when it is not complete JSON.
fn mapvault_answer(request_line: &str, reply: crate::mapvault::Reply) -> Value {
    let mut value = json!({
        "request": request_line,
        "status": reply.status,
        "ok": (200..300).contains(&reply.status),
    });
    let parsed = (!reply.truncated && reply.content_type.starts_with("application/json"))
        .then(|| serde_json::from_slice::<Value>(&reply.body).ok())
        .flatten();
    match parsed {
        Some(parsed) => value["json"] = parsed,
        None => value["text"] = json!(String::from_utf8_lossy(&reply.body)),
    }
    if reply.truncated {
        value["truncated"] = json!(true);
        value["note"] = json!(format!(
            "The answer was longer than {MAPVAULT_ANSWER_MAX} bytes and was cut; narrow the request (page, q) to see the rest."
        ));
    } else if (300..400).contains(&reply.status) {
        value["note"] = json!("Redirects are not followed.");
    }
    value
}

/// What a player-data body changes in substance, for its card: how many
/// changes or rows and which fields, with the body's SHA-256, since a long
/// body is shown only by its start and end.
fn mapvault_body_summary(action: crate::mapvault::Action, body: &str) -> Option<String> {
    use crate::mapvault::Action;
    let parsed: Value = serde_json::from_str(body).ok()?;
    let fields = |keys: Vec<String>| {
        let mut keys = keys;
        keys.sort();
        keys.dedup();
        let shown = keys.len().min(20);
        let mut text = keys[..shown].join(", ");
        if keys.len() > shown {
            text.push_str(&format!(", … (+{})", keys.len() - shown));
        }
        visible_text(&text)
    };
    let summary = match action {
        Action::PlayerEdit => {
            let changes = parsed.get("changes")?.as_array()?;
            let keys = changes
                .iter()
                .filter_map(|change| change.get("key").and_then(Value::as_str))
                .map(str::to_string)
                .collect();
            // The site's ops are `set` (replace) and `add` (may be negative).
            let mut ops = BTreeMap::<String, usize>::new();
            for change in changes {
                let op = change.get("op").and_then(Value::as_str).unwrap_or("?");
                *ops.entry(op.to_string()).or_default() += 1;
            }
            let ops = ops
                .iter()
                .map(|(op, count)| format!("{op} {count}"))
                .collect::<Vec<_>>()
                .join(", ");
            crate::tr!(
                "tool.confirm.mapvault_summary_changes",
                count = changes.len(),
                ops = visible_text(&ops),
                keys = fields(keys)
            )
        }
        Action::DataImport { .. } => {
            // Read as the site's `parseUpload` reads it: a leading BOM
            // dropped, lines split on CRLF, CR or LF, blank lines skipped,
            // tab-separated when the header holds a tab, else comma.
            let text = parsed.get("text")?.as_str()?;
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            let mut lines = text
                .split("\r\n")
                .flat_map(|part| part.split(['\r', '\n']))
                .filter(|line| !line.trim().is_empty());
            let header = lines.next().unwrap_or_default();
            let separator = if header.contains('\t') { '\t' } else { ',' };
            let columns = mapvault_csv_cells(header, separator)
                .into_iter()
                .skip(1)
                .collect();
            crate::tr!(
                "tool.confirm.mapvault_summary_rows",
                rows = lines.count(),
                columns = fields(columns)
            )
        }
        _ => return None,
    };
    Some(format!(
        "{summary}\n{}",
        crate::tr!(
            "tool.confirm.mapvault_body_sha256",
            sha256 = format!("{:x}", Sha256::digest(body.as_bytes()))
        )
    ))
}

/// Whether a text write (`fs_write`/`fs_edit`/`file_write`/`file_edit`/
/// `file_create`) carries the mask tokens the app puts over MapVault SDK key
/// lines: writing them back would replace the key with the placeholder.
fn mapvault_masked_write(tool: &str, args: &Value) -> bool {
    fn holds_mask(value: &Value) -> bool {
        match value {
            Value::String(text) => text.contains("0x[masked]") || text.contains("\"[masked]\""),
            Value::Array(items) => items.iter().any(holds_mask),
            Value::Object(map) => map.values().any(holds_mask),
            _ => false,
        }
    }
    matches!(
        tool,
        tools::FS_WRITE_TOOL | tools::FS_EDIT_TOOL | "file_write" | "file_edit" | "file_create"
    ) && holds_mask(args)
}

/// One CSV line's cells as the site's `cells` (playeradmin.ts) reads them:
/// a cell that starts (after blanks) with `"` is quoted, `""` is a quote,
/// cells are trimmed and trailing empty cells dropped.
fn mapvault_csv_cells(line: &str, separator: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch != '"' {
                current.push(ch);
            } else if chars.peek() == Some(&'"') {
                current.push('"');
                chars.next();
            } else {
                quoted = false;
            }
        } else if ch == '"' && current.trim().is_empty() {
            current.clear();
            quoted = true;
        } else if ch == separator {
            out.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    out.push(current.trim().to_string());
    while out.len() > 1 && out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

/// A request body as the MapVault card shows it: within the card's preview
/// room, its start and end when it is longer, invisible characters escaped.
fn mapvault_body_preview(body: &str) -> String {
    const END: usize = 700;
    let shown = if body.len() <= 2 * END {
        body.to_string()
    } else {
        let mut head = END;
        while !body.is_char_boundary(head) {
            head -= 1;
        }
        let mut tail = body.len() - END;
        while !body.is_char_boundary(tail) {
            tail += 1;
        }
        format!(
            "{}\n{}\n{}",
            &body[..head],
            crate::tr!("tool.preview.middle_omitted", bytes = tail - head),
            &body[tail..]
        )
    };
    visible_text(&shown)
}

/// A note for a collapsed blank run of `run` at one end, or nothing.
fn blank_run_note(run: &str, leading: bool) -> Option<String> {
    (!run.is_empty()).then(|| {
        let count = run.matches('\n').count();
        let lines = if count > 0 {
            crate::tr!("tool.preview.blank_lines", count = count)
        } else {
            String::new()
        };
        if leading {
            crate::tr!(
                "tool.preview.blank_leading",
                bytes = run.len(),
                lines = lines
            )
        } else {
            crate::tr!(
                "tool.preview.blank_trailing",
                bytes = run.len(),
                lines = lines
            )
        }
    })
}

/// The bytes `ch` takes once [`visible_text`] wrote it out.
fn visible_len(ch: char) -> usize {
    if hides_text(ch) {
        format!("\\u{{{:04X}}}", ch as u32).len()
    } else {
        ch.len_utf8()
    }
}

/// The longest prefix of `text` whose visible form fits in `max` bytes.
fn visible_prefix(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (index, ch) in text.char_indices() {
        used += visible_len(ch);
        if used > max {
            return &text[..index];
        }
    }
    text
}

/// The longest suffix of `text` whose visible form fits in `max` bytes.
fn visible_suffix(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (index, ch) in text.char_indices().rev() {
        used += visible_len(ch);
        if used > max {
            return &text[index + ch.len_utf8()..];
        }
    }
    text
}

/// `text` made visible for a card: hidden characters escaped, blank runs
/// at either end collapsed into a note saying how much they held, and,
/// when its visible form is longer than `2 * end` bytes, its first and last
/// `end` visible bytes around a note of what was left out. The text is cut
/// on character boundaries first and only the kept parts are escaped, so a
/// cut never splits an escape.
fn preview_text(text: &str, end: usize) -> String {
    // A hidden character is shown escaped, never folded into a blank run.
    let blank = |ch: char| ch.is_whitespace() && !hides_text(ch);
    let body = text.trim_matches(blank);
    let leading = &text[..text.len() - text.trim_start_matches(blank).len()];
    let trailing = &text[text.trim_end_matches(blank).len()..];
    let mut shown = String::new();
    if let Some(note) = blank_run_note(if body.is_empty() { text } else { leading }, true) {
        shown.push_str(&note);
        shown.push('\n');
    }
    if body.chars().map(visible_len).sum::<usize>() <= end * 2 {
        shown.push_str(&visible_text(body));
    } else {
        let head = visible_prefix(body, end);
        let tail = visible_suffix(body, end);
        shown.push_str(&visible_text(head));
        shown.push_str(&format!(
            "\n{}\n",
            crate::tr!(
                "tool.preview.middle_omitted",
                bytes = body.len() - head.len() - tail.len()
            )
        ));
        shown.push_str(&visible_text(tail));
    }
    if !body.is_empty() {
        if let Some(note) = blank_run_note(trailing, false) {
            shown.push('\n');
            shown.push_str(&note);
        }
    }
    shown
}

/// What an `fs_write`/`fs_edit` of an agent-instruction file would write,
/// for its card, within [`ASK_PREVIEW_MAX`]: the content's size, start and
/// end; or every edit's sizes, with the first and the last edit's old and
/// new text always shown (and the ones between while they fit).
fn instruction_write_preview(tool: &str, args: &Value) -> String {
    if tool != tools::FS_EDIT_TOOL {
        let content = args.get("content").and_then(Value::as_str).unwrap_or("");
        let preview = format!(
            "{}\n{}",
            crate::tr!("tool.preview.content", bytes = content.len()),
            preview_text(content, INSTRUCTION_PREVIEW_CONTENT_END)
        );
        return bounded_prefix(&preview, ASK_PREVIEW_MAX).0.to_string();
    }
    let edits = args
        .get("edits")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let texts = edits
        .iter()
        .map(|edit| {
            let text = |keys: [&str; 2]| {
                keys.iter()
                    .find_map(|key| edit.get(*key).and_then(Value::as_str))
                    .unwrap_or("")
            };
            (text(["old_text", "oldText"]), text(["new_text", "newText"]))
        })
        .collect::<Vec<_>>();
    let summary = |index: usize, (old, new): (&str, &str)| {
        format!(
            "\n{}",
            crate::tr!(
                "tool.preview.edit_line",
                index = index + 1,
                old = old.len(),
                new = new.len()
            )
        )
    };
    let detail = |index: usize, (old, new): (&str, &str)| {
        format!(
            "{}\n- {}\n+ {}",
            summary(index, (old, new)),
            preview_text(old, INSTRUCTION_PREVIEW_EDIT_END),
            preview_text(new, INSTRUCTION_PREVIEW_EDIT_END)
        )
    };
    let mut preview = crate::tr!(
        "tool.preview.edits",
        count = texts.len(),
        removed = texts.iter().map(|(old, _)| old.len()).sum::<usize>(),
        added = texts.iter().map(|(_, new)| new.len()).sum::<usize>()
    );
    let last = texts
        .len()
        .checked_sub(1)
        .filter(|last| *last > 0)
        .map(|last| detail(last, texts[last]));
    let reserve = last.as_ref().map_or(0, String::len);
    let mut omitted = 0;
    for (index, text) in texts.iter().enumerate() {
        if last.is_some() && index == texts.len() - 1 {
            break;
        }
        let full = detail(index, *text);
        let line = summary(index, *text);
        // Leave room for the note of edits left out below.
        let room = ASK_PREVIEW_MAX.saturating_sub(preview.len() + reserve + 40);
        if index == 0 || (omitted == 0 && full.len() <= room) {
            preview.push_str(&full);
        } else if omitted == 0 && line.len() <= room {
            preview.push_str(&line);
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        preview.push_str(&format!(
            "\n{}",
            crate::tr!("tool.preview.edits_omitted", count = omitted)
        ));
    }
    if let Some(last) = last {
        preview.push_str(&last);
    }
    bounded_prefix(&preview, ASK_PREVIEW_MAX).0.to_string()
}

/// The session's one confirmation card slot, held while a card is shown
/// (and, for an allowed instruction write, until that write ran).
pub(crate) type ConfirmSlot = tokio::sync::OwnedMutexGuard<()>;

/// What one 허용/거부 confirmation card says.
struct UserConfirmation {
    kind: crate::ipc::AskKind,
    question_id: &'static str,
    header: String,
    allow_description: String,
    deny_description: String,
    /// What the action would do, shown under the question.
    preview: Option<String>,
}

fn validate_ask_questions(questions: &[crate::ipc::AskQuestion]) -> Result<(), String> {
    if !(1..=4).contains(&questions.len()) {
        return Err("ask requires between 1 and 4 related questions".to_string());
    }

    let mut ids = HashSet::new();
    for question in questions {
        let id = question.id.trim();
        if id.is_empty() || id.len() > 64 {
            return Err("each ask question id must contain 1 to 64 characters".to_string());
        }
        if !ids.insert(id) {
            return Err(format!("ask question id `{id}` is duplicated"));
        }
        if question.question.trim().is_empty() || question.question.len() > 1_000 {
            return Err(format!(
                "ask question `{id}` must contain 1 to 1000 characters"
            ));
        }
        if question
            .header
            .as_ref()
            .is_some_and(|header| header.len() > 80)
        {
            return Err(format!("ask question `{id}` header exceeds 80 characters"));
        }
        if question
            .preview
            .as_ref()
            .is_some_and(|preview| preview.len() > ASK_PREVIEW_MAX)
        {
            return Err(format!(
                "ask question `{id}` preview exceeds {ASK_PREVIEW_MAX} characters"
            ));
        }
        if question.options.is_empty() {
            if question.multi {
                return Err(format!(
                    "ask question `{id}` cannot enable multi without selectable options"
                ));
            }
            continue;
        }
        if !(2..=5).contains(&question.options.len()) {
            return Err(format!(
                "ask question `{id}` requires between 2 and 5 selectable options"
            ));
        }
        let mut labels = HashSet::new();
        for option in &question.options {
            let label = option.label.trim();
            if label.is_empty() || option.label.len() > 120 {
                return Err(format!(
                    "ask question `{id}` option labels must contain 1 to 120 characters"
                ));
            }
            if !labels.insert(label) {
                return Err(format!(
                    "ask question `{id}` option label `{label}` is duplicated"
                ));
            }
            if option
                .description
                .as_ref()
                .is_some_and(|description| description.len() > 500)
            {
                return Err(format!(
                    "ask question `{id}` option description exceeds 500 characters"
                ));
            }
        }
    }
    Ok(())
}

fn validate_ask_answers(
    questions: &[crate::ipc::AskQuestion],
    answers: BTreeMap<String, crate::ipc::AskAnswer>,
) -> Result<BTreeMap<String, crate::ipc::AskAnswer>, String> {
    if answers.len() != questions.len() {
        return Err("ask response must answer every question exactly once".to_string());
    }

    let expected = questions
        .iter()
        .map(|question| question.id.as_str())
        .collect::<HashSet<_>>();
    if answers.keys().any(|id| !expected.contains(id.as_str())) {
        return Err("ask response contains an unknown question id".to_string());
    }

    let mut normalized = BTreeMap::new();
    for question in questions {
        let answer = answers
            .get(&question.id)
            .ok_or_else(|| format!("ask question `{}` has no answer", question.id))?;
        if answer.answers.is_empty() {
            return Err(format!(
                "ask question `{}` requires at least one answer",
                question.id
            ));
        }
        let max_answers = if question.multi {
            question.options.len() + 1
        } else {
            1
        };
        if answer.answers.len() > max_answers {
            return Err(format!(
                "ask question `{}` accepts at most {max_answers} answer(s)",
                question.id
            ));
        }
        let mut values = Vec::with_capacity(answer.answers.len());
        let mut seen = HashSet::new();
        for value in &answer.answers {
            let value = value.trim();
            if value.is_empty() || value.len() > 2_000 {
                return Err(format!(
                    "ask question `{}` answers must contain 1 to 2000 characters",
                    question.id
                ));
            }
            if !seen.insert(value) {
                return Err(format!(
                    "ask question `{}` contains a duplicated answer",
                    question.id
                ));
            }
            values.push(value.to_string());
        }
        normalized.insert(
            question.id.clone(),
            crate::ipc::AskAnswer { answers: values },
        );
    }
    Ok(normalized)
}

/// One session's MCP request state. Clones are shared only by that session's
/// engine and loopback MCP handler.
#[derive(Clone)]
pub struct SessionToolRuntime {
    services: ToolServices,
    session_id: String,
    kind: crate::session::SessionKind,
    request: Arc<Mutex<Option<SessionRequest>>>,
    request_state: Arc<Mutex<Option<RequestState>>>,
    pending_plan: Arc<Mutex<Option<(String, String)>>>,
    /// `(request id, version)` of the release `release_prepare` set up; the
    /// request's commit boundary tags it once its build succeeded.
    pending_release: Arc<Mutex<Option<(String, String)>>>,
    write_state: Arc<Mutex<SessionWriteState>>,
    execution_lock: Arc<Mutex<()>>,
    #[cfg(test)]
    completion_barrier: Arc<Mutex<Option<ToolCompletionBarrier>>>,
    ask: Arc<Mutex<AskState>>,
    ask_waiting: tokio::sync::watch::Sender<bool>,
    /// One confirmation card (browser action, instruction write) at a time;
    /// the next waits here for the shown one to settle.
    confirm_queue: Arc<tokio::sync::Mutex<()>>,
    /// The agent-instruction write the user just allowed, taken by that
    /// exact call.
    instruction_write_approval: Arc<Mutex<Option<InstructionWriteApproval>>>,
    /// MapVault changes a stopped turn dropped while sending: the next
    /// foreground run's model is told they may have been applied.
    mapvault_interrupted: Arc<Mutex<Vec<String>>>,
    team_executor: Arc<Mutex<Option<TeamExecutor>>>,
    team_action_executor: Arc<Mutex<Option<TeamActionExecutor>>>,
    browser_executor: Arc<Mutex<Option<BrowserExecutor>>>,
    /// The browser's downloads, for `browser_download`/`browser_downloads`/
    /// `browser_save` (EPS sessions).
    browser_downloads: Arc<Mutex<Option<crate::browser::downloads::DownloadStore>>>,
    worker_executor: Arc<Mutex<Option<WorkerExecutor>>>,
    workflow_progress_executor: Arc<Mutex<Option<WorkflowProgressExecutor>>>,
    pending_workflow_progress: Arc<Mutex<Vec<PendingWorkflowProgress>>>,
    /// For a worker session: the EPS session that started it.
    worker_parent: Arc<Mutex<Option<String>>>,
    worker_profile: Arc<Mutex<crate::worker::WorkerProfile>>,
    palette_notifier: Arc<Mutex<Option<PaletteNotifier>>>,
    cancellation: Arc<Mutex<Option<tokio::sync::watch::Receiver<u64>>>>,
    progress_emitter: Arc<Mutex<Option<ProgressEmitter>>>,
    autonomous_emitter: Arc<Mutex<Option<AutonomousEmitter>>>,
    provider_identity: Arc<Mutex<Option<(crate::provider::ProviderId, String)>>>,
    /// The complete JSON of the request's latest `build_run`, retained as
    /// verifier evidence (file/line diagnostics, not only counts).
    last_build_result: Arc<Mutex<Option<Value>>>,
    sound_build_required: Arc<Mutex<bool>>,
    games: game_tools::OpenGames,
    gallery: crate::game::gallery::Gallery,
    autonomous_pause_requested: Arc<AtomicBool>,
    /// Messages the user sent while this session's turn runs.
    steer_inbox: crate::steer::SteerInbox,
}

struct PendingAskLease {
    runtime: SessionToolRuntime,
    request_id: String,
}

impl Drop for PendingAskLease {
    fn drop(&mut self) {
        if self.runtime.remove_pending_ask(&self.request_id).is_some() {
            self.runtime.emit_activity_after_ask();
        }
    }
}

impl SessionToolRuntime {
    pub fn new(services: ToolServices, session_id: String) -> Self {
        Self::new_kind(services, session_id, crate::session::SessionKind::Eps)
    }

    pub fn new_kind(
        services: ToolServices,
        session_id: String,
        kind: crate::session::SessionKind,
    ) -> Self {
        let (ask_waiting, _) = tokio::sync::watch::channel(false);
        Self {
            gallery: crate::game::gallery::Gallery::new(services.dirs.app_local_data(), &session_id),
            services,
            session_id,
            kind,
            request: Arc::new(Mutex::new(None)),
            request_state: Arc::new(Mutex::new(None)),
            pending_plan: Arc::new(Mutex::new(None)),
            pending_release: Arc::new(Mutex::new(None)),
            write_state: Arc::new(Mutex::new(SessionWriteState::default())),
            execution_lock: Arc::new(Mutex::new(())),
            #[cfg(test)]
            completion_barrier: Arc::new(Mutex::new(None)),
            ask: Arc::new(Mutex::new(AskState::default())),
            ask_waiting,
            confirm_queue: Arc::new(tokio::sync::Mutex::new(())),
            instruction_write_approval: Arc::new(Mutex::new(None)),
            mapvault_interrupted: Arc::new(Mutex::new(Vec::new())),
            team_executor: Arc::new(Mutex::new(None)),
            team_action_executor: Arc::new(Mutex::new(None)),
            browser_executor: Arc::new(Mutex::new(None)),
            browser_downloads: Arc::new(Mutex::new(None)),
            worker_executor: Arc::new(Mutex::new(None)),
            workflow_progress_executor: Arc::new(Mutex::new(None)),
            pending_workflow_progress: Arc::new(Mutex::new(Vec::new())),
            worker_parent: Arc::new(Mutex::new(None)),
            worker_profile: Arc::new(Mutex::new(crate::worker::WorkerProfile::default())),
            palette_notifier: Arc::new(Mutex::new(None)),
            cancellation: Arc::new(Mutex::new(None)),
            progress_emitter: Arc::new(Mutex::new(None)),
            autonomous_emitter: Arc::new(Mutex::new(None)),
            provider_identity: Arc::new(Mutex::new(None)),
            last_build_result: Arc::new(Mutex::new(None)),
            sound_build_required: Arc::new(Mutex::new(false)),
            games: game_tools::OpenGames::default(),
            autonomous_pause_requested: Arc::new(AtomicBool::new(false)),
            steer_inbox: crate::steer::SteerInbox::default(),
        }
    }

    pub fn steer_inbox(&self) -> crate::steer::SteerInbox {
        self.steer_inbox.clone()
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub fn kind(&self) -> crate::session::SessionKind {
        self.kind
    }
    pub fn autonomous_pause_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.autonomous_pause_requested)
    }

    pub fn autonomous_pause_requested(&self) -> bool {
        self.autonomous_pause_requested.load(Ordering::SeqCst)
    }

    pub fn set_autonomous_pause_requested(&self, requested: bool) {
        self.autonomous_pause_requested
            .store(requested, Ordering::SeqCst);
    }

    pub(crate) fn tool_descriptors(&self) -> Vec<Value> {
        if self.kind == crate::session::SessionKind::Map {
            crate::tools::map_mcp_tool_descriptors()
        } else if self.worker_parent().is_some() {
            crate::tools::mcp_tool_descriptors()
                .into_iter()
                .filter(|descriptor| {
                    descriptor["name"]
                        .as_str()
                        .is_some_and(|tool| self.worker_profile().permits(tool))
                })
                .collect()
        } else {
            crate::tools::mcp_tool_descriptors()
        }
    }

    /// For a worker session: the EPS session that started it.
    pub fn worker_parent(&self) -> Option<String> {
        self.worker_parent.lock().clone()
    }

    pub fn set_worker_parent(&self, parent: Option<String>) {
        *self.worker_parent.lock() = parent;
    }

    pub fn worker_profile(&self) -> crate::worker::WorkerProfile {
        *self.worker_profile.lock()
    }

    pub fn set_worker_profile(&self, profile: crate::worker::WorkerProfile) {
        *self.worker_profile.lock() = profile;
    }

    pub fn set_worker_executor(
        &self,
        executor: impl Fn(WorkerAction) -> Result<crate::worker::WorkerRecord, String>
            + Send
            + Sync
            + 'static,
    ) {
        *self.worker_executor.lock() = Some(Arc::new(executor));
    }

    pub fn set_workflow_progress_executor(
        &self,
        executor: impl Fn(PendingWorkflowProgress) -> Result<Value, String> + Send + Sync + 'static,
    ) {
        *self.workflow_progress_executor.lock() = Some(Arc::new(executor));
    }

    pub fn set_client_turn_id(&self, client_turn_id: &str) {
        if let Some(request) = self.request.lock().as_mut() {
            request.client_turn_id = Some(client_turn_id.to_string());
        }
    }

    pub fn take_pending_workflow_progress(&self) -> Vec<PendingWorkflowProgress> {
        std::mem::take(&mut *self.pending_workflow_progress.lock())
    }

    pub fn discard_pending_workflow_progress(&self) {
        self.pending_workflow_progress.lock().clear();
    }

    /// The usage error a worker session gets for a tool it is not offered.
    pub(crate) fn hidden_tool_refusal(&self, tool: &str) -> Option<String> {
        (self.kind == crate::session::SessionKind::Eps
            && self.worker_parent().is_some()
            && !self.worker_profile().permits(tool))
        .then(|| {
            format!(
                "worker_tool_unavailable: `{tool}` is not available to the {:?} worker profile. Use its advertised tools and return a concise evidence-backed summary to the parent.", self.worker_profile()
            )
        })
    }

    pub(crate) fn matches_run_scope(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
    ) -> bool {
        self.matches_request_scope(identity)
            && self
                .cancellation
                .lock()
                .as_ref()
                .is_some_and(|receiver| *receiver.borrow() == identity.cancellation_generation)
    }

    pub fn journal(&self) -> &JournalStore {
        &self.services.journal
    }

    pub fn app_data_dir(&self) -> std::path::PathBuf {
        self.services.dirs.app_data().to_path_buf()
    }

    pub fn data_dirs(&self) -> DataDirs {
        self.services.dirs.clone()
    }

    /// The workspace manager of this session's project.
    pub fn workspace_manager(&self) -> crate::workspace::WorkspaceManager {
        match self.project_root() {
            Ok(root) => crate::workspace::WorkspaceManager::for_root(self.data_dirs(), root),
            Err(_) => crate::workspace::WorkspaceManager::new(self.data_dirs()),
        }
    }

    /// The saved source map context of this session's project.
    pub fn map_context(&self) -> Result<crate::map_context::MapContextService, String> {
        Ok(crate::map_context::MapContextService::for_root(
            self.data_dirs(),
            self.project_root()?,
        ))
    }

    pub fn mentions(&self) -> crate::mentions::MentionService {
        self.services.mentions()
    }

    pub fn set_ask_emitter(
        &self,
        emitter: impl Fn(crate::ipc::AskEvent) -> Result<(), String> + Send + Sync + 'static,
    ) {
        self.ask.lock().emitter = Some(Arc::new(emitter));
    }

    pub fn set_progress_emitter(
        &self,
        emitter: impl Fn(crate::ipc::ProgressEvent) -> Result<(), String> + Send + Sync + 'static,
    ) {
        *self.progress_emitter.lock() = Some(Arc::new(emitter));
    }
    pub fn set_autonomous_emitter(
        &self,
        emitter: impl Fn(crate::autonomous::AutonomousRunState) -> Result<(), String>
            + Send
            + Sync
            + 'static,
    ) {
        *self.autonomous_emitter.lock() = Some(Arc::new(emitter));
    }

    pub fn set_team_executor(
        &self,
        executor: impl Fn(TeamTaskRequest) -> TeamTaskFuture + Send + Sync + 'static,
    ) {
        *self.team_executor.lock() = Some(Arc::new(executor));
    }

    pub fn set_team_action_executor(
        &self,
        executor: impl Fn(TeamTaskAction) -> Result<crate::team::TeamTask, String>
            + Send
            + Sync
            + 'static,
    ) {
        *self.team_action_executor.lock() = Some(Arc::new(executor));
    }

    pub fn set_browser_executor(
        &self,
        executor: impl Fn(crate::browser::BrowserCall) -> BrowserFuture + Send + Sync + 'static,
    ) {
        *self.browser_executor.lock() = Some(Arc::new(executor));
    }

    pub fn set_browser_downloads(&self, downloads: crate::browser::downloads::DownloadStore) {
        *self.browser_downloads.lock() = Some(downloads);
    }

    fn download_store(&self) -> Result<crate::browser::downloads::DownloadStore, String> {
        self.browser_downloads.lock().clone().ok_or_else(|| {
            "브라우저 다운로드를 이 세션에서 쓸 수 없습니다. EPS 대화에서 다시 시도하세요."
                .to_string()
        })
    }

    pub fn set_palette_notifier(&self, notifier: impl Fn() + Send + Sync + 'static) {
        *self.palette_notifier.lock() = Some(Arc::new(notifier));
    }

    pub fn set_cancellation(&self, cancellation: tokio::sync::watch::Receiver<u64>) {
        *self.cancellation.lock() = Some(cancellation);
    }
    pub fn set_provider_identity(
        &self,
        provider: crate::provider::ProviderId,
        model: impl Into<String>,
    ) {
        *self.provider_identity.lock() = Some((provider, model.into()));
    }
    pub fn subscribe_ask_waiting(&self) -> tokio::sync::watch::Receiver<bool> {
        self.ask_waiting.subscribe()
    }

    /// Override the bounded ask wait (tests only; production keeps
    /// [`tools::ASK_WAIT_TIMEOUT`]).
    #[cfg(test)]
    pub(crate) fn set_ask_wait_timeout(&self, timeout: Duration) {
        self.ask.lock().wait_timeout = timeout;
    }

    #[cfg(test)]
    pub(crate) fn set_ask_total_limit(&self, limit: Duration) {
        self.ask.lock().total_limit = limit;
    }

    /// Whether an ask of `request_id` expired in the current foreground run, so
    /// the turn is ending with the question restated as text.
    pub(crate) fn ask_expired_for_request(&self, request_id: &str) -> bool {
        self.ask
            .lock()
            .expired
            .as_ref()
            .is_some_and(|expired| expired.owner_request_id == request_id)
    }

    /// Forget an expired ask. The engine calls this whenever it starts a new
    /// foreground run for the same request (continuation, plan feedback, write
    /// transition), so the "do not ask again" rule covers exactly one run.
    pub(crate) fn clear_expired_ask(&self) {
        self.ask.lock().expired = None;
    }

    fn emit_progress(&self, stage: crate::ipc::ProgressStage, detail: &str) {
        if let Some(emitter) = self.progress_emitter.lock().clone() {
            let identity = self.provider_identity.lock().clone();
            let _ = emitter(crate::ipc::ProgressEvent {
                stage,
                detail: Some(detail.to_string()),
                provider: identity.as_ref().map(|(provider, _)| *provider),
                model: identity.map(|(_, model)| model),
            });
        }
    }

    pub async fn ask(&self, args: &Value) -> Result<Value, String> {
        let owner_request_id = self.current_request_id().ok_or_else(|| {
            "no agent request is open; ask is only valid during a turn".to_string()
        })?;
        self.ask_scoped(&owner_request_id, None, args).await
    }

    pub(crate) async fn ask_for_run(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        args: &Value,
    ) -> Result<Value, String> {
        if self.session_id != identity.session_id || self.kind != identity.session_kind {
            return Err("stale provider run cannot create an ask request".to_string());
        }
        self.ask_scoped(
            &identity.request_id,
            Some(identity.cancellation_generation),
            args,
        )
        .await
    }

    /// The session's team tasks from durable session state.
    fn team_tasks(&self) -> Vec<crate::team::TeamTask> {
        crate::session::SessionStore::new(&self.services.dirs)
            .load(&self.session_id)
            .map(|record| record.team_tasks)
            .unwrap_or_default()
    }

    /// The one team task still excluding this session's own map writes.
    pub(crate) fn active_team_task(&self) -> Option<crate::team::TeamTask> {
        self.team_tasks()
            .into_iter()
            .find(|task| task.status.is_active())
    }

    /// Hand placement work to the team Map session on behalf of foreground
    /// run `identity`. Every failure short of a stale scope completes as a
    /// correctable usage error.
    pub(crate) async fn map_task_request_for_run(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        args: &Value,
    ) -> Result<Value, String> {
        if self.session_id != identity.session_id || self.kind != identity.session_kind {
            return Err("stale provider run cannot request a map task".to_string());
        }
        if self.kind != crate::session::SessionKind::Eps {
            return Err("map_task_request is available on EPS sessions only".to_string());
        }
        let input: MapTaskRequestToolInput = serde_json::from_value(args.clone())
            .map_err(|error| format!("invalid map_task_request arguments: {error}"))?;
        let goal = input.goal.trim().to_string();
        if goal.is_empty() {
            return Err("map_task_request requires a non-empty goal".to_string());
        }
        let mut layers = input.layers;
        layers.sort();
        layers.dedup();
        if layers.is_empty()
            && (!input.target.is_empty()
                || !input.protect.is_empty()
                || !input.selection_ids.is_empty())
        {
            return Err(
                "map_task_request needs layers when a spatial scope is supplied".to_string(),
            );
        }
        let mut selection_ids = input
            .selection_ids
            .into_iter()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>();
        selection_ids.dedup();
        let mut location_ids = input.location_ids;
        location_ids.sort_unstable();
        location_ids.dedup();
        // Target selections are united with the scope, so a protect cut out
        // of the scope could not hold inside a selection.
        if !input.protect.is_empty() && !selection_ids.is_empty() {
            return Err(
                "map_task_request protect cannot be combined with selectionIds; give the area as target rectangles instead"
                    .to_string(),
            );
        }
        if !self.matches_run_scope(identity) {
            return Err("stale provider run cannot request a map task".to_string());
        }
        {
            let state = self.request_state.lock();
            let inspected = state
                .as_ref()
                .filter(|state| state.request_id == identity.request_id)
                .is_some_and(|state| state.map_inspected);
            if !inspected {
                return Err(
                    "evidence gate: call map_info (summary, then the layers the task touches) in this request before map_task_request, so the goal reflects the current saved map."
                        .to_string(),
                );
            }
        }
        // A ready candidate may be replaced or revised by a new request (the
        // executor supersedes the earlier task); a queued/running one may not.
        if let Some(active) = self
            .active_team_task()
            .filter(|task| task.status != crate::team::TeamTaskStatus::CandidateReady)
        {
            return Err(format!(
                "map_task_in_progress: task {} is still {}; read map_task_status and wait for its candidate before requesting another map task",
                active.id,
                active.status.label()
            ));
        }
        let executor = self
            .team_executor
            .lock()
            .clone()
            .ok_or_else(|| "map_task_request is unavailable for this session".to_string())?;
        let task = executor(TeamTaskRequest {
            identity: identity.clone(),
            goal,
            layers,
            selection_ids,
            location_ids,
            revises_task_id: input
                .revises_task_id
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty()),
            target: input.target,
            protect: input.protect,
        })
        .await
        .map_err(|error| format!("map_task_failed: {error}"))?;
        Ok(task.to_tool_value())
    }

    /// Run one browser tool for foreground run `identity`. Admission is the
    /// synchronous path's (request scope, pending ask, worker profile,
    /// schema and budgets); the call itself awaits the browser window's UI
    /// thread instead of holding a blocking worker.
    pub(crate) async fn browser_for_run(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        if self.session_id != identity.session_id || self.kind != identity.session_kind {
            return Err("stale provider run cannot execute tools".to_string());
        }
        let mut call = self.admit_browser_call(identity, tool, args)?;
        match tool {
            // These read the downloads the browser already has; no tab is
            // involved.
            tools::BROWSER_DOWNLOADS_TOOL => return self.browser_downloads_list(),
            tools::BROWSER_SAVE_TOOL => {
                let (runtime, request_id, args) =
                    (self.clone(), identity.request_id.clone(), args.clone());
                return tokio::task::spawn_blocking(move || {
                    runtime.browser_save(&request_id, &args)
                })
                .await
                .map_err(|error| format!("browser_save 작업이 실패했습니다: {error}"))?;
            }
            _ => {}
        }
        let executor = self.browser_executor.lock().clone().ok_or_else(|| {
            "브라우저를 이 세션에서 쓸 수 없습니다. EPS 대화에서 다시 시도하세요.".to_string()
        })?;
        let runtime = self.clone();
        let run = identity.clone();
        call.confirm = Some(crate::browser::BrowserConfirm::new(move |confirmation| {
            let runtime = runtime.clone();
            let run = run.clone();
            Box::pin(async move { runtime.confirm_browser_action(&run, confirmation).await })
        }));
        let value = executor(call).await?;
        if tool != tools::BROWSER_DOWNLOAD_TOOL {
            return Ok(value);
        }
        let (runtime, request_id) = (self.clone(), identity.request_id.clone());
        tokio::task::spawn_blocking(move || runtime.deliver_download(&request_id, value))
            .await
            .map_err(|error| format!("browser_download 결과를 만들지 못했습니다: {error}"))?
    }

    /// `browser_downloads`: this session's downloads, without their files.
    fn browser_downloads_list(&self) -> Result<Value, String> {
        let downloads = self
            .download_store()?
            .of_session(&self.session_id)
            .iter()
            .map(crate::browser::downloads::DownloadRecord::tool_value)
            .collect::<Vec<_>>();
        Ok(json!({"downloads": downloads, "untrusted": true}))
    }

    /// Finish a `browser_download` result: bind downloaded audio to the
    /// request as an audioRef, show a small image, leave other files as
    /// metadata. A binding that fails is reported beside the download, which
    /// itself succeeded.
    fn deliver_download(&self, request_id: &str, mut value: Value) -> Result<Value, String> {
        use crate::browser::downloads::{self, DownloadKind};
        let id = value
            .get("downloadId")
            .and_then(Value::as_str)
            .ok_or_else(|| "browser_download 결과에 downloadId 가 없습니다.".to_string())?
            .to_string();
        let record = self.download_store()?.get(&self.session_id, &id)?;
        let bytes = std::fs::read(&record.path).map_err(|error| {
            format!("받은 파일을 읽을 수 없습니다({error}). browser_download 로 다시 받으세요.")
        })?;
        match downloads::detect_kind(&bytes, &record.file_name) {
            DownloadKind::Audio { mime, extension } => {
                let bound = self.request_audio_temp(request_id).and_then(|request_temp| {
                    let cancellation = self.cancellation.lock().clone();
                    let binding = self.stage_audio_binding(
                        &request_temp,
                        record.file_name.clone(),
                        (mime, extension),
                        &bytes,
                        cancellation.as_ref(),
                        "브라우저에서 받은 오디오 스트림을 확인하고 있습니다.",
                        &record.file_name,
                    )?;
                    self.register_audio_bindings(request_id, vec![binding], "browser_download")
                });
                match bound {
                    Ok(mut outputs) => {
                        if let Some(Value::Object(output)) = outputs.pop() {
                            for key in ["audioRef", "durationMs", "codec", "channels", "sampleRate"]
                            {
                                if let Some(field) = output.get(key) {
                                    value[key] = field.clone();
                                }
                            }
                        }
                        value["audioNote"] = json!("Bound to this request: pass audioRef to audio_ffmpeg or map_sound_import. browser_save keeps the file in the project.");
                    }
                    Err(error) => value["audioError"] = json!(error),
                }
            }
            DownloadKind::Image { mime } => match downloads::image_envelope(&bytes, mime) {
                Some(image) => value["image"] = image,
                None => {
                    value["imageNote"] = json!(
                        "The image is not shown (BMP, or over 5 MiB). browser_save keeps it in the project."
                    )
                }
            },
            DownloadKind::Other { .. } => {}
        }
        Ok(value)
    }

    /// `browser_save`: copy one completed download of this session into the
    /// project. Like `fs_write` it needs no write registration (the path
    /// policy keeps it away from canonical authoring files); the path is
    /// claimed before the write so this request's turn commit takes it.
    fn browser_save(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        use crate::browser::downloads::{self, DownloadState};
        let _execution = self.execution_lock.lock();
        if self.current_request_id().as_deref() != Some(request_id) {
            return Err("stale provider run cannot execute tools".to_string());
        }
        let download_id = str_arg(args, "downloadId")?;
        let requested = str_arg(args, "path")?;
        let overwrite = args
            .get("overwrite")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let record = self.download_store()?.get(&self.session_id, download_id)?;
        match record.state {
            DownloadState::Completed => {}
            DownloadState::InProgress => {
                return Err(format!(
                    "다운로드 {} 를 아직 받는 중입니다. browser_download {{tabId: \"{}\"}} 로 끝날 때까지 기다린 뒤 저장하세요.",
                    record.download_id, record.tab_id
                ))
            }
            DownloadState::Failed => {
                return Err(format!(
                    "실패한 다운로드는 저장할 수 없습니다: {}",
                    record.error.as_deref().unwrap_or("알 수 없는 오류")
                ))
            }
        }
        let bytes = std::fs::read(&record.path).map_err(|_| {
            "받은 파일이 더 이상 없습니다(받은 파일은 하루 뒤 정리됩니다). browser_download 로 다시 받으세요."
                .to_string()
        })?;
        if format!("{:x}", Sha256::digest(&bytes)) != record.sha256 {
            return Err(
                "받은 파일이 받은 뒤에 바뀌었습니다. browser_download 로 다시 받으세요."
                    .to_string(),
            );
        }
        let root = self.services.native().project_root()?;
        let root = std::fs::canonicalize(&root)
            .map_err(|error| format!("프로젝트 루트를 확인하지 못했습니다: {error}"))?;
        let (relative, path) = downloads::save_target(&root, requested, &bytes, overwrite)?;
        self.claim_project_paths(request_id, vec![relative.clone()]);
        let created = !path.exists();
        crate::memory::write_atomic_bytes(&path, &bytes)
            .map_err(|error| format!("'{relative}' 을(를) 쓰지 못했습니다: {error}"))?;
        Ok(json!({
            "ok": true,
            "downloadId": record.download_id,
            "path": relative,
            "created": created,
            "bytes": bytes.len(),
            "sha256": record.sha256,
        }))
    }

    fn admit_browser_call(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        tool: &str,
        args: &Value,
    ) -> Result<crate::browser::BrowserCall, String> {
        if !tools::is_browser_tool(tool) {
            return Err(format!("`{tool}` is not a browser tool"));
        }
        if let Some(refusal) = self.pending_ask_refusal() {
            return Err(refusal);
        }
        // Never the execution lock here: a long synchronous tool (build_run)
        // holds it, and this runs on an async worker. The run scope (request
        // and cancellation generation) is checked instead, and the request
        // state below admits the call only for this same request.
        if !self.matches_run_scope(identity) {
            return Err("stale provider run cannot execute tools".to_string());
        }
        if self.kind != crate::session::SessionKind::Eps {
            return Err(format!("`{tool}` is available on EPS sessions only"));
        }
        if let Some(refusal) = self.hidden_tool_refusal(tool) {
            return Err(refusal);
        }
        tools::tool_spec(tool).ok_or_else(|| format!("Unknown tool `{tool}`."))?;
        {
            let mut state = self.request_state.lock();
            let state = state
                .as_mut()
                .filter(|state| state.request_id == identity.request_id)
                .ok_or_else(|| format!("request state for {} is missing", identity.request_id))?;
            tools::admit_tool_call(state, tool, args).map_err(|error| error.to_string())?;
        }
        let project_id = self
            .current_project_id()
            .ok_or_else(|| "현재 에이전트 프로젝트가 열려 있지 않습니다.".to_string())?;
        Ok(crate::browser::BrowserCall {
            session_id: self.session_id.clone(),
            project_id,
            tool: tool.to_string(),
            args: args.clone(),
            confirm: None,
        })
    }

    /// Run one MapVault tool for foreground run `identity`. Admission is the
    /// browser tools' (request scope, pending ask, main EPS session only,
    /// schema and budgets); the requests are awaited on the async runtime.
    /// The key is read here and never leaves this call: every result and
    /// error is scrubbed of it.
    pub(crate) async fn mapvault_for_run(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        if self.session_id != identity.session_id || self.kind != identity.session_kind {
            return Err("stale provider run cannot execute tools".to_string());
        }
        self.admit_mapvault_call(identity, tool, args)?;
        let deadline = std::time::Instant::now() + MAPVAULT_CALL_BOUND;
        let key = (self.services.mapvault_key)()
            .map_err(|_| {
                "The MapVault API key could not be read from the OS credential store. Ask the user to check Settings → MapVault.".to_string()
            })?
            .filter(|key| !key.trim().is_empty())
            .ok_or_else(|| MAPVAULT_KEY_MISSING.to_string())?;
        let config = self
            .services
            .dirs
            .load_config()
            .map_err(|error| format!("the app settings could not be read: {error}"))?;
        let origin = crate::mapvault::normalize_address(&config.mapvault.address).ok_or_else(|| {
            "The MapVault site address in Settings → MapVault is not valid. Ask the user to correct it there.".to_string()
        })?;
        let outcome = if tool == tools::MAPVAULT_REQUEST_TOOL {
            self.mapvault_request(
                identity,
                &origin,
                &key,
                args,
                deadline,
                config.mapvault.auto_approve,
            )
            .await
        } else {
            self.mapvault_sdk_install(identity, &origin, &key, args, deadline)
                .await
        };
        match outcome {
            Ok(mut value) => {
                crate::mapvault::redact_value(&mut value, &key);
                Ok(value)
            }
            Err(error) => Err(crate::mapvault::redact(&error, &key)),
        }
    }

    /// Remove the stored MapVault key, when one is set, from a tool outcome.
    fn redact_mapvault_key(&self, outcome: &mut Result<Value, String>) {
        let Ok(Some(key)) = (self.services.mapvault_key)() else {
            return;
        };
        if key.is_empty() {
            return;
        }
        match outcome {
            Ok(value) => crate::mapvault::redact_value(value, &key),
            Err(error) => *error = crate::mapvault::redact(error, &key),
        }
    }

    fn admit_mapvault_call(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        tool: &str,
        args: &Value,
    ) -> Result<(), String> {
        if !tools::is_mapvault_tool(tool) {
            return Err(format!("`{tool}` is not a MapVault tool"));
        }
        if let Some(refusal) = self.pending_ask_refusal() {
            return Err(refusal);
        }
        if !self.matches_run_scope(identity) {
            return Err("stale provider run cannot execute tools".to_string());
        }
        if self.kind != crate::session::SessionKind::Eps {
            return Err(format!("`{tool}` is available on EPS sessions only"));
        }
        if let Some(refusal) = self.hidden_tool_refusal(tool) {
            return Err(refusal);
        }
        let mut state = self.request_state.lock();
        let state = state
            .as_mut()
            .filter(|state| state.request_id == identity.request_id)
            .ok_or_else(|| format!("request state for {} is missing", identity.request_id))?;
        tools::admit_tool_call(state, tool, args).map_err(|error| error.to_string())
    }

    /// `mapvault_request`: classify, ask when the route needs it, send.
    async fn mapvault_request(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        origin: &str,
        key: &str,
        args: &Value,
        deadline: std::time::Instant,
        auto_approve: bool,
    ) -> Result<Value, String> {
        use crate::mapvault::{Gate, Payload};
        let method = str_arg(args, "method")?.to_string();
        let path = crate::mapvault::parse_api_path(str_arg(args, "path")?)?;
        let body_text = args.get("body").and_then(Value::as_str);
        let body = body_text
            .map(|text| {
                serde_json::from_str::<Value>(text).map_err(|error| {
                    format!("`body` must be the JSON request body as text, e.g. {{\"status\":\"active\"}}: {error}")
                })
            })
            .transpose()?;
        let file = args.get("file").and_then(Value::as_str);
        if method == "GET" && (body.is_some() || file.is_some()) {
            return Err("a GET request takes no `body` or `file`".to_string());
        }
        let gate = crate::mapvault::classify(&method, &path, body.as_ref());
        if gate == Gate::Sdk {
            return Err(MAPVAULT_SDK_REFUSED.to_string());
        }
        let mut url = crate::mapvault::api_url(origin, &path)?;
        let (payload, upload) = match (file, crate::mapvault::is_upload_route(&method, &path)) {
            (Some(_), false) => {
                return Err(
                    "`file` is only for POST /maps/<slug>/versions/<id>/file (the map-file upload)"
                        .to_string(),
                )
            }
            (None, true) => {
                return Err("the map-file upload sends a built map: pass `file` with the project's output map path".to_string())
            }
            (Some(file), true) => {
                if body.is_some() || path.query.is_some() {
                    return Err("an upload takes only `file`; its filename and sha256 are added for you".to_string());
                }
                let (runtime, request_id, file) =
                    (self.clone(), identity.request_id.clone(), file.to_string());
                // Refused before it is hashed when the call cannot send it.
                let room = deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .saturating_sub(MAPVAULT_MIN_CARD_WAIT);
                let max_len = crate::mapvault::practical_upload_limit(room, Duration::ZERO);
                let upload = tokio::task::spawn_blocking(move || {
                    runtime.mapvault_upload_file(&request_id, &file, max_len)
                })
                .await
                .map_err(|error| format!("the map file could not be checked: {error}"))??;
                url.query_pairs_mut()
                    .append_pair("filename", &upload.name)
                    .append_pair("sha256", &upload.sha256);
                (
                    Payload::File {
                        path: upload.absolute.clone(),
                        len: upload.len,
                    },
                    Some(upload),
                )
            }
            (None, false) => (
                body_text.map_or(Payload::None, |text| Payload::Json(text.as_bytes().to_vec())),
                None,
            ),
        };
        let request_line = format!("{method} {}{}", crate::mapvault::API_BASE, path.path);
        // An upload keeps enough of the call for its bytes; the card waits
        // only for what is left.
        let send_need = upload.as_ref().map_or(MAPVAULT_MIN_SEND, |upload| {
            crate::mapvault::upload_send_time(upload.len)
        });
        if upload.is_some()
            && deadline
                .saturating_duration_since(std::time::Instant::now())
                .saturating_sub(send_need)
                < MAPVAULT_MIN_CARD_WAIT
        {
            return Err(mapvault_upload_too_large(
                upload.as_ref().map_or(0, |upload| upload.len),
            ));
        }
        // Settings → MapVault can send these without the card.
        let auto_approved = auto_approve && matches!(gate, Gate::Confirm(_));
        // The card slot stays held until the allowed request was sent.
        let _shown = match gate {
            Gate::Confirm(_) if auto_approved => None,
            Gate::Confirm(action) => {
                self.mapvault_confirm(
                    identity,
                    origin,
                    &method,
                    &path,
                    action,
                    body_text,
                    upload.as_ref(),
                    deadline,
                    send_need,
                )
                .await?
            }
            _ => None,
        };
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left < send_need.min(MAPVAULT_MIN_SEND) || (upload.is_some() && left < send_need) {
            return Err(format!(
                "Not enough time was left in this tool call to send `{request_line}`; nothing was sent. Call it again (an approval is asked again)."
            ));
        }
        let changes = method != "GET";
        // A change dropped mid-send (the turn stopped) may still have been
        // applied: the next turn is told so.
        let mut in_flight = changes.then(|| MapvaultInFlight {
            runtime: self.clone(),
            request_line: request_line.clone(),
            settled: false,
        });
        let reply =
            crate::mapvault::send(url, key, &method, payload, left, MAPVAULT_ANSWER_MAX).await;
        if let Some(guard) = in_flight.as_mut() {
            guard.settled = true;
        }
        let reply = reply.map_err(|error| mapvault_send_error(&error, origin, changes))?;
        let mut answer = mapvault_answer(&request_line, reply);
        if auto_approved {
            // Sent without a card: the user turned confirmation off.
            answer["autoApproved"] = json!(true);
        }
        Ok(answer)
    }

    /// The project's output map, checked for an upload: built successfully
    /// for the current revision, inside the project, a .scx/.scm within the
    /// site's size limit, with its SHA-256.
    fn mapvault_upload_file(
        &self,
        request_id: &str,
        file: &str,
        max_len: u64,
    ) -> Result<MapUpload, String> {
        let (relative, absolute, name) = self.mapvault_upload_target(request_id, file)?;
        // Hashed outside the execution lock: a large map takes a while.
        let mut reader = std::fs::File::open(&absolute)
            .map_err(|error| format!("'{relative}' could not be opened: {error}"))?;
        let len = reader
            .metadata()
            .map_err(|error| format!("'{relative}' could not be read: {error}"))?
            .len();
        if len == 0 || len > crate::mapvault::MAX_MAP_UPLOAD {
            return Err(format!(
                "'{relative}' is {len} bytes; MapVault takes map files of 1 byte to 300 MB"
            ));
        }
        if len > max_len {
            return Err(mapvault_upload_too_large(len));
        }
        let mut hasher = Sha256::new();
        std::io::copy(&mut reader, &mut hasher)
            .map_err(|error| format!("'{relative}' could not be read: {error}"))?;
        Ok(MapUpload {
            relative,
            absolute,
            name,
            len,
            sha256: format!("{:x}", hasher.finalize()),
        })
    }

    /// Under the execution lock: the request is current, its last build is
    /// fresh, and `file` is the project's output map (.scx/.scm).
    fn mapvault_upload_target(
        &self,
        request_id: &str,
        file: &str,
    ) -> Result<(String, PathBuf, String), String> {
        let _execution = self.execution_lock.lock();
        if self.current_request_id().as_deref() != Some(request_id) {
            return Err("stale provider run cannot execute tools".to_string());
        }
        let project = self.services.native().open()?;
        let revision = project.revision()?;
        let fresh = self
            .last_build_result
            .lock()
            .as_ref()
            .and_then(|value| value.get("buildProgress"))
            .is_some_and(|progress| {
                progress.get("inputRevision").and_then(Value::as_str) == Some(revision.as_str())
                    && progress.get("success") == Some(&Value::Bool(true))
            });
        if !fresh {
            return Err("Upload a map only after build_run succeeded for the current revision in this session: run build_run first, then upload its output map.".to_string());
        }
        let (relative, absolute) = crate::fs_tools::resolve(project.root(), file)?;
        let output = project
            .output_map_path()
            .ok()
            .and_then(|path| std::fs::canonicalize(path).ok());
        if output.as_deref() != Some(absolute.as_path()) {
            return Err(format!(
                "`file` must be the project's output map ({}), the map build_run writes; '{relative}' is not it.",
                project.manifest().output_map
            ));
        }
        let name = absolute
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let lower = name.to_ascii_lowercase();
        if !(lower.ends_with(".scx") || lower.ends_with(".scm")) {
            return Err(format!("'{relative}' is not a .scx or .scm map file"));
        }
        Ok((relative, absolute, name))
    }

    /// The MapVault 확인 card for one request: what it does, on which map,
    /// version or player, whether it can be undone, and the exact request.
    /// Only 허용 lets it through; the slot it returns keeps the next card
    /// waiting until the request was sent.
    #[allow(clippy::too_many_arguments)]
    async fn mapvault_confirm(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        origin: &str,
        method: &str,
        path: &crate::mapvault::ApiPath,
        action: crate::mapvault::Action,
        body: Option<&str>,
        upload: Option<&MapUpload>,
        deadline: std::time::Instant,
        send_need: Duration,
    ) -> Result<Option<ConfirmSlot>, String> {
        use crate::browser::ConfirmAnswer;
        use crate::mapvault::Action;
        let request_line = format!("{method} {}{}", crate::mapvault::API_BASE, path.path);
        let params = crate::mapvault::route_params(method, path);
        let param = |name: &str| {
            params
                .iter()
                .find(|(found, _)| *found == name)
                .map(|(_, value)| visible_text(value))
        };
        let target = match (param("slug"), param("id"), param("uid")) {
            (Some(map), Some(version), _) => crate::tr!(
                "tool.confirm.mapvault_target_version",
                map = map,
                version = version
            ),
            (Some(map), None, Some(player)) => crate::tr!(
                "tool.confirm.mapvault_target_player",
                map = map,
                player = player
            ),
            (Some(map), None, None) => crate::tr!("tool.confirm.mapvault_target_map", map = map),
            _ => crate::tr!(
                "tool.confirm.mapvault_target_request",
                request = visible_text(&request_line)
            ),
        };
        let what = match action {
            Action::MapEdit => crate::tr!("tool.confirm.mapvault_action_map_edit"),
            Action::VersionDelete => crate::tr!("tool.confirm.mapvault_action_version_delete"),
            Action::Release => crate::tr!("tool.confirm.mapvault_action_release"),
            Action::Block => crate::tr!("tool.confirm.mapvault_action_block"),
            Action::StatusChange => crate::tr!("tool.confirm.mapvault_action_status_change"),
            Action::FileLink => crate::tr!("tool.confirm.mapvault_action_file_link"),
            Action::FileUpload => crate::tr!("tool.confirm.mapvault_action_file_upload"),
            Action::FileUnlink => crate::tr!("tool.confirm.mapvault_action_file_unlink"),
            Action::PlayerEdit => crate::tr!("tool.confirm.mapvault_action_player_edit"),
            Action::PlayerReset => crate::tr!("tool.confirm.mapvault_action_player_reset"),
            Action::PlayerBlock => crate::tr!("tool.confirm.mapvault_action_player_block"),
            Action::PlayerUnblock => crate::tr!("tool.confirm.mapvault_action_player_unblock"),
            Action::DataImport { overwrite: false } => {
                crate::tr!("tool.confirm.mapvault_action_data_import")
            }
            Action::DataImport { overwrite: true } => {
                crate::tr!("tool.confirm.mapvault_action_data_import_overwrite")
            }
            Action::WaitingDelete => crate::tr!("tool.confirm.mapvault_action_waiting_delete"),
            Action::Unknown => crate::tr!("tool.confirm.mapvault_action_unknown"),
        };
        let reason = match action {
            Action::MapEdit => Some(crate::tr!("tool.confirm.mapvault_final_map_edit")),
            Action::Release => Some(crate::tr!("tool.confirm.mapvault_final_release")),
            Action::FileUpload => Some(crate::tr!("tool.confirm.mapvault_final_file_upload")),
            Action::PlayerReset => Some(crate::tr!("tool.confirm.mapvault_final_player_reset")),
            Action::VersionDelete => Some(crate::tr!("tool.confirm.mapvault_final_version_delete")),
            Action::DataImport { overwrite: true } => {
                Some(crate::tr!("tool.confirm.mapvault_final_data_import"))
            }
            _ => None,
        };
        debug_assert_eq!(reason.is_some(), action.irreversible());
        let warning = reason.map_or_else(String::new, |reason| {
            crate::tr!("tool.confirm.mapvault_irreversible", reason = reason)
        });
        let question = crate::tr!(
            "tool.confirm.mapvault_question",
            site = origin,
            action = what,
            target = target,
            warning = warning
        );
        let mut preview = visible_text(&match &path.query {
            Some(query) => format!("{request_line}?{query}"),
            None => request_line.clone(),
        });
        if let Some(upload) = upload {
            preview.push('\n');
            preview.push_str(&crate::tr!(
                "tool.confirm.mapvault_preview_file",
                path = visible_text(&upload.relative),
                bytes = upload.len,
                sha256 = upload.sha256.as_str()
            ));
        }
        if let Some(body) = body {
            if let Some(summary) = mapvault_body_summary(action, body) {
                preview.push('\n');
                preview.push_str(&summary);
            }
            preview.push('\n');
            preview.push_str(&mapvault_body_preview(body));
        }
        if preview.len() > ASK_PREVIEW_MAX {
            let mut end = ASK_PREVIEW_MAX - '…'.len_utf8();
            while !preview.is_char_boundary(end) {
                end -= 1;
            }
            preview.truncate(end);
            preview.push('…');
        }
        let wait = crate::browser::CONFIRM_WAIT.min(
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .saturating_sub(send_need),
        );
        let (answer, shown) = self
            .confirm_with_user(
                identity,
                UserConfirmation {
                    kind: crate::ipc::AskKind::MapvaultConfirm,
                    question_id: MAPVAULT_CONFIRM_QUESTION_ID,
                    header: crate::tr!("tool.confirm.mapvault_header"),
                    allow_description: crate::tr!("tool.confirm.mapvault_allow"),
                    deny_description: crate::tr!("tool.confirm.mapvault_deny"),
                    preview: Some(preview),
                },
                question,
                wait,
            )
            .await?;
        match answer {
            ConfirmAnswer::Allowed => Ok(shown),
            ConfirmAnswer::Denied => Err(format!(
                "The user did not allow `{request_line}` (or did not answer in time). Nothing was sent. Do not send it again unless the user asks for it again."
            )),
            ConfirmAnswer::Unasked => Err(format!(
                "`{request_line}` was not sent: the user could not be asked (another question or confirmation was waiting, or this session cannot ask). This is not the user's refusal; try again after that question ends."
            )),
        }
    }

    /// `mapvault_sdk_install`: read the version, download its SDK and plugin
    /// text, write `src/mapvault.eps` through the source writer and return a
    /// summary without the file's content.
    async fn mapvault_sdk_install(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        origin: &str,
        key: &str,
        args: &Value,
        deadline: std::time::Instant,
    ) -> Result<Value, String> {
        let map = str_arg(args, "map")?;
        if map.is_empty()
            || map.len() > 64
            || !map
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(
                "`map` is the map's slug (lowercase letters, digits and -) as GET /maps lists it"
                    .to_string(),
            );
        }
        let version = args
            .get("version")
            .and_then(Value::as_u64)
            .filter(|version| *version >= 1)
            .ok_or_else(|| {
                "`version` is the version id (a positive integer) as GET /maps/<slug> lists it"
                    .to_string()
            })?;
        let base = format!("/maps/{map}/versions/{version}");
        let info = self
            .mapvault_get(origin, key, &base, 64 * 1024, deadline)
            .await?;
        let info: Value = serde_json::from_slice(&info)
            .map_err(|_| format!("GET {base} did not answer with JSON; nothing was written"))?;
        let sdk = self
            .mapvault_get(
                origin,
                key,
                &format!("{base}/sdk/mapvault.eps"),
                crate::native_project::MAX_TEXT_BYTES,
                deadline,
            )
            .await?;
        let sdk =
            zeroize::Zeroizing::new(String::from_utf8(sdk).map_err(|_| {
                "the SDK download was not UTF-8 text; nothing was written".to_string()
            })?);
        if !crate::mapvault::is_sdk_source(&sdk, version) {
            return Err(format!(
                "the SDK download was not the MapVault SDK of version {version}; nothing was written"
            ));
        }
        let edd = self
            .mapvault_get(
                origin,
                key,
                &format!("{base}/sdk/msqc.edd"),
                16 * 1024,
                deadline,
            )
            .await?;
        let plugin = std::str::from_utf8(&edd)
            .ok()
            .and_then(crate::mapvault::plugin_text)
            .ok_or_else(|| {
                "the plugin text (msqc.edd) was not the generated [eudTurbo]/[MSQC] snippet; nothing was written".to_string()
            })?;
        let (usage, fields) = crate::mapvault::sdk_header(&sdk);
        let (runtime, run, code) = (self.clone(), identity.clone(), sdk.clone());
        let created = tokio::task::spawn_blocking(move || runtime.mapvault_write_sdk(&run, &code))
            .await
            .map_err(|error| {
                format!(
                    "{} was not written: {error}",
                    crate::mapvault::SDK_SOURCE_PATH
                )
            })??;
        let pick = |name: &str| info.get(name).cloned().unwrap_or(Value::Null);
        Ok(json!({
            "ok": true,
            "path": crate::mapvault::SDK_SOURCE_PATH,
            "created": created,
            "map": map,
            "version": {
                "id": version,
                "label": pick("label"),
                "status": pick("status"),
                "screenLang": pick("screenLang"),
                "stream": pick("stream"),
                "cameraLocation": pick("cameraLocation"),
                "stats": pick("stats"),
                "file": pick("file"),
            },
            "usage": usage,
            "fields": fields,
            "plugin": plugin,
            "pluginNote": "The map needs these sections before its main plugin entry (the main .eps). Add them with the plugin tools when missing; when they exist, make them equal to this text (the [MSQC] channel lines follow the version's stream setting).",
            "note": "src/mapvault.eps is generated and holds this version's secret key: never read, print or edit it; reinstall after a schema or version-setting change. Run build_run next.",
        }))
    }

    /// One GET of the SDK install, its answer bounded by `max`; any status
    /// but 200 (or a longer answer) is an error naming the site's reason.
    async fn mapvault_get(
        &self,
        origin: &str,
        key: &str,
        path: &str,
        max: usize,
        deadline: std::time::Instant,
    ) -> Result<Vec<u8>, String> {
        let url = crate::mapvault::api_url(origin, &crate::mapvault::parse_api_path(path)?)?;
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left < Duration::from_secs(1) {
            return Err(
                "No time was left in this tool call; nothing was written. Call it again."
                    .to_string(),
            );
        }
        let reply =
            crate::mapvault::send(url, key, "GET", crate::mapvault::Payload::None, left, max)
                .await
                .map_err(|error| mapvault_send_error(&error, origin, false))?;
        if reply.status != 200 {
            let reason = serde_json::from_slice::<Value>(&reply.body)
                .ok()
                .and_then(|value| {
                    value
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_default();
            let reason: String = reason.chars().take(300).collect();
            return Err(format!(
                "GET {}{path} answered {} {reason}; nothing was written",
                crate::mapvault::API_BASE,
                reply.status
            ));
        }
        if reply.truncated {
            return Err(format!(
                "GET {}{path} answered more than {max} bytes; nothing was written",
                crate::mapvault::API_BASE
            ));
        }
        Ok(reply.body)
    }

    /// Write `code` as `src/mapvault.eps` through the ordinary source writer
    /// (`file_create`, or `file_write` over an existing file) of run
    /// `identity`, so it is journaled, claimed and committed like any edit.
    /// Returns whether the file was created.
    fn mapvault_write_sdk(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        code: &str,
    ) -> Result<bool, String> {
        let path = crate::mapvault::SDK_SOURCE_PATH;
        let exists = self
            .services
            .native()
            .project_root()?
            .join("src")
            .join("mapvault.eps")
            .exists();
        let (tool, args) = if exists {
            ("file_write", json!({"path": path, "code": code}))
        } else {
            (
                "file_create",
                json!({"path": path, "ftype": "CUIEps", "code": code}),
            )
        };
        self.execute_for_run(identity, tool, &args)
            .map_err(|error| format!("{path} was not written: {error}"))?;
        if self.services.native().read_source(path)? != code {
            return Err(format!(
                "{path} was merged with a change made to it elsewhere at the same time, so it is not a clean SDK. Run mapvault_sdk_install again."
            ));
        }
        Ok(!exists)
    }

    fn map_task_status(&self, args: &Value) -> Result<Value, String> {
        let task_id = str_arg(args, "taskId")?;
        self.team_tasks()
            .into_iter()
            .find(|task| task.id == task_id)
            .map(|task| task.to_tool_value())
            .ok_or_else(|| format!("map task '{task_id}' does not exist on this session"))
    }

    /// The task named by `taskId` when its candidate is ready for inspection,
    /// apply, or discard.
    fn ready_team_task(&self, args: &Value) -> Result<crate::team::TeamTask, String> {
        let task_id = str_arg(args, "taskId")?;
        let task = self
            .team_tasks()
            .into_iter()
            .find(|task| task.id == task_id)
            .ok_or_else(|| format!("map task '{task_id}' does not exist on this session"))?;
        if task.status != crate::team::TeamTaskStatus::CandidateReady {
            return Err(format!(
                "map task '{task_id}' is {}, not candidate_ready; only a ready candidate can be inspected, applied, or discarded",
                task.status.label()
            ));
        }
        if task.candidate.is_none() {
            return Err(format!("map task '{task_id}' has no candidate summary"));
        }
        Ok(task)
    }

    /// `map_task_diff` / `map_task_objects` / `map_task_render`: read the team
    /// session's live candidate for a ready task, refusing when the candidate
    /// no longer is the revision the task announced.
    fn map_task_candidate_read(&self, tool: &str, args: &Value) -> Result<Value, String> {
        let task = self.ready_team_task(args)?;
        let candidate = task.candidate.as_ref().expect("ready task has a candidate");
        let team = crate::session::SessionStore::new(&self.services.dirs)
            .load(&task.map_session_id)
            .map_err(|error| format!("the team Map session could not be loaded: {error}"))?;
        let project_id = team.meta.project;
        let candidates = self.services.map_candidates();
        let state = candidates.state(&project_id, &task.map_session_id)?;
        // Revision numbers never repeat within a session; the announced hash
        // legitimately changes when the session follows a changed source.
        if state.stale || state.current_revision != candidate.revision {
            return Err(format!(
                "map task '{}' candidate changed since it was announced (team session is at r{}{}); read map_task_status and request the task again if needed",
                task.id,
                state.current_revision,
                if state.stale { ", stale" } else { "" }
            ));
        }
        match tool {
            tools::MAP_TASK_DIFF_TOOL => {
                let revision = state
                    .revisions
                    .iter()
                    .find(|revision| revision.revision == state.current_revision);
                let properties = if revision.is_some_and(|revision| revision.diff.properties > 0) {
                    let map = candidates.current_map(&project_id, &task.map_session_id)?;
                    let chk = isom::chk_extract(&map).map_err(|error| error.to_string())?;
                    let digest = crate::chk::digest_chk(&chk);
                    Some(json!({"players": digest.players, "forces": digest.forces}))
                } else {
                    None
                };
                Ok(json!({
                    "taskId": task.id,
                    "candidateRevision": state.current_revision,
                    "sourceDiverged": state.source_diverged,
                    "summary": candidate.summary,
                    "diff": revision.map(|revision| &revision.diff),
                    "verification": revision.map(|revision| &revision.verification),
                    "properties": properties,
                }))
            }
            tools::MAP_TASK_OBJECTS_TOOL => {
                let layer = str_arg(args, "layer")?;
                let offset = usize_arg_default(args, "offset", 0)?;
                let limit = usize_arg_default(args, "limit", 100)?.min(500);
                let map = candidates.current_map(&project_id, &task.map_session_id)?;
                let page = map_objects_page(
                    &map,
                    candidates.starcraft_path()?.as_path(),
                    &state.revision_key,
                    &state.baseline.file_sha256,
                    layer,
                    offset,
                    limit,
                )?;
                candidates.annotate_object_page(&project_id, &task.map_session_id, page)
            }
            tools::MAP_TASK_RENDER_TOOL => {
                let map = candidates.current_map(&project_id, &task.map_session_id)?;
                render_map_tool(&map, &state, args, candidates.starcraft_path()?.as_path())
            }
            _ => Err(format!("`{tool}` is not a team candidate read")),
        }
    }

    /// `map_task_apply` / `map_task_discard` through the injected executor.
    /// Apply additionally requires that this request inspected the candidate.
    fn map_task_action(
        &self,
        request_id: &str,
        kind: TeamTaskActionKind,
        args: &Value,
    ) -> Result<Value, String> {
        let task = self.ready_team_task(args)?;
        if kind == TeamTaskActionKind::Apply {
            let inspected = self
                .request_state
                .lock()
                .as_ref()
                .filter(|state| state.request_id == request_id)
                .is_some_and(|state| state.candidate_inspected(&task.id));
            if !inspected {
                return Err(format!(
                    "evidence gate: inspect map task '{}' with map_task_diff, map_task_objects, or map_task_render in this request before map_task_apply",
                    task.id
                ));
            }
        }
        let executor =
            self.team_action_executor.lock().clone().ok_or_else(|| {
                "team map task actions are unavailable for this session".to_string()
            })?;
        let task = executor(TeamTaskAction {
            session_id: self.session_id.clone(),
            request_id: request_id.to_string(),
            task_id: task.id,
            kind,
        })
        .map_err(|error| {
            format!(
                "map_task_{}_failed: {error}",
                match kind {
                    TeamTaskActionKind::Apply => "apply",
                    TeamTaskActionKind::Discard => "discard",
                }
            )
        })?;
        Ok(task.to_tool_value())
    }

    /// This session's workers from durable session state.
    fn worker_record(&self, args: &Value) -> Result<crate::worker::WorkerRecord, String> {
        let worker_id = str_arg(args, "workerId")?;
        crate::session::SessionStore::new(&self.services.dirs)
            .load(&self.session_id)
            .map_err(|error| format!("this session could not be loaded: {error}"))?
            .workers
            .into_iter()
            .find(|worker| worker.id == worker_id)
            .ok_or_else(|| format!("worker '{worker_id}' does not exist on this session"))
    }

    /// `worker_start`: admit, then hand the goal to the injected executor,
    /// which persists the worker and queues its turn without waiting for it.
    fn worker_start(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        if self.kind != crate::session::SessionKind::Eps {
            return Err("worker_start is available on EPS sessions only".to_string());
        }
        if self.worker_parent().is_some() {
            return Err(
                "worker_depth: a background worker cannot start workers of its own".to_string(),
            );
        }
        let goal = str_arg(args, "goal")?.trim().to_string();
        let title = str_arg(args, "title")?.trim().to_string();
        let profile = args
            .get("profile")
            .map(|value| serde_json::from_value::<crate::worker::WorkerProfile>(value.clone()))
            .transpose()
            .map_err(|error| format!("invalid worker profile: {error}"))?
            .unwrap_or_default();
        if goal.is_empty() || title.is_empty() {
            return Err("worker_start requires a non-empty goal and title".to_string());
        }
        let record = crate::session::SessionStore::new(&self.services.dirs)
            .load(&self.session_id)
            .map_err(|error| format!("this session could not be loaded: {error}"))?;
        if record
            .autonomous_run
            .as_ref()
            .is_some_and(|run| !run.status.is_terminal())
        {
            return Err(
                "worker_autonomous: workers cannot be started during an autonomous run; do the work in this run instead"
                    .to_string(),
            );
        }
        let active = record
            .workers
            .iter()
            .filter(|worker| worker.status.is_active())
            .count();
        // A cheap early refusal; the executor re-checks atomically with the
        // insert, so parallel calls cannot exceed the limit.
        if active >= crate::worker::MAX_ACTIVE_WORKERS {
            return Err(crate::worker::limit_refusal(active));
        }
        let executor = self
            .worker_executor
            .lock()
            .clone()
            .ok_or_else(|| "worker_start is unavailable for this session".to_string())?;
        let worker = executor(WorkerAction::Start {
            parent_request_id: request_id.to_string(),
            goal,
            title,
            profile,
        })
        .map_err(|error| {
            if error.starts_with("worker_limit:") {
                error
            } else {
                format!("worker_start_failed: {error}")
            }
        })?;
        Ok(json!({
            "workerId": worker.id,
            "sessionId": worker.child_session_id,
            "status": worker.status.label(),
        }))
    }

    /// `worker_status`: the record plus each commit's detail, bounded like
    /// every other observation.
    fn worker_status(&self, args: &Value) -> Result<Value, String> {
        let worker = self.worker_record(args)?;
        let mut value = worker.to_tool_value();
        if !worker.commits.is_empty() {
            let root = self.project_root()?;
            let details = worker
                .commits
                .iter()
                .map(|sha| match crate::git::commit_detail(&root, sha) {
                    Ok(detail) => serde_json::to_value(detail)
                        .unwrap_or_else(|error| json!({"sha": sha, "error": error.to_string()})),
                    Err(error) => json!({"sha": sha, "error": error}),
                })
                .collect::<Vec<_>>();
            value["commitDetails"] = Value::Array(details);
        }
        Ok(bound_worker_status(value))
    }

    /// `worker_cancel` through the injected executor.
    fn worker_cancel(&self, args: &Value) -> Result<Value, String> {
        let worker = self.worker_record(args)?;
        if !worker.status.is_active() {
            return Err(format!(
                "worker '{}' is already {}; only a queued or running worker can be cancelled",
                worker.id,
                worker.status.label()
            ));
        }
        let executor = self
            .worker_executor
            .lock()
            .clone()
            .ok_or_else(|| "worker_cancel is unavailable for this session".to_string())?;
        let worker = executor(WorkerAction::Cancel {
            worker_id: worker.id,
        })
        .map_err(|error| format!("worker_cancel_failed: {error}"))?;
        Ok(worker.to_tool_value())
    }

    /// `worker_revert`: revert the worker's commits newest first inside the
    /// project's git transaction, the one every turn commit takes.
    fn worker_revert(&self, args: &Value) -> Result<Value, String> {
        let worker = self.worker_record(args)?;
        if worker.status.is_active() {
            return Err(format!(
                "worker '{}' is still {}; cancel it with worker_cancel before reverting it",
                worker.id,
                worker.status.label()
            ));
        }
        if worker.commits.is_empty() {
            return Err(format!(
                "worker '{}' made no commits; there is nothing to revert",
                worker.id
            ));
        }
        let root = self.project_root()?;
        let scope = self
            .git_scope()
            .or_else(|| self.current_git_key())
            .ok_or_else(|| "no agent project is open".to_string())?;
        if !worker.reverted.is_empty() {
            return Err(format!(
                "worker_already_reverted: worker '{}' was already reverted ({} of its commits); revert anything left with a new change instead of worker_revert",
                worker.id,
                worker.reverted.len()
            ));
        }
        let sessions = crate::session::SessionStore::new(&self.services.dirs);
        let outcome = self.services.writes.transaction(&scope, || {
            let outcome = crate::worker::revert_commits(&root, &worker.commits);
            // The instruction files the reverts changed are settled, so no
            // running turn's sweep puts its baseline back over them.
            let revert_shas = outcome
                .reverted
                .iter()
                .map(|(_, record)| record.sha.clone())
                .collect::<Vec<_>>();
            crate::instruction_guard::settle_commits(
                &root,
                &self.services.writes,
                &scope,
                &revert_shas,
            );
            // Recorded inside the transaction: a second worker_revert racing
            // this one sees the reverted commits and refuses.
            let reverted = outcome
                .reverted
                .iter()
                .map(|(original, _)| original.clone())
                .collect::<Vec<_>>();
            if !reverted.is_empty() {
                if let Err(error) = sessions.update_worker(&self.session_id, &worker.id, |record| {
                    record.reverted = reverted;
                    true
                }) {
                    eprintln!(
                        "eud-agent: worker {} revert could not be recorded: {error}",
                        worker.id
                    );
                }
            }
            outcome
        })?;
        let reverted = outcome
            .reverted
            .iter()
            .map(|(original, record)| {
                json!({"reverts": original, "sha": record.sha, "subject": record.subject, "files": record.files})
            })
            .collect::<Vec<_>>();
        match outcome.error {
            Some(error) if reverted.is_empty() => Err(error),
            Some(error) => Ok(json!({
                "workerId": worker.id,
                "reverted": reverted,
                "stopped": error,
            })),
            None => Ok(json!({
                "workerId": worker.id,
                "reverted": reverted,
            })),
        }
    }

    async fn ask_scoped(
        &self,
        expected_request_id: &str,
        expected_generation: Option<u64>,
        args: &Value,
    ) -> Result<Value, String> {
        let input: AskToolInput = serde_json::from_value(args.clone())
            .map_err(|error| format!("invalid ask arguments: {error}"))?;
        if input
            .questions
            .iter()
            .any(|question| question.preview.is_some())
        {
            // Only the app's own confirmations show a preview.
            return Err("ask questions take no `preview`".to_string());
        }
        validate_ask_questions(&input.questions)?;
        let question_ids = input
            .questions
            .iter()
            .map(|question| question.id.clone())
            .collect::<Vec<_>>();
        match self
            .ask_wait(
                expected_request_id,
                expected_generation,
                input.questions,
                None,
                crate::ipc::AskKind::Question,
            )
            .await?
        {
            AskWaitOutcome::Answered(answers) => Ok(json!({ "answers": answers })),
            AskWaitOutcome::Expired { wait_seconds } => Ok(json!({
                "status": "unanswered",
                "questionIds": question_ids,
                "waitedSeconds": wait_seconds,
            })),
        }
    }

    /// Ask the user to allow one browser action on behalf of run `identity`
    /// (a sensitive click, a held form submission): a one-question ask card
    /// with 허용/거부, waiting at most `confirmation.wait`
    /// ([`Self::confirm_with_user`]).
    pub(crate) async fn confirm_browser_action(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        confirmation: crate::browser::BrowserConfirmation,
    ) -> Result<crate::browser::ConfirmAnswer, String> {
        self.confirm_with_user(
            identity,
            UserConfirmation {
                kind: crate::ipc::AskKind::BrowserConfirm,
                question_id: BROWSER_CONFIRM_QUESTION_ID,
                header: crate::tr!("tool.confirm.browser_header"),
                allow_description: crate::tr!("tool.confirm.browser_allow"),
                deny_description: crate::tr!("tool.confirm.browser_deny"),
                preview: None,
            },
            confirmation.question,
            confirmation.wait,
        )
        .await
        .map(|(answer, _shown)| answer)
    }

    /// Whether `tool` with `args` is a write to an agent-instruction file
    /// that this session may make only after the user allowed it: an
    /// `fs_write`/`fs_edit` of the main EPS session to a path the write
    /// boundary otherwise lets through. Map sessions and workers are refused
    /// outright by [`Self::execute_scoped`], and provider permission settings
    /// keep their own refusal.
    pub(crate) fn instruction_write_needs_confirmation(&self, tool: &str, args: &Value) -> bool {
        matches!(tool, tools::FS_WRITE_TOOL | tools::FS_EDIT_TOOL)
            && self.kind == crate::session::SessionKind::Eps
            && self.worker_parent().is_none()
            && self.project_root().ok().is_some_and(|root| {
                crate::fs_tools::instruction_write_target(&root, args)
                    .is_some_and(|(_, allowed)| allowed)
            })
    }

    /// Before an `fs_write`/`fs_edit` of an agent-instruction file in the
    /// main EPS session: a 지시 파일 수정 확인 card showing what would be
    /// written. 허용 lets exactly that call (this request, tool, path and
    /// arguments) through [`Self::execute_scoped`] once; 거부 or no answer
    /// refuses it, and a card that could not be shown says so instead of
    /// naming a refusal the user never gave.
    ///
    /// An allowed write returns the session's confirmation slot: the caller
    /// holds it until the write ran, so no other card comes up between the
    /// user's 허용 and the write it allowed.
    pub(crate) async fn confirm_instruction_write(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        tool: &str,
        args: &Value,
    ) -> Result<Option<ConfirmSlot>, String> {
        use crate::browser::ConfirmAnswer;
        let root = self.project_root()?;
        let Some((relative, true)) = crate::fs_tools::instruction_write_target(&root, args) else {
            // Not (or no longer) such a write: the tool decides it itself.
            return Ok(None);
        };
        let action = if tool == tools::FS_EDIT_TOOL {
            crate::tr!("tool.confirm.action_edit")
        } else if root
            .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR))
            .exists()
        {
            crate::tr!("tool.confirm.action_overwrite")
        } else {
            crate::tr!("tool.confirm.action_create")
        };
        let question = crate::tr!(
            "tool.confirm.instruction_question",
            action = action,
            path = visible_text(&relative)
        );
        let answer = self
            .confirm_with_user(
                identity,
                UserConfirmation {
                    kind: crate::ipc::AskKind::InstructionWrite,
                    question_id: INSTRUCTION_WRITE_QUESTION_ID,
                    header: crate::tr!("tool.confirm.instruction_header"),
                    allow_description: crate::tr!("tool.confirm.instruction_allow"),
                    deny_description: crate::tr!("tool.confirm.instruction_deny"),
                    preview: Some(instruction_write_preview(tool, args)),
                },
                question,
                INSTRUCTION_WRITE_WAIT,
            )
            .await?;
        match answer {
            (ConfirmAnswer::Allowed, shown) => {
                *self.instruction_write_approval.lock() = Some(InstructionWriteApproval {
                    request_id: identity.request_id.clone(),
                    tool: tool.to_string(),
                    path: relative,
                    args_sha256: tool_args_sha256(args),
                });
                Ok(shown)
            }
            (ConfirmAnswer::Denied, _) => Err(format!(
                "사용자가 에이전트 지시 파일 '{relative}' 쓰기를 허용하지 않았습니다(또는 시간 안에 답하지 않았습니다). 파일은 바뀌지 않았습니다; 같은 쓰기를 다시 시도하지 말고, 필요하면 사용자에게 직접 고쳐 달라고 요청하세요."
            )),
            (ConfirmAnswer::Unasked, _) => Err(format!(
                "에이전트 지시 파일 '{relative}' 쓰기를 사용자에게 확인받지 못해 쓰지 않았습니다(다른 확인이나 질문이 답을 기다리고 있었습니다). 사용자가 거부한 것이 아닙니다; 그 질문이 끝난 뒤 다시 시도하세요."
            )),
        }
    }

    /// Whether `tool` with exactly `args` is the instruction write of
    /// `request_id` the user allowed and that has not run yet.
    fn instruction_write_allowed(&self, request_id: &str, tool: &str, args: &Value) -> bool {
        let Some(approval) = self.instruction_write_approval.lock().clone() else {
            return false;
        };
        approval.request_id == request_id
            && approval.tool == tool
            && approval.args_sha256 == tool_args_sha256(args)
            && self.project_root().ok().is_some_and(|root| {
                crate::fs_tools::instruction_write_target(&root, args)
                    .is_some_and(|(relative, _)| relative == approval.path)
            })
    }

    /// The note for the next foreground run about MapVault changes a stopped
    /// turn dropped while they were being sent, once.
    pub(crate) fn take_mapvault_note(&self) -> Option<String> {
        let lines = std::mem::take(&mut *self.mapvault_interrupted.lock());
        (!lines.is_empty()).then(|| {
            format!(
                "[mapvault requests interrupted]\nThe last turn stopped while these MapVault changes were being sent; each may or may not have been applied: {}. Check with a GET before sending any of them again.",
                lines.join(", ")
            )
        })
    }

    /// Forget an instruction write the user allowed once it ran (or could
    /// not run).
    pub(crate) fn clear_instruction_write_approval(&self) {
        self.instruction_write_approval.lock().take();
    }

    /// Ask the user to allow one action of run `identity` with a 허용/거부
    /// card, waiting at most `wait` in all. The session shows one such card
    /// at a time: a second waits until the shown one settles, within its own
    /// `wait`. Only 허용 allows; 거부, any other answer and a shown card that
    /// expires are [`crate::browser::ConfirmAnswer::Denied`]. A question
    /// that never reached the user (a worker session, which cannot ask; the
    /// wait spent queued; the model's own `ask` pending) is
    /// [`crate::browser::ConfirmAnswer::Unasked`], never the user's refusal.
    /// It runs inside the tool call that needs it, so the pending-ask
    /// admission refusal never meets it. A card that was shown comes back
    /// with the session's confirmation slot, which keeps the next card
    /// waiting for as long as the caller holds it.
    async fn confirm_with_user(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        card: UserConfirmation,
        question: String,
        wait: Duration,
    ) -> Result<(crate::browser::ConfirmAnswer, Option<ConfirmSlot>), String> {
        use crate::browser::ConfirmAnswer;
        if self.session_id != identity.session_id || self.kind != identity.session_kind {
            return Err("stale provider run cannot create an ask request".to_string());
        }
        if self.worker_parent().is_some() {
            return Ok((ConfirmAnswer::Unasked, None));
        }
        let (shown, wait) = match Arc::clone(&self.confirm_queue).try_lock_owned() {
            Ok(shown) => (shown, wait),
            // Another card is up: wait for it to settle, within this wait.
            Err(_) => {
                let queued_at = std::time::Instant::now();
                let Ok(shown) =
                    tokio::time::timeout(wait, Arc::clone(&self.confirm_queue).lock_owned()).await
                else {
                    return Ok((ConfirmAnswer::Unasked, None));
                };
                let left = wait.saturating_sub(queued_at.elapsed());
                if left < MIN_CONFIRM_WAIT {
                    return Ok((ConfirmAnswer::Unasked, None));
                }
                (shown, left)
            }
        };
        if !self.ask.lock().pending.is_empty() {
            return Ok((ConfirmAnswer::Unasked, None));
        }
        let mut question = question.trim().to_string();
        while question.len() > 1_000 {
            question.pop();
        }
        // The answer comes back as the label the card showed, in the
        // language it was shown in.
        let allow = crate::tr!("tool.confirm.allow");
        let questions = vec![crate::ipc::AskQuestion {
            id: card.question_id.to_string(),
            header: Some(card.header),
            question,
            options: vec![
                crate::ipc::AskOption {
                    label: allow.clone(),
                    description: Some(card.allow_description),
                },
                crate::ipc::AskOption {
                    label: crate::tr!("tool.confirm.deny"),
                    description: Some(card.deny_description),
                },
            ],
            multi: false,
            preview: card.preview,
        }];
        validate_ask_questions(&questions)?;
        match self
            .ask_wait(
                &identity.request_id,
                Some(identity.cancellation_generation),
                questions,
                Some(wait),
                card.kind,
            )
            .await
        {
            Ok(AskWaitOutcome::Answered(answers)) => Ok((
                if answers
                    .get(card.question_id)
                    .is_some_and(|answer| answer.answers == [allow])
                {
                    ConfirmAnswer::Allowed
                } else {
                    ConfirmAnswer::Denied
                },
                Some(shown),
            )),
            Ok(AskWaitOutcome::Expired { .. }) => Ok((ConfirmAnswer::Denied, Some(shown))),
            // The model's own `ask` took the card slot meanwhile.
            Err(error) if error == ANOTHER_ASK_PENDING => Ok((ConfirmAnswer::Unasked, None)),
            Err(error) => Err(error),
        }
    }

    /// The refusal of a tool call while an ask card waits for the user,
    /// naming what waits: the model's own `ask`, or a confirmation the app
    /// raised (which ends on its own once answered or expired).
    fn pending_ask_refusal(&self) -> Option<String> {
        let ask = self.ask.lock();
        let kind = ask.pending.values().map(|pending| pending.kind).next()?;
        Some(match kind {
            crate::ipc::AskKind::Question => {
                "a user answer is pending; wait for the ask tool to complete before calling another tool".to_string()
            }
            crate::ipc::AskKind::BrowserConfirm => {
                "a browser confirmation (the 브라우저 확인 card) is waiting for the user's answer; this tool was not run. Call it again after the browser call that asked returns (it does once the user answers or the card expires).".to_string()
            }
            crate::ipc::AskKind::InstructionWrite => {
                "an instruction-file write confirmation (the 지시 파일 수정 확인 card) is waiting for the user's answer; this tool was not run. Call it again after that write returns.".to_string()
            }
            crate::ipc::AskKind::MapvaultConfirm => {
                "a MapVault request confirmation (the MapVault 확인 card) is waiting for the user's answer; this tool was not run. Call it again after that mapvault_request returns.".to_string()
            }
        })
    }

    /// Whether `expected_request_id` is still this session's request, and
    /// (when given) its cancellation generation still `expected_generation`.
    fn request_is_current(
        &self,
        expected_request_id: &str,
        expected_generation: Option<u64>,
    ) -> bool {
        let generation_matches = expected_generation.map_or(true, |expected| {
            self.cancellation
                .lock()
                .as_ref()
                .is_some_and(|receiver| *receiver.borrow() == expected)
        });
        generation_matches && self.current_request_id().as_deref() == Some(expected_request_id)
    }

    /// Show validated `questions` as the session's one pending ask of
    /// `expected_request_id` and wait for the answer, at most the ask wait
    /// (or `wait_limit`, when shorter). A [`crate::ipc::AskKind::Question`]
    /// expiring ends the run's asking (the `ask` tool's text handoff); a
    /// browser confirmation expiring is only a refusal.
    async fn ask_wait(
        &self,
        expected_request_id: &str,
        expected_generation: Option<u64>,
        questions: Vec<crate::ipc::AskQuestion>,
        wait_limit: Option<Duration>,
        kind: crate::ipc::AskKind,
    ) -> Result<AskWaitOutcome, String> {
        let remember_expiry = kind == crate::ipc::AskKind::Question;
        // Never the execution lock here: a long synchronous tool (build_run)
        // holds it, and this runs on an async worker. The request is checked
        // before the card is registered and again after: `clear_current`
        // forgets the request before it cancels pending asks, so a card
        // registered after that cancel always sees the request gone.
        if !self.request_is_current(expected_request_id, expected_generation) {
            return Err("stale provider run cannot create an ask request".to_string());
        }
        let (request_id, response, emitter, wait_timeout) = {
            let mut ask = self.ask.lock();
            if !ask.pending.is_empty() {
                return Err(ANOTHER_ASK_PENDING.to_string());
            }
            if remember_expiry
                && ask
                    .expired
                    .as_ref()
                    .is_some_and(|expired| expired.owner_request_id == expected_request_id)
            {
                return Err(
                    "a previous ask in this turn went unanswered; restate the questions as your final text answer and end the turn instead of calling ask again"
                        .to_string(),
                );
            }
            let emitter = ask
                .emitter
                .clone()
                .ok_or_else(|| "ask UI is unavailable for this session".to_string())?;
            ask.next_id = ask
                .next_id
                .checked_add(1)
                .ok_or_else(|| "ask request id overflow".to_string())?;
            let request_id = format!("ask-{}", ask.next_id);
            let (send, response) = tokio::sync::oneshot::channel();
            let wait_timeout =
                wait_limit.map_or(ask.wait_timeout, |limit| limit.min(ask.wait_timeout));
            let now = tokio::time::Instant::now();
            let deadline = now + wait_timeout;
            // Only the model's own question extends while the user types; an
            // app confirmation keeps the bound its tool call was planned with.
            let deadline_limit = if kind == crate::ipc::AskKind::Question {
                (now + ask.total_limit).max(deadline)
            } else {
                deadline
            };
            ask.pending.insert(
                request_id.clone(),
                PendingAsk {
                    owner_request_id: expected_request_id.to_string(),
                    questions: questions.clone(),
                    deadline,
                    deadline_limit,
                    kind,
                    response: send,
                },
            );
            self.ask_waiting.send_replace(true);
            (request_id, response, emitter, wait_timeout)
        };
        let _lease = PendingAskLease {
            runtime: self.clone(),
            request_id: request_id.clone(),
        };
        if !self.request_is_current(expected_request_id, expected_generation) {
            // The lease withdraws the card that was never shown.
            return Err("stale provider run cannot create an ask request".to_string());
        }

        self.emit_activity(crate::write_coordinator::SessionActivity::WaitingInput);
        self.update_autonomous_status(
            crate::autonomous::AutonomousRunStatus::WaitingInput,
            Some(crate::autonomous::AutonomousPauseReason::WaitingInput),
        )?;
        let wait_seconds = wait_timeout.as_secs();
        emitter(crate::ipc::AskEvent {
            request_id: request_id.clone(),
            status: crate::ipc::AskEventStatus::Pending,
            kind,
            wait_seconds: Some(wait_seconds),
            questions: questions.clone(),
        })?;

        tokio::pin!(response);
        let started = tokio::time::Instant::now();
        let mut deadline_at = started + wait_timeout;
        let answers = loop {
            let deadline = tokio::time::sleep_until(deadline_at);
            tokio::pin!(deadline);
            let answered = tokio::select! {
                biased;
                answered = &mut response => Some(answered),
                _ = &mut deadline => None,
            };
            if answered.is_some() {
                break answered;
            }
            // The user's typing may have moved the deadline meanwhile.
            let moved = self
                .ask
                .lock()
                .pending
                .get(&request_id)
                .map(|pending| pending.deadline)
                .filter(|moved| *moved > deadline_at);
            match moved {
                Some(moved) => deadline_at = moved,
                None => break None,
            }
        };
        let answers = match answers {
            Some(answered) => answered,
            None => {
                // The wait elapsed. If `answer_ask` removed the pending entry in
                // the meantime its answer already sits in the channel and wins;
                // otherwise this ask expires and the turn continues as text.
                let expired = {
                    let mut ask = self.ask.lock();
                    let removed = ask.pending.remove(&request_id).is_some();
                    if removed {
                        self.ask_waiting.send_replace(!ask.pending.is_empty());
                        if remember_expiry {
                            ask.expired = Some(ExpiredAsk {
                                ask_request_id: request_id.clone(),
                                owner_request_id: expected_request_id.to_string(),
                            });
                        }
                    }
                    removed
                };
                if !expired {
                    response.await
                } else {
                    // The expiry is already recorded; status/UI publication
                    // failures must not turn it into a tool error.
                    self.emit_activity_after_ask();
                    if let Err(error) = self.update_autonomous_status(
                        crate::autonomous::AutonomousRunStatus::Running,
                        None,
                    ) {
                        eprintln!("eud-agent: ask expiry status update failed: {error}");
                    }
                    let waited_seconds = started.elapsed().as_secs().max(wait_seconds);
                    if let Err(error) = emitter(crate::ipc::AskEvent {
                        request_id,
                        status: crate::ipc::AskEventStatus::Expired,
                        kind,
                        wait_seconds: Some(waited_seconds),
                        questions,
                    }) {
                        eprintln!("eud-agent: ask expiry event failed: {error}");
                    }
                    return Ok(AskWaitOutcome::Expired {
                        wait_seconds: waited_seconds,
                    });
                }
            }
        };
        let answers = answers.map_err(|_| "ask response channel closed".to_string())??;
        self.update_autonomous_status(crate::autonomous::AutonomousRunStatus::Running, None)?;
        Ok(AskWaitOutcome::Answered(answers))
    }

    pub fn pending_ask(&self) -> Option<crate::ipc::AskEvent> {
        let owner_request_id = self.current_request_id()?;
        let ask = self.ask.lock();
        ask.pending.iter().find_map(|(request_id, pending)| {
            (pending.owner_request_id == owner_request_id).then(|| crate::ipc::AskEvent {
                request_id: request_id.clone(),
                status: crate::ipc::AskEventStatus::Pending,
                kind: pending.kind,
                wait_seconds: Some(
                    pending
                        .deadline
                        .saturating_duration_since(tokio::time::Instant::now())
                        .as_secs(),
                ),
                questions: pending.questions.clone(),
            })
        })
    }

    /// The user typed or picked on question card `request_id`: restart its
    /// wait (the ask wait again from now, never past its total limit) and
    /// return the whole seconds now left. An app confirmation never extends;
    /// it only reports what is left.
    pub fn touch_ask(&self, request_id: &str) -> Result<u64, String> {
        let mut ask = self.ask.lock();
        let wait_timeout = ask.wait_timeout;
        let pending = ask
            .pending
            .get_mut(request_id)
            .ok_or_else(|| format!("ask request `{request_id}` is not pending"))?;
        let now = tokio::time::Instant::now();
        let restarted = (now + wait_timeout).min(pending.deadline_limit);
        if restarted > pending.deadline {
            pending.deadline = restarted;
        }
        Ok(pending.deadline.saturating_duration_since(now).as_secs())
    }

    pub(crate) fn matches_request_scope(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
    ) -> bool {
        self.session_id == identity.session_id
            && self.kind == identity.session_kind
            && self.current_request_id().as_deref() == Some(identity.request_id.as_str())
    }

    fn remove_pending_ask(&self, request_id: &str) -> Option<PendingAsk> {
        let mut ask = self.ask.lock();
        let pending = ask.pending.remove(request_id);
        if pending.is_some() {
            self.ask_waiting.send_replace(!ask.pending.is_empty());
        }
        pending
    }
    pub fn answer_ask(
        &self,
        request_id: &str,
        answers: BTreeMap<String, crate::ipc::AskAnswer>,
    ) -> Result<(), String> {
        let mut ask = self.ask.lock();
        if ask
            .expired
            .as_ref()
            .is_some_and(|expired| expired.ask_request_id == request_id)
        {
            return Err(format!(
                "ask_expired: {}",
                crate::tr!("tool.ask_expired", seconds = ask.wait_timeout.as_secs())
            ));
        }
        let pending = ask
            .pending
            .get(request_id)
            .ok_or_else(|| format!("ask request `{request_id}` is not pending"))?;
        let answers = validate_ask_answers(&pending.questions, answers)?;
        let pending = ask
            .pending
            .remove(request_id)
            .ok_or_else(|| format!("ask request `{request_id}` is not pending"))?;
        self.ask_waiting.send_replace(!ask.pending.is_empty());
        drop(ask);
        pending
            .response
            .send(Ok(answers))
            .map_err(|_| format!("ask request `{request_id}` is no longer active"))?;
        self.emit_activity_after_ask();
        Ok(())
    }

    pub fn cancel_pending_ask(&self) {
        let pending = {
            let mut ask = self.ask.lock();
            let pending = std::mem::take(&mut ask.pending);
            self.ask_waiting.send_replace(false);
            pending
        };
        for (_, pending) in pending {
            let _ = pending
                .response
                .send(Err("ask request cancelled".to_string()));
        }
    }

    fn update_autonomous_status(
        &self,
        status: crate::autonomous::AutonomousRunStatus,
        pause_reason: Option<crate::autonomous::AutonomousPauseReason>,
    ) -> Result<(), String> {
        let sessions = crate::session::SessionStore::new(&self.services.dirs);
        let Ok(record) = sessions.load(&self.session_id) else {
            return Ok(());
        };
        if record.autonomous_run.is_none() {
            return Ok(());
        }
        let updated = sessions
            .update_autonomous_status(&self.session_id, status, pause_reason, None)
            .map_err(|error| format!("장시간 작업 상태를 저장하지 못했습니다: {error}"))?;
        if let (Some(run), Some(emitter)) = (updated, self.autonomous_emitter.lock().clone()) {
            emitter(run)?;
        }
        Ok(())
    }

    fn emit_activity_after_ask(&self) {
        let activity = if self.write_ticket().is_some() {
            crate::write_coordinator::SessionActivity::RunningWrite
        } else {
            crate::write_coordinator::SessionActivity::RunningRead
        };
        self.emit_activity(activity);
    }
    pub fn begin_request(&self, request_id: &str, project_id: &str) -> Result<(), String> {
        self.set_autonomous_pause_requested(false);
        let _execution = self.execution_lock.try_lock().ok_or_else(|| {
            "a previously admitted tool is still running; wait for its completion before opening a new request"
                .to_string()
        })?;
        if let Some(ticket) = self.write_state.lock().ticket.as_ref() {
            return Err(format!(
                "previous write ticket {} is still active; settle or abort it before opening {request_id}",
                ticket.request_id()
            ));
        }
        let replaced = self
            .current_request_id()
            .as_deref()
            .is_some_and(|current| current != request_id);
        self.services.writes.clear_session_claims(&self.session_id);
        // The new request goes first: an ask of the old one registered after
        // the cancel below finds it gone ([`Self::ask_wait`] checks again
        // after registering).
        *self.request.lock() = Some(SessionRequest {
            report_only: false,
            request_id: request_id.to_owned(),
            project_id: project_id.to_owned(),
            sound_results: 0,
            source_baseline_root: None,
            image_refs: BTreeMap::new(),
            image_placement_required: false,
            placed_images: BTreeSet::new(),
            audio_refs: BTreeMap::new(),
            audio_temp: None,
            client_turn_id: None,
        });
        *self.request_state.lock() = Some(RequestState::for_request(request_id));
        if replaced {
            self.cancel_pending_ask();
        }
        self.ask.lock().expired = None;
        *self.pending_plan.lock() = None;
        *self.pending_release.lock() = None;
        *self.last_build_result.lock() = None;
        *self.sound_build_required.lock() = false;
        self.discard_pending_workflow_progress();
        Ok(())
    }

    /// Reset only the soft iteration action counter for a continuing request.
    pub fn begin_iteration(&self, request_id: &str) -> Result<(), String> {
        {
            let mut state = self.request_state.lock();
            let state = state
                .as_mut()
                .filter(|state| state.request_id == request_id)
                .ok_or_else(|| format!("request state for {request_id} is missing"))?;
            state.begin_iteration();
        }
        self.ask.lock().expired = None;
        Ok(())
    }

    pub fn iteration_action_boundary_reached(&self, request_id: &str) -> bool {
        self.request_state
            .lock()
            .as_ref()
            .filter(|state| state.request_id == request_id)
            .is_some_and(RequestState::iteration_action_boundary_reached)
    }

    pub fn latest_build_progress(&self) -> Option<tools::BuildProgress> {
        self.request_state
            .lock()
            .as_ref()
            .and_then(RequestState::latest_build)
            .cloned()
    }

    pub fn request_action_counts(&self) -> (u64, u64) {
        self.request_state.lock().as_ref().map_or((0, 0), |state| {
            (state.read_action_count, state.write_action_count)
        })
    }

    /// The configured project's root directory.
    pub fn project_root(&self) -> Result<PathBuf, String> {
        self.services.native().project_root()
    }

    pub fn current_project_revision(&self) -> Result<String, String> {
        self.services.native().open()?.revision()
    }

    /// The open native project this session's tools act on.
    pub fn services_native_open(&self) -> Result<crate::native_project::NativeProject, String> {
        self.services.native().open()
    }

    pub fn restore_autonomous_progress(
        &self,
        request_id: &str,
        progress: &crate::autonomous::AutonomousRunProgress,
    ) -> Result<(), String> {
        let mut state = self.request_state.lock();
        let state = state
            .as_mut()
            .filter(|state| state.request_id == request_id)
            .ok_or_else(|| format!("request state for {request_id} is missing"))?;
        state.restore_autonomous_progress(
            progress.read_actions,
            progress.write_actions,
            progress.latest_build.clone().map(Into::into),
        );
        if let Some(checks) = &progress.map_checks {
            state.map_checks = checks.clone();
        }
        Ok(())
    }

    pub fn bind_map_images(
        &self,
        request_id: &str,
        attachments: &[crate::attachment::ResolvedImageAttachment],
    ) -> Result<Vec<crate::map_image::MapImageRequestRef>, String> {
        if self.kind != crate::session::SessionKind::Map {
            return Err(
                "request-local imageRef bindings are available only to Map Agent".to_string(),
            );
        }
        let project_id = self
            .request
            .lock()
            .as_ref()
            .filter(|request| request.request_id == request_id)
            .map(|request| request.project_id.clone())
            .ok_or_else(|| format!("request {request_id} is not active"))?;
        let state = self
            .services
            .map_candidates
            .state(&project_id, &self.session_id)?;
        let bindings = self.services.map_images.bind_request_images(
            &self.session_id,
            request_id,
            attachments,
            &state.revision_key,
            &state.baseline.file_sha256,
        )?;
        let refs = bindings
            .iter()
            .map(crate::map_image::MapImageBinding::request_ref)
            .collect();
        let mut request = self.request.lock();
        let request = request
            .as_mut()
            .filter(|request| request.request_id == request_id)
            .ok_or_else(|| format!("request {request_id} ended while images were binding"))?;
        request.image_refs = bindings
            .into_iter()
            .map(|binding| (binding.image_ref.clone(), binding))
            .collect();
        Ok(refs)
    }

    /// Require every image bound to `request_id` to be placed on the draft
    /// before `map_candidate_finalize` succeeds.
    pub fn require_image_placement(&self, request_id: &str) -> Result<(), String> {
        let mut request = self.request.lock();
        let request = request
            .as_mut()
            .filter(|request| request.request_id == request_id)
            .ok_or_else(|| format!("request {request_id} is not active"))?;
        if request.image_refs.is_empty() {
            return Err("사진 배치에는 이미지 첨부가 필요합니다.".to_string());
        }
        request.image_placement_required = true;
        Ok(())
    }

    fn update_placed_images(&self, request_id: &str, update: impl FnOnce(&mut BTreeSet<String>)) {
        if let Some(request) = self
            .request
            .lock()
            .as_mut()
            .filter(|request| request.request_id == request_id)
        {
            update(&mut request.placed_images);
        }
    }

    /// Required "사진 배치" imageRefs not yet placed on the current draft.
    /// A Map request stays current until the next one begins.
    pub fn unplaced_required_images(&self, request_id: &str) -> Vec<String> {
        self.request
            .lock()
            .as_ref()
            .filter(|request| request.request_id == request_id && request.image_placement_required)
            .map(|request| {
                request
                    .image_refs
                    .keys()
                    .filter(|image_ref| !request.placed_images.contains(*image_ref))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn bind_audio_attachments(
        &self,
        request_id: &str,
        attachments: Vec<crate::attachment::ResolvedAudioAttachment>,
    ) -> Result<Vec<crate::audio::TrustedAudioRef>, String> {
        if self.kind != crate::session::SessionKind::Eps {
            return Err("오디오 첨부는 메인 EPS 대화에서만 사용할 수 있습니다.".to_string());
        }
        if attachments.is_empty() {
            return Ok(Vec::new());
        }
        let (start, request_temp, existing_ids) = {
            let mut request = self.request.lock();
            let request = request
                .as_mut()
                .filter(|request| request.request_id == request_id)
                .ok_or_else(|| format!("request {request_id} is not active"))?;
            let request_temp = match request.audio_temp.clone() {
                Some(temp) => temp,
                None => {
                    let temp = self.services.audio.request_temp()?;
                    request.audio_temp = Some(temp.clone());
                    temp
                }
            };
            let existing_ids = request
                .audio_refs
                .values()
                .map(|binding| binding.descriptor.id.clone())
                .collect::<HashSet<_>>();
            (request.audio_refs.len(), request_temp, existing_ids)
        };
        let cancellation = self.cancellation.lock().clone();
        let mut bindings = Vec::with_capacity(attachments.len());
        for (offset, attachment) in attachments.into_iter().enumerate() {
            if existing_ids.contains(&attachment.descriptor.id)
                || bindings.iter().any(|binding: &crate::audio::AudioBinding| {
                    binding.descriptor.id == attachment.descriptor.id
                })
            {
                return Err("같은 오디오 첨부를 한 요청에 두 번 바인딩할 수 없습니다.".to_string());
            }
            let audio_ref = format!("audio-{}", start + offset + 1);
            self.emit_progress(
                crate::ipc::ProgressStage::AudioProbe,
                "첨부 오디오 스트림을 확인하고 있습니다.",
            );
            let binding = self.services.audio.bind(
                attachment,
                audio_ref,
                request_temp.clone(),
                cancellation.as_ref(),
            )?;
            bindings.push(binding);
        }
        let refs = bindings
            .iter()
            .map(crate::audio::AudioBinding::trusted_ref)
            .collect::<Vec<_>>();
        let mut request = self.request.lock();
        let request = request
            .as_mut()
            .filter(|request| request.request_id == request_id)
            .ok_or_else(|| format!("request {request_id} ended while audio was binding"))?;
        for binding in bindings {
            request
                .audio_refs
                .insert(binding.audio_ref.clone(), binding);
        }
        Ok(refs)
    }

    fn audio_binding(
        &self,
        request_id: &str,
        audio_ref: &str,
    ) -> Result<crate::audio::AudioBinding, String> {
        self.request
            .lock()
            .as_ref()
            .filter(|request| request.request_id == request_id)
            .and_then(|request| request.audio_refs.get(audio_ref))
            .cloned()
            .ok_or_else(|| {
                format!("audioRef '{audio_ref}' is not bound to the current session/request")
            })
    }

    pub fn clear_audio_cache(&self) {
        if let Some(request) = self.request.lock().as_mut() {
            request.audio_refs.clear();
            request.audio_temp = None;
        }
    }

    fn next_sound_ref(&self, request_id: &str) -> Result<String, String> {
        let mut request = self.request.lock();
        let request = request
            .as_mut()
            .filter(|request| request.request_id == request_id)
            .ok_or_else(|| format!("request {request_id} is not active"))?;
        request.sound_results = request
            .sound_results
            .checked_add(1)
            .ok_or_else(|| "soundRef sequence overflow".to_string())?;
        Ok(format!("sound-{}", request.sound_results))
    }

    fn map_image_binding(
        &self,
        request_id: &str,
        image_ref: &str,
    ) -> Result<crate::map_image::MapImageBinding, String> {
        self.request
            .lock()
            .as_ref()
            .filter(|request| request.request_id == request_id)
            .and_then(|request| request.image_refs.get(image_ref))
            .cloned()
            .ok_or_else(|| {
                format!("imageRef '{image_ref}' is not bound to the current Map Agent request")
            })
    }

    pub fn current_request_id(&self) -> Option<String> {
        self.request
            .lock()
            .as_ref()
            .map(|request| request.request_id.clone())
    }

    pub fn current_project_id(&self) -> Option<String> {
        self.request
            .lock()
            .as_ref()
            .map(|request| request.project_id.clone())
    }

    fn workflow_progress_request(
        &self,
        request_id: &str,
        args: &Value,
    ) -> Result<PendingWorkflowProgress, String> {
        let request: WorkflowProgressRequest = serde_json::from_value(args.clone())
            .map_err(|error| format!("invalid task_progress_update arguments: {error}"))?;
        let client_turn_id = self
            .request
            .lock()
            .as_ref()
            .filter(|request| request.request_id == request_id)
            .and_then(|request| request.client_turn_id.clone())
            .ok_or_else(|| "task_progress_update requires the active client turn".to_string())?;
        Ok(PendingWorkflowProgress {
            session_id: self.session_id.clone(),
            request_id: request_id.to_string(),
            client_turn_id,
            request,
        })
    }

    /// The coordinator key this session's project transactions and write
    /// registrations use: `eps:<id>` for an EPS session, `map:<id>` for a Map
    /// session.
    fn current_transaction_key(&self) -> Option<String> {
        self.current_project_id().map(|id| {
            crate::write_coordinator::TxnKey::for_session(
                self.kind,
                &crate::project_id::ProjectId::from_stored(id),
            )
        })
    }

    /// The git key of the request's project, for when no project is open to
    /// ask; see [`ToolServices::git_scope`].
    fn current_git_key(&self) -> Option<String> {
        self.current_project_id().map(|id| {
            crate::write_coordinator::TxnKey::git(&crate::project_id::ProjectId::from_stored(id))
        })
    }

    pub fn last_build_evidence(&self) -> Option<BuildEvidence> {
        self.latest_build_progress()?;
        self.build_evidence_for(&self.current_project_revision().ok()?)
    }

    pub(crate) fn build_evidence_for(&self, revision: &str) -> Option<BuildEvidence> {
        self.latest_build_progress()
            .filter(|build| build.input_revision == revision)
            .map(|build| BuildEvidence {
                ok: build.success,
                error_count: build.error_count,
            })
    }

    /// The latest complete `build_run` result JSON of this request.
    pub fn last_build_result(&self) -> Option<Value> {
        self.last_build_result.lock().clone()
    }

    pub fn sound_build_required(&self) -> bool {
        *self.sound_build_required.lock()
    }

    /// Bind the trusted turn baseline captured by [`WorkspaceManager::begin_turn`].
    ///
    /// Only write turns capture a baseline; mutating tools run exclusively in
    /// write turns, so the stale-check reference is always present when needed.
    pub fn bind_source_baseline(
        &self,
        request_id: &str,
        baseline_root: PathBuf,
    ) -> Result<(), String> {
        let mut request = self.request.lock();
        let active = request
            .as_mut()
            .filter(|request| request.request_id == request_id)
            .ok_or_else(|| format!("request {request_id} is not active"))?;
        active.source_baseline_root = Some(baseline_root);
        Ok(())
    }

    fn source_baseline(&self, path: &str) -> Result<Option<String>, String> {
        let baseline_root = self
            .request
            .lock()
            .as_ref()
            .and_then(|request| request.source_baseline_root.clone())
            .ok_or_else(|| "the current request has no captured source baseline".to_string())?;
        crate::workspace::read_source_baseline(&baseline_root, path)
            .map_err(|error| error.to_string())
    }

    /// Traces the live file at `path` back through this request's own moves and
    /// renames. A file the request moved keeps the baseline captured at its
    /// original path, and the last content the request wrote along that chain
    /// is what the live file must still hold, so moving a file never makes it
    /// uneditable and editing it never makes it unmovable.
    fn source_lineage(&self, request_id: &str, path: &str) -> Result<SourceLineage, String> {
        let entries = match self
            .services
            .journal
            .selected_entries(request_id, &crate::journal::DecisionIds::All)
        {
            Ok(entries) => entries,
            // The request's first write has no journal yet.
            Err(crate::journal::JournalError::MissingJournal { .. }) => Vec::new(),
            Err(error) => return Err(error.to_string()),
        };
        let mut origin = path.to_string();
        let mut latest_write = None;
        let mut created = false;
        for entry in entries.into_iter().rev() {
            match (entry.tool, entry.target) {
                (WriteTool::FileWrite, JournalTarget::Path { path: target })
                    if target == origin && latest_write.is_none() =>
                {
                    if let Snapshot::FileContent { content } = entry.after {
                        latest_write = Some(content);
                    }
                }
                (
                    WriteTool::FileMove | WriteTool::FileRename,
                    JournalTarget::Rename { from, to },
                ) if to == origin => {
                    origin = from;
                }
                (WriteTool::FileCreate, JournalTarget::Path { path: target })
                    if created_source_matches(&target, &origin) =>
                {
                    created = true;
                    break;
                }
                _ => {}
            }
        }
        // A baseline captured at `path` itself (a later turn of this request)
        // wins over the chain that led there.
        let baseline = match self.source_baseline(path)? {
            Some(base) => Some(base),
            None if !created && origin != path => self.source_baseline(&origin)?,
            None => None,
        };
        Ok(SourceLineage {
            baseline,
            latest_write,
            created,
        })
    }

    /// Refuses a move, rename, or delete of a file someone else changed after
    /// this request last read or wrote it.
    fn ensure_source_unchanged(&self, request_id: &str, path: &str) -> Result<(), String> {
        let lineage = self.source_lineage(request_id, path)?;
        if let Some(expected) = lineage.latest_write.or(lineage.baseline) {
            if self.services.native().read_source(path)? != expected {
                return Err(concurrent_source_conflict(
                    path,
                    "the live file changed after this session read it",
                ));
            }
        }
        Ok(())
    }

    pub fn clear_current(&self) {
        let _execution = self.execution_lock.lock();
        // The request goes first: an ask registered after the cancel below
        // finds it gone ([`Self::ask_wait`] checks again after registering).
        *self.request.lock() = None;
        self.cancel_pending_ask();
        if let Some(state) = self.request_state.lock().take() {
            eprintln!(
                "eud-agent: retrieval session={} request={} searches={} hits={} unique={} repeated={} search_bytes={} docs_get={} documents={} docs_bytes={}",
                self.session_id,
                state.request_id,
                state.search_docs_count,
                state.search_docs_returned_hits,
                state.search_docs_unique_hits,
                state.search_docs_repeated_hits,
                state.search_docs_result_bytes,
                state.docs_get_count,
                state.docs_get_documents,
                state.docs_get_result_bytes,
            );
        }
        *self.pending_plan.lock() = None;
    }

    /// The release version `release_prepare` set up for `request_id`, if any.
    pub fn pending_release(&self, request_id: &str) -> Option<String> {
        match self.pending_release.lock().as_ref() {
            Some((id, version)) if id == request_id => Some(version.clone()),
            _ => None,
        }
    }

    /// Forget `request_id`'s pending release once it is tagged.
    pub fn clear_pending_release(&self, request_id: &str) {
        let mut pending = self.pending_release.lock();
        if pending.as_ref().is_some_and(|(id, _)| id == request_id) {
            *pending = None;
        }
    }

    /// Whether this request's latest `build_run` succeeded for the project's
    /// current revision: the condition a release tag needs.
    pub fn built_current_revision(&self) -> bool {
        let Ok(revision) = self.current_project_revision() else {
            return false;
        };
        self.latest_build_progress()
            .is_some_and(|build| build.success && build.input_revision == revision)
    }

    pub fn take_pending_plan(&self, request_id: &str) -> Option<String> {
        let mut pending = self.pending_plan.lock();
        match pending.as_ref() {
            Some((id, _)) if id == request_id => pending.take().map(|(_, markdown)| markdown),
            _ => None,
        }
    }

    pub(crate) fn register_write_request(
        &self,
        reason: impl Into<String>,
    ) -> Result<crate::write_coordinator::WriteTicket, String> {
        if !self.worker_profile().can_write() {
            return Err(
                "worker_read_only: investigation workers cannot acquire write access".to_string(),
            );
        }
        let request = self
            .request
            .lock()
            .clone()
            .ok_or_else(|| "no agent request is open".to_string())?;
        let mut write = self.write_state.lock();
        if let Some(ticket) = &write.ticket {
            return Ok(ticket.clone());
        }
        let key = crate::write_coordinator::TxnKey::for_session(
            self.kind,
            &crate::project_id::ProjectId::from_stored(request.project_id.clone()),
        );
        let ticket = self
            .services
            .writes
            .request(&key, &self.session_id, &request.request_id)?;
        write.reason = Some(reason.into());
        write.ticket = Some(ticket.clone());
        Ok(ticket)
    }

    pub fn restore_review(
        &self,
        project_id: &str,
        request_id: &str,
    ) -> Result<crate::write_coordinator::WriteTicket, String> {
        let key = crate::write_coordinator::TxnKey::for_session(
            self.kind,
            &crate::project_id::ProjectId::from_stored(project_id),
        );
        let ticket = self
            .services
            .writes
            .restore_review(&key, &self.session_id, request_id)?;
        *self.write_state.lock() = SessionWriteState {
            ticket: Some(ticket.clone()),
            reason: Some("restored pending review".to_string()),
            hazard: None,
        };
        Ok(ticket)
    }

    pub fn write_ticket(&self) -> Option<crate::write_coordinator::WriteTicket> {
        self.write_state.lock().ticket.clone()
    }

    pub fn write_reason(&self) -> Option<String> {
        self.write_state.lock().reason.clone()
    }

    pub fn owns_write_registration(&self) -> bool {
        let Some(ticket) = self.write_ticket() else {
            return false;
        };
        self.services.writes.owns(
            ticket.project_id(),
            ticket.session_id(),
            ticket.request_id(),
        )
    }

    fn mark_write_hazard(&self, detail: impl Into<String>) {
        self.write_state.lock().hazard = Some(detail.into());
    }

    pub fn release_write_registration(&self) -> Result<bool, String> {
        if let Some(hazard) = self.write_state.lock().hazard.clone() {
            return Err(format!(
                "write lease retained because map rollback did not settle: {hazard}"
            ));
        }
        let ticket = self.write_state.lock().ticket.clone();
        let Some(ticket) = ticket else {
            return Ok(false);
        };
        let released = self.services.writes.release(ticket.request_id())?;
        if released {
            *self.write_state.lock() = SessionWriteState::default();
        }
        Ok(released)
    }

    /// Release a read turn's write intent after the turn itself failed. Read mode
    /// cannot mutate the session workspace or call mutating MCP tools, so a
    /// journal entry here is an invariant violation and must retain registration.
    pub fn abort_unmutated_write_intent(&self) -> Result<(), String> {
        let Some(ticket) = self.write_ticket() else {
            return Ok(());
        };
        if let Some(request_id) = self.current_request_id() {
            if self.services.journal.entry_count(&request_id) > 0 {
                return Err(format!(
                    "cannot abort write ticket {}; request has journaled mutations",
                    ticket.request_id()
                ));
            }
        }
        if self.release_write_registration()? {
            return Ok(());
        }
        if ticket.state() == crate::write_coordinator::TicketState::Cancelled {
            *self.write_state.lock() = SessionWriteState::default();
            return Ok(());
        }
        Err(format!(
            "failed to abort stale write ticket {}",
            ticket.request_id()
        ))
    }

    pub fn emit_activity(&self, activity: crate::write_coordinator::SessionActivity) {
        self.services
            .writes
            .emit_activity(self.session_id.clone(), activity);
    }

    #[track_caller]
    pub fn project_transaction<T>(&self, operation: impl FnOnce() -> T) -> Result<T, String> {
        let key = self
            .current_transaction_key()
            .ok_or_else(|| "no agent project is open".to_string())?;
        self.services.writes.transaction(&key, operation)
    }

    /// The project transaction of an agent tool call: it waits at most
    /// [`TOOL_TRANSACTION_WAIT`] for another holder and stops waiting when the run is
    /// cancelled, so a lock nobody releases never hangs the call. The call's budget
    /// ([`tool_call_started`]) counts from before the wait.
    fn tool_transaction<T>(&self, tool: &str, operation: impl FnOnce() -> T) -> Result<T, String> {
        let key = self
            .current_transaction_key()
            .ok_or_else(|| "no agent project is open".to_string())?;
        let cancellation = self.cancellation.lock().clone();
        let generation = cancellation.as_ref().map(|receiver| *receiver.borrow());
        let cancelled = || {
            cancellation
                .as_ref()
                .is_some_and(|receiver| Some(*receiver.borrow()) != generation)
        };
        let session: String = self.session_id.chars().take(8).collect();
        let label = format!("{tool} (session {session})");
        let _started = ToolCallStarted::mark();
        self.services
            .writes
            .transaction_within(&key, &label, TOOL_TRANSACTION_WAIT, cancelled, operation)
            .map_err(|error| tool_transaction_error(tool, error))
    }

    pub(crate) fn write_coordinator(&self) -> &crate::write_coordinator::ProjectWriteCoordinator {
        self.services.writes()
    }

    /// The project id git mutations serialize under and path claims are kept
    /// under; see [`ToolServices::git_scope`].
    pub(crate) fn git_scope(&self) -> Option<String> {
        self.services.git_scope()
    }

    /// End the claims `request_id` still holds. Every turn calls this on its
    /// way out, whatever the outcome; `begin_request` retires anything an exit
    /// path missed.
    pub(crate) fn end_request_claims(&self, request_id: &str) {
        self.services.writes.clear_claims(request_id);
    }

    /// Release the session's clients when its worker leaves the project.
    pub(crate) fn end_games(&self) {
        self.games.clear();
    }

    /// Claim project files `request_id` changes, so another session's turn
    /// commit leaves them to this request's own commit. Paths are
    /// project-relative or absolute under the project root; anything else is
    /// not a project file and is ignored.
    fn claim_project_paths(&self, request_id: &str, paths: Vec<String>) {
        self.track_project_paths(request_id, paths, true);
    }

    fn track_project_paths(&self, request_id: &str, paths: Vec<String>, written: bool) {
        if paths.is_empty() || self.current_request_id().as_deref() != Some(request_id) {
            return;
        }
        let Some(scope) = self.git_scope().or_else(|| self.current_git_key()) else {
            return;
        };
        let root = self.project_root().ok();
        let relative = paths
            .into_iter()
            .filter_map(|path| project_relative_path(root.as_deref(), &path))
            .collect::<Vec<_>>();
        let writes = &self.services.writes;
        writes.claim(
            &scope,
            &self.session_id,
            request_id,
            relative.iter().cloned(),
        );
        if written {
            writes.note_written(&scope, &self.session_id, request_id, &relative);
        }
    }

    /// Before a writer runs, claim the files its arguments name, so no commit
    /// of another session can stage a file halfway through being written.
    /// `fs_*` writes take no project transaction, so claiming afterwards
    /// would leave that window open; a claim on a write that then fails
    /// costs nothing.
    fn claim_argument_paths(&self, request_id: &str, tool: &str, args: &Value) {
        let path = args.get("path").and_then(Value::as_str);
        let paths = match (tool, path) {
            // Claimed as the write will spell it on disk (and git reports
            // it), not as the caller cased it.
            (tools::FS_WRITE_TOOL | tools::FS_EDIT_TOOL, Some(path)) => {
                let canonical = self
                    .project_root()
                    .ok()
                    .and_then(|root| crate::fs_tools::resolve(&root, path).ok())
                    .map(|(relative, _)| relative);
                vec![canonical.unwrap_or_else(|| path.to_string())]
            }
            ("file_write" | "file_edit" | "file_create" | "file_delete", Some(path)) => {
                vec![native_source_path(path)]
            }
            ("file_rename", Some(path)) => {
                let from = native_source_path(path);
                let mut paths = vec![from.clone()];
                if let Some(name) = args.get("newname").and_then(Value::as_str) {
                    paths.push(sibling_path(&from, name));
                }
                paths
            }
            ("file_move", Some(path)) => {
                let from = native_source_path(path);
                let dest =
                    native_source_dir(args.get("destFolder").and_then(Value::as_str).unwrap_or(""));
                vec![moved_path(&from, &dest), from]
            }
            _ => return,
        };
        self.track_project_paths(request_id, paths, false);
    }

    /// After a successful tool, claim the project files it changed: the
    /// targets of this request's journal (dat families, sources, renames,
    /// manifest, the source map) and the files the unjournaled writers name.
    fn claim_tool_paths(&self, request_id: &str, tool: &str, value: &Value) {
        let mut paths = Vec::new();
        match tool {
            tools::FS_WRITE_TOOL | tools::FS_EDIT_TOOL => {
                if let Some(path) = value.get("path").and_then(Value::as_str) {
                    paths.push(path.to_string());
                }
            }
            tools::MAP_SELECTION_WRITE_TOOL => {
                paths.push(crate::map_candidate::PROJECT_SELECTION_PALETTE.to_string());
            }
            _ => {}
        }
        let spec = tools::tool_spec(tool);
        let mutating = spec
            .as_ref()
            .is_some_and(|spec| spec.requires_write_workspace || spec.requires_project_transaction);
        if mutating {
            let project = self.services.native().open().ok();
            let manifest = project
                .as_ref()
                .map(|project| project.manifest_path().to_string_lossy().into_owned());
            let source_map = project
                .as_ref()
                .map(|project| project.manifest().source_map.clone());
            if tool == tools::MAP_TASK_APPLY_TOOL {
                paths.extend(source_map.clone());
            }
            let entries = self
                .services
                .journal
                .selected_entries(request_id, &crate::journal::DecisionIds::All)
                .unwrap_or_default();
            for entry in entries {
                paths.extend(journal_claim_paths(
                    &entry,
                    manifest.as_deref(),
                    source_map.as_deref(),
                ));
            }
        }
        self.claim_project_paths(request_id, paths);
    }

    /// Claim the file a provider's own edit tool changed: Claude Code's
    /// `Edit`/`Write`/`MultiEdit`/`NotebookEdit`, and Codex's `fileChange`
    /// patch. Codex shell commands write files too, but name none, so those
    /// writes stay unattributed and commit with whichever turn ends first.
    pub(crate) fn claim_native_tool_paths(&self, name: &str, arguments: &Value) {
        let paths = match name {
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ["file_path", "notebook_path"]
                .iter()
                .filter_map(|key| arguments.get(*key).and_then(Value::as_str))
                .map(str::to_string)
                .collect::<Vec<_>>(),
            "fileChange" => arguments
                .get("changes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|change| {
                    ["path", "movePath", "move_path"]
                        .iter()
                        .filter_map(|key| change.get(*key).and_then(Value::as_str))
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .collect(),
            _ => return,
        };
        if let Some(request_id) = self.current_request_id() {
            self.claim_project_paths(&request_id, paths);
        }
    }

    pub(crate) fn restrict_to_report(&self, id: &str) {
        if let Some(request) = self.request.lock().as_mut().filter(|r| r.request_id == id) {
            request.report_only = true;
        }
    }

    pub fn execute(&self, tool: &str, args: &Value) -> Result<Value, String> {
        let request_id = self.current_request_id().ok_or_else(|| {
            "no agent request is open; tool calls are only valid during a turn".to_string()
        })?;
        self.execute_scoped(&request_id, None, tool, args)
    }

    pub(crate) fn execute_for_run(
        &self,
        identity: &crate::provider_runtime::RunIdentity,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        if self.session_id != identity.session_id || self.kind != identity.session_kind {
            return Err("stale provider run cannot execute tools".to_string());
        }
        self.execute_scoped(
            &identity.request_id,
            Some(identity.cancellation_generation),
            tool,
            args,
        )
    }

    fn execute_scoped(
        &self,
        expected_request_id: &str,
        expected_generation: Option<u64>,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        if let Some(refusal) = self.pending_ask_refusal() {
            // The write the user just allowed is that confirmation's own
            // completion, not another tool: a card shown since (the
            // model's `ask` beside it) must not drop it.
            if !self.instruction_write_allowed(expected_request_id, tool, args) {
                return Err(refusal);
            }
        }
        if mapvault_masked_write(tool, args) {
            return Err(format!(
                "{tool}: the text holds masked MapVault SDK key lines (`0x[masked]` / `\"[masked]\"`), which the app shows in place of the version's secret key. Masked lines cannot be written back: edit around them without including them, or reinstall the SDK with mapvault_sdk_install."
            ));
        }
        let _execution = self.execution_lock.lock();
        let generation_matches = expected_generation.map_or(true, |expected| {
            self.cancellation
                .lock()
                .as_ref()
                .is_some_and(|receiver| *receiver.borrow() == expected)
        });
        let request_id = self
            .current_request_id()
            .filter(|request_id| request_id == expected_request_id && generation_matches)
            .ok_or_else(|| "stale provider run cannot execute tools".to_string())?;
        if self.request.lock().as_ref().is_some_and(|r| r.report_only) {
            return Err(
                "Shared verification was deferred. Return the final answer without tools.".into(),
            );
        }
        let mut approved_instruction = None;
        if matches!(tool, tools::FS_WRITE_TOOL | tools::FS_EDIT_TOOL) {
            let target = self
                .project_root()
                .ok()
                .and_then(|root| crate::fs_tools::instruction_write_target(&root, args));
            // A path the boundary refuses (`.claude/`, permission settings)
            // gets that refusal from the tool itself, in every session.
            if let Some((relative, true)) = target {
                if self.kind == crate::session::SessionKind::Map || self.worker_parent().is_some() {
                    return Err(format!(
                        "{tool}: '{relative}'은(는) 에이전트 지시 파일이라 이 세션(맵 세션·작업자)은 쓸 수 없습니다. 바꿀 내용을 결과로 남겨 부모 대화가 사용자 확인을 받아 쓰거나 사용자가 직접 고치게 하세요."
                    ));
                }
                let expected = InstructionWriteApproval {
                    request_id: request_id.clone(),
                    tool: tool.to_string(),
                    path: relative.clone(),
                    args_sha256: tool_args_sha256(args),
                };
                // Only the allowed call takes the approval; another call
                // (unconfirmed, other arguments) leaves it for that one.
                let approved = {
                    let mut approval = self.instruction_write_approval.lock();
                    let approved = approval.as_ref() == Some(&expected);
                    if approved {
                        approval.take();
                    }
                    approved
                };
                if !approved {
                    return Err(format!(
                        "{tool}: '{relative}'은(는) 에이전트 지시 파일이라 사용자가 허용해야 씁니다. 이 호출은 확인 없이 실행될 수 없었습니다; 같은 도구를 다시 호출하면 확인 카드가 뜹니다."
                    ));
                }
                approved_instruction = Some(relative);
            }
        }
        if tools::is_fs_tool(tool)
            && (self.kind == crate::session::SessionKind::Map
                || (self.worker_parent().is_some() && !self.worker_profile().can_write()))
        {
            let root = self.project_root().ok();
            crate::fs_tools::require_document_write(tool, args, root.as_deref())?;
        }
        if self.kind == crate::session::SessionKind::Map {
            tools::validate_map_tool_call(tool, args).map_err(|error| error.to_string())?;
            let result = self.dispatch_map(&request_id, tool, args);
            if let Ok(value) = &result {
                self.claim_tool_paths(&request_id, tool, value);
            }
            return result;
        }

        if tool == tools::PYTHON_DEPENDENCIES_PREPARE_TOOL && self.owns_write_registration() {
            return Err(
                "Python 의존성 준비는 프로젝트 쓰기 등록을 보유하지 않은 상태에서 실행해야 합니다."
                    .to_string(),
            );
        }

        if let Some(refusal) = self.hidden_tool_refusal(tool) {
            return Err(refusal);
        }
        let effects = tools::tool_spec(tool).ok_or_else(|| format!("Unknown tool `{tool}`."))?;
        if tools::TEAM_EXCLUDED_MAP_TOOLS.contains(&tool) {
            if let Some(active) = self.active_team_task() {
                return Err(format!(
                    "map_task_in_progress: {tool} is refused while team map task {} is {}; the Map candidate and this session must not write the same map. Apply it with map_task_apply after inspecting it, discard it with map_task_discard, or wait for it to settle.",
                    active.id,
                    active.status.label()
                ));
            }
        }
        if effects.requires_write_workspace && !self.owns_write_registration() {
            return Err(
                "WriteRegistrationRequired: canonical authoring requires runtime-managed write admission."
                    .to_string(),
            );
        }

        {
            let mut state = self.request_state.lock();
            let state = state
                .as_mut()
                .filter(|state| state.request_id == request_id)
                .ok_or_else(|| format!("request state for {request_id} is missing"))?;
            tools::admit_tool_call(state, tool, args).map_err(|error| error.to_string())?;
        }

        self.claim_argument_paths(&request_id, tool, args);
        let mut result = if tool == tools::PYTHON_DEPENDENCIES_SET_TOOL {
            let token = str_arg(args, "candidateToken")?;
            let project_id = self
                .current_project_id()
                .ok_or_else(|| "현재 에이전트 프로젝트가 열려 있지 않습니다.".to_string())?;
            let claimed = self.services.native().claim_python_dependencies(
                token,
                &self.session_id,
                &project_id,
            )?;
            self.project_transaction(|| {
                self.python_dependencies_set(&request_id, &project_id, claimed)
            })?
        } else if let Some(relative) = approved_instruction.as_deref() {
            self.approved_instruction_write(&request_id, tool, args, relative)?
        } else if matches!(
            tool,
            tools::MAP_SOUND_IMPORT_TOOL
                | tools::MAP_SOUND_EDIT_TOOL
                | tools::MAP_SOUND_REMOVE_TOOL
        ) {
            match tool {
                tools::MAP_SOUND_IMPORT_TOOL => self.map_sound_import(&request_id, args),
                tools::MAP_SOUND_EDIT_TOOL => self.map_sound_edit(&request_id, args),
                _ => self.map_sound_remove(&request_id, args),
            }
        } else if effects.requires_project_transaction {
            self.tool_transaction(tool, || self.dispatch(&request_id, tool, args))?
        } else {
            self.dispatch(&request_id, tool, args)
        };
        if matches!(tool, tools::BUILD_RUN_TOOL | tools::BUILD_LOG_READ_TOOL) {
            // Build code runs as the user and could print the stored key.
            self.redact_mapvault_key(&mut result);
        }
        if let Ok(value) = result.as_mut() {
            if tool == tools::MAP_INFO_TOOL {
                if let Some(state) = self
                    .request_state
                    .lock()
                    .as_mut()
                    .filter(|state| state.request_id == request_id)
                {
                    state.record_map_inspection();
                }
            }
            if tools::TEAM_CANDIDATE_READ_TOOLS.contains(&tool) {
                if let (Ok(task_id), Some(state)) = (
                    str_arg(args, "taskId"),
                    self.request_state
                        .lock()
                        .as_mut()
                        .filter(|state| state.request_id == request_id),
                ) {
                    state.record_candidate_inspection(task_id);
                }
            }
            if tool == tools::SEARCH_DOCS_TOOL {
                self.record_search_docs_result(&request_id, args, value)?;
            } else if tool == tools::DOCS_GET_TOOL {
                self.record_docs_get_result(&request_id, value)?;
            }
            self.claim_tool_paths(&request_id, tool, value);
        }
        #[cfg(test)]
        if result.is_ok() && effects.requires_write_workspace {
            if let Some(barrier) = self.completion_barrier.lock().take() {
                barrier
                    .reached
                    .send(())
                    .expect("completion observer is waiting");
                barrier
                    .released
                    .recv_timeout(std::time::Duration::from_secs(15))
                    .expect("test releases the completed mutation");
            }
        }
        result
    }

    /// Run an instruction write the user allowed inside the project's git
    /// scope transaction, the one every turn-end instruction sweep takes, so
    /// no sweep restores the file while it is being written; then record the
    /// content it left, which every sweep of the project keeps from then on,
    /// whichever request's turn ends.
    fn approved_instruction_write(
        &self,
        request_id: &str,
        tool: &str,
        args: &Value,
        relative: &str,
    ) -> Result<Result<Value, String>, String> {
        let Some(scope) = self.git_scope().or_else(|| self.current_git_key()) else {
            return Err("no agent project is open".to_string());
        };
        self.services.writes.transaction(&scope, || {
            let result = self.dispatch(request_id, tool, args);
            if result.is_ok() {
                if let Ok(root) = self.project_root() {
                    if let Some(content) =
                        crate::instruction_guard::ApprovedContent::read(&root, relative)
                    {
                        crate::instruction_guard::record_approved(
                            &root,
                            &self.services.writes,
                            &scope,
                            relative,
                            content,
                        );
                    }
                }
            }
            result
        })
    }

    fn record_search_docs_result(
        &self,
        request_id: &str,
        args: &Value,
        value: &mut Value,
    ) -> Result<(), String> {
        let ids = value
            .get("hits")
            .and_then(Value::as_array)
            .ok_or_else(|| "search_docs returned no hits array".to_string())?
            .iter()
            .map(|hit| {
                hit.get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "search_docs hit omitted its id".to_string())
                    .and_then(parse_doc_id)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let mut states = self.request_state.lock();
        let state = states
            .as_mut()
            .filter(|state| state.request_id == request_id)
            .ok_or_else(|| format!("request state for {request_id} is missing"))?;
        let repeated = state.record_search_docs_hits(args, &ids);
        let repeated_count = repeated.iter().filter(|flag| **flag).count();
        let new_count = repeated.len() - repeated_count;

        let hits = value
            .get_mut("hits")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "search_docs returned no mutable hits array".to_string())?;
        for (hit, repeated) in hits.iter_mut().zip(repeated) {
            hit.as_object_mut()
                .ok_or_else(|| "search_docs returned a non-object hit".to_string())?
                .insert("repeated".to_string(), Value::Bool(repeated));
        }
        let object = value
            .as_object_mut()
            .ok_or_else(|| "search_docs returned a non-object result".to_string())?;
        object.insert("newCount".to_string(), Value::from(new_count));
        object.insert("repeatedCount".to_string(), Value::from(repeated_count));

        let bytes = serde_json::to_vec(value)
            .map_err(|error| format!("failed to measure search_docs result: {error}"))?
            .len();
        state.record_search_docs_payload(bytes);
        eprintln!(
            "eud-agent: search_docs session={} request={} call={} hits={} new={} repeated={} bytes={}",
            self.session_id,
            request_id,
            state.search_docs_count,
            ids.len(),
            new_count,
            repeated_count,
            bytes,
        );
        if state.search_docs_count > 1 && new_count == 0 {
            return Err(
                "search_docs no-progress: this normalized search produced no new stable document ids. Reuse the existing evidence or change the query and filters."
                    .to_string(),
            );
        }
        Ok(())
    }

    fn record_docs_get_result(&self, request_id: &str, value: &Value) -> Result<(), String> {
        let documents = value
            .get("documents")
            .and_then(Value::as_array)
            .ok_or_else(|| "docs_get returned no documents array".to_string())?
            .len();
        let bytes = serde_json::to_vec(value)
            .map_err(|error| format!("failed to measure docs_get result: {error}"))?
            .len();
        let mut states = self.request_state.lock();
        let state = states
            .as_mut()
            .filter(|state| state.request_id == request_id)
            .ok_or_else(|| format!("request state for {request_id} is missing"))?;
        state.record_docs_get(documents, bytes);
        eprintln!(
            "eud-agent: docs_get session={} request={} call={} documents={} bytes={}",
            self.session_id, request_id, state.docs_get_count, documents, bytes,
        );
        Ok(())
    }

    #[cfg(test)]
    fn request_state_snapshot(&self) -> Option<RequestState> {
        self.request_state.lock().clone()
    }

    /// The Map project id of the open project, which keys its selection
    /// palette exactly as the Map window's does.
    fn source_map_project_id(&self) -> Result<String, String> {
        let project = self.services.native().open()?;
        Ok(crate::project_id::ProjectId::of(&project).into_string())
    }

    /// `map_selection_write` for both session kinds: save or delete one area
    /// of the project's selection palette on a `width` x `height` map, then
    /// tell open windows so the Map window shows it.
    fn map_selection_write(
        &self,
        project_id: &str,
        width: u16,
        height: u16,
        args: &Value,
    ) -> Result<Value, String> {
        use crate::map_model::{MapLayer, SelectionRole};
        use crate::team::TeamTileRect;
        let candidates = self.services.map_candidates();
        let selection_id = args.get("selectionId").and_then(Value::as_str);
        if selection_id.is_some_and(|id| id.starts_with("team-")) {
            return Err(
                "a team- selection is the working area of a map_task_request and only that request changes it"
                    .to_string(),
            );
        }
        let value = match str_arg(args, "action")? {
            "delete" => {
                if let Some(field) = ["label", "role", "layers", "rects", "exclude"]
                    .into_iter()
                    .find(|field| args.get(*field).is_some())
                {
                    return Err(format!(
                        "map_selection_write delete takes only selectionId; remove {field}"
                    ));
                }
                let selection_id = selection_id
                    .ok_or_else(|| "map_selection_write delete requires selectionId".to_string())?;
                let removed = candidates.palette_delete(project_id, selection_id)?;
                json!({ "ok": true, "action": "delete", "selection": selection_summary(&removed) })
            }
            "save" => {
                let label = args
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .ok_or_else(|| {
                        "map_selection_write save requires a non-blank label".to_string()
                    })?;
                let field = |name: &str| {
                    args.get(name)
                        .cloned()
                        .ok_or_else(|| format!("map_selection_write save requires {name}"))
                };
                let role: SelectionRole =
                    serde_json::from_value(field("role")?).map_err(|error| error.to_string())?;
                let layers: std::collections::BTreeSet<MapLayer> =
                    serde_json::from_value(field("layers")?).map_err(|error| error.to_string())?;
                let rects: Vec<TeamTileRect> =
                    serde_json::from_value(field("rects")?).map_err(|error| error.to_string())?;
                let exclude: Vec<TeamTileRect> =
                    serde_json::from_value(args.get("exclude").cloned().unwrap_or(json!([])))
                        .map_err(|error| error.to_string())?;
                if rects.is_empty() {
                    return Err("map_selection_write save requires at least one rect".to_string());
                }
                for (name, rect) in rects
                    .iter()
                    .map(|rect| ("rects", rect))
                    .chain(exclude.iter().map(|rect| ("exclude", rect)))
                {
                    if rect.width == 0
                        || rect.height == 0
                        || u32::from(rect.x) + u32::from(rect.width) > u32::from(width)
                        || u32::from(rect.y) + u32::from(rect.height) > u32::from(height)
                    {
                        return Err(format!(
                            "{name} rectangle x={} y={} width={} height={} is empty or leaves the {width}x{height} map",
                            rect.x, rect.y, rect.width, rect.height
                        ));
                    }
                }
                let rows = crate::map_agent::MapAgentService::team_scope_rows(
                    width, height, &rects, &exclude,
                )
                .ok()
                .flatten()
                .ok_or_else(|| {
                    "exclude covers every cell of rects; the selection would be empty".to_string()
                })?;
                let created = selection_id.is_none();
                let id = match selection_id {
                    Some(id) => {
                        if !candidates
                            .persistent_selections(project_id)?
                            .iter()
                            .any(|selection| selection.id == id)
                        {
                            return Err(format!(
                                "selection '{id}' does not exist in the palette; omit selectionId to create a new selection"
                            ));
                        }
                        id.to_string()
                    }
                    None => uuid::Uuid::new_v4().to_string(),
                };
                let mask = crate::map_model::SelectionMask::canonical(
                    id,
                    label,
                    String::new(),
                    role,
                    layers,
                    crate::map_model::MaskGrid {
                        width,
                        height,
                        rows,
                    },
                )?;
                let saved = candidates.palette_save(
                    project_id,
                    width,
                    height,
                    crate::map_stamp::PersistentSelection::from_selection(&mask),
                )?;
                json!({
                    "ok": true,
                    "action": "save",
                    "created": created,
                    "selection": selection_summary(&saved),
                })
            }
            other => return Err(format!("unknown map_selection_write action '{other}'")),
        };
        if let Some(notify) = self.palette_notifier.lock().clone() {
            notify();
        }
        Ok(value)
    }

    fn dispatch_map(&self, request_id: &str, tool: &str, args: &Value) -> Result<Value, String> {
        if tools::is_fs_tool(tool) {
            return self.dispatch(request_id, tool, args);
        }
        let project_id = self
            .current_project_id()
            .ok_or_else(|| "no Map Agent project is open".to_string())?;
        let candidates = self.services.map_candidates();
        match tool {
            tools::TASK_PROGRESS_UPDATE_TOOL => {
                let pending = self.workflow_progress_request(request_id, args)?;
                let validator = self
                    .workflow_progress_executor
                    .lock()
                    .clone()
                    .ok_or_else(|| "task progress executor is unavailable".to_string())?;
                validator(pending.clone())?;
                let mut staged = self.pending_workflow_progress.lock();
                if staged.len() >= 8 {
                    return Err(
                        "task_progress_update permits at most 8 staged Map snapshots per request"
                            .to_string(),
                    );
                }
                staged.push(pending.clone());
                Ok(json!({
                    "ok": true,
                    "staged": true,
                    "expectedTaskRevision": pending.request.expected_task_revision,
                }))
            }
            "map_status" => serde_json::to_value(candidates.state(&project_id, &self.session_id)?)
                .map_err(|error| error.to_string()),
            "map_properties_read" => {
                let map = candidates.current_map(&project_id, &self.session_id)?;
                let chk = isom::chk_extract(&map).map_err(|error| error.to_string())?;
                let digest = crate::chk::digest_chk(&chk);
                Ok(json!({"players": digest.players, "forces": digest.forces}))
            }
            tools::MAP_SELECTION_READ_TOOL => {
                let selection_id = str_arg(args, "selectionId")?;
                let state = candidates.state(&project_id, &self.session_id)?;
                let selection = state
                    .selections
                    .into_iter()
                    .find(|selection| selection.selection.id == selection_id)
                    .ok_or_else(|| format!("selection '{selection_id}' does not exist"))?;
                serde_json::to_value(selection).map_err(|error| error.to_string())
            }
            tools::MAP_SELECTION_LIST_TOOL => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let selections = state
                    .selections
                    .iter()
                    .map(|view| {
                        selection_summary(&crate::map_stamp::PersistentSelection::from_selection(
                            &view.selection,
                        ))
                    })
                    .collect::<Vec<_>>();
                Ok(json!({ "count": selections.len(), "selections": selections }))
            }
            tools::MAP_SELECTION_WRITE_TOOL => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let result = self.map_selection_write(
                    &project_id,
                    state.baseline.width,
                    state.baseline.height,
                    args,
                )?;
                // Rebind this session's copy of the palette right away.
                candidates.state(&project_id, &self.session_id)?;
                Ok(result)
            }
            "map_objects_read" => {
                let layer = str_arg(args, "layer")?;
                let offset = usize_arg_default(args, "offset", 0)?;
                let limit = usize_arg_default(args, "limit", 100)?.min(500);
                let state = candidates.state(&project_id, &self.session_id)?;
                let map = candidates.current_map(&project_id, &self.session_id)?;
                let page = map_objects_page(
                    &map,
                    candidates.starcraft_path()?.as_path(),
                    &state.revision_key,
                    &state.baseline.file_sha256,
                    layer,
                    offset,
                    limit,
                )?;
                candidates.annotate_object_page(&project_id, &self.session_id, page)
            }
            "map_render" => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let map = candidates.current_map(&project_id, &self.session_id)?;
                render_map_tool(&map, &state, args, candidates.starcraft_path()?.as_path())
            }
            "map_terrain_read" => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let map = candidates.current_map(&project_id, &self.session_id)?;
                terrain_read_tool(&map, &state, args)
            }
            "map_palette_query" => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let request = map_palette_catalog_request(args, state.baseline.tileset.era())?;
                let result = isom::catalog_query(
                    &candidates.starcraft_path()?,
                    request.to_string().as_bytes(),
                )
                .map_err(|error| error.to_string())?;
                let value: Value =
                    serde_json::from_str(&result).map_err(|error| error.to_string())?;
                enforce_map_palette_result_bound(value)
            }
            "map_tile_info" => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let tile_id = usize_arg_default(args, "tileId", usize::MAX)?;
                let request = json!({
                    "schema": "eud-map-catalog/1",
                    "kind": "tiles",
                    "tileset": state.baseline.tileset.era(),
                    "offset": tile_id,
                    "limit": 1,
                });
                let result = isom::catalog_query(
                    &candidates.starcraft_path()?,
                    request.to_string().as_bytes(),
                )
                .map_err(|error| error.to_string())?;
                let value: Value =
                    serde_json::from_str(&result).map_err(|error| error.to_string())?;
                value["entries"]
                    .as_array()
                    .and_then(|entries| entries.first())
                    .cloned()
                    .ok_or_else(|| format!("tile {tile_id} does not exist in this tileset"))
            }
            "map_analyze" | "map_candidate_diff" => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let revision = state
                    .revisions
                    .iter()
                    .find(|revision| revision.revision == state.current_revision);
                Ok(json!({
                    "candidateRevision": state.current_revision,
                    "stale": state.stale,
                    "diff": revision.map(|revision| &revision.diff),
                    "verification": revision.map(|revision| &revision.verification),
                }))
            }
            "map_draft_begin" => candidates.draft_begin(&project_id, &self.session_id, request_id),
            "map_stamp_preview" => {
                let input: crate::map_stamp::StampPreviewInput =
                    serde_json::from_value(args.clone())
                        .map_err(|error| format!("invalid map_stamp_preview arguments: {error}"))?;
                let source = candidates.normalize_stamp_tool_source(
                    &project_id,
                    &self.session_id,
                    request_id,
                    &input.source,
                )?;
                serde_json::to_value(candidates.draft_stamp_preview(
                    &project_id,
                    &self.session_id,
                    request_id,
                    &source,
                    &input.destinations,
                )?)
                .map_err(|error| error.to_string())
            }
            "map_stamp_place" => {
                let input: crate::map_stamp::StampPlaceInput = serde_json::from_value(args.clone())
                    .map_err(|error| format!("invalid map_stamp_place arguments: {error}"))?;
                let source = candidates.normalize_stamp_tool_source(
                    &project_id,
                    &self.session_id,
                    request_id,
                    &input.source,
                )?;
                serde_json::to_value(candidates.draft_stamp_place(
                    &project_id,
                    &self.session_id,
                    request_id,
                    &source,
                    &input.destinations,
                    input.collision_policy,
                )?)
                .map_err(|error| error.to_string())
            }
            "map_draft_patch" => {
                let operations: Vec<crate::map_model::MapOperation> = serde_json::from_value(
                    args.get("operations")
                        .cloned()
                        .ok_or_else(|| "map_draft_patch requires operations".to_string())?,
                )
                .map_err(|error| format!("invalid map draft operations: {error}"))?;
                candidates.draft_patch(&project_id, &self.session_id, request_id, operations)
            }
            "map_properties_patch" => {
                let input: crate::map_candidate::MapPropertiesPatchInput =
                    serde_json::from_value(args.clone())
                        .map_err(|error| format!("invalid map properties patch: {error}"))?;
                candidates.draft_properties_patch(&project_id, &self.session_id, request_id, &input)
            }
            "map_image_place" => {
                let input: crate::map_image::MapImagePlaceInput =
                    serde_json::from_value(args.clone())
                        .map_err(|error| format!("invalid map_image_place arguments: {error}"))?;
                let binding = self.map_image_binding(request_id, &input.image_ref)?;
                if binding.session_id != self.session_id || binding.request_id != request_id {
                    return Err(
                        "imageRef belongs to another Map Agent session or request".to_string()
                    );
                }
                let state = candidates.state(&project_id, &self.session_id)?;
                if binding.candidate_revision_key != state.revision_key
                    || binding.baseline_hash != state.baseline.file_sha256
                {
                    return Err("imageRef belongs to another candidate revision".to_string());
                }
                if !candidates.request_has_draft(&self.session_id, request_id)? {
                    candidates.draft_begin(&project_id, &self.session_id, request_id)?;
                }
                let (authority, expected_revision, draft) =
                    candidates.image_request_context(&project_id, &self.session_id, request_id)?;
                let starcraft_path = candidates.starcraft_path()?;
                let conversion = self.services.map_images.convert(
                    &self.session_id,
                    &binding.attachment,
                    input.placement(),
                    crate::map_image::MapImageMapContext {
                        map_path: &draft,
                        revision: &expected_revision,
                        authority: &authority,
                        starcraft_path: &starcraft_path,
                    },
                )?;
                if conversion.report.protected_conflicts != 0 {
                    return Err(format!(
                        "map_image_place changes {} protected terrain cell(s)",
                        conversion.report.protected_conflicts
                    ));
                }
                if conversion.report.outside_authority_conflicts != 0 {
                    return Err(format!(
                        "map_image_place changes {} cell(s) outside the current terrain authority",
                        conversion.report.outside_authority_conflicts
                    ));
                }
                let report = conversion.report;
                let patch = candidates.draft_patch_image(
                    &project_id,
                    &self.session_id,
                    request_id,
                    conversion.operation,
                    conversion.metadata,
                )?;
                self.update_placed_images(request_id, |placed| {
                    placed.insert(input.image_ref.clone());
                });
                Ok(json!({
                    "ok": true,
                    "imageRef": input.image_ref,
                    "report": report,
                    "draft": patch,
                }))
            }
            "map_draft_render" => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let map = candidates.draft_map(&self.session_id, request_id)?;
                render_map_tool(&map, &state, args, candidates.starcraft_path()?.as_path())
            }
            "map_draft_terrain_read" => {
                let state = candidates.state(&project_id, &self.session_id)?;
                let map = candidates.draft_map(&self.session_id, request_id)?;
                terrain_read_tool(&map, &state, args)
            }
            "map_draft_analyze" => serde_json::to_value(candidates.draft_analyze(
                &project_id,
                &self.session_id,
                request_id,
            )?)
            .map_err(|error| error.to_string()),
            "map_draft_reset" => {
                let result = candidates.draft_reset(&project_id, &self.session_id, request_id)?;
                self.update_placed_images(request_id, BTreeSet::clear);
                Ok(result)
            }
            "map_candidate_finalize" => {
                let unplaced = self.unplaced_required_images(request_id);
                if !unplaced.is_empty() {
                    return Err(format!(
                        "photo placement was requested: place {} on the draft with map_image_place before finalizing; never redraw a photo with terrain patches",
                        unplaced.join(", ")
                    ));
                }
                serde_json::to_value(candidates.finalize(
                    &project_id,
                    &self.session_id,
                    request_id,
                )?)
                .map_err(|error| error.to_string())
            }
            _ => Err(format!("unknown Map Agent tool '{tool}'")),
        }
    }

    fn dispatch(&self, request_id: &str, tool: &str, args: &Value) -> Result<Value, String> {
        match tool {
            tools::TASK_PROGRESS_UPDATE_TOOL => {
                let invocation = self.workflow_progress_request(request_id, args)?;
                let executor = self
                    .workflow_progress_executor
                    .lock()
                    .clone()
                    .ok_or_else(|| "task progress executor is unavailable".to_string())?;
                executor(invocation)
            }
            // ---- read tools (no journal) ----
            "project_status" => {
                let project = self.services.native().open()?;
                let status = project.status()?;
                Ok(json!({
                    "status": {
                        "name": status.name,
                        "root": status.root,
                        "sourceMap": status.source_map,
                        "outputMap": status.output_map,
                        "revision": status.revision,
                    },
                    "mainFile": status.main_file,
                    "pythonEntrypoints": project.manifest().python_entrypoints.clone(),
                    "pythonDependencies": project.manifest().python_dependencies.clone(),
                    "pythonLock": project.manifest().python_lock.clone(),
                }))
            }
            "list_files" => {
                let files = self.services.native().list_files()?;
                let items: Vec<Value> = files
                    .into_iter()
                    .map(|file| {
                        json!({ "path": file.path, "ftype": file.file_type, "settable": file.settable })
                    })
                    .collect();
                Ok(json!({ "count": items.len(), "files": items }))
            }
            "read_file" => {
                let path = str_arg(args, "path")?;
                let content = self.services.native().read_source(path)?;
                ranged_file_result(path, &content, args)
            }
            tools::BUILD_LOG_READ_TOOL => {
                let project = self.services.native().open()?;
                let path = crate::native_build::build_log_path(project.root());
                let content = match std::fs::read(&path) {
                    Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Err(format!(
                            "이 프로젝트에는 아직 빌드 로그({})가 없습니다. build_run을 먼저 실행하세요.",
                            crate::native_build::BUILD_LOG_RELATIVE_PATH
                        ));
                    }
                    Err(error) => {
                        return Err(format!(
                            "빌드 로그({})를 읽지 못했습니다: {error}",
                            crate::native_build::BUILD_LOG_RELATIVE_PATH
                        ));
                    }
                };
                build_log_page(&content, args)
            }
            // The pure-IO tools need the root, not the manifest: they are the
            // same filesystem Codex and Claude Code already edit natively.
            name if tools::is_fs_tool(name) => {
                let root = self.services.native().project_root()?;
                let root = std::fs::canonicalize(&root)
                    .map_err(|error| format!("프로젝트 루트를 확인하지 못했습니다: {error}"))?;
                match name {
                    tools::FS_READ_TOOL => crate::fs_tools::read(&root, args),
                    tools::FS_WRITE_TOOL => crate::fs_tools::write(&root, args),
                    tools::FS_EDIT_TOOL => crate::fs_tools::edit(&root, args),
                    tools::FS_GLOB_TOOL => crate::fs_tools::glob(&root, args),
                    _ => crate::fs_tools::grep(&root, args),
                }
            }
            tools::PYTHON_DEPENDENCIES_PREPARE_TOOL => {
                let values = array_arg(args, "dependencies")?;
                let dependencies = values
                    .iter()
                    .map(|value| {
                        value.as_str().map(str::to_string).ok_or_else(|| {
                            "dependencies에는 문자열만 사용할 수 있습니다.".to_string()
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let project_id = self
                    .current_project_id()
                    .ok_or_else(|| "현재 에이전트 프로젝트가 열려 있지 않습니다.".to_string())?;
                let bridge = self
                    .cancellation
                    .lock()
                    .clone()
                    .map(ProcessCancellationBridge::new);
                serde_json::to_value(
                    self.services
                        .native()
                        .prepare_python_dependencies_with_cancellation(
                            &self.session_id,
                            &project_id,
                            dependencies,
                            bridge.as_ref().map(ProcessCancellationBridge::token),
                        )?,
                )
                .map_err(|error| {
                    format!("Python 의존성 준비 결과를 직렬화하지 못했습니다: {error}")
                })
            }
            "dat_get" => {
                let items = array_arg(args, "items")?;
                let mut targets = Vec::with_capacity(items.len());
                let mut metadata = Vec::with_capacity(items.len());
                for item in items {
                    let (dat, param, obj_id) = (
                        str_arg(item, "dat")?,
                        str_arg(item, "param")?,
                        i64_arg(item, "objId")?,
                    );
                    let object_id = u32::try_from(obj_id)
                        .map_err(|_| "objId must be a non-negative integer".to_string())?;
                    targets.push(DatTarget::Dat {
                        dat: dat.to_string(),
                        object_id,
                        field: param.to_string(),
                    });
                    metadata.push((dat, param, obj_id));
                }
                let values = self.services.native().dat_values(&targets)?;
                let results: Vec<_> = targets
                    .iter()
                    .zip(metadata)
                    .map(|(target, (dat, param, obj_id))| {
                        json!({
                            "dat": dat,
                            "param": param,
                            "objId": obj_id,
                            "ok": true,
                            "value": dat_scalar_json(&values[target]),
                        })
                    })
                    .collect();
                Ok(json!({"count": results.len(), "results": results}))
            }
            "xdat_get" => {
                let items = array_arg(args, "items")?;
                let mut targets = Vec::with_capacity(items.len());
                let mut metadata = Vec::with_capacity(items.len());
                for item in items {
                    let (dat, name, obj_id) = (
                        str_arg(item, "dat")?,
                        str_arg(item, "name")?,
                        i64_arg(item, "objId")?,
                    );
                    let object_id = u32::try_from(obj_id)
                        .map_err(|_| "objId must be a non-negative integer".to_string())?;
                    targets.push(DatTarget::Xdat {
                        dat: dat.to_string(),
                        object_id,
                        field: name.to_string(),
                    });
                    metadata.push((dat, name, obj_id));
                }
                let values = self.services.native().dat_values(&targets)?;
                let results: Vec<_> = targets
                    .iter()
                    .zip(metadata)
                    .map(|(target, (dat, name, obj_id))| {
                        json!({
                            "dat": dat,
                            "name": name,
                            "objId": obj_id,
                            "ok": true,
                            "value": dat_scalar_json(&values[target]),
                        })
                    })
                    .collect();
                Ok(json!({"count": results.len(), "results": results}))
            }
            "tbl_get" => {
                let items = array_arg(args, "items")?;
                let targets: Result<Vec<_>, String> = items
                    .iter()
                    .map(|item| {
                        u32::try_from(i64_arg(item, "index")?)
                            .map(DatTarget::Tbl)
                            .map_err(|_| "index must be a non-negative integer".to_string())
                    })
                    .collect();
                let targets = targets?;
                let values = self.services.native().dat_values(&targets)?;
                let results: Vec<_> = targets
                    .iter()
                    .map(|target| match target {
                        DatTarget::Tbl(index) => json!({
                            "index": index,
                            "ok": true,
                            "value": dat_scalar_json(&values[target]),
                        }),
                        _ => unreachable!(),
                    })
                    .collect();
                Ok(json!({"count": results.len(), "results": results}))
            }
            "req_get" => {
                let items = array_arg(args, "items")?;
                let mut targets = Vec::with_capacity(items.len());
                for item in items {
                    let dat = str_arg(item, "dat")?;
                    let object_id = u32::try_from(i64_arg(item, "objId")?)
                        .map_err(|_| "objId must be a non-negative integer".to_string())?;
                    targets.push(DatTarget::Requirement {
                        dat: dat.to_string(),
                        object_id,
                    });
                }
                let values = self.services.native().dat_values(&targets)?;
                let results: Vec<_> = targets
                    .iter()
                    .map(|target| match target {
                        DatTarget::Requirement { dat, object_id } => json!({
                            "dat": dat,
                            "objId": object_id,
                            "ok": true,
                            "value": dat_scalar_json(&values[target]),
                        }),
                        _ => unreachable!(),
                    })
                    .collect();
                Ok(json!({"count": results.len(), "results": results}))
            }
            "btn_get" => {
                let items = array_arg(args, "items")?;
                let targets: Result<Vec<_>, String> = items
                    .iter()
                    .map(|item| {
                        u32::try_from(i64_arg(item, "setId")?)
                            .map(DatTarget::Button)
                            .map_err(|_| "setId must be a non-negative integer".to_string())
                    })
                    .collect();
                let targets = targets?;
                let values = self.services.native().dat_values(&targets)?;
                let results: Vec<_> = targets
                    .iter()
                    .map(|target| match target {
                        DatTarget::Button(set_id) => json!({
                            "setId": set_id,
                            "ok": true,
                            "csv": dat_scalar_json(&values[target]),
                        }),
                        _ => unreachable!(),
                    })
                    .collect();
                Ok(json!({"count": results.len(), "results": results}))
            }
            crate::tools::ISCRIPT_INFO_TOOL => {
                let ids = array_arg(args, "ids")?;
                let mut script_ids = Vec::with_capacity(ids.len());
                for value in ids {
                    let raw = value
                        .as_i64()
                        .ok_or_else(|| "ids must be integers".to_string())?;
                    script_ids.push(
                        u16::try_from(raw)
                            .map_err(|_| format!("iscript id {raw} is outside 0..65535"))?,
                    );
                }
                let starcraft = crate::map_context::resolve_starcraft_path(&self.services.dirs)?;
                let bytes = isom::game_asset(&starcraft, crate::iscript::ISCRIPT_ASSET).map_err(
                    |error| format!("iscript.bin could not be read from StarCraft data: {error}"),
                )?;
                let iscript = crate::iscript::Iscript::parse(bytes)?;
                let scripts: Vec<_> = script_ids
                    .iter()
                    .map(|id| iscript.script(*id))
                    .collect::<Result<_, _>>()?;
                let users = self.images_by_iscript()?;
                // Name only the images actually listed, so one call reads the GRP
                // table at most once and never for the whole 999-entry table.
                let listed: Vec<u32> = scripts
                    .iter()
                    .flat_map(|script| {
                        users
                            .get(&i64::from(script.id))
                            .map(Vec::as_slice)
                            .unwrap_or_default()
                            .iter()
                            .take(crate::tools::ISCRIPT_INFO_MAX_IMAGES)
                            .copied()
                    })
                    .collect();
                let grp = self.image_grp_names(&starcraft, &listed)?;
                let results: Vec<_> = scripts
                    .iter()
                    .map(|script| {
                        let images = users
                            .get(&i64::from(script.id))
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        let shown: Vec<_> = images
                            .iter()
                            .take(crate::tools::ISCRIPT_INFO_MAX_IMAGES)
                            .map(|image_id| {
                                json!({
                                    "imageId": image_id,
                                    "grp": grp.get(image_id).cloned().unwrap_or_default(),
                                })
                            })
                            .collect();
                        json!({
                            "id": script.id,
                            "type": script.declared_type,
                            "headerOffset": script.header_offset,
                            "slotCount": script.slots.len(),
                            "slots": script
                                .slots
                                .iter()
                                .map(|slot| json!({
                                    "index": slot.index,
                                    "name": slot.name,
                                    "present": slot.present,
                                }))
                                .collect::<Vec<_>>(),
                            "usedBy": {
                                "total": images.len(),
                                "omitted": images.len().saturating_sub(shown.len()),
                                "images": shown,
                            },
                        })
                    })
                    .collect();
                Ok(json!({
                    "schema": "eud-iscript/1",
                    "count": results.len(),
                    "scripts": results,
                }))
            }
            "settings_get" => {
                let (scope, key) = (str_arg(args, "scope")?, str_arg(args, "key")?);
                let config = self
                    .services
                    .dirs
                    .load_config()
                    .map_err(|error| error.to_string())?;
                let project = self.services.native().open()?;
                let value = match (scope, key) {
                    ("project", "OpenMapName") => project.manifest().source_map.clone(),
                    ("project", "SaveMapName") => project.manifest().output_map.clone(),
                    ("project", "UseCustomtbl") => {
                        project.manifest().settings.use_custom_tbl.to_string()
                    }
                    ("project", "OutputTitle") => project
                        .manifest()
                        .settings
                        .output_title
                        .clone()
                        .unwrap_or_default(),
                    ("project", "ReleaseTitle") => project
                        .manifest()
                        .settings
                        .release_title
                        .clone()
                        .unwrap_or_default(),
                    ("program", "euddraft") => config.euddraft_path,
                    ("program", "starcraft") => config.starcraft_path,
                    _ => return Err(format!("unsupported native setting {scope}.{key}")),
                };
                Ok(json!({ "value": value }))
            }
            "plugins_list" => {
                let plugins = self.services.native().open()?.manifest().plugins.clone();
                Ok(json!({ "plugins": plugins }))
            }
            tools::MAP_INFO_TOOL => {
                let map_path = self.services.native().source_map_path()?;
                tools::map_info_path(&map_path, args).map_err(stringify)
            }
            tools::MAP_MINIMAP_TOOL => {
                let map_path = self.services.native().source_map_path()?;
                let starcraft = minimap_starcraft_path(&self.services.dirs, args)?;
                tools::map_minimap_path(&map_path, &starcraft, args).map_err(stringify)
            }
            tools::MAP_SOUND_LIST_TOOL => self.map_sound_list(request_id),
            tools::AUDIO_FFMPEG_TOOL => self.audio_ffmpeg(request_id, args),
            tools::AUDIO_FROM_PROJECT_TOOL => self.audio_from_project(request_id, args),
            tools::SEARCH_DOCS_TOOL => Ok(self.search_docs(args)),
            tools::DOCS_GET_TOOL => self.docs_get(args),
            tools::RELEASE_HISTORY_TOOL => self.release_history(),

            // ---- write tools (journaled) ----
            "dat_patch" => {
                let changes: Vec<NativeDatChange> = serde_json::from_value(
                    args.get("changes")
                        .cloned()
                        .ok_or_else(|| "missing argument 'changes'".to_string())?,
                )
                .map_err(|error| format!("invalid dat_patch changes: {error}"))?;
                let patch = NativeDatPatch {
                    changes: changes.clone(),
                };
                let revision = self.services.native().apply_dat_patch(&patch)?;
                for change in changes {
                    self.record_native_dat_change(request_id, &change)?;
                }
                Ok(json!({
                    "ok": true,
                    "changeCount": patch.changes.len(),
                    "revision": revision,
                }))
            }
            "file_create" => self.file_create(request_id, args),
            "file_write" => self.file_write(request_id, args),
            "file_edit" => self.file_edit(request_id, args),
            "file_rename" => self.file_rename(request_id, args),
            "file_delete" => self.file_delete(request_id, args),
            "file_move" => self.file_move(request_id, args),
            "mkdir" => self.mkdir(request_id, args),
            "set_main" => self.set_main(request_id, args),
            "settings_set" => self.settings_set(request_id, args),
            tools::RELEASE_PREPARE_TOOL => self.release_prepare(request_id, args),
            "plugin_add" => self.plugin_add(request_id, args),
            "plugin_edit" => self.plugin_edit(request_id, args),
            "plugin_remove" => self.plugin_remove(request_id, args),
            "plugin_move" => self.plugin_move(request_id, args),
            tools::MAP_TEST_RUN_TOOL => self.map_test_run(request_id, args),
            tools::GAME_OPEN_TOOL => self.game_open(args),
            tools::GAME_LIST_TOOL => self.game_list(),
            tools::GAME_EVAL_TOOL => self.game_eval(args),
            tools::GAME_CLOSE_TOOL => self.game_close(args),
            tools::BUILD_RUN_TOOL => {
                let started = Instant::now();
                let project_id = self
                    .current_project_id()
                    .ok_or_else(|| "현재 에이전트 프로젝트가 열려 있지 않습니다.".to_string())?;
                let input_revision = self.services.native().open()?.revision()?;
                {
                    let state = self.request_state.lock();
                    let state = state
                        .as_ref()
                        .filter(|state| state.request_id == request_id)
                        .ok_or_else(|| format!("request state for {request_id} is missing"))?;
                    if state.build_blocked_for_revision(&input_revision) {
                        return Err(format!(
                            "build_run no-progress: revision `{input_revision}` is blocked until a canonical input change produces a new revision."
                        ));
                    }
                }
                let bridge = self
                    .cancellation
                    .lock()
                    .clone()
                    .map(ProcessCancellationBridge::new);
                let result = self.services.native().build_with_cancellation(
                    &project_id,
                    bridge.as_ref().map(ProcessCancellationBridge::token),
                )?;
                *self.sound_build_required.lock() = false;
                let progress = {
                    let mut state = self.request_state.lock();
                    let state = state
                        .as_mut()
                        .filter(|state| state.request_id == request_id)
                        .ok_or_else(|| format!("request state for {request_id} is missing"))?;
                    state.record_build(input_revision, &result)
                };
                let checked_map = result
                    .ok
                    .then(|| PathBuf::from(&result.artifacts.output_map));
                let mut value = build_run_observation(result)?;
                if let Some(map) = checked_map {
                    self.games.clear();
                    let runtime = self.map_runtime_check(
                        &map,
                        started,
                        bridge.as_ref().map(ProcessCancellationBridge::token),
                    );
                    self.record_map_check(request_id, runtime.as_ref());
                    if let Some(runtime) = runtime {
                        value
                            .as_object_mut()
                            .ok_or_else(|| "failed to serialize build result object".to_string())?
                            .insert("runtime".to_string(), runtime);
                    }
                }
                let (progress, no_progress_reason) = match progress {
                    tools::BuildProgressOutcome::Progress(progress) => (progress, None),
                    tools::BuildProgressOutcome::NoProgress { progress, reason } => {
                        (progress, Some(reason))
                    }
                };
                value
                    .as_object_mut()
                    .ok_or_else(|| "failed to serialize build result object".to_string())?
                    .insert(
                        "buildProgress".to_string(),
                        json!({
                            "inputRevision": progress.input_revision,
                            "diagnosticsFingerprint": progress.diagnostics_fingerprint,
                            "errorCount": progress.error_count,
                            "success": progress.success,
                            "consecutiveNoProgress": progress.consecutive_no_progress,
                        }),
                    );
                *self.last_build_result.lock() = Some(value.clone());
                if let Some(reason) = no_progress_reason {
                    return Err(reason);
                }
                Ok(value)
            }
            "location_write" => {
                let map_path = self.services.native().source_map_path()?;
                let chk = isom::chk_extract(&map_path).map_err(|error| error.to_string())?;
                tools::location_write_apply(
                    &self.services.map_safe,
                    &self.services.journal,
                    request_id,
                    &map_path,
                    &chk,
                    args,
                    epoch_secs(),
                )
                .map_err(stringify)
            }
            "player_setup" => {
                let map_path = self.services.native().source_map_path()?;
                tools::player_setup_apply(
                    &self.services.map_safe,
                    &self.services.journal,
                    request_id,
                    &map_path,
                    args,
                    epoch_secs(),
                )
                .map_err(stringify)
            }
            tools::SWITCH_WRITE_TOOL => {
                let map_path = self.services.native().source_map_path()?;
                let chk = isom::chk_extract(&map_path).map_err(|error| error.to_string())?;
                tools::switch_write_apply(
                    &self.services.map_safe,
                    &self.services.journal,
                    request_id,
                    &map_path,
                    &chk,
                    args,
                    epoch_secs(),
                )
                .map_err(stringify)
            }
            tools::MAP_TASK_STATUS_TOOL => self.map_task_status(args),
            tools::MAP_SELECTION_LIST_TOOL => {
                let selections = self
                    .services
                    .map_candidates()
                    .persistent_selections(&self.source_map_project_id()?)?
                    .iter()
                    .map(selection_summary)
                    .collect::<Vec<_>>();
                Ok(json!({ "count": selections.len(), "selections": selections }))
            }
            tools::MAP_SELECTION_READ_TOOL => {
                let selection_id = str_arg(args, "selectionId")?;
                let selection = self
                    .services
                    .map_candidates()
                    .persistent_selections(&self.source_map_project_id()?)?
                    .into_iter()
                    .find(|selection| selection.id == selection_id)
                    .ok_or_else(|| format!("selection '{selection_id}' does not exist"))?;
                serde_json::to_value(selection).map_err(|error| error.to_string())
            }
            tools::MAP_SELECTION_WRITE_TOOL => {
                let map_path = self.services.native().source_map_path()?;
                let chk = isom::chk_extract(&map_path).map_err(|error| error.to_string())?;
                let header = crate::chk::digest_chk(&chk).map;
                self.map_selection_write(
                    &self.source_map_project_id()?,
                    header.width,
                    header.height,
                    args,
                )
            }
            tools::MAP_TASK_DIFF_TOOL
            | tools::MAP_TASK_OBJECTS_TOOL
            | tools::MAP_TASK_RENDER_TOOL => self.map_task_candidate_read(tool, args),
            tools::MAP_TASK_APPLY_TOOL => {
                self.map_task_action(request_id, TeamTaskActionKind::Apply, args)
            }
            tools::MAP_TASK_DISCARD_TOOL => {
                self.map_task_action(request_id, TeamTaskActionKind::Discard, args)
            }
            tools::WORKER_START_TOOL => self.worker_start(request_id, args),
            tools::WORKER_STATUS_TOOL => self.worker_status(args),
            tools::WORKER_CANCEL_TOOL => self.worker_cancel(args),
            tools::WORKER_REVERT_TOOL => self.worker_revert(args),
            "propose_plan" => {
                let markdown = str_arg(args, "markdown")?.to_string();
                *self.pending_plan.lock() = Some((request_id.to_owned(), markdown));
                Ok(json!({
                    "ok": true,
                    "note": "Plan recorded for user review. Stop this turn now and wait for the user to approve before applying any change."
                }))
            }
            // The tool gate awaits these (`browser_for_run`); a synchronous
            // caller gets the reason instead of an unknown-tool error.
            other if tools::is_browser_tool(other) || tools::is_mapvault_tool(other) => Err(
                format!("`{other}` runs only through the provider tool gate of a foreground run"),
            ),
            other => Err(format!("unknown tool '{other}'")),
        }
    }

    /// Which images currently point at each iscript, keyed by the script id.
    ///
    /// The values are the project's EFFECTIVE `Iscript ID` (catalog baseline plus
    /// this project's sparse overrides), not stock StarCraft, so a script the
    /// project already repointed an image at is reported as in use.
    fn images_by_iscript(&self) -> Result<BTreeMap<i64, Vec<u32>>, String> {
        let native = self.services.native();
        let (first, last) = native.dat_field_range("images", IMAGE_ISCRIPT_FIELD)?;
        let targets: Vec<DatTarget> = (first..=last)
            .map(|object_id| DatTarget::Dat {
                dat: "images".to_string(),
                object_id,
                field: IMAGE_ISCRIPT_FIELD.to_string(),
            })
            .collect();
        let values = native.dat_values(&targets)?;
        let mut users: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
        for target in &targets {
            let DatTarget::Dat { object_id, .. } = target else {
                continue;
            };
            if let Some(DatScalar::Number(script)) = values.get(target) {
                users.entry(*script).or_default().push(*object_id);
            }
        }
        Ok(users)
    }

    /// The GRP file name of each given image, from `images.dat`'s GRP index into
    /// `images.tbl`. An image whose index is outside the table is left out rather
    /// than reported under a guessed name.
    fn image_grp_names(
        &self,
        starcraft: &Path,
        image_ids: &[u32],
    ) -> Result<BTreeMap<u32, String>, String> {
        if image_ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let targets: Vec<DatTarget> = image_ids
            .iter()
            .map(|object_id| DatTarget::Dat {
                dat: "images".to_string(),
                object_id: *object_id,
                field: IMAGE_GRP_FIELD.to_string(),
            })
            .collect();
        let values = self.services.native().dat_values(&targets)?;
        let table = crate::iscript::tbl_strings(
            &isom::game_asset(starcraft, crate::iscript::IMAGES_TBL_ASSET).map_err(|error| {
                format!("images.tbl could not be read from StarCraft data: {error}")
            })?,
        )?;
        let mut names = BTreeMap::new();
        for target in &targets {
            let DatTarget::Dat { object_id, .. } = target else {
                continue;
            };
            let Some(DatScalar::Number(index)) = values.get(target) else {
                continue;
            };
            // images.tbl indices are 1-based and 0 means "no GRP", while
            // `tbl_strings` returns the table 0-based.
            let Ok(index) = usize::try_from(*index) else {
                continue;
            };
            if let Some(name) = index.checked_sub(1).and_then(|entry| table.get(entry)) {
                names.insert(*object_id, name.clone());
            }
        }
        Ok(names)
    }

    // ---- write-tool helpers ----
    /// The project audio store is keyed by the project's local workspace id,
    /// a stable digest that survives folder moves; the request's project is
    /// only the display name and is never a valid store id.
    /// The project's audio store (`.eud-agent/audio`), for the active request.
    fn audio_store(&self, request_id: &str) -> Result<std::path::PathBuf, String> {
        if !self
            .request
            .lock()
            .as_ref()
            .is_some_and(|request| request.request_id == request_id)
        {
            return Err(format!("request {request_id} is not active"));
        }
        let workspace_id = self.workspace_manager().prepare_current()?.id;
        let root = self.project_root()?;
        self.services.audio.project_store(&root, &workspace_id)
    }

    fn map_sound_list(&self, request_id: &str) -> Result<Value, String> {
        let store = self.audio_store(request_id)?;
        let map_path = self.services.native().source_map_path()?;
        let chk = isom::chk_extract(&map_path)
            .map_err(|_| "저장된 맵의 사운드 목록을 읽을 수 없습니다.".to_string())?;
        let assets = map_asset_inventory(&map_path)?;
        let sounds = crate::chk::parse_sounds(&chk)
            .into_iter()
            .take(512)
            .map(|sound| {
                let asset_sha256 = assets.get(&sound.mpq_path.to_ascii_lowercase()).cloned();
                let managed = managed_sound_hash(&sound.mpq_path).is_some();
                let source = if managed {
                    self.services.audio.source_record(&store, &sound.mpq_path)?
                } else {
                    None
                };
                Ok(json!({
                    "soundIndex": sound.sound_index,
                    "mpqPath": sound.mpq_path,
                    "assetPresent": asset_sha256.is_some(),
                    "assetSha256": asset_sha256,
                    "managed": managed,
                    "sourceAvailable": source.is_some(),
                    "sourceName": source.as_ref().map(|source| source.source_display_name.clone()),
                    "originalDurationMs": source.as_ref().map(|source| source.source_duration_ms),
                    "volumePercent": source.as_ref().map(|source| source.effects.volume_percent),
                    "fadeInMs": source.as_ref().map(|source| source.effects.fade_in_ms),
                    "fadeOutMs": source.as_ref().map(|source| source.effects.fade_out_ms),
                }))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(json!({"sounds": sounds}))
    }

    /// Run one allowlisted FFmpeg audio job on request audioRefs and saved-map
    /// sounds, and bind every output as a new request audioRef. Only the
    /// request temp changes; the project and the map are never written.
    fn audio_ffmpeg(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        if self.kind != crate::session::SessionKind::Eps {
            return Err("audio_ffmpeg는 메인 EPS 대화에서만 사용할 수 있습니다.".to_string());
        }
        let plan = crate::audio::ffmpeg::parse_request(args)?;
        let request_temp = {
            let mut request = self.request.lock();
            let request = request
                .as_mut()
                .filter(|request| request.request_id == request_id)
                .ok_or_else(|| format!("request {request_id} is not active"))?;
            match request.audio_temp.clone() {
                Some(temp) => temp,
                None => {
                    let temp = self.services.audio.request_temp()?;
                    request.audio_temp = Some(temp.clone());
                    temp
                }
            }
        };
        let mut map_sounds: Option<(std::path::PathBuf, BTreeMap<String, String>, Vec<String>)> =
            None;
        let mut input_paths = Vec::with_capacity(plan.inputs.len());
        let mut input_origins = Vec::with_capacity(plan.inputs.len());
        for (index, input) in plan.inputs.iter().enumerate() {
            let path = match input {
                crate::audio::ffmpeg::FfmpegInput::AudioRef(audio_ref) => {
                    let binding = self.audio_binding(request_id, audio_ref).map_err(|_| {
                        format!(
                            "inputs[{index}].audioRef '{audio_ref}'는 이 요청에 바인딩되어 있지 않습니다. [audio attachments]나 이 요청의 audio_ffmpeg 결과에 있는 audio-N만 쓸 수 있습니다."
                        )
                    })?;
                    input_origins.push(binding.origins());
                    binding.verified_source_path()?
                }
                crate::audio::ffmpeg::FfmpegInput::MpqPath(mpq_path) => {
                    if map_sounds.is_none() {
                        let map_path = self.services.native().source_map_path()?;
                        let inventory = map_asset_inventory(&map_path)?;
                        let chk = isom::chk_extract(&map_path).map_err(|_| {
                            "저장된 맵의 사운드 목록을 읽을 수 없습니다.".to_string()
                        })?;
                        let registered = crate::chk::parse_sounds(&chk)
                            .into_iter()
                            .map(|sound| sound.mpq_path)
                            .collect();
                        map_sounds = Some((map_path, inventory, registered));
                    }
                    let (map_path, inventory, registered) =
                        map_sounds.as_ref().expect("map sounds were just loaded");
                    let key = mpq_path.to_ascii_lowercase();
                    if !registered
                        .iter()
                        .any(|registered| registered.to_ascii_lowercase() == key)
                    {
                        return Err(format!(
                            "inputs[{index}].mpqPath '{mpq_path}'는 저장된 맵의 WAV 등록에 없습니다. map_sound_list의 mpqPath를 그대로 쓰세요."
                        ));
                    }
                    let expected_sha256 = inventory.get(&key).ok_or_else(|| {
                        format!(
                            "inputs[{index}].mpqPath '{mpq_path}'의 MPQ 자산이 저장된 맵에 없습니다 (assetPresent=false)."
                        )
                    })?;
                    self.emit_progress(
                        crate::ipc::ProgressStage::AudioProbe,
                        "저장된 맵에서 사운드 자산을 읽고 있습니다.",
                    );
                    let bytes = isom::map_asset(
                        map_path,
                        mpq_path,
                        crate::attachment::MAX_AUDIO_BYTES,
                    )
                    .map_err(|error| {
                        format!("inputs[{index}].mpqPath '{mpq_path}'를 맵에서 읽을 수 없습니다: {error}")
                    })?;
                    if format!("{:x}", Sha256::digest(&bytes)) != *expected_sha256 {
                        return Err(format!(
                            "inputs[{index}].mpqPath '{mpq_path}'의 bytes가 맵 inventory checksum과 다릅니다."
                        ));
                    }
                    let extension = key.rsplit_once('.').map_or("", |(_, extension)| extension);
                    let staged = self.services.audio.stage_request_input(
                        &request_temp,
                        extension,
                        &bytes,
                    )?;
                    // A map sound the store knows descends from its recorded
                    // originals; any other is its own original.
                    let store = self.audio_store(request_id)?;
                    let origins = match self.services.audio.sound_origins(&store, mpq_path)? {
                        Some(origins) => origins,
                        None => vec![crate::audio::AudioOrigin {
                            path: staged.clone(),
                            sha256: expected_sha256.clone(),
                            name: mpq_path
                                .rsplit(['\\', '/'])
                                .next()
                                .unwrap_or(mpq_path)
                                .to_string(),
                            record: None,
                        }],
                    };
                    input_origins.push(origins);
                    staged
                }
            };
            input_paths.push(path);
        }

        self.emit_progress(
            crate::ipc::ProgressStage::AudioTranscode,
            "FFmpeg로 오디오를 처리하고 있습니다.",
        );
        let cancellation = self.cancellation.lock().clone();
        let mut bindings = self.services.audio.run_ffmpeg(
            &plan,
            &input_paths,
            &input_origins,
            request_temp,
            cancellation.as_ref(),
        )?;
        self.emit_progress(
            crate::ipc::ProgressStage::AudioValidate,
            "FFmpeg 출력 오디오를 검증했습니다.",
        );
        let mut request = self.request.lock();
        let request = request
            .as_mut()
            .filter(|request| request.request_id == request_id)
            .ok_or_else(|| format!("request {request_id} ended while audio_ffmpeg was running"))?;
        let start = request.audio_refs.len();
        let mut outputs = Vec::with_capacity(bindings.len());
        for (offset, binding) in bindings.iter_mut().enumerate() {
            binding.audio_ref = format!("audio-{}", start + offset + 1);
            if request.audio_refs.contains_key(&binding.audio_ref) {
                return Err("audioRef 번호가 이미 사용 중입니다.".to_string());
            }
            outputs.push(json!({
                "audioRef": binding.audio_ref,
                "name": binding.descriptor.name,
                "durationMs": binding.probe.duration_ms,
                "codec": binding.probe.codec,
                "channels": binding.probe.channels,
                "sampleRate": binding.probe.sample_rate,
                "bytes": binding.descriptor.size,
            }));
        }
        for binding in bindings {
            request
                .audio_refs
                .insert(binding.audio_ref.clone(), binding);
        }
        Ok(json!({"outputs": outputs}))
    }

    /// Bind audio files from the project root as request audioRefs. Each file
    /// is copied into the request temp first, so the binding's source checksum
    /// holds even if the project file changes before it is imported.
    fn audio_from_project(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        if self.kind != crate::session::SessionKind::Eps {
            return Err("audio_from_project는 메인 EPS 대화에서만 사용할 수 있습니다.".to_string());
        }
        let mut paths = Vec::new();
        for (index, value) in array_arg(args, "paths")?.iter().enumerate() {
            let path = value
                .as_str()
                .ok_or_else(|| format!("paths[{index}]는 문자열이어야 합니다."))?;
            paths.push(path);
        }
        if paths.is_empty() || paths.len() > tools::MAX_PROJECT_AUDIO_FILES {
            return Err(format!(
                "paths는 1~{}개여야 합니다 (현재 {}개).",
                tools::MAX_PROJECT_AUDIO_FILES,
                paths.len()
            ));
        }
        let root = self.services.native().project_root()?;
        let root = std::fs::canonicalize(&root)
            .map_err(|error| format!("프로젝트 루트를 확인하지 못했습니다: {error}"))?;
        let mut resolved: Vec<(String, PathBuf)> = Vec::with_capacity(paths.len());
        let mut total_bytes = 0u64;
        for (index, path) in paths.iter().enumerate() {
            let (relative, absolute) = crate::fs_tools::resolve(&root, path)
                .map_err(|error| format!("paths[{index}] '{path}': {error}"))?;
            if resolved
                .iter()
                .any(|(seen, _)| seen.eq_ignore_ascii_case(&relative))
            {
                return Err(format!(
                    "paths[{index}] '{relative}'가 중복되었습니다. 각 파일은 한 번만 넣으세요."
                ));
            }
            let metadata = std::fs::metadata(&absolute).map_err(|_| {
                format!("paths[{index}] '{relative}' 파일이 없습니다. fs_glob으로 정확한 경로를 확인하세요.")
            })?;
            if !metadata.is_file() {
                return Err(format!(
                    "paths[{index}] '{relative}'는 파일이 아닙니다. 폴더는 fs_glob(예: \"{relative}/*.mp3\")으로 파일 목록을 얻은 뒤 파일 경로를 넣으세요."
                ));
            }
            let size = metadata.len();
            if size == 0 || size > crate::attachment::MAX_AUDIO_BYTES as u64 {
                return Err(format!(
                    "paths[{index}] '{relative}'는 비어 있거나 64 MiB를 넘습니다 ({size} bytes)."
                ));
            }
            total_bytes += size;
            if total_bytes > MAX_PROJECT_AUDIO_TOTAL_BYTES {
                return Err(
                    "한 번에 바인딩하는 오디오는 합계 512 MiB 이하여야 합니다. 나누어 호출하세요."
                        .to_string(),
                );
            }
            resolved.push((relative, absolute));
        }

        let request_temp = self.request_audio_temp(request_id)?;
        let cancellation = self.cancellation.lock().clone();
        let mut bindings = Vec::with_capacity(resolved.len());
        for (index, (relative, absolute)) in resolved.iter().enumerate() {
            let bytes = std::fs::read(absolute).map_err(|error| {
                format!("paths[{index}] '{relative}'를 읽지 못했습니다: {error}")
            })?;
            if bytes.is_empty() || bytes.len() > crate::attachment::MAX_AUDIO_BYTES {
                return Err(format!(
                    "paths[{index}] '{relative}'는 비어 있거나 64 MiB를 넘습니다."
                ));
            }
            let detected = crate::attachment::detect_audio(&bytes).ok_or_else(|| {
                format!(
                    "paths[{index}] '{relative}'는 지원하는 오디오 파일이 아닙니다 (WAV/OGG/FLAC/MP3/AAC/M4A/AIFF/WMA)."
                )
            })?;
            let name = relative
                .rsplit_once('/')
                .map_or(relative.as_str(), |(_, name)| name)
                .to_string();
            bindings.push(self.stage_audio_binding(
                &request_temp,
                name,
                detected,
                &bytes,
                cancellation.as_ref(),
                "프로젝트 오디오 스트림을 확인하고 있습니다.",
                &format!("paths[{index}] '{relative}'"),
            )?);
        }

        let mut outputs =
            self.register_audio_bindings(request_id, bindings, "audio_from_project")?;
        for (output, (relative, _)) in outputs.iter_mut().zip(&resolved) {
            output["path"] = json!(relative);
        }
        Ok(json!({"outputs": outputs}))
    }

    /// The request's audio temp folder, created on first use.
    fn request_audio_temp(
        &self,
        request_id: &str,
    ) -> Result<Arc<crate::audio::RequestAudioTemp>, String> {
        let mut request = self.request.lock();
        let request = request
            .as_mut()
            .filter(|request| request.request_id == request_id)
            .ok_or_else(|| format!("request {request_id} is not active"))?;
        match request.audio_temp.clone() {
            Some(temp) => Ok(temp),
            None => {
                let temp = self.services.audio.request_temp()?;
                request.audio_temp = Some(temp.clone());
                Ok(temp)
            }
        }
    }

    /// Copy audio `bytes` (already recognized as `(mime, extension)`) into
    /// the request temp and probe it into an unnumbered binding. A probe
    /// failure is reported as `<context>: <error>`.
    #[allow(clippy::too_many_arguments)]
    fn stage_audio_binding(
        &self,
        request_temp: &Arc<crate::audio::RequestAudioTemp>,
        name: String,
        (mime, extension): (&str, &str),
        bytes: &[u8],
        cancellation: Option<&tokio::sync::watch::Receiver<u64>>,
        progress: &str,
        context: &str,
    ) -> Result<crate::audio::AudioBinding, String> {
        self.emit_progress(crate::ipc::ProgressStage::AudioProbe, progress);
        let staged = self
            .services
            .audio
            .stage_request_input(request_temp, extension, bytes)?;
        let attachment = crate::attachment::ResolvedAudioAttachment {
            descriptor: crate::attachment::AttachmentDescriptor {
                id: uuid::Uuid::new_v4().to_string(),
                name,
                mime: mime.to_string(),
                kind: crate::attachment::AttachmentKind::Audio,
                size: bytes.len() as u64,
            },
            path: staged,
            sha256: format!("{:x}", Sha256::digest(bytes)),
        };
        self.services
            .audio
            .bind(
                attachment,
                String::new(),
                request_temp.clone(),
                cancellation,
            )
            .map_err(|error| format!("{context}: {error}"))
    }

    /// Number `bindings` as the request's next `audio-N` refs and keep them;
    /// returns each one's {audioRef, durationMs, codec, channels, sampleRate,
    /// bytes} in order.
    fn register_audio_bindings(
        &self,
        request_id: &str,
        mut bindings: Vec<crate::audio::AudioBinding>,
        tool: &str,
    ) -> Result<Vec<Value>, String> {
        let mut request = self.request.lock();
        let request = request
            .as_mut()
            .filter(|request| request.request_id == request_id)
            .ok_or_else(|| format!("request {request_id} ended while {tool} was binding"))?;
        let start = request.audio_refs.len();
        let mut outputs = Vec::with_capacity(bindings.len());
        for (offset, binding) in bindings.iter_mut().enumerate() {
            binding.audio_ref = format!("audio-{}", start + offset + 1);
            if request.audio_refs.contains_key(&binding.audio_ref) {
                return Err("audioRef 번호가 이미 사용 중입니다.".to_string());
            }
            outputs.push(json!({
                "audioRef": binding.audio_ref,
                "durationMs": binding.probe.duration_ms,
                "codec": binding.probe.codec,
                "channels": binding.probe.channels,
                "sampleRate": binding.probe.sample_rate,
                "bytes": binding.descriptor.size,
            }));
        }
        for binding in bindings {
            request
                .audio_refs
                .insert(binding.audio_ref.clone(), binding);
        }
        Ok(outputs)
    }

    /// The Korean recovery message for a failed MapSafe sound registration.
    fn map_sound_write_error(&self, error: crate::mapsafe::MapSafeError) -> String {
        match error {
            crate::mapsafe::MapSafeError::Compiling => {
                "euddraft 빌드 중이므로 맵 사운드를 추가할 수 없습니다.".to_string()
            }
            crate::mapsafe::MapSafeError::MapLocked(_) => {
                self.emit_progress(
                    crate::ipc::ProgressStage::WaitingMapClose,
                    "SCMDraft에서 현재 맵을 저장하고 닫은 뒤 다시 시도해 주세요.",
                );
                "SCMDraft에서 현재 맵을 저장하고 닫은 뒤 다시 시도해 주세요.".to_string()
            }
            crate::mapsafe::MapSafeError::StaleSource { .. } => {
                "저장된 원본 맵이 오디오 변환 중 변경되었습니다.".to_string()
            }
            crate::mapsafe::MapSafeError::PostVerifyRestored { .. } => {
                "맵 사운드 저장 후 검증에 실패해 원본 backup을 복원했습니다.".to_string()
            }
            crate::mapsafe::MapSafeError::Rollback { .. } => {
                self.mark_write_hazard("map sound post-verify rollback failed");
                "맵 사운드 rollback에 실패했습니다. write lease와 backup을 유지합니다.".to_string()
            }
            crate::mapsafe::MapSafeError::Apply(detail) => {
                if detail.contains("512 WAV") {
                    "맵의 WAV 슬롯 512개가 모두 사용 중입니다.".to_string()
                } else if detail.contains("different bytes") {
                    "기존 MPQ sound path에 다른 bytes가 있습니다.".to_string()
                } else if detail.contains("partial state") {
                    "기존 맵 사운드의 MPQ/string/WAV 상태가 불완전합니다.".to_string()
                } else {
                    format!("native 맵 사운드 등록에 실패했습니다: {detail}")
                }
            }
            crate::mapsafe::MapSafeError::Verify { .. } => {
                "맵 사운드 저장 후 검증에 실패했습니다.".to_string()
            }
            crate::mapsafe::MapSafeError::InsufficientDisk { .. } => {
                "맵 사운드 등록에 필요한 디스크 공간이 부족합니다.".to_string()
            }
            crate::mapsafe::MapSafeError::Io(_)
            | crate::mapsafe::MapSafeError::BackupNotFound(_) => {
                "맵 backup 또는 atomic replace에 실패했습니다.".to_string()
            }
        }
    }

    /// `map_sound_import` with `audioRefs`: normalize every ref first, then
    /// register every sound in ONE MapSafe transaction (one backup, one native
    /// write, one post-verify). Nothing is written unless every ref normalized
    /// and the map has a free WAV slot for every new sound.
    fn map_sound_import_batch(
        &self,
        request_id: &str,
        audio_refs: &[String],
    ) -> Result<Value, String> {
        let store = self.audio_store(request_id)?;
        let bindings = audio_refs
            .iter()
            .map(|audio_ref| self.audio_binding(request_id, audio_ref))
            .collect::<Result<Vec<_>, _>>()?;
        let map_path = self.services.native().source_map_path()?;
        let expected_map_sha256 = crate::bootstrap::sha256_file(&map_path)
            .map_err(|_| "저장된 원본 맵을 읽을 수 없습니다.".to_string())?;
        let cancellation = self.cancellation.lock().clone();
        let mut normalized = Vec::with_capacity(bindings.len());
        for (index, binding) in bindings.iter().enumerate() {
            self.emit_progress(
                crate::ipc::ProgressStage::AudioTranscode,
                &format!(
                    "canonical OGG Vorbis로 변환하고 있습니다 ({}/{}).",
                    index + 1,
                    bindings.len()
                ),
            );
            let audio = self
                .services
                .audio
                .normalize(binding, cancellation.as_ref())
                .map_err(|error| format!("audioRefs[{index}] '{}': {error}", binding.audio_ref))?;
            let ogg_bytes = std::fs::read(&audio.path)
                .map_err(|_| "검증된 OGG cache를 읽을 수 없습니다.".to_string())?;
            if ogg_bytes.len() as u64 != audio.bytes
                || !ogg_bytes.starts_with(b"OggS")
                || format!("{:x}", Sha256::digest(&ogg_bytes)) != audio.sha256
            {
                return Err("검증된 OGG cache invariant가 변경되었습니다.".to_string());
            }
            normalized.push((audio, ogg_bytes));
        }
        self.emit_progress(
            crate::ipc::ProgressStage::AudioValidate,
            "canonical OGG profile을 모두 검증했습니다.",
        );

        let inventory = map_asset_inventory(&map_path)?;
        let chk = isom::chk_extract(&map_path)
            .map_err(|_| "저장된 맵의 사운드 목록을 읽을 수 없습니다.".to_string())?;
        let plan = plan_sound_batch(
            &inventory,
            crate::chk::parse_sounds(&chk).len(),
            normalized.iter().map(|(audio, _)| audio.sha256.as_str()),
        )?;
        for (path, first) in &plan.unique {
            self.services
                .audio
                .remember_import(&store, path, &bindings[*first])?;
        }
        self.emit_progress(
            crate::ipc::ProgressStage::MapSoundWrite,
            "저장된 SCX에 MPQ asset, game string, WAV slot을 한 번에 등록하고 있습니다.",
        );

        let operation = self.project_transaction(|| {
            let items = plan
                .unique
                .iter()
                .map(|(path, first)| (path.as_str(), normalized[*first].1.as_slice()))
                .collect::<Vec<_>>();
            let write = self
                .services
                .map_safe
                .write_sound_batch(&map_path, &expected_map_sha256, &items)
                .map_err(|error| self.map_sound_write_error(error))?;
            let native_report = serde_json::to_vec(&write.report)
                .map_err(|_| "native sound report를 직렬화할 수 없습니다.".to_string())?;
            let native_report_sha256 = format!("{:x}", Sha256::digest(&native_report));
            let mut recorded: Vec<String> = Vec::new();
            for (sound, (_, first)) in write.report.sounds.iter().zip(&plan.unique) {
                if sound.reused {
                    continue;
                }
                let (audio, _) = &normalized[*first];
                let binding = &bindings[*first];
                let seq = self.services.journal.entry_count(request_id) as u64 + 1;
                let entry = JournalEntry {
                    id: format!("sound-{seq}"),
                    seq,
                    tool: WriteTool::MapSound,
                    target: JournalTarget::MapSound {
                        source_map: map_path.clone(),
                        mpq_path: sound.mpq_path.clone(),
                        normalized_sha256: audio.sha256.clone(),
                    },
                    before: Snapshot::MapBackup {
                        map_path: map_path.to_string_lossy().into_owned(),
                        backup_path: write.backup_path.to_string_lossy().into_owned(),
                    },
                    after: Snapshot::MapSound {
                        source_sha256: binding.source_sha256.clone(),
                        source_codec: binding.probe.codec.clone(),
                        duration_ms: audio.duration_ms,
                        channels: binding.probe.channels,
                        sample_rate: binding.probe.sample_rate,
                        normalization_profile: format!(
                            "{};ogg/vorbis/44100/stereo/q4",
                            audio.profile_version
                        ),
                        normalized_sha256: audio.sha256.clone(),
                        normalized_bytes: audio.bytes,
                        mpq_path: sound.mpq_path.clone(),
                        wav_index: sound.sound_index,
                        string_id: sound.sound_string_id,
                        map_sha256_before: write.report.input_sha256.clone(),
                        map_sha256_after: write.report.output_sha256.clone(),
                        backup_path: write.backup_path.clone(),
                        native_report_sha256: native_report_sha256.clone(),
                        map_bytes_before: write.map_bytes_before,
                        map_bytes_after: write.map_bytes_after,
                        source_display_name: binding.descriptor.name.clone(),
                        edit: None,
                    },
                    ts: epoch_secs(),
                };
                let id = entry.id.clone();
                if let Err(error) = self.services.journal.record(request_id, entry) {
                    for id in &recorded {
                        let _ = self
                            .services
                            .journal
                            .forget_unpersisted_entry(request_id, id);
                    }
                    let restore = self
                        .services
                        .map_safe
                        .restore(&crate::mapsafe::JournalEntry {
                            map_path: map_path.clone(),
                            backup_path: write.backup_path.clone(),
                        });
                    let restored_exactly = crate::bootstrap::sha256_file(&map_path)
                        .is_ok_and(|hash| hash == expected_map_sha256);
                    if restore.is_err() || !restored_exactly {
                        self.mark_write_hazard(
                            "map sound batch journal record failed and rollback did not settle",
                        );
                    }
                    return Err(format!("맵 사운드 journal 기록에 실패했습니다: {error}"));
                }
                recorded.push(id);
            }
            if !recorded.is_empty() {
                *self.sound_build_required.lock() = true;
            }
            Ok(write)
        })?;
        let write = operation?;
        self.emit_progress(
            crate::ipc::ProgressStage::MapSoundVerify,
            "SCX sound asset과 WAV slot 일괄 저장 검증을 완료했습니다.",
        );
        let mut sounds = Vec::with_capacity(audio_refs.len());
        for (index, (audio, _)) in normalized.iter().enumerate() {
            let slot = plan.slot_of[index];
            let sound = &write.report.sounds[slot];
            sounds.push(json!({
                "audioRef": audio_refs[index],
                "soundRef": self.next_sound_ref(request_id)?,
                "mpqPath": sound.mpq_path,
                "durationMs": audio.duration_ms,
                "normalizedBytes": audio.bytes,
                "sourceCodec": audio.source_codec,
                "outputCodec": "vorbis",
                "reused": sound.reused || plan.unique[slot].1 != index,
            }));
        }
        let map_size_delta = i128::from(write.map_bytes_after) - i128::from(write.map_bytes_before);
        Ok(json!({
            "sounds": sounds,
            "mapSha256Before": write.report.input_sha256,
            "mapSha256After": write.report.output_sha256,
            "mapSizeDelta": map_size_delta,
        }))
    }

    fn map_sound_remove_error(&self, error: crate::mapsafe::MapSafeError) -> String {
        match error {
            crate::mapsafe::MapSafeError::Compiling => {
                "euddraft 빌드 중이므로 맵 사운드를 제거할 수 없습니다.".to_string()
            }
            crate::mapsafe::MapSafeError::StaleSource { .. } => {
                "저장된 원본 맵이 사운드 제거 중 변경되었습니다. map_sound_list로 다시 확인해 주세요."
                    .to_string()
            }
            crate::mapsafe::MapSafeError::PostVerifyRestored { .. } => {
                "맵 사운드 제거 후 검증에 실패해 원본 backup을 복원했습니다.".to_string()
            }
            crate::mapsafe::MapSafeError::Rollback { .. } => {
                self.mark_write_hazard("map sound removal rollback failed");
                "맵 사운드 제거 rollback에 실패했습니다. write lease와 backup을 유지합니다."
                    .to_string()
            }
            crate::mapsafe::MapSafeError::Apply(detail) => {
                let message = if detail.contains("still used by") {
                    "트리거, 브리핑 등 다른 맵 데이터가 이 사운드의 경로 문자열을 아직 사용하므로 제거하지 않았습니다. SCMDraft에서 그 참조를 먼저 지워 주세요."
                } else if detail.contains("another WAV slot") {
                    "다른 WAV 슬롯이 같은 MPQ 경로를 재생하므로 제거하지 않았습니다. 같은 경로의 슬롯을 함께 지정해야 합니다."
                } else {
                    "native 맵 사운드 제거에 실패했습니다."
                };
                format!("{message} (native: {detail})")
            }
            crate::mapsafe::MapSafeError::InsufficientDisk { .. } => {
                "맵 사운드 제거에 필요한 임시 디스크 공간이 부족합니다.".to_string()
            }
            other => self.map_sound_write_error(other),
        }
    }

    /// Remove registered sounds by their exact `map_sound_list` mpqPath in ONE
    /// MapSafe transaction, journaling one entry per removed sound against the
    /// shared backup. Nothing is written unless every path names exactly one
    /// WAV registration and no other CHK user references its string.
    fn map_sound_remove(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let store = self.audio_store(request_id)?;
        let paths = args
            .get("mpqPaths")
            .and_then(Value::as_array)
            .filter(|paths| !paths.is_empty() && paths.len() <= 512)
            .ok_or_else(|| "mpqPaths는 1~512개의 문자열 배열이어야 합니다.".to_string())?
            .iter()
            .enumerate()
            .map(|(index, path)| {
                path.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("mpqPaths[{index}]는 문자열이어야 합니다."))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let map_path = self.services.native().source_map_path()?;
        let expected_map_sha256 = crate::bootstrap::sha256_file(&map_path)
            .map_err(|_| "저장된 원본 맵을 읽을 수 없습니다.".to_string())?;
        let chk = isom::chk_extract(&map_path)
            .map_err(|_| "저장된 맵의 사운드 목록을 읽을 수 없습니다.".to_string())?;
        let registered = crate::chk::parse_sounds(&chk);
        let mut targets: Vec<(u16, &str)> = Vec::with_capacity(paths.len());
        for (index, path) in paths.iter().enumerate() {
            if paths[..index]
                .iter()
                .any(|seen| seen.eq_ignore_ascii_case(path))
            {
                return Err(format!(
                    "mpqPaths[{index}] '{path}'가 중복되었습니다. 각 경로는 한 번만 넣으세요."
                ));
            }
            let slots = registered
                .iter()
                .filter(|sound| sound.mpq_path == *path)
                .collect::<Vec<_>>();
            match slots.as_slice() {
                [sound] => targets.push((sound.sound_index as u16, path.as_str())),
                [] => {
                    return Err(format!(
                        "mpqPaths[{index}] '{path}'는 저장된 맵의 WAV 등록에 없습니다. map_sound_list의 mpqPath를 그대로 쓰세요."
                    ))
                }
                _ => {
                    return Err(format!(
                        "mpqPaths[{index}] '{path}'의 WAV 등록이 하나가 아닙니다."
                    ))
                }
            }
        }
        let source_names = targets
            .iter()
            .map(|(_, path)| {
                if managed_sound_hash(path).is_none() {
                    return Ok(None);
                }
                Ok(self
                    .services
                    .audio
                    .source_record(&store, path)?
                    .map(|source| source.source_display_name))
            })
            .collect::<Result<Vec<_>, String>>()?;
        self.emit_progress(
            crate::ipc::ProgressStage::MapSoundWrite,
            "저장된 SCX에서 WAV slot, game string, MPQ asset을 한 번에 제거하고 있습니다.",
        );

        let operation = self.project_transaction(|| {
            let write = self
                .services
                .map_safe
                .remove_sounds(&map_path, &expected_map_sha256, &targets)
                .map_err(|error| self.map_sound_remove_error(error))?;
            let native_report = serde_json::to_vec(&write.report)
                .map_err(|_| "native sound removal report를 직렬화할 수 없습니다.".to_string())?;
            let native_report_sha256 = format!("{:x}", Sha256::digest(&native_report));
            let mut recorded: Vec<String> = Vec::new();
            for ((sound, (_, path)), source_name) in
                write.report.sounds.iter().zip(&targets).zip(&source_names)
            {
                let asset_sha256 =
                    (!sound.asset_sha256.is_empty()).then(|| sound.asset_sha256.clone());
                let seq = self.services.journal.entry_count(request_id) as u64 + 1;
                let entry = JournalEntry {
                    id: format!("sound-{seq}"),
                    seq,
                    tool: WriteTool::MapSound,
                    target: JournalTarget::MapSound {
                        source_map: map_path.clone(),
                        mpq_path: path.to_string(),
                        normalized_sha256: sound.asset_sha256.clone(),
                    },
                    before: Snapshot::MapBackup {
                        map_path: map_path.to_string_lossy().into_owned(),
                        backup_path: write.backup_path.to_string_lossy().into_owned(),
                    },
                    after: Snapshot::MapSoundRemoved {
                        mpq_path: path.to_string(),
                        wav_index: sound.sound_index,
                        string_id: sound.sound_string_id,
                        asset_sha256,
                        map_sha256_before: write.report.input_sha256.clone(),
                        map_sha256_after: write.report.output_sha256.clone(),
                        backup_path: write.backup_path.clone(),
                        native_report_sha256: native_report_sha256.clone(),
                        map_bytes_before: write.map_bytes_before,
                        map_bytes_after: write.map_bytes_after,
                        source_display_name: source_name.clone(),
                    },
                    ts: epoch_secs(),
                };
                let id = entry.id.clone();
                if let Err(error) = self.services.journal.record(request_id, entry) {
                    for id in &recorded {
                        let _ = self
                            .services
                            .journal
                            .forget_unpersisted_entry(request_id, id);
                    }
                    let restore = self
                        .services
                        .map_safe
                        .restore(&crate::mapsafe::JournalEntry {
                            map_path: map_path.clone(),
                            backup_path: write.backup_path.clone(),
                        });
                    let restored_exactly = crate::bootstrap::sha256_file(&map_path)
                        .is_ok_and(|hash| hash == expected_map_sha256);
                    if restore.is_err() || !restored_exactly {
                        self.mark_write_hazard(
                            "map sound removal journal record failed and rollback did not settle",
                        );
                    }
                    return Err(format!(
                        "맵 사운드 제거 journal 기록에 실패했습니다: {error}"
                    ));
                }
                recorded.push(id);
            }
            *self.sound_build_required.lock() = true;
            Ok(write)
        })?;
        let write = operation?;
        self.emit_progress(
            crate::ipc::ProgressStage::MapSoundVerify,
            "SCX 사운드 제거 검증을 완료했습니다.",
        );
        // The removed sounds' originals leave the project store unless another
        // sound still descends from them; git history keeps them.
        let removed_paths = targets
            .iter()
            .map(|(_, path)| path.to_string())
            .collect::<Vec<_>>();
        let cleanup_warning = self
            .services
            .audio
            .forget_sounds(&store, &removed_paths)
            .err();
        let removed = write
            .report
            .sounds
            .iter()
            .zip(&targets)
            .map(|(sound, (_, path))| {
                json!({
                    "mpqPath": path,
                    "soundIndex": sound.sound_index,
                    "assetRemoved": !sound.asset_sha256.is_empty(),
                })
            })
            .collect::<Vec<_>>();
        let map_size_delta = i128::from(write.map_bytes_after) - i128::from(write.map_bytes_before);
        Ok(json!({
            "removed": removed,
            "mapSha256Before": write.report.input_sha256,
            "mapSha256After": write.report.output_sha256,
            "mapSizeDelta": map_size_delta,
            "requiresCodeMigration": true,
            "audioSourceCleanupWarning": cleanup_warning,
        }))
    }

    fn map_sound_import(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        if let Some(audio_refs) = args.get("audioRefs") {
            if args.get("audioRef").is_some() {
                return Err(
                    "audioRef와 audioRefs 중 하나만 지정하세요 (여러 조각은 audioRefs)."
                        .to_string(),
                );
            }
            let audio_refs = tools::parse_sound_import_refs(audio_refs)?;
            return self.map_sound_import_batch(request_id, &audio_refs);
        }
        let store = self.audio_store(request_id)?;
        let audio_ref = str_arg(args, "audioRef")?;
        let binding = self.audio_binding(request_id, audio_ref)?;
        let map_path = self.services.native().source_map_path()?;
        let expected_map_sha256 = crate::bootstrap::sha256_file(&map_path)
            .map_err(|_| "저장된 원본 맵을 읽을 수 없습니다.".to_string())?;
        self.emit_progress(
            crate::ipc::ProgressStage::AudioTranscode,
            "canonical OGG Vorbis로 변환하고 있습니다.",
        );
        let cancellation = self.cancellation.lock().clone();
        let normalized = self
            .services
            .audio
            .normalize(&binding, cancellation.as_ref())?;
        self.emit_progress(
            crate::ipc::ProgressStage::AudioValidate,
            "canonical OGG profile을 검증했습니다.",
        );
        let ogg_bytes = std::fs::read(&normalized.path)
            .map_err(|_| "검증된 OGG cache를 읽을 수 없습니다.".to_string())?;
        if ogg_bytes.len() as u64 != normalized.bytes
            || !ogg_bytes.starts_with(b"OggS")
            || format!("{:x}", Sha256::digest(&ogg_bytes)) != normalized.sha256
        {
            return Err("검증된 OGG cache invariant가 변경되었습니다.".to_string());
        }
        let mpq_path = select_managed_sound_path(&map_path, &normalized.sha256)?;
        self.services
            .audio
            .remember_import(&store, &mpq_path, &binding)?;
        self.emit_progress(
            crate::ipc::ProgressStage::MapSoundWrite,
            "저장된 SCX에 MPQ asset, game string, WAV slot을 등록하고 있습니다.",
        );

        let operation = self.project_transaction(|| {
            let write = self
                .services
                .map_safe
                .write_sound(&map_path, &expected_map_sha256, &mpq_path, &ogg_bytes)
                .map_err(|error| self.map_sound_write_error(error))?;
            if write.report.reused {
                return Ok(write);
            }
            let seq = self.services.journal.entry_count(request_id) as u64 + 1;
            let native_report = serde_json::to_vec(&write.report)
                .map_err(|_| "native sound report를 직렬화할 수 없습니다.".to_string())?;
            let entry = JournalEntry {
                id: format!("sound-{seq}"),
                seq,
                tool: WriteTool::MapSound,
                target: JournalTarget::MapSound {
                    source_map: map_path.clone(),
                    mpq_path: mpq_path.clone(),
                    normalized_sha256: normalized.sha256.clone(),
                },
                before: Snapshot::MapBackup {
                    map_path: map_path.to_string_lossy().into_owned(),
                    backup_path: write.backup_path.to_string_lossy().into_owned(),
                },
                after: Snapshot::MapSound {
                    source_sha256: binding.source_sha256.clone(),
                    source_codec: binding.probe.codec.clone(),
                    duration_ms: normalized.duration_ms,
                    channels: binding.probe.channels,
                    sample_rate: binding.probe.sample_rate,
                    normalization_profile: format!(
                        "{};ogg/vorbis/44100/stereo/q4",
                        normalized.profile_version
                    ),
                    normalized_sha256: normalized.sha256.clone(),
                    normalized_bytes: normalized.bytes,
                    mpq_path: mpq_path.clone(),
                    wav_index: write.report.sound_index,
                    string_id: write.report.sound_string_id,
                    map_sha256_before: write.report.input_sha256.clone(),
                    map_sha256_after: write.report.output_sha256.clone(),
                    backup_path: write.backup_path.clone(),
                    native_report_sha256: format!("{:x}", Sha256::digest(&native_report)),
                    map_bytes_before: write.map_bytes_before,
                    map_bytes_after: write.map_bytes_after,
                    source_display_name: binding.descriptor.name.clone(),
                    edit: None,
                },
                ts: epoch_secs(),
            };
            if let Err(error) = self.services.journal.record(request_id, entry) {
                let restore = self
                    .services
                    .map_safe
                    .restore(&crate::mapsafe::JournalEntry {
                        map_path: map_path.clone(),
                        backup_path: write.backup_path.clone(),
                    });
                let restored_exactly = crate::bootstrap::sha256_file(&map_path)
                    .is_ok_and(|hash| hash == expected_map_sha256);
                if restore.is_err() || !restored_exactly {
                    self.mark_write_hazard(
                        "map sound journal record failed and rollback did not settle",
                    );
                }
                return Err(format!("맵 사운드 journal 기록에 실패했습니다: {error}"));
            }
            *self.sound_build_required.lock() = true;
            Ok(write)
        })?;
        let write = operation?;
        let sound_ref = self.next_sound_ref(request_id)?;
        self.emit_progress(
            crate::ipc::ProgressStage::MapSoundVerify,
            "SCX sound asset과 WAV slot 저장 검증을 완료했습니다.",
        );
        let map_size_delta = i128::from(write.map_bytes_after) - i128::from(write.map_bytes_before);
        Ok(json!({
            "soundRef": sound_ref,
            "mpqPath": write.report.mpq_path,
            "durationMs": normalized.duration_ms,
            "normalizedBytes": normalized.bytes,
            "sourceCodec": normalized.source_codec,
            "outputCodec": "vorbis",
            "reused": write.report.reused,
            "mapSha256Before": write.report.input_sha256,
            "mapSha256After": write.report.output_sha256,
            "mapSizeDelta": map_size_delta,
        }))
    }

    fn map_sound_edit(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let store = self.audio_store(request_id)?;
        let old_mpq_path = str_arg(args, "mpqPath")?;
        if managed_sound_hash(old_mpq_path).is_none() {
            return Err("eud-agent가 관리하는 MPQ 사운드 경로만 편집할 수 있습니다.".to_string());
        }
        let volume_percent = optional_u64_arg(args, "volumePercent")?;
        if volume_percent.is_some_and(|value| value > u64::from(crate::audio::MAX_VOLUME_PERCENT)) {
            return Err(format!(
                "volumePercent는 0~{} 범위여야 합니다.",
                crate::audio::MAX_VOLUME_PERCENT
            ));
        }
        let fade_in_ms = optional_u64_arg(args, "fadeInMs")?;
        let fade_out_ms = optional_u64_arg(args, "fadeOutMs")?;
        if fade_in_ms
            .into_iter()
            .chain(fade_out_ms)
            .any(|value| value > crate::audio::MAX_AUDIO_DURATION_MS)
        {
            return Err("fade 시간은 오디오 최대 길이를 초과할 수 없습니다.".to_string());
        }
        let patch = crate::audio::AudioEditPatch {
            volume_percent: volume_percent.map(|value| value as u16),
            fade_in_ms,
            fade_out_ms,
        };
        if patch.is_empty() {
            return Err(
                "volumePercent, fadeInMs, fadeOutMs 중 하나를 지정해야 합니다.".to_string(),
            );
        }

        let map_path = self.services.native().source_map_path()?;
        let expected_map_sha256 = crate::bootstrap::sha256_file(&map_path)
            .map_err(|_| "저장된 원본 맵을 읽을 수 없습니다.".to_string())?;
        let inventory = map_asset_inventory(&map_path)?;
        let old_asset_sha256 = inventory
            .get(&old_mpq_path.to_ascii_lowercase())
            .cloned()
            .ok_or_else(|| "편집할 관리형 MPQ 사운드 자산이 맵에 없습니다.".to_string())?;
        let chk = isom::chk_extract(&map_path)
            .map_err(|_| "저장된 맵의 사운드 목록을 읽을 수 없습니다.".to_string())?;
        if crate::chk::parse_sounds(&chk)
            .iter()
            .filter(|sound| sound.mpq_path == old_mpq_path)
            .count()
            != 1
        {
            return Err("편집할 MPQ 사운드의 WAV 등록이 하나가 아닙니다.".to_string());
        }

        let supplied_audio_ref = args.get("audioRef").and_then(Value::as_str);
        let existing_source = self.services.audio.source_record(&store, old_mpq_path)?;
        if existing_source.is_some() && supplied_audio_ref.is_some() {
            return Err(
                "이미 프로젝트 원본이 있는 사운드에는 audioRef를 다시 지정할 수 없습니다."
                    .to_string(),
            );
        }
        if existing_source.is_none() {
            let audio_ref = supplied_audio_ref.ok_or_else(|| {
                "이 사운드의 프로젝트 원본이 없습니다. 기존 등록에 사용한 원본을 다시 첨부해 주세요."
                    .to_string()
            })?;
            let binding = self.audio_binding(request_id, audio_ref)?;
            let cancellation = self.cancellation.lock().clone();
            let normalized = self
                .services
                .audio
                .normalize(&binding, cancellation.as_ref())?;
            if normalized.sha256 != old_asset_sha256 {
                return Err(
                    "첨부한 원본을 기본 변환한 결과가 기존 등록 사운드와 일치하지 않습니다."
                        .to_string(),
                );
            }
            self.services
                .audio
                .remember_import(&store, old_mpq_path, &binding)?;
        }

        self.emit_progress(
            crate::ipc::ProgressStage::AudioTranscode,
            "프로젝트 원본에 볼륨과 페이드 설정을 적용하고 있습니다.",
        );
        let request_temp = self.services.audio.request_temp()?;
        let cancellation = self.cancellation.lock().clone();
        let edited = self.services.audio.render_edit(
            &store,
            old_mpq_path,
            patch,
            request_temp.as_ref(),
            cancellation.as_ref(),
        )?;
        self.emit_progress(
            crate::ipc::ProgressStage::AudioValidate,
            "편집된 canonical OGG profile을 검증했습니다.",
        );
        let ogg_bytes = std::fs::read(&edited.normalized.path)
            .map_err(|_| "검증된 편집 OGG cache를 읽을 수 없습니다.".to_string())?;
        if ogg_bytes.len() as u64 != edited.normalized.bytes
            || !ogg_bytes.starts_with(b"OggS")
            || format!("{:x}", Sha256::digest(&ogg_bytes)) != edited.normalized.sha256
        {
            return Err("검증된 편집 OGG cache invariant가 변경되었습니다.".to_string());
        }
        if edited.normalized.sha256 == old_asset_sha256 {
            return Err("편집 결과가 현재 맵 사운드 bytes와 같습니다.".to_string());
        }
        let new_mpq_path = select_managed_sound_replacement_path_from_inventory(
            &inventory,
            old_mpq_path,
            &edited.normalized.sha256,
        )?;
        self.services
            .audio
            .remember_edit(&store, &new_mpq_path, &edited)?;
        self.emit_progress(
            crate::ipc::ProgressStage::MapSoundWrite,
            "SCX의 기존 MPQ asset, game string, WAV 등록을 편집본으로 교체하고 있습니다.",
        );

        let operation = self.project_transaction(|| {
            let write = match self.services.map_safe.replace_sound(
                &map_path,
                &expected_map_sha256,
                old_mpq_path,
                &new_mpq_path,
                &ogg_bytes,
            ) {
                Ok(write) => write,
                Err(crate::mapsafe::MapSafeError::Compiling) => {
                    return Err("euddraft 빌드 중이므로 맵 사운드를 교체할 수 없습니다.".to_string())
                }
                Err(crate::mapsafe::MapSafeError::MapLocked(_)) => {
                    self.emit_progress(
                        crate::ipc::ProgressStage::WaitingMapClose,
                        "SCMDraft에서 현재 맵을 저장하고 닫은 뒤 다시 시도해 주세요.",
                    );
                    return Err(
                        "SCMDraft에서 현재 맵을 저장하고 닫은 뒤 다시 시도해 주세요.".to_string(),
                    );
                }
                Err(crate::mapsafe::MapSafeError::StaleSource { .. }) => {
                    return Err("저장된 원본 맵이 오디오 편집 중 변경되었습니다.".to_string())
                }
                Err(crate::mapsafe::MapSafeError::PostVerifyRestored { .. }) => {
                    return Err(
                        "맵 사운드 교체 검증에 실패해 원본 backup을 복원했습니다.".to_string()
                    )
                }
                Err(crate::mapsafe::MapSafeError::Rollback { .. }) => {
                    self.mark_write_hazard("map sound replacement rollback failed");
                    return Err(
                        "맵 사운드 교체 rollback에 실패했습니다. write lease와 backup을 유지합니다."
                            .to_string(),
                    );
                }
                Err(crate::mapsafe::MapSafeError::Apply(detail)) => {
                    let message = if detail.contains("source") {
                        "기존 맵 사운드의 MPQ/string/WAV 등록이 완전하지 않습니다."
                    } else if detail.contains("destination") {
                        "편집본 MPQ sound path가 이미 사용 중입니다."
                    } else {
                        "native 맵 사운드 교체에 실패했습니다."
                    };
                    return Err(message.to_string());
                }
                Err(crate::mapsafe::MapSafeError::Verify { .. }) => {
                    return Err("맵 사운드 교체 후 검증에 실패했습니다.".to_string())
                }
                Err(crate::mapsafe::MapSafeError::InsufficientDisk { .. }) => {
                    return Err("맵 사운드 교체에 필요한 디스크 공간이 부족합니다.".to_string())
                }
                Err(crate::mapsafe::MapSafeError::Io(_))
                | Err(crate::mapsafe::MapSafeError::BackupNotFound(_)) => {
                    return Err("맵 backup 또는 atomic replace에 실패했습니다.".to_string())
                }
            };
            let seq = self.services.journal.entry_count(request_id) as u64 + 1;
            let native_report = serde_json::to_vec(&write.report).map_err(|_| {
                "native sound replacement report를 직렬화할 수 없습니다.".to_string()
            })?;
            let entry = JournalEntry {
                id: format!("sound-{seq}"),
                seq,
                tool: WriteTool::MapSound,
                target: JournalTarget::MapSound {
                    source_map: map_path.clone(),
                    mpq_path: new_mpq_path.clone(),
                    normalized_sha256: edited.normalized.sha256.clone(),
                },
                before: Snapshot::MapBackup {
                    map_path: map_path.to_string_lossy().into_owned(),
                    backup_path: write.backup_path.to_string_lossy().into_owned(),
                },
                after: Snapshot::MapSound {
                    source_sha256: edited.source.source_sha256.clone(),
                    source_codec: edited.source.source_codec.clone(),
                    duration_ms: edited.normalized.duration_ms,
                    channels: edited.source.source_channels,
                    sample_rate: edited.source.source_sample_rate,
                    normalization_profile: format!(
                        "{};ogg/vorbis/44100/stereo/q4;volume={}%;fadeInMs={};fadeOutMs={}",
                        edited.normalized.profile_version,
                        edited.effects.volume_percent,
                        edited.effects.fade_in_ms,
                        edited.effects.fade_out_ms,
                    ),
                    normalized_sha256: edited.normalized.sha256.clone(),
                    normalized_bytes: edited.normalized.bytes,
                    mpq_path: new_mpq_path.clone(),
                    wav_index: write.report.sound_index,
                    string_id: write.report.sound_string_id,
                    map_sha256_before: write.report.input_sha256.clone(),
                    map_sha256_after: write.report.output_sha256.clone(),
                    backup_path: write.backup_path.clone(),
                    native_report_sha256: format!("{:x}", Sha256::digest(&native_report)),
                    map_bytes_before: write.map_bytes_before,
                    map_bytes_after: write.map_bytes_after,
                    source_display_name: edited.source.source_display_name.clone(),
                    edit: Some(crate::journal::MapSoundEditChange {
                        previous_mpq_path: old_mpq_path.to_string(),
                        before: crate::journal::MapSoundEffects {
                            volume_percent: edited.previous_effects.volume_percent,
                            fade_in_ms: edited.previous_effects.fade_in_ms,
                            fade_out_ms: edited.previous_effects.fade_out_ms,
                        },
                        after: crate::journal::MapSoundEffects {
                            volume_percent: edited.effects.volume_percent,
                            fade_in_ms: edited.effects.fade_in_ms,
                            fade_out_ms: edited.effects.fade_out_ms,
                        },
                    }),
                },
                ts: epoch_secs(),
            };
            if let Err(error) = self.services.journal.record(request_id, entry) {
                let restore = self
                    .services
                    .map_safe
                    .restore(&crate::mapsafe::JournalEntry {
                        map_path: map_path.clone(),
                        backup_path: write.backup_path.clone(),
                    });
                let restored_exactly = crate::bootstrap::sha256_file(&map_path)
                    .is_ok_and(|hash| hash == expected_map_sha256);
                if restore.is_err() || !restored_exactly {
                    self.mark_write_hazard(
                        "map sound replacement journal record failed and rollback did not settle",
                    );
                }
                return Err(format!(
                    "맵 사운드 교체 journal 기록에 실패했습니다: {error}"
                ));
            }
            *self.sound_build_required.lock() = true;
            Ok(write)
        })?;
        let write = operation?;
        self.emit_progress(
            crate::ipc::ProgressStage::MapSoundVerify,
            "기존 사운드 제거와 편집본 MPQ/WAV 등록 검증을 완료했습니다.",
        );
        // The replaced asset's record goes; its source stays while the new
        // record (same source) names it.
        let _ = self
            .services
            .audio
            .forget_sounds(&store, &[old_mpq_path.to_string()]);
        let map_size_delta = i128::from(write.map_bytes_after) - i128::from(write.map_bytes_before);
        Ok(json!({
            "oldMpqPath": old_mpq_path,
            "mpqPath": write.report.mpq_path,
            "durationMs": edited.normalized.duration_ms,
            "normalizedBytes": edited.normalized.bytes,
            "outputCodec": "vorbis",
            "volumePercent": edited.effects.volume_percent,
            "fadeInMs": edited.effects.fade_in_ms,
            "fadeOutMs": edited.effects.fade_out_ms,
            "mapSha256Before": write.report.input_sha256,
            "mapSha256After": write.report.output_sha256,
            "mapSizeDelta": map_size_delta,
            "requiresCodeMigration": true,
        }))
    }

    fn record_native_dat_change(
        &self,
        request_id: &str,
        change: &NativeDatChange,
    ) -> Result<(), String> {
        match change {
            NativeDatChange::Dat {
                dat,
                object_id,
                field,
                before,
                after,
            } => self.record_dat(
                request_id,
                WriteTool::DatSet,
                DatTable::Dat,
                dat,
                i64::from(*object_id),
                field,
                Value::from(*before),
                Value::from(*after),
            ),
            NativeDatChange::Xdat {
                dat,
                object_id,
                field,
                before,
                after,
            } => self.record_dat(
                request_id,
                WriteTool::XdatSet,
                DatTable::Xdat,
                dat,
                i64::from(*object_id),
                field,
                Value::from(*before),
                Value::from(*after),
            ),
            NativeDatChange::Tbl {
                index,
                before,
                after,
            } => self.record_dat(
                request_id,
                WriteTool::TblSet,
                DatTable::Tbl,
                "",
                i64::from(*index),
                "text",
                Value::String(before.clone()),
                Value::String(after.clone()),
            ),
            NativeDatChange::Requirement {
                dat,
                object_id,
                before,
                after,
            } => self.record_dat(
                request_id,
                WriteTool::ReqSet,
                DatTable::Req,
                dat,
                i64::from(*object_id),
                "payload",
                Value::String(before.clone()),
                Value::String(after.clone()),
            ),
            NativeDatChange::Button {
                set_id,
                before,
                after,
            } => self.record_dat(
                request_id,
                WriteTool::BtnSet,
                DatTable::Btn,
                "",
                i64::from(*set_id),
                "csv",
                Value::String(before.clone()),
                Value::String(after.clone()),
            ),
        }
    }

    // An internal journal-entry builder: the dat/xdat/tbl/req/btn writes all
    // share this exact shape (target coordinates + before/after value), so the
    // argument count is inherent rather than a sign of a missing abstraction.
    #[allow(clippy::too_many_arguments)]
    fn record_dat(
        &self,
        request_id: &str,
        tool: WriteTool,
        table: DatTable,
        dat: &str,
        obj_id: i64,
        property: &str,
        old: Value,
        new: Value,
    ) -> Result<(), String> {
        let obj_id = u32::try_from(obj_id)
            .map_err(|_| "objId must be a non-negative integer".to_string())?;
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("dat-{seq}"),
            seq,
            tool,
            target: JournalTarget::Dat {
                table,
                dat: dat.to_owned(),
                obj_id,
                property: property.to_owned(),
            },
            before: Snapshot::DatValue {
                value: old,
                was_default: false,
            },
            after: Snapshot::DatValue {
                value: new,
                was_default: false,
            },
            ts: epoch_secs(),
        })
    }

    fn file_create(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let (requested_path, ftype) = (str_arg(args, "path")?, str_arg(args, "ftype")?);
        if !matches!(ftype, "CUIEps" | "CUIPy") {
            return Err("파일 형식은 CUIEps 또는 CUIPy여야 합니다.".to_string());
        }
        let code = args.get("code").and_then(Value::as_str).unwrap_or("");
        let path = native_source_path(requested_path);
        self.services.native().create_source(&path, code)?;
        self.record_file(
            request_id,
            WriteTool::FileCreate,
            &path,
            Snapshot::Created,
            Snapshot::Created,
        )?;
        Ok(json!({ "ok": true, "path": path }))
    }

    fn file_write(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let requested_path = str_arg(args, "path")?;
        let path = native_source_path(requested_path);
        let code = str_arg(args, "code")?;
        let old = self.services.native().read_source(&path)?;
        let lineage = self.source_lineage(request_id, &path)?;
        let merged = match lineage.baseline {
            Some(base) => crate::workspace::merge_concurrent_text(&path, &base, code, &old)
                .map_err(|error| error.to_string())?,
            None if lineage.created || old == code => code.to_string(),
            None => {
                return Err(concurrent_source_conflict(
                    &path,
                    "the file was absent from this session's source baseline",
                ))
            }
        };
        self.services.native().write_source(&path, &merged)?;
        self.record_file(
            request_id,
            WriteTool::FileWrite,
            &path,
            Snapshot::FileContent { content: old },
            Snapshot::FileContent { content: merged },
        )?;
        Ok(json!({ "ok": true, "path": path }))
    }

    fn file_edit(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let requested_path = str_arg(args, "path")?;
        let path = native_source_path(requested_path);
        let edits: Vec<ExactTextEdit> = serde_json::from_value(
            args.get("edits")
                .cloned()
                .ok_or_else(|| "missing argument 'edits'".to_string())?,
        )
        .map_err(|error| format!("invalid file_edit edits: {error}"))?;
        let old = self.services.native().read_source(&path)?;
        let lineage = self.source_lineage(request_id, &path)?;
        let merged = match lineage.baseline {
            Some(base) => {
                let edit_base = lineage.latest_write.unwrap_or(base);
                let ours = apply_exact_text_edits("file_edit", &path, &edit_base, &edits)
                    .map_err(|error| error.to_string())?;
                crate::workspace::merge_concurrent_text(&path, &edit_base, &ours, &old)
                    .map_err(|error| error.to_string())?
            }
            None if lineage.created => apply_exact_text_edits("file_edit", &path, &old, &edits)
                .map_err(|error| error.to_string())?,
            None => {
                return Err(concurrent_source_conflict(
                    &path,
                    "the file was absent from this session's source baseline",
                ))
            }
        };
        self.services.native().write_source(&path, &merged)?;
        self.record_file(
            request_id,
            WriteTool::FileWrite,
            &path,
            Snapshot::FileContent { content: old },
            Snapshot::FileContent { content: merged },
        )?;
        Ok(json!({
            "ok": true,
            "path": path,
            "editsApplied": edits.len(),
        }))
    }

    fn file_delete(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let requested_path = str_arg(args, "path")?;
        let path = native_source_path(requested_path);
        self.ensure_source_unchanged(request_id, &path)?;
        let old = self.services.native().read_source(&path)?;
        self.services.native().delete_source(&path)?;
        self.record_file(
            request_id,
            WriteTool::FileDelete,
            &path,
            Snapshot::DeletedFile {
                content: old,
                position: None,
            },
            Snapshot::Deleted,
        )?;
        Ok(json!({ "ok": true, "path": path }))
    }

    fn mkdir(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let requested_path = str_arg(args, "path")?;
        let path = native_source_dir(requested_path);
        self.services.native().create_source_dir(&path)?;
        self.record_file(
            request_id,
            WriteTool::Mkdir,
            &path,
            Snapshot::Created,
            Snapshot::Created,
        )?;
        Ok(json!({ "ok": true, "path": path }))
    }

    fn file_rename(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let path = native_source_path(str_arg(args, "path")?);
        let newname = str_arg(args, "newname")?;
        self.ensure_source_unchanged(request_id, &path)?;
        let to = sibling_path(&path, newname);
        self.services.native().move_source(&path, &to)?;
        self.record_rename(request_id, WriteTool::FileRename, &path, &to)?;
        Ok(json!({ "ok": true, "from": path, "to": to }))
    }

    fn file_move(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let path = native_source_path(str_arg(args, "path")?);
        self.ensure_source_unchanged(request_id, &path)?;
        let requested_dest = args.get("destFolder").and_then(Value::as_str).unwrap_or("");
        let dest = native_source_dir(requested_dest);
        let to = moved_path(&path, &dest);
        self.services.native().move_source(&path, &to)?;
        self.record_rename(request_id, WriteTool::FileMove, &path, &to)?;
        Ok(json!({ "ok": true, "from": path, "to": to }))
    }

    /// The crash check of a successful build: `None` while map tests are off, else the `runtime` summary.
    fn map_runtime_check(
        &self,
        map: &Path,
        started: Instant,
        cancellation: Option<&ProcessCancellation>,
    ) -> Option<Value> {
        if !crate::map_test::available() {
            return None;
        }
        let Some(time_limit) = map_test_time_limit(started) else {
            return Some(crate::map_test::skipped("time_budget", None));
        };
        let epmap = epmap_beside(map);
        let root = self.project_root().ok();
        if let Some((root, bundle)) = root.as_deref().zip(crate::map_test::installed(&self.services.dirs).ok()) {
            bundle.write_declarations(root);
        }
        let desync_dir = root.as_deref().and_then(|root| fresh_desync_dir(root, None));
        let source_map = self.services.native().source_map_path().ok();
        let request = crate::map_test::RunRequest {
            map,
            source_map: source_map.as_deref(),
            script: None,
            frames: Some(crate::map_test::CRASH_CHECK_FRAMES),
            epmap: epmap.as_deref(),
            profile: false,
            time_limit,
            shots_dir: None,
            gallery: None,
            // Two humans where the map has two human slots, so a local-player branch
            // that changes shared state shows up as a desync without any test.
            players: Some(CRASH_CHECK_PLAYERS),
            desync_dir: desync_dir.as_deref(),
        };
        Some(
            match crate::map_test::run(&self.services.dirs, &request, cancellation) {
                Ok(report) => {
                    let mut summary = crate::map_test::crash_check_summary(&report);
                    if let Some(root) = root.as_deref() {
                        relativize_desync_dumps(&mut summary, root);
                    }
                    summary
                }
                Err(error) => crate::map_test::skipped("runner_error", Some(error)),
            },
        )
    }

    /// `map_test_run`: plays the current revision's last successful build with the project's tests
    /// (`.test.js` files and folders).
    fn map_test_run(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let started = tool_call_started();
        if !crate::map_test::available() {
            return Err("맵 실행 테스트가 꺼져 있거나 설치되지 않았습니다. 사용자가 설정 → 컴파일에서 맵 실행 테스트를 켜야 합니다.".to_string());
        }
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty());
        let frames = match args.get("frames") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|frames| (1..=24_000).contains(frames))
                    .ok_or_else(|| "frames는 1부터 24000 사이의 정수여야 합니다.".to_string())?
                    as u32,
            ),
        };
        if path.is_some() && frames.is_some() {
            return Err(
                "path(스크립트 실행)와 frames(스크립트 없이 실행)는 함께 쓸 수 없습니다."
                    .to_string(),
            );
        }
        let players = match args.get("players") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|players| (1..=8).contains(players))
                    .ok_or_else(|| "players는 1부터 8 사이의 정수여야 합니다.".to_string())?
                    as u8,
            ),
        };
        if players.is_some() && frames.is_none() {
            return Err(
                "players는 frames(스크립트 없이 실행)와 함께만 씁니다. 여러 명 테스트는 tests/이름/ 폴더에 p1.js, p2.js처럼 플레이어마다 파일을 둡니다."
                    .to_string(),
            );
        }
        let flag = |name: &str| args.get(name).and_then(Value::as_bool).unwrap_or(false);
        let (trace, profile) = (flag("trace"), flag("profile"));
        let native = self.services.native();
        let project = native.open()?;
        let revision = project.revision()?;
        let fresh = self
            .last_build_result
            .lock()
            .as_ref()
            .and_then(|value| value.get("buildProgress"))
            .is_some_and(|progress| {
                progress.get("inputRevision").and_then(Value::as_str) == Some(revision.as_str())
                    && progress.get("success") == Some(&Value::Bool(true))
            });
        if !fresh {
            return Err("map_test_run은 현재 리비전을 성공적으로 빌드한 맵을 실행합니다. 먼저 build_run을 실행하세요.".to_string());
        }
        let root = project.root().to_path_buf();
        let source_map = project.source_map_path().ok();
        let (scripts, omitted) = if frames.is_some() {
            (Vec::new(), 0)
        } else if let Some(path) = path {
            let (relative, absolute) = crate::fs_tools::resolve(&root, path)?;
            let found = if absolute.is_dir() {
                crate::map_test::test_driver::is_test_folder(&absolute)
            } else {
                is_map_test_file(&relative) && absolute.is_file()
            };
            if !found {
                return Err(format!(
                    "{relative}은(는) 테스트가 아닙니다. 테스트는 tests/이름.test.js 파일이거나 p1.js가 있는 tests/이름/ 폴더입니다."
                ));
            }
            (vec![(relative, absolute)], 0)
        } else {
            project_test_scripts(&root, 20)
        };
        let bridge = self
            .cancellation
            .lock()
            .clone()
            .map(ProcessCancellationBridge::new);
        let token = bridge.as_ref().map(ProcessCancellationBridge::token);
        let (map, epmap) = if trace || profile {
            let variant = native.build_test_variant(token)?;
            if !variant.ok {
                return Err(format!(
                    "테스트용 debug 빌드가 실패했습니다 (전체 로그: build/test/build.log):\n{}",
                    variant.failure
                ));
            }
            (variant.map, variant.epmap)
        } else {
            let map = project.output_map_path()?;
            let epmap = epmap_beside(&map);
            (map, epmap)
        };
        if !map.is_file() {
            return Err("빌드된 맵이 없습니다. build_run을 다시 실행하세요.".to_string());
        }
        let runs: Vec<Option<(String, PathBuf)>> = if scripts.is_empty() {
            vec![None]
        } else {
            scripts.into_iter().map(Some).collect()
        };
        let mut results = Vec::new();
        for run in runs {
            let label = run.as_ref().map(|(relative, _)| relative.clone());
            let Some(time_limit) = map_test_time_limit(started) else {
                let skipped = json!({"path": label, "result": "not_run", "reason": "time_budget"});
                self.record_map_test(request_id, &revision, &skipped, None);
                results.push(skipped);
                continue;
            };
            let shots_dir = label.as_deref().map(|label| shots_dir_for(&root, label));
            if let Some(dir) = &shots_dir {
                let _ = std::fs::remove_dir_all(dir);
                std::fs::create_dir_all(dir).map_err(|error| {
                    format!(
                        "스크린샷 폴더 {}를 만들지 못했습니다: {error}",
                        dir.display()
                    )
                })?;
            }
            let desync_dir = fresh_desync_dir(&root, label.as_deref());
            let request = crate::map_test::RunRequest {
                map: &map,
                source_map: source_map.as_deref(),
                script: run.as_ref().map(|(_, absolute)| absolute.as_path()),
                frames: run
                    .is_none()
                    .then(|| frames.unwrap_or(crate::map_test::CRASH_CHECK_FRAMES)),
                epmap: epmap.as_deref(),
                profile,
                time_limit,
                shots_dir: shots_dir.as_deref(),
                gallery: Some(&self.gallery),
                players: run
                    .is_none()
                    .then(|| players.unwrap_or(CRASH_CHECK_PLAYERS))
                    .filter(|players| *players >= 2),
                desync_dir: desync_dir.as_deref(),
            };
            let hash = request.script.and_then(crate::map_test::test_driver::hash);
            let report = if let Some(debug) = args.get("debug").filter(|v| !v.is_null()) {
                if frames.is_none() && path.is_none() {
                    return Err("debug에는 frames 또는 단일 테스트 path가 필요합니다.".into());
                }
                crate::map_test::debug::execute(&self.services.dirs, &root, &request, token, debug.clone())
            } else {
                crate::map_test::run(&self.services.dirs, &request, token)
            };
            let mut report = report.inspect_err(|_| {
                self.record_map_test(request_id, &revision, &json!({"path": label, "result":"error"}), None);
            })?;
            if let Some(runtime) = report.get_mut("runtime") {
                relativize_desync_dumps(runtime, &root);
            }
            let mut observation = match label {
                Some(label) => crate::map_test::test_report_for_model(&label, &report),
                None => crate::map_test::plain_report_for_model(&report),
            };
            self.record_map_test(request_id, &revision, &observation, hash);
            if let Some(mut debug) = report.get_mut("debug").map(Value::take) {
                if let Some(rows) = debug["timeline"].as_array_mut() {
                    let stride = rows.len().div_ceil(12).max(1);
                    *rows = rows.iter().step_by(stride).cloned().collect();
                }
                observation["debug"] = debug;
            }
            results.push(observation);
        }
        let count = |result: &str| {
            results
                .iter()
                .filter(|value| value.get("result").and_then(Value::as_str) == Some(result))
                .count()
        };
        let summary = json!({
            "passed": count("passed"),
            "failed": count("failed"),
            "inconclusive": count("inconclusive"),
            "error": count("error"),
            "notRun": count("not_run"),
        });
        let map_label = map
            .strip_prefix(&root)
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| map.to_string_lossy().into_owned());
        let mut value = json!({
            "map": map_label,
            "debugBuild": trace || profile,
            "summary": summary,
            "results": results,
        });
        if omitted > 0 {
            value["omittedScripts"] = json!(omitted);
        }
        let shown = relativize_shots(&mut value, &root);
        bound_map_test_observation(&mut value);
        if !shown.is_empty() {
            let names: Vec<Value> = shown
                .iter()
                .map(|(name, _)| Value::String(name.clone()))
                .collect();
            let files: Vec<PathBuf> = shown.into_iter().map(|(_, file)| file).collect();
            match crate::map_test::shot_sheet(&files) {
                Ok(image) => {
                    value["image"] = image;
                    value["imageShots"] = Value::Array(names);
                }
                Err(error) => value["imageError"] = Value::String(error),
            }
        }
        Ok(value)
    }

    fn set_main(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let path = native_source_path(str_arg(args, "path")?);
        let old = self.services.native().status()?.main_file;
        self.services.native().set_main_file(&path)?;
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("main-{seq}"),
            seq,
            tool: WriteTool::SetMain,
            target: JournalTarget::Path { path: path.clone() },
            before: Snapshot::MainPath { path: Some(old) },
            after: Snapshot::MainPath {
                path: Some(path.clone()),
            },
            ts: epoch_secs(),
        })?;
        Ok(json!({ "ok": true, "mainFile": path }))
    }

    fn settings_set(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let (scope, key, value) = (
            str_arg(args, "scope")?,
            str_arg(args, "key")?,
            str_arg(args, "value")?,
        );
        let old = if scope == "project" {
            let project = self.services.native().open()?;
            match key {
                "OpenMapName" => project.manifest().source_map.clone(),
                "SaveMapName" => project.manifest().output_map.clone(),
                "UseCustomtbl" => project.manifest().settings.use_custom_tbl.to_string(),
                "sectorSize" => project.manifest().settings.sector_size.to_string(),
                "OutputTitle" => project
                    .manifest()
                    .settings
                    .output_title
                    .clone()
                    .unwrap_or_default(),
                "ReleaseTitle" => project
                    .manifest()
                    .settings
                    .release_title
                    .clone()
                    .unwrap_or_default(),
                _ => return Err(format!("unsupported native project setting {key}")),
            }
        } else {
            let config = self
                .services
                .dirs
                .load_config()
                .map_err(|error| error.to_string())?;
            match key {
                "euddraft" => config.euddraft_path,
                "starcraft" => config.starcraft_path,
                _ => return Err(format!("unsupported native program setting {key}")),
            }
        };
        if scope == "project" {
            self.services.native().set_project_setting(key, value)?;
        } else {
            let mut config = self
                .services
                .dirs
                .load_config()
                .map_err(|error| error.to_string())?;
            match key {
                "euddraft" => config.euddraft_path = value.to_string(),
                "starcraft" => config.starcraft_path = value.to_string(),
                _ => unreachable!(),
            }
            self.services
                .dirs
                .save_config(&config)
                .map_err(|error| error.to_string())?;
        }
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("set-{seq}"),
            seq,
            tool: WriteTool::SettingsSet,
            target: JournalTarget::Setting {
                key: format!("{scope}|{key}"),
            },
            before: Snapshot::SettingValue {
                value: Value::String(old),
            },
            after: Snapshot::SettingValue {
                value: Value::String(value.to_string()),
            },
            ts: epoch_secs(),
        })?;
        Ok(json!({ "ok": true, "scope": scope, "key": key, "value": value }))
    }

    /// `release_history`: what changed since the previous release, and the
    /// titles a release would use.
    fn release_history(&self) -> Result<Value, String> {
        let project = self.services.native().open()?;
        let settings = &project.manifest().settings;
        let mut value = json!({
            "sourceTitle": source_map_title(&project)?,
            "releaseTitle": settings.release_title,
            "outputTitle": settings.output_title,
            "outputMap": project.manifest().output_map,
            "changelogPath": crate::release::CHANGELOG_PATH,
        });
        let root = project.root().to_path_buf();
        let history = (|| {
            if !crate::git::available() {
                return Err("git이 설치되어 있지 않습니다.".to_string());
            }
            let previous = crate::release::latest_release(&root)?;
            let (commits, total) = crate::git::commits_since(
                &root,
                previous.as_ref().map(|(tag, _)| tag.as_str()),
                crate::release::HISTORY_COMMIT_LIMIT,
            )?;
            Ok((previous, commits, total))
        })();
        let object = value
            .as_object_mut()
            .ok_or_else(|| "release history is not an object".to_string())?;
        match history {
            Ok((previous, commits, total)) => {
                let version = previous.as_ref().map(|(_, version)| *version);
                object.insert("gitAvailable".into(), json!(true));
                object.insert(
                    "previousTag".into(),
                    json!(previous.as_ref().map(|(tag, _)| tag)),
                );
                object.insert(
                    "previousVersion".into(),
                    json!(version.map(|version| version.to_string())),
                );
                object.insert(
                    "nextVersion".into(),
                    json!(crate::release::resolve_version(None, version)?.to_string()),
                );
                object.insert("totalCommits".into(), json!(total));
                object.insert(
                    "commitsOmitted".into(),
                    json!(total.saturating_sub(commits.len())),
                );
                object.insert(
                    "commits".into(),
                    serde_json::to_value(commits).map_err(|error| error.to_string())?,
                );
            }
            Err(error) => {
                object.insert("gitAvailable".into(), json!(false));
                object.insert(
                    "gitError".into(),
                    json!(format!(
                        "{error} 변경 이력 없이 사용자가 알려준 변경만으로 기록하세요."
                    )),
                );
                object.insert(
                    "nextVersion".into(),
                    json!(crate::release::ReleaseVersion::FIRST.to_string()),
                );
            }
        }
        Ok(bound_release_history(value))
    }

    /// `release_prepare`: resolve the version and title, point the build at
    /// them in one manifest write, and remember the release for the tag.
    fn release_prepare(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let project = self.services.native().open()?;
        let previous = if crate::git::available() {
            crate::release::latest_release(project.root())
                .ok()
                .flatten()
                .map(|(_, version)| version)
        } else {
            None
        };
        let version =
            crate::release::resolve_version(args.get("version").and_then(Value::as_str), previous)?;
        let requested_title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty());
        let settings = &project.manifest().settings;
        let mut title = match (requested_title, &settings.release_title) {
            (Some(title), _) => title.to_string(),
            (None, Some(stored)) => stored.clone(),
            (None, None) => {
                crate::release::title_without_version(&source_map_title(&project)?).to_string()
            }
        };
        // A title with nothing a file name can carry (empty, or only color
        // codes) falls back to the project name.
        if crate::release::file_title(&title).is_empty() {
            title = project.manifest().name.clone();
        }
        let file_title = crate::release::file_title(&title);
        if file_title.is_empty() {
            return Err(
                "배포 제목에 파일 이름으로 쓸 수 있는 글자가 없습니다. title로 제목을 지정하세요."
                    .to_string(),
            );
        }
        let extension = std::path::Path::new(&project.manifest().source_map)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("scx")
            .to_ascii_lowercase();
        let output_map = crate::release::output_map(&file_title, version, &extension);
        let output_title = crate::release::output_title(&title, version);
        let stored_title = settings.release_title.clone().unwrap_or_default();
        let changes = [
            (
                "SaveMapName",
                project.manifest().output_map.clone(),
                output_map.clone(),
            ),
            (
                "OutputTitle",
                settings.output_title.clone().unwrap_or_default(),
                output_title.clone(),
            ),
            (
                "ReleaseTitle",
                stored_title.clone(),
                requested_title.map_or(stored_title, str::to_string),
            ),
        ];
        self.services
            .native()
            .set_release_output(&output_map, &output_title, requested_title)?;
        for (key, old, new) in changes {
            if old == new {
                continue;
            }
            let seq = self.next_seq(request_id);
            self.record(JournalEntry {
                id: format!("release-{seq}"),
                seq,
                tool: WriteTool::SettingsSet,
                target: JournalTarget::Setting {
                    key: format!("project|{key}"),
                },
                before: Snapshot::SettingValue {
                    value: Value::String(old),
                },
                after: Snapshot::SettingValue {
                    value: Value::String(new),
                },
                ts: epoch_secs(),
            })?;
        }
        *self.pending_release.lock() = Some((request_id.to_string(), version.to_string()));
        Ok(json!({
            "ok": true,
            "version": version.to_string(),
            "previousVersion": previous.map(|version| version.to_string()),
            "tag": version.tag(),
            "title": title,
            "outputTitle": output_title,
            "outputMap": output_map,
            "changelogPath": crate::release::CHANGELOG_PATH,
            "next": "build_run을 실행하세요. 현재 상태의 빌드가 성공하면 이 턴의 커밋에 배포 태그가 붙습니다.",
        }))
    }

    fn python_dependencies_set(
        &self,
        request_id: &str,
        project_id: &str,
        claimed: crate::native_runtime::ClaimedPythonDependencies,
    ) -> Result<Value, String> {
        let commit = self.services.native().commit_python_dependencies(
            claimed,
            &self.session_id,
            project_id,
        )?;
        let seq = self.next_seq(request_id);
        let entry = JournalEntry {
            id: format!("python-dependencies-{seq}"),
            seq,
            tool: WriteTool::PythonDependenciesSet,
            target: JournalTarget::ProjectManifest {
                path: crate::native_project::PROJECT_MANIFEST_FILE.to_string(),
            },
            before: Snapshot::ManifestBytes {
                bytes: commit.before_manifest.clone(),
                manifest_sha256: commit.before_manifest_sha256,
            },
            after: Snapshot::ManifestBytes {
                bytes: commit.after_manifest,
                manifest_sha256: commit.after_manifest_sha256.clone(),
            },
            ts: epoch_secs(),
        };
        let entry_id = entry.id.clone();
        if let Err(error) = self.record(entry) {
            self.services
                .native()
                .restore_manifest_bytes(
                    &commit.after_manifest_sha256,
                    &commit.before_manifest,
                )
                .map_err(|restore_error| {
                    format!(
                        "Python 의존성 저널 기록과 매니페스트 복원이 모두 실패했습니다: {error}; {restore_error}"
                    )
                })?;
            return Err(format!(
                "Python 의존성 저널을 기록하지 못해 매니페스트를 복원했습니다: {error}"
            ));
        }
        if let Err(error) = self.services.journal.persist(request_id) {
            self.services
                .native()
                .restore_manifest_bytes(
                    &commit.after_manifest_sha256,
                    &commit.before_manifest,
                )
                .map_err(|restore_error| {
                    format!(
                        "Python 의존성 저널 저장과 매니페스트 복원이 모두 실패했습니다: {error}; {restore_error}"
                    )
                })?;
            self.services
                .journal
                .forget_unpersisted_entry(request_id, &entry_id)
                .map_err(|cleanup_error| {
                    format!(
                        "Python 의존성 매니페스트는 복원했지만 미저장 저널을 정리하지 못했습니다: {cleanup_error}"
                    )
                })?;
            return Err(format!(
                "Python 의존성 저널을 저장하지 못해 매니페스트를 복원했습니다: {error}"
            ));
        }
        Ok(json!({
            "ok": true,
            "revision": commit.revision,
            "normalizedDependencies": commit.normalized_dependencies,
            "lockDigest": commit.lock_digest,
        }))
    }

    fn plugin_add(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let index = args.get("index").and_then(Value::as_i64).unwrap_or(-1);
        let texts = args.get("texts").and_then(Value::as_str).unwrap_or("");
        let at = self.services.native().plugin_add(index, texts)?;
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("plug-{seq}"),
            seq,
            tool: WriteTool::PluginAdd,
            target: JournalTarget::Plugin {
                plugin_id: at.to_string(),
            },
            before: Snapshot::PluginAbsent,
            after: Snapshot::PluginTexts {
                texts: vec![texts.to_string()],
                index: at,
            },
            ts: epoch_secs(),
        })?;
        Ok(json!({ "ok": true, "index": at }))
    }

    fn plugin_edit(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let index = usize::try_from(i64_arg(args, "index")?)
            .map_err(|_| "plugin index must be non-negative".to_string())?;
        let texts = args.get("texts").and_then(Value::as_str).unwrap_or("");
        let old = self
            .services
            .native()
            .open()?
            .manifest()
            .plugins
            .get(index)
            .map(plugin_text)
            .ok_or_else(|| format!("plugin index {index} is out of range"))?;
        self.services.native().plugin_edit(index, texts)?;
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("plug-{seq}"),
            seq,
            tool: WriteTool::PluginEdit,
            target: JournalTarget::Plugin {
                plugin_id: index.to_string(),
            },
            before: Snapshot::PluginTexts {
                texts: vec![old],
                index,
            },
            after: Snapshot::PluginTexts {
                texts: vec![texts.to_string()],
                index,
            },
            ts: epoch_secs(),
        })?;
        Ok(json!({ "ok": true, "index": index }))
    }

    fn plugin_remove(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let index = usize::try_from(i64_arg(args, "index")?)
            .map_err(|_| "plugin index must be non-negative".to_string())?;
        let removed = self.services.native().plugin_remove(index)?;
        let old = plugin_text(&removed);
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("plug-{seq}"),
            seq,
            tool: WriteTool::PluginRemove,
            target: JournalTarget::Plugin {
                plugin_id: index.to_string(),
            },
            before: Snapshot::PluginTexts {
                texts: vec![old],
                index,
            },
            after: Snapshot::PluginAbsent,
            ts: epoch_secs(),
        })?;
        Ok(json!({ "ok": true, "index": index }))
    }

    fn plugin_move(&self, request_id: &str, args: &Value) -> Result<Value, String> {
        let from = usize::try_from(i64_arg(args, "from")?)
            .map_err(|_| "plugin from index must be non-negative".to_string())?;
        let to = usize::try_from(i64_arg(args, "to")?)
            .map_err(|_| "plugin to index must be non-negative".to_string())?;
        self.services.native().plugin_move(from, to)?;
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("plug-{seq}"),
            seq,
            tool: WriteTool::PluginMove,
            target: JournalTarget::Plugin {
                plugin_id: from.to_string(),
            },
            before: Snapshot::PluginTexts {
                texts: Vec::new(),
                index: from,
            },
            after: Snapshot::PluginTexts {
                texts: Vec::new(),
                index: to,
            },
            ts: epoch_secs(),
        })?;
        Ok(json!({ "ok": true, "from": from, "to": to }))
    }

    fn record_file(
        &self,
        request_id: &str,
        tool: WriteTool,
        path: &str,
        before: Snapshot,
        after: Snapshot,
    ) -> Result<(), String> {
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("file-{seq}"),
            seq,
            tool,
            target: JournalTarget::Path {
                path: path.to_string(),
            },
            before,
            after,
            ts: epoch_secs(),
        })
    }

    fn record_rename(
        &self,
        request_id: &str,
        tool: WriteTool,
        from: &str,
        to: &str,
    ) -> Result<(), String> {
        let seq = self.next_seq(request_id);
        self.record(JournalEntry {
            id: format!("file-{seq}"),
            seq,
            tool,
            target: JournalTarget::Rename {
                from: from.to_string(),
                to: to.to_string(),
            },
            before: Snapshot::Path {
                path: from.to_string(),
            },
            after: Snapshot::Path {
                path: to.to_string(),
            },
            ts: epoch_secs(),
        })
    }

    fn search_docs(&self, args: &Value) -> Value {
        let query = args.get("query").and_then(Value::as_str).unwrap_or("");
        let k = args
            .get("k")
            .and_then(Value::as_i64)
            .unwrap_or(SEARCH_DOCS_DEFAULT_K)
            .clamp(1, SEARCH_DOCS_MAX_K) as usize;

        // Empty index (no asset yet) returns zero hits. Otherwise hybrid search:
        // lexical substring hits (exact identifiers/Korean terms, no model needed)
        // first, then dense semantic hits fill the rest. A model still warming
        // yields no semantic hits but lexical still works; zero hits either way
        // still lift the evidence gate.
        let (hits, rerank_scores) = if self.services.rag.is_empty() {
            (Vec::new(), None)
        } else if self.jev_enabled() {
            // Opt-in Jev rerank over a wider pool embedded once with the
            // hybrid search; any failure keeps the hybrid result unchanged.
            let (hybrid, candidates) =
                self.services
                    .rag
                    .search_hybrid_with_pool(query, k, crate::jev::POOL_SIZE);
            let passages = candidates.iter().map(|hit| hit.text.clone()).collect();
            match self.services.jev.rerank(query, passages, k) {
                Ok(selected) => {
                    let (hits, scores): (Vec<_>, Vec<_>) = selected
                        .into_iter()
                        .map(|(index, score)| (candidates[index].clone(), score))
                        .unzip();
                    (hits, Some(scores))
                }
                Err(_) => (hybrid, None),
            }
        } else {
            (self.services.rag.search_hybrid(query, k), None)
        };

        let items: Vec<Value> = hits
            .iter()
            .enumerate()
            .map(|(index, hit)| {
                let (preview, preview_start_char, preview_truncated) =
                    search_docs_preview(&hit.text, query);
                let mut item = json!({
                    "id": format_doc_id(hit.id),
                    "source": hit.source,
                    "tier": tier_label(hit.tier_level),
                    "match": hit.match_kind.as_str(),
                    "score": hit.score,
                    "preview": preview,
                    "previewStartChar": preview_start_char,
                    "previewTruncated": preview_truncated,
                });
                if let Some(scores) = &rerank_scores {
                    item["rerankScore"] = json!(scores[index]);
                }
                item
            })
            .collect();
        let note = if items.is_empty() {
            "no reference document matched; treat affected items as 근거 없음 (일반 EUD 지식) — never fabricate a source"
        } else {
            "previews are exact excerpts, not summaries; call docs_get with promising ids before relying on omitted details"
        };
        let mut result =
            json!({ "query": query, "count": items.len(), "hits": items, "note": note });
        if rerank_scores.is_some() {
            result["reranked"] = json!("jev");
        }
        if self.services.rag.semantic_unavailable() {
            result["semanticSearch"] = json!(
                "unavailable on this install: keyword matches only; rephrase with exact identifiers or Korean terms"
            );
        }
        result
    }

    /// Whether the opt-in Jev rerank is on; an unreadable config is off.
    fn jev_enabled(&self) -> bool {
        match self.services.dirs.load_config() {
            Ok(config) => config.jev.enabled,
            Err(_) => {
                eprintln!("eud-agent: jev rerank skipped: config unreadable");
                false
            }
        }
    }

    fn docs_get(&self, args: &Value) -> Result<Value, String> {
        let raw_ids = array_arg(args, "ids")?;
        if raw_ids.len() > DOCS_GET_MAX_IDS {
            return Err(format!(
                "docs_get accepts at most {DOCS_GET_MAX_IDS} ids per call; continue in another call"
            ));
        }
        let mut seen = HashSet::with_capacity(raw_ids.len());
        let mut documents = Vec::with_capacity(raw_ids.len());
        let mut missing_ids = Vec::new();
        for raw_id in raw_ids {
            let text = raw_id
                .as_str()
                .ok_or_else(|| "docs_get ids must be strings".to_string())?;
            let id = parse_doc_id(text)?;
            if !seen.insert(id) {
                return Err(format!("docs_get id '{text}' is duplicated"));
            }
            let Some(entry) = self.services.rag.document(id) else {
                missing_ids.push(text.to_string());
                continue;
            };
            documents.push(json!({
                "id": format_doc_id(entry.id),
                "source": entry.source,
                "tier": tier_label(entry.tier_level),
                "text": entry.text,
            }));
        }
        Ok(json!({
            "count": documents.len(),
            "documents": documents,
            "missingIds": missing_ids,
        }))
    }

    fn next_seq(&self, request_id: &str) -> u64 {
        self.services.journal.entry_count(request_id) as u64 + 1
    }

    fn record(&self, entry: JournalEntry) -> Result<(), String> {
        let request_id = self
            .current_request_id()
            .ok_or_else(|| "no open request to journal against".to_string())?;
        self.services
            .journal
            .record(&request_id, entry)
            .map_err(stringify)
    }
}

#[cfg(test)]
impl ToolServices {
    pub fn for_tests() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        // Nanoseconds alone collide when parallel tests construct runtimes in
        // the same tick; the UUID keeps every runtime's data dirs private.
        let base = std::env::temp_dir().join(format!(
            "eud-agent-runtime-test-{nanos}-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = DataDirs::from_bases(&base, &base);
        let registry = crate::project_registry::ProjectRegistry::new(dirs.clone());
        let candidates = crate::map_candidate::CandidateStore::with_registry(
            dirs.clone(),
            crate::map_import::MapImportStore::new(dirs.clone()),
            registry.clone(),
        );
        let mut services = Self::new(
            dirs,
            candidates,
            crate::write_coordinator::ProjectWriteCoordinator::silent(),
            registry,
        );
        // Tests never read the user's real credential store.
        services.mapvault_key = Arc::new(|| Ok(None));
        services
    }

    /// The MapVault key every session of these services reads.
    pub(crate) fn set_mapvault_key_for_tests(&mut self, key: Option<&str>) {
        let key = key.map(str::to_string);
        self.mapvault_key = Arc::new(move || Ok(key.clone().map(zeroize::Zeroizing::new)));
    }

    /// Open `project` as the one open project of these services and bind
    /// them (and every runtime made from them) to it, the way a session's
    /// services are bound to its project's handle.
    pub fn bind_for_tests(&self, project: &crate::native_project::NativeProject) {
        for handle in self.registry.handles() {
            self.registry.close(handle.id());
        }
        let handle = self.registry.register(project).unwrap();
        *self.native.write() = handle.native().unwrap();
    }
}

#[cfg(test)]
impl SessionToolRuntime {
    pub fn for_tests() -> Self {
        ToolServices::for_tests().session("test-session")
    }

    /// Bind this runtime (and every clone of it) to `project`.
    pub fn bind_for_tests(&self, project: &crate::native_project::NativeProject) {
        self.services.bind_for_tests(project);
    }

    pub(crate) fn execution_lock_for_tests(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.execution_lock)
    }

    pub fn require_sound_build_for_tests(&self) {
        *self.sound_build_required.lock() = true;
    }
}

fn map_palette_catalog_request(args: &Value, tileset: u16) -> Result<Value, String> {
    if args.get("offset").is_some() || args.get("limit").is_some() {
        return Err(
            "map_palette_query does not accept pagination; refine query/filter instead".to_string(),
        );
    }
    let kind = str_arg(args, "kind")?;
    let query = match args.get("query") {
        Some(value) => {
            let query = value
                .as_str()
                .ok_or_else(|| "argument 'query' must be a string".to_string())?
                .trim();
            if query.is_empty() {
                return Err("map_palette_query query must not be blank".to_string());
            }
            Some(query)
        }
        None => None,
    };
    let filter = match args.get("filter") {
        Some(value) => {
            let object = value
                .as_object()
                .ok_or_else(|| "argument 'filter' must be an object".to_string())?;
            if object.is_empty() {
                return Err("map_palette_query filter must not be empty".to_string());
            }
            Some(value)
        }
        None => None,
    };
    if query.is_none() && filter.is_none() {
        return Err(
            "map_palette_query requires a non-blank name query or structured filter".to_string(),
        );
    }

    let mut request = json!({
        "schema": "eud-map-catalog/1",
        "kind": kind,
        "tileset": tileset,
        "offset": 0,
        "limit": MAP_PALETTE_QUERY_MAX_MATCHES + 1,
    });
    if let Some(query) = query {
        request["query"] = json!(query);
    }
    if let Some(filter) = filter {
        request["filter"] = filter.clone();
    }
    Ok(request)
}

fn enforce_map_palette_result_bound(value: Value) -> Result<Value, String> {
    let total = value
        .get("total")
        .and_then(Value::as_u64)
        .ok_or_else(|| "map palette catalog response is missing integer total".to_string())?;
    if total > MAP_PALETTE_QUERY_MAX_MATCHES as u64 {
        return Err(format!(
            "map_palette_query matched {total} entries; refine query/filter to at most {MAP_PALETTE_QUERY_MAX_MATCHES} matches (for exact tiles, search brushes first and filter by terrainType, group, or tile metadata)"
        ));
    }
    let returned = value
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| "map palette catalog response is missing entries".to_string())?
        .len() as u64;
    if returned != total {
        return Err(format!(
            "map palette catalog returned {returned} of {total} bounded matches"
        ));
    }
    Ok(value)
}

fn usize_arg_default(args: &Value, name: &str, default: usize) -> Result<usize, String> {
    let Some(value) = args.get(name) else {
        return Ok(default);
    };
    let value = value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        .ok_or_else(|| format!("argument '{name}' must be a non-negative integer"))?;
    usize::try_from(value).map_err(|_| format!("argument '{name}' is too large"))
}

/// The model-facing `build_run` result: structured diagnostics plus a bounded output excerpt.
/// The raw stdout/stderr stay in the project build log, which `build_log_read` pages, so the
/// observation stays under every provider's tool-result ceiling even when euddraft prints one
/// line per map tile.
/// Wall time a tool call that plays a map may spend in total, below the 240 s tool bound.
const MAP_TEST_TOOL_BUDGET: Duration = Duration::from_secs(220);
/// The serialized size `map_test_run` keeps its observation under.
const MAP_TEST_OBSERVATION_BYTES: usize = 36 * 1024;

/// The time limit of the next run of a tool call that started at `started`, `None` when too little is left.
fn map_test_time_limit(started: Instant) -> Option<Duration> {
    let remaining = MAP_TEST_TOOL_BUDGET.checked_sub(started.elapsed())?;
    let usable = remaining.checked_sub(crate::map_test::RESPONSE_LIMIT)?;
    (usable >= crate::map_test::MIN_RUN_TIME).then(|| usable.min(crate::map_test::RUN_TIME_LIMIT))
}

/// How long a tool call waits for the project transaction another operation holds.
const TOOL_TRANSACTION_WAIT: Duration = Duration::from_secs(120);

thread_local! {
    static TOOL_CALL_STARTED: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Marks, on this thread, when the tool call now entering its project transaction
/// began, for the call's own time budget; cleared when dropped.
struct ToolCallStarted;

impl ToolCallStarted {
    fn mark() -> Self {
        TOOL_CALL_STARTED.with(|started| started.set(Some(Instant::now())));
        Self
    }
}

impl Drop for ToolCallStarted {
    fn drop(&mut self) {
        TOOL_CALL_STARTED.with(|started| started.set(None));
    }
}

/// When the current tool call began, the wait for its project transaction included;
/// now when it did not go through [`SessionToolRuntime::tool_transaction`].
fn tool_call_started() -> Instant {
    TOOL_CALL_STARTED
        .with(|started| started.get())
        .unwrap_or_else(Instant::now)
}

fn tool_transaction_error(
    tool: &str,
    error: crate::write_coordinator::TransactionWaitError,
) -> String {
    use crate::write_coordinator::TransactionWaitError;
    match error {
        TransactionWaitError::Invalid(error) => error,
        TransactionWaitError::Cancelled => {
            format!("{tool}: 프로젝트 작업 차례를 기다리는 중에 실행이 취소되었습니다.")
        }
        TransactionWaitError::Busy(holder) => {
            let holder = holder
                .map(|holder| format!("{} ({}초째)", holder.label, holder.held.as_secs()))
                .unwrap_or_else(|| "알 수 없음".to_string());
            format!(
                "project_busy: 다른 작업이 프로젝트를 쓰고 있어 {}초를 기다린 뒤 {tool}을(를) 실행하지 않았습니다. 잡고 있는 작업: {holder}. 아무것도 바뀌지 않았으니 잠시 뒤 같은 호출을 다시 시도하고, 계속 막히면 사용자에게 이 메시지를 그대로 알리세요.",
                TOOL_TRANSACTION_WAIT.as_secs()
            )
        }
    }
}

/// The trace file euddraft wrote beside a `[main] debug` map.
fn epmap_beside(map: &Path) -> Option<PathBuf> {
    let mut epmap = map.to_path_buf().into_os_string();
    epmap.push(".epmap");
    let epmap = PathBuf::from(epmap);
    epmap.is_file().then_some(epmap)
}

mod game_tools;
pub(crate) mod map_verification;

/// Whether a project path names a map test: a JavaScript test (`NAME.test.js`) or an older `.mtest` script.
fn is_map_test_file(path: &str) -> bool {
    let lower = path.to_lowercase();
    lower.ends_with(".test.js") || lower.ends_with(".mtest")
}

/// `build/test/shots/<test>/` of one test (`tests/a.test.js` or `tests/a.mtest` → `build/test/shots/a`, the
/// folder `tests/a` → `a_players`).
fn shots_dir_for(root: &Path, label: &str) -> PathBuf {
    let name = label.strip_prefix("tests/").unwrap_or(label);
    let lower = name.to_lowercase();
    let cut = [".test.js", ".mtest"]
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
        .map_or(name.len(), |suffix| name.len() - suffix.len());
    let players = if cut == name.len() { "_players" } else { "" };
    let stem = name[..cut].replace(['/', '\\'], "_");
    root.join("build").join("test").join("shots").join(stem + players)
}

/// The humans of the crash check after a build and of a plain `map_test_run`: two, capped by the
/// map's human slots, so a local-player branch that changes shared state is caught as a desync.
const CRASH_CHECK_PLAYERS: u8 = 2;

/// `build/test/desync/<test>/` of one test, or `build/test/desync/_run/` of a run without one,
/// emptied for the run; `None` when it cannot be made (the run then keeps its dumps in temp).
fn fresh_desync_dir(root: &Path, label: Option<&str>) -> Option<PathBuf> {
    let base = root.join("build").join("test").join("desync");
    let dir = match label {
        Some(label) => {
            let shots = shots_dir_for(root, label);
            base.join(shots.file_name()?)
        }
        None => base.join("_run"),
    };
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Rewrites a desync's dump paths under `root` to project-relative ones the model can read.
fn relativize_desync_dumps(runtime: &mut Value, root: &Path) {
    let Some(dumps) = runtime.get_mut("dumps").and_then(Value::as_array_mut) else {
        return;
    };
    let plain_root = PathBuf::from(
        root.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string(),
    );
    for dump in dumps.iter_mut() {
        if let Some(relative) = dump
            .as_str()
            .and_then(|path| {
                let path = Path::new(path.trim_start_matches(r"\\?\"));
                path.strip_prefix(&plain_root).ok().map(Path::to_path_buf)
            })
            .map(|path| path.to_string_lossy().replace('\\', "/"))
        {
            *dump = Value::String(relative);
        }
    }
}

/// Rewrites every shot's `file` to a project-relative path and returns the first
/// [`crate::map_test::SHOTS_SHOWN`] taken shots (`<script>#<name>`, absolute file) in run order.
fn relativize_shots(value: &mut Value, root: &Path) -> Vec<(String, PathBuf)> {
    let mut shown = Vec::new();
    let Some(results) = value.get_mut("results").and_then(Value::as_array_mut) else {
        return shown;
    };
    for result in results.iter_mut() {
        let script = result
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(shots) = result.get_mut("shots").and_then(Value::as_array_mut) else {
            continue;
        };
        for shot in shots.iter_mut() {
            let Some(file) = shot.get("file").and_then(Value::as_str).map(PathBuf::from) else {
                continue;
            };
            if let Ok(relative) = dunce::simplified(&file).strip_prefix(dunce::simplified(root)) {
                shot["file"] = Value::String(relative.to_string_lossy().replace('\\', "/"));
            }
            if shown.len() < crate::map_test::SHOTS_SHOWN && file.is_file() {
                let name = shot
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                shown.push((format!("{script}#{name}"), file));
            }
        }
    }
    shown
}

/// The tests of `tests/` (`.test.js`, `.mtest` and folders, not recursive), sorted, at most `limit`, and how many more there are.
fn project_test_scripts(root: &Path, limit: usize) -> (Vec<(String, PathBuf)>, usize) {
    let Ok(entries) = std::fs::read_dir(root.join("tests")) else {
        return (Vec::new(), 0);
    };
    let mut scripts: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = entry.file_type().ok()?;
            let is_test = if kind.is_dir() {
                crate::map_test::test_driver::is_test_folder(&entry.path())
            } else {
                kind.is_file() && is_map_test_file(&name)
            };
            is_test.then(|| (format!("tests/{name}"), entry.path()))
        })
        .collect();
    scripts.sort_by(|left, right| left.0.cmp(&right.0));
    let omitted = scripts.len().saturating_sub(limit);
    scripts.truncate(limit);
    (scripts, omitted)
}

/// Shrinks a `map_test_run` observation under [`MAP_TEST_OBSERVATION_BYTES`]: screens first, then passed expects.
fn bound_map_test_observation(value: &mut Value) {
    let size = |value: &Value| serde_json::to_string(value).map_or(0, |text| text.len());
    if size(value) <= MAP_TEST_OBSERVATION_BYTES {
        return;
    }
    let Some(results) = value.get_mut("results").and_then(Value::as_array_mut) else {
        return;
    };
    for result in results.iter_mut() {
        if let Some(object) = result.as_object_mut() {
            object.remove("screenText");
        }
        // A JavaScript test keeps the newest log lines, which hold the error that ended it.
        if let Some(lines) = result.pointer_mut("/jsLog/lines").and_then(Value::as_array_mut) {
            let cut = lines.len().saturating_sub(5);
            lines.drain(..cut);
        }
    }
    for result in results.iter_mut() {
        if let Some(expects) = result.get_mut("expects").and_then(Value::as_array_mut) {
            let total = expects.len();
            let failed: Vec<Value> = expects
                .iter()
                .filter(|expect| expect.get("ok") != Some(&Value::Bool(true)))
                .take(20)
                .cloned()
                .collect();
            *expects = failed;
            if let Some(object) = result.as_object_mut() {
                object.insert("expectsShown".to_string(), json!("failed only"));
                object.insert("expectCount".to_string(), json!(total));
            }
        }
    }
    value["truncated"] = Value::Bool(true);
}

fn build_run_observation(result: crate::native_build::NativeBuildResult) -> Result<Value, String> {
    let excerpt = crate::native_build::output_excerpt(&result.stdout, &result.stderr);
    let log_written = !result.log_path.is_empty();
    let mut value = serde_json::to_value(result)
        .map_err(|error| format!("failed to serialize build result: {error}"))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| "failed to serialize build result object".to_string())?;
    object.remove("stdout");
    object.remove("stderr");
    let errors = object
        .remove("errors")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    let mut warnings = object
        .remove("warnings")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    for warning in &mut warnings {
        // A warning's stack is context, not something to repair; the log keeps it.
        if let Some(warning) = warning.as_object_mut() {
            warning.remove("raw");
        }
    }
    object.insert("outputExcerpt".to_string(), Value::String(excerpt));
    object.insert(
        "logPath".to_string(),
        if log_written {
            Value::String(crate::native_build::BUILD_LOG_RELATIVE_PATH.to_string())
        } else {
            Value::Null
        },
    );
    let mut used = double_escaped_len(&Value::Object(object.clone()));
    let mut take = |entries: Vec<Value>| -> (Vec<Value>, usize) {
        let mut kept = Vec::new();
        let mut omitted = 0usize;
        for entry in entries {
            let cost = double_escaped_len(&entry) + 1;
            if used + cost > BUILD_RUN_OBSERVATION_BYTES {
                omitted += 1;
                continue;
            }
            used += cost;
            kept.push(entry);
        }
        (kept, omitted)
    };
    let (errors, omitted_errors) = take(errors);
    let (warnings, omitted_warnings) = take(warnings);
    object.insert("errors".to_string(), Value::Array(errors));
    object.insert("warnings".to_string(), Value::Array(warnings));
    object.insert("omittedErrors".to_string(), json!(omitted_errors));
    object.insert("omittedWarnings".to_string(), json!(omitted_warnings));
    Ok(value)
}

/// The source map's current scenario title, as the map digest reads it.
fn source_map_title(project: &crate::native_project::NativeProject) -> Result<String, String> {
    let chk = isom::chk_extract(&project.source_map_path()?).map_err(|error| error.to_string())?;
    Ok(crate::chk::digest_chk(&chk).map.title)
}

/// Budget for one `release_history` observation, in the same double-escaped measure.
const RELEASE_HISTORY_OBSERVATION_BYTES: usize = 40 * 1024;

/// Keep a `release_history` observation within its budget: first shorten each
/// commit's path list (keeping `pathCount`), then drop the oldest commits,
/// counting them in `commitsOmitted`.
fn bound_release_history(mut value: Value) -> Value {
    for keep in [20, 5, 0] {
        if double_escaped_len(&value) <= RELEASE_HISTORY_OBSERVATION_BYTES {
            return value;
        }
        if let Some(commits) = value["commits"].as_array_mut() {
            for commit in commits.iter_mut() {
                let Some(paths) = commit["paths"].as_array_mut() else {
                    continue;
                };
                if paths.len() > keep {
                    let total = paths.len();
                    paths.truncate(keep);
                    if commit.get("pathCount").is_none() {
                        commit["pathCount"] = json!(total);
                    }
                }
            }
        }
    }
    while double_escaped_len(&value) > RELEASE_HISTORY_OBSERVATION_BYTES {
        let Some(commits) = value["commits"].as_array_mut() else {
            break;
        };
        if commits.pop().is_none() {
            break;
        }
        let omitted = value["commitsOmitted"].as_u64().unwrap_or(0);
        value["commitsOmitted"] = json!(omitted + 1);
    }
    value
}

/// Budget for one `worker_status` observation, in the same double-escaped measure.
const WORKER_STATUS_OBSERVATION_BYTES: usize = 40 * 1024;

/// Keep a `worker_status` observation within its budget: first drop every
/// patch (the file list and counts stay, with `patchesOmitted`), then the
/// per-file detail, keeping each commit's sha and subject.
fn bound_worker_status(mut value: Value) -> Value {
    if double_escaped_len(&value) <= WORKER_STATUS_OBSERVATION_BYTES {
        return value;
    }
    if let Some(details) = value["commitDetails"].as_array_mut() {
        for detail in details.iter_mut() {
            if let Some(files) = detail["files"].as_array_mut() {
                for file in files.iter_mut() {
                    if let Some(file) = file.as_object_mut() {
                        file.remove("patch");
                        file.remove("omitted");
                    }
                }
            }
        }
    }
    value["patchesOmitted"] = Value::Bool(true);
    if double_escaped_len(&value) <= WORKER_STATUS_OBSERVATION_BYTES {
        return value;
    }
    if let Some(details) = value["commitDetails"].as_array_mut() {
        for detail in details.iter_mut() {
            if let Some(detail) = detail.as_object_mut() {
                let files = detail
                    .remove("files")
                    .and_then(|files| files.as_array().map(Vec::len))
                    .unwrap_or(0);
                detail.remove("body");
                detail.insert("fileCount".to_string(), json!(files));
            }
        }
    }
    if let Some(files) = value["changedFiles"].as_array_mut() {
        let total = files.len();
        files.truncate(200);
        if total > 200 {
            value["changedFilesOmitted"] = json!(total - 200);
        }
    }
    if double_escaped_len(&value) <= WORKER_STATUS_OBSERVATION_BYTES {
        return value;
    }
    // Last resort: shorten every list and text until the budget holds, and
    // say how much was left out. Each step only shrinks, so this ends.
    for (lists, texts) in [(50, 2000), (10, 500), (0, 120)] {
        for (key, omitted) in [
            ("commitDetails", "commitDetailsOmitted"),
            ("commits", "commitsOmitted"),
            ("changedFiles", "changedFilesOmitted"),
            ("reverted", "revertedOmitted"),
        ] {
            if let Some(items) = value[key].as_array_mut() {
                if items.len() > lists {
                    let dropped = items.len() - lists;
                    items.truncate(lists);
                    let before = value[omitted].as_u64().unwrap_or(0);
                    value[omitted] = json!(before + dropped as u64);
                }
            }
        }
        for (key, truncated) in [
            ("goal", "goalTruncated"),
            ("summary", "summaryTruncated"),
            ("reason", "reasonTruncated"),
            ("title", "titleTruncated"),
        ] {
            if let Some(text) = value[key].as_str() {
                if text.chars().count() > texts {
                    let kept = text.chars().take(texts).collect::<String>();
                    value[key] = Value::String(kept);
                    value[truncated] = Value::Bool(true);
                }
            }
        }
        if double_escaped_len(&value) <= WORKER_STATUS_OBSERVATION_BYTES {
            return value;
        }
    }
    json!({
        "workerId": value["workerId"],
        "status": value["status"],
        "omitted": "the worker record exceeds the observation budget",
    })
}

/// Bytes of `value` once it is rendered as compact JSON and then embedded as a JSON string —
/// how the Claude adapter measures the text block a native CLI echoes back for a tool result.
fn double_escaped_len(value: &Value) -> usize {
    serde_json::to_string(&Value::String(value.to_string()))
        .map(|text| text.len())
        .unwrap_or(usize::MAX)
}

/// One page of the build log: a 1-based line range, or the lines containing `query`.
fn build_log_page(content: &str, args: &Value) -> Result<Value, String> {
    let path = crate::native_build::BUILD_LOG_RELATIVE_PATH;
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    let query = match args.get("query") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let query = value
                .as_str()
                .ok_or_else(|| "argument 'query' must be a string".to_string())?
                .trim();
            if query.is_empty() {
                return Err("build_log_read query must not be blank".to_string());
            }
            Some(query.to_lowercase())
        }
    };
    let start = usize_arg_default(args, "startLine", 1)?;
    if start == 0 {
        return Err("build_log_read startLine is 1-based and must be at least 1".to_string());
    }
    if total_lines == 0 {
        return Ok(json!({
            "path": path,
            "totalLines": 0,
            "startLine": Value::Null,
            "endLine": 0,
            "count": 0,
            "hasMore": false,
            "nextLine": Value::Null,
            "lines": [],
        }));
    }
    if start > total_lines {
        return Err(format!(
            "build_log_read startLine {start} exceeds {total_lines} total lines"
        ));
    }
    let cut_line = |text: &str| -> String {
        let length = text.chars().count();
        if length <= BUILD_LOG_LINE_CHARS {
            text.to_string()
        } else {
            let head: String = text.chars().take(BUILD_LOG_LINE_CHARS).collect();
            format!(
                "{head} [… line cut, {} more chars]",
                length - BUILD_LOG_LINE_CHARS
            )
        }
    };
    let mut items = Vec::new();
    let mut used_bytes = 256usize; // envelope fields
    let mut last_scanned = start - 1;
    let end = match &query {
        None => {
            let default_end = start
                .saturating_add(BUILD_LOG_DEFAULT_LINES - 1)
                .min(total_lines);
            let end = usize_arg_default(args, "endLine", default_end)?
                .min(total_lines)
                .min(start.saturating_add(BUILD_LOG_MAX_LINES - 1));
            if end < start {
                return Err(format!(
                    "build_log_read endLine {end} precedes startLine {start}"
                ));
            }
            end
        }
        Some(_) => {
            let end = usize_arg_default(args, "endLine", total_lines)?.min(total_lines);
            if end < start {
                return Err(format!(
                    "build_log_read endLine {end} precedes startLine {start}"
                ));
            }
            end
        }
    };
    for line_number in start..=end {
        let text = lines[line_number - 1];
        let selected = match &query {
            None => true,
            Some(query) => text.to_lowercase().contains(query.as_str()),
        };
        if selected {
            let item = json!({ "line": line_number, "text": cut_line(text) });
            let cost = double_escaped_len(&item) + 1;
            let at_limit = !items.is_empty()
                && (used_bytes + cost > BUILD_LOG_PAGE_BYTES
                    || items.len()
                        >= query
                            .as_ref()
                            .map_or(BUILD_LOG_MAX_LINES, |_| BUILD_LOG_MAX_MATCHES));
            if at_limit {
                break;
            }
            used_bytes += cost;
            items.push(item);
        }
        last_scanned = line_number;
    }
    let has_more = last_scanned < end || (query.is_none() && end < total_lines);
    let next_line = has_more.then_some(last_scanned + 1);
    Ok(json!({
        "path": path,
        "totalLines": total_lines,
        "query": query.is_some().then(|| args["query"].clone()),
        "startLine": start,
        "endLine": last_scanned,
        "count": items.len(),
        "hasMore": has_more,
        "nextLine": next_line,
        "lines": items,
    }))
}

fn ranged_file_result(path: &str, content: &str, args: &Value) -> Result<Value, String> {
    let total_lines = content.lines().count();
    if args.get("startLine").is_none() && args.get("endLine").is_none() {
        return Ok(json!({
            "path": path,
            "content": content,
            "startLine": (total_lines > 0).then_some(1),
            "endLine": total_lines,
            "totalLines": total_lines,
            "hasMore": false,
        }));
    }

    let start = usize_arg_default(args, "startLine", 1)?;
    if start == 0 {
        return Err("read_file startLine is 1-based and must be at least 1".to_string());
    }
    if total_lines == 0 {
        return Ok(json!({
            "path": path,
            "content": "",
            "startLine": Value::Null,
            "endLine": 0,
            "totalLines": 0,
            "hasMore": false,
        }));
    }
    if start > total_lines {
        return Err(format!(
            "read_file startLine {start} exceeds {total_lines} total lines"
        ));
    }
    let default_end = start
        .saturating_add(READ_FILE_DEFAULT_LINES - 1)
        .min(total_lines);
    let end = usize_arg_default(args, "endLine", default_end)?.min(total_lines);
    if end < start {
        return Err(format!(
            "read_file endLine {end} precedes startLine {start}"
        ));
    }
    let selected = content
        .lines()
        .skip(start - 1)
        .take(end - start + 1)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(json!({
        "path": path,
        "content": selected,
        "startLine": start,
        "endLine": end,
        "totalLines": total_lines,
        "hasMore": end < total_lines,
    }))
}

fn search_docs_preview(text: &str, query: &str) -> (String, usize, bool) {
    let total_chars = text.chars().count();
    if total_chars <= SEARCH_DOCS_PREVIEW_CHARS {
        return (text.to_string(), 0, false);
    }

    let lower = text.to_lowercase();
    let matched_char = crate::rag::tokenize_lexical(query)
        .iter()
        .filter_map(|term| {
            lower
                .find(term)
                .map(|byte_index| lower[..byte_index].chars().count())
        })
        .min()
        .unwrap_or(0);
    let start = matched_char
        .saturating_sub(SEARCH_DOCS_PREVIEW_CHARS / 3)
        .min(total_chars - SEARCH_DOCS_PREVIEW_CHARS);
    let preview = text
        .chars()
        .skip(start)
        .take(SEARCH_DOCS_PREVIEW_CHARS)
        .collect();
    (preview, start, true)
}

pub(crate) fn format_doc_id(id: u64) -> String {
    format!("{id:016x}")
}

fn parse_doc_id(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    if text.is_empty() || text.len() > 16 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "documentation id '{text}' must contain 1 to 16 hexadecimal digits"
        ));
    }
    u64::from_str_radix(text, 16)
        .map_err(|error| format!("invalid documentation id '{text}': {error}"))
}

pub(crate) fn tier_label(tier_level: u8) -> &'static str {
    match tier_level {
        3 => "primary",
        2 => "lecture",
        1 => "general",
        _ => "qa",
    }
}
/// An explicit non-empty `starcraftPath` wins; otherwise the minimap resolves the
/// StarCraft folder exactly like every other Map renderer, so an unset config
/// falls back to the default install folder instead of reaching the native
/// renderer as an empty path.
fn minimap_starcraft_path(dirs: &DataDirs, args: &Value) -> Result<PathBuf, String> {
    match args.get("starcraftPath").and_then(Value::as_str) {
        Some(explicit) if !explicit.trim().is_empty() => Ok(PathBuf::from(explicit)),
        _ => crate::map_context::resolve_starcraft_path(dirs),
    }
}

fn render_scale_arg(args: &Value) -> Result<usize, String> {
    let scale = usize_arg_default(args, "scale", 4)?;
    if !matches!(scale, 1 | 2 | 4 | 8) {
        return Err("map render scale must be 1, 2, 4, or 8".to_string());
    }
    Ok(scale)
}

fn render_map_tool(
    map: &std::path::Path,
    state: &crate::map_candidate::CandidateStateView,
    args: &Value,
    starcraft_path: &std::path::Path,
) -> Result<Value, String> {
    let x = usize_arg_default(args, "x", 0)?;
    let y = usize_arg_default(args, "y", 0)?;
    let width = usize_arg_default(args, "width", usize::from(state.baseline.width))?;
    let height = usize_arg_default(args, "height", usize::from(state.baseline.height))?;
    let scale = render_scale_arg(args)?;
    if width == 0
        || height == 0
        || x + width > usize::from(state.baseline.width)
        || y + height > usize::from(state.baseline.height)
    {
        return Err("map render crop is outside candidate dimensions".to_string());
    }
    let layers = args
        .get("layers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| {
            vec![
                json!("terrain"),
                json!("doodads"),
                json!("sprites"),
                json!("units"),
                json!("buildings"),
            ]
        });
    let request = json!({
        "schema": "eud-map-render/1",
        "mode": "region",
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "scale": scale,
        "layers": layers,
    });
    let grid = match args.get("grid") {
        None => true,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| "argument 'grid' must be a boolean".to_string())?,
    };
    let image = isom::render_region(map, starcraft_path, request.to_string().as_bytes())
        .map_err(|error| format!("map render failed: {error}"))?;
    if !grid {
        return crate::map_agent::mcp_image(&image);
    }
    let (image, metadata) = crate::map_render_grid::annotate(&image, x, y, scale);
    let mut result = crate::map_agent::mcp_image(&image)?;
    result["grid"] = metadata;
    Ok(result)
}

/// Exact MTXM tile ids of one bounded rectangle of `map` (the visible
/// candidate or the request draft), returned as row-major rows so the model
/// reads ids instead of probing them through `terrain.set` conflicts.
/// One saved selection without its rows, as `map_selection_list` and
/// `map_selection_write` report it.
fn selection_summary(selection: &crate::map_stamp::PersistentSelection) -> Value {
    json!({
        "id": selection.id,
        "label": selection.label,
        "role": selection.role,
        "layers": selection.layers,
        "bounds": selection.bounds,
        "selectedCells": selection.selected_cells,
    })
}

fn terrain_read_tool(
    map: &std::path::Path,
    state: &crate::map_candidate::CandidateStateView,
    args: &Value,
) -> Result<Value, String> {
    let required = |name: &str| -> Result<usize, String> {
        if args.get(name).is_none() {
            return Err(format!("argument '{name}' is required"));
        }
        usize_arg_default(args, name, 0)
    };
    let x = required("x")?;
    let y = required("y")?;
    let width = required("width")?;
    let height = required("height")?;
    let map_width = usize::from(state.baseline.width);
    let map_height = usize::from(state.baseline.height);
    if width == 0 || height == 0 {
        return Err("map terrain read rectangle must have a nonzero width and height".to_string());
    }
    let count = width.saturating_mul(height);
    if count > tools::MAP_TERRAIN_READ_MAX_TILES {
        return Err(format!(
            "map terrain read covers {count} tiles; read at most {} tiles per call; split the rectangle",
            tools::MAP_TERRAIN_READ_MAX_TILES
        ));
    }
    if x >= map_width || y >= map_height || width > map_width - x || height > map_height - y {
        return Err(format!(
            "map terrain read rectangle ({x},{y},{width},{height}) is outside candidate dimensions {map_width}x{map_height}"
        ));
    }
    let chk = isom::chk_extract(map).map_err(|error| error.to_string())?;
    let digest = crate::chk::digest_chk(&chk);
    let stride = usize::from(digest.map.width);
    if stride != map_width || usize::from(digest.map.height) != map_height {
        return Err(format!(
            "map dimensions {}x{} do not match the candidate baseline {map_width}x{map_height}",
            digest.map.width, digest.map.height
        ));
    }
    if digest.tiles.len() < map_width * map_height {
        return Err(format!(
            "MTXM holds {} of {} expected tiles; the map terrain is incomplete",
            digest.tiles.len(),
            map_width * map_height
        ));
    }
    let rows = (y..y + height)
        .map(|row| {
            let start = row * stride + x;
            Value::Array(
                digest.tiles[start..start + width]
                    .iter()
                    .map(|tile| json!(tile))
                    .collect(),
            )
        })
        .collect::<Vec<_>>();
    let sections = crate::chk::assemble_sections(&crate::chk::walk_sections(&chk));
    let editor_rows = sections
        .get("TILE")
        .filter(|tiles| tiles.len() == map_width * map_height * 2)
        .map(|tiles| {
            (y..y + height)
                .map(|row| {
                    let start = (row * stride + x) * 2;
                    tiles[start..start + width * 2]
                        .chunks_exact(2)
                        .map(|cell| u16::from_le_bytes([cell[0], cell[1]]))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        });
    Ok(json!({
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "count": count,
        "rows": rows,
        "editorRows": editor_rows,
    }))
}

pub(crate) struct MapObjectSnapshot {
    layers: std::collections::BTreeMap<&'static str, Vec<Value>>,
}

impl MapObjectSnapshot {
    pub(crate) fn page(&self, layer: &str, offset: usize, limit: usize) -> Result<Value, String> {
        let items = self
            .layers
            .get(layer)
            .ok_or_else(|| format!("unsupported map object layer '{layer}'"))?;
        let total = items.len();
        let items = items
            .iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect::<Vec<_>>();
        Ok(json!({"layer": layer, "offset": offset, "total": total, "items": items}))
    }
}

pub(crate) fn map_object_snapshot(
    map: &std::path::Path,
    starcraft_path: &std::path::Path,
    revision_key: &str,
    baseline_hash: &str,
) -> Result<MapObjectSnapshot, String> {
    let chk = isom::chk_extract(map).map_err(|error| error.to_string())?;
    let digest = crate::chk::digest_chk(&chk);
    let sections = crate::chk::assemble_sections(&crate::chk::walk_sections(&chk));
    let buildings = map_building_ids(starcraft_path, &digest.map.tileset)?;
    let mut layers = std::collections::BTreeMap::from([
        ("units", Vec::new()),
        ("buildings", Vec::new()),
        ("doodads", Vec::new()),
        ("sprites", Vec::new()),
        ("locations", Vec::new()),
    ]);

    let raw_units = sections.get("UNIT").map(Vec::as_slice).unwrap_or(&[]);
    for (ordinal, (unit, bytes)) in digest
        .units
        .iter()
        .zip(raw_units.chunks_exact(crate::chk::UNIT_ENTRY_SIZE))
        .enumerate()
    {
        let building = buildings.contains(&unit.type_id);
        let layer = if building { "buildings" } else { "units" };
        layers
            .get_mut(layer)
            .expect("object layer exists")
            .push(json!({
                "object": unit,
                "objectRef": {
                    "kind": if building { "building" } else { "unit" },
                    "ordinal": ordinal,
                    "semanticFingerprint": crate::map_model::hex_sha256(bytes),
                    "revisionKey": revision_key,
                    "baselineHash": baseline_hash,
                }
            }));
    }

    let raw_doodads = sections.get("DD2 ").map(Vec::as_slice).unwrap_or(&[]);
    for doodad in &digest.doodads {
        let start = doodad.ordinal.saturating_mul(crate::chk::DD2_ENTRY_SIZE);
        let Some(bytes) = raw_doodads.get(start..start.saturating_add(crate::chk::DD2_ENTRY_SIZE))
        else {
            continue;
        };
        layers
            .get_mut("doodads")
            .expect("object layer exists")
            .push(json!({
                "object": doodad,
                "objectRef": {
                    "kind": "doodad",
                    "ordinal": doodad.ordinal,
                    "semanticFingerprint": crate::map_model::hex_sha256(bytes),
                    "revisionKey": revision_key,
                    "baselineHash": baseline_hash,
                }
            }));
    }

    let raw_sprites = sections.get("THG2").map(Vec::as_slice).unwrap_or(&[]);
    for sprite in &digest.sprites {
        let start = sprite.ordinal.saturating_mul(crate::chk::THG2_ENTRY_SIZE);
        let Some(bytes) = raw_sprites.get(start..start.saturating_add(crate::chk::THG2_ENTRY_SIZE))
        else {
            continue;
        };
        layers
            .get_mut("sprites")
            .expect("object layer exists")
            .push(json!({
                "object": sprite,
                "objectRef": {
                    "kind": "sprite",
                    "ordinal": sprite.ordinal,
                    "semanticFingerprint": crate::map_model::hex_sha256(bytes),
                    "revisionKey": revision_key,
                    "baselineHash": baseline_hash,
                }
            }));
    }

    layers
        .get_mut("locations")
        .expect("object layer exists")
        .extend(digest.locations.iter().map(|location| {
            json!({
                "location": location,
                "revisionKey": revision_key,
                "baselineHash": baseline_hash,
            })
        }));

    Ok(MapObjectSnapshot { layers })
}

pub(crate) fn map_objects_page(
    map: &std::path::Path,
    starcraft_path: &std::path::Path,
    revision_key: &str,
    baseline_hash: &str,
    layer: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, String> {
    map_object_snapshot(map, starcraft_path, revision_key, baseline_hash)?
        .page(layer, offset, limit)
}

pub(crate) fn map_building_ids(
    starcraft_path: &std::path::Path,
    tileset_name: &str,
) -> Result<std::collections::BTreeSet<u16>, String> {
    let tileset = [
        "badlands",
        "platform",
        "installation",
        "ashworld",
        "jungle",
        "desert",
        "arctic",
        "twilight",
    ]
    .iter()
    .position(|candidate| *candidate == tileset_name)
    .ok_or_else(|| format!("unknown map tileset: {tileset_name}"))?;
    let request = json!({
        "schema": "eud-map-catalog/1",
        "kind": "buildings",
        "tileset": tileset,
        "offset": 0,
        "limit": 512,
    });
    let result = isom::catalog_query(starcraft_path, request.to_string().as_bytes())
        .map_err(|error| format!("building DAT catalog is unavailable: {error}"))?;
    let value: Value = serde_json::from_str(&result)
        .map_err(|error| format!("building DAT catalog response is invalid: {error}"))?;
    let entries = value["entries"]
        .as_array()
        .ok_or_else(|| "building DAT catalog has no entries array".to_string())?;
    if entries.is_empty() {
        return Err("building DAT catalog is empty".to_string());
    }
    entries
        .iter()
        .map(|entry| {
            entry["id"]
                .as_u64()
                .and_then(|id| u16::try_from(id).ok())
                .ok_or_else(|| "building DAT catalog contains an invalid id".to_string())
        })
        .collect()
}

pub(crate) fn map_asset_inventory(map_path: &std::path::Path) -> Result<BTreeMap<String, String>, String> {
    let digest = isom::map_digest(map_path)
        .map_err(|_| "저장된 맵의 MPQ inventory를 읽을 수 없습니다.".to_string())?;
    let value: Value = serde_json::from_str(&digest)
        .map_err(|_| "맵 MPQ inventory 응답이 올바르지 않습니다.".to_string())?;
    let assets = value["extraAssets"]["assets"]
        .as_array()
        .ok_or_else(|| "맵 MPQ inventory가 없습니다.".to_string())?;
    let mut inventory = BTreeMap::new();
    for asset in assets {
        let path = asset["path"]
            .as_str()
            .filter(|path| !path.is_empty())
            .ok_or_else(|| "맵 MPQ asset path가 올바르지 않습니다.".to_string())?;
        let sha256 = asset["sha256"]
            .as_str()
            .filter(|sha256| sha256.len() == 64)
            .ok_or_else(|| "맵 MPQ asset checksum이 올바르지 않습니다.".to_string())?;
        if inventory
            .insert(path.to_ascii_lowercase(), sha256.to_string())
            .is_some()
        {
            return Err("맵 MPQ inventory에 중복 path가 있습니다.".to_string());
        }
    }
    Ok(inventory)
}

pub(crate) fn managed_sound_hash(path: &str) -> Option<&str> {
    let hash = path
        .strip_prefix("staredit\\wav\\ea_")?
        .strip_suffix(".ogg")?;
    if matches!(hash.len(), 16 | 24 | 32 | 64)
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Some(hash)
    } else {
        None
    }
}

/// Where each normalized OGG of a batch lands: `unique` holds each distinct
/// destination with the first input index that produced it (native order),
/// and `slot_of[i]` is input `i`'s position in `unique`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SoundBatchPlan {
    unique: Vec<(String, usize)>,
    slot_of: Vec<usize>,
}

/// Choose content-addressed destinations for a whole batch (later inputs see
/// earlier choices, so two different OGGs never share a path) and refuse the
/// batch up front when the map lacks a free WAV slot for every new sound.
fn plan_sound_batch<'a>(
    inventory: &BTreeMap<String, String>,
    used_wav_slots: usize,
    normalized_sha256s: impl Iterator<Item = &'a str>,
) -> Result<SoundBatchPlan, String> {
    let mut working = inventory.clone();
    let mut plan = SoundBatchPlan {
        unique: Vec::new(),
        slot_of: Vec::new(),
    };
    for (index, sha256) in normalized_sha256s.enumerate() {
        let path = select_managed_sound_path_from_inventory(&working, sha256)?;
        working.insert(path.clone(), sha256.to_string());
        let slot = match plan
            .unique
            .iter()
            .position(|(existing, _)| *existing == path)
        {
            Some(slot) => slot,
            None => {
                plan.unique.push((path, index));
                plan.unique.len() - 1
            }
        };
        plan.slot_of.push(slot);
    }
    let new_sounds = plan
        .unique
        .iter()
        .filter(|(path, _)| !inventory.contains_key(path))
        .count();
    let free = 512_usize.saturating_sub(used_wav_slots);
    if new_sounds > free {
        return Err(format!(
            "맵의 WAV 슬롯이 부족합니다: 새 사운드 {new_sounds}개가 필요하지만 빈 슬롯은 {free}개입니다. 조각 길이를 늘리거나 쓰지 않는 사운드를 정리한 뒤 다시 시도하세요. 맵은 변경하지 않았습니다."
        ));
    }
    Ok(plan)
}

fn select_managed_sound_path(
    map_path: &std::path::Path,
    normalized_sha256: &str,
) -> Result<String, String> {
    let inventory = map_asset_inventory(map_path)?;
    select_managed_sound_path_from_inventory(&inventory, normalized_sha256)
}

fn select_managed_sound_path_from_inventory(
    inventory: &BTreeMap<String, String>,
    normalized_sha256: &str,
) -> Result<String, String> {
    if normalized_sha256.len() != 64
        || !normalized_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("정규화된 OGG checksum이 올바르지 않습니다.".to_string());
    }
    for length in [16usize, 24, 32, 64] {
        let path = format!("staredit\\wav\\ea_{}.ogg", &normalized_sha256[..length]);
        match inventory.get(&path) {
            None => return Ok(path),
            Some(existing) if existing == normalized_sha256 => return Ok(path),
            Some(_) => continue,
        }
    }
    Err("관리형 MPQ sound path checksum prefix가 모두 충돌합니다.".to_string())
}

fn select_managed_sound_replacement_path_from_inventory(
    inventory: &BTreeMap<String, String>,
    old_mpq_path: &str,
    normalized_sha256: &str,
) -> Result<String, String> {
    if managed_sound_hash(old_mpq_path).is_none()
        || normalized_sha256.len() != 64
        || !normalized_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("편집된 OGG 경로 또는 checksum이 올바르지 않습니다.".to_string());
    }
    for length in [16usize, 24, 32, 64] {
        let path = format!("staredit\\wav\\ea_{}.ogg", &normalized_sha256[..length]);
        if path != old_mpq_path && !inventory.contains_key(&path) {
            return Ok(path);
        }
    }
    Err("편집본용 관리형 MPQ sound path checksum prefix가 모두 사용 중입니다.".to_string())
}

fn load_rag(dirs: &DataDirs) -> Rag {
    let index_path = dirs.rag_dir().join(crate::bootstrap::RAG_INDEX_FILENAME);
    let cache_dir = Some(dirs.models_dir());
    match Rag::from_index_file(&index_path, cache_dir.clone()) {
        Ok(rag) => rag,
        Err(_) => Rag::new(Vec::new(), cache_dir),
    }
}

fn stringify(error: impl std::fmt::Display) -> String {
    error.to_string()
}

struct SourceLineage {
    baseline: Option<String>,
    latest_write: Option<String>,
    created: bool,
}

/// The project files one journal entry changed. `manifest` is the `.eap`
/// path and `source_map` the source map, as the open project names them.
fn journal_claim_paths(
    entry: &JournalEntry,
    manifest: Option<&str>,
    source_map: Option<&str>,
) -> Vec<String> {
    let manifest = || manifest.map(str::to_string);
    let source_map = || source_map.map(str::to_string);
    match (&entry.tool, &entry.target) {
        // The main file lives in the manifest; the source itself is unchanged.
        (WriteTool::SetMain, _) => manifest().into_iter().collect(),
        (_, JournalTarget::Dat { table, .. }) => vec![match table {
            DatTable::Dat => "dat/standard.json",
            DatTable::Xdat => "dat/xdat.json",
            DatTable::Tbl => "dat/tbl.json",
            DatTable::Req => "dat/requirements.json",
            DatTable::Btn => "dat/buttons.json",
        }
        .to_string()],
        (_, JournalTarget::Path { path }) => vec![path.clone()],
        (_, JournalTarget::Rename { from, to }) => vec![from.clone(), to.clone()],
        (
            _,
            JournalTarget::Setting { .. }
            | JournalTarget::Plugin { .. }
            | JournalTarget::ProjectManifest { .. },
        ) => manifest().into_iter().collect(),
        (_, JournalTarget::Map { .. } | JournalTarget::MapSound { .. }) => {
            source_map().into_iter().collect()
        }
        (_, JournalTarget::WorkspacePath { .. }) => Vec::new(),
    }
}

/// `path` as the project-relative `/` spelling `git status` reports, or `None`
/// when it is not inside the project root. A provider's own tools report
/// absolute paths, and the root may be spelled canonically or not.
fn project_relative_path(root: Option<&Path>, path: &str) -> Option<String> {
    let spelled = |path: &Path| {
        let text = path.to_string_lossy().replace('\\', "/");
        text.strip_prefix("//?/")
            .unwrap_or(&text)
            .trim_end_matches('/')
            .to_string()
    };
    let candidate = Path::new(path);
    if !candidate.is_absolute() && !path.contains(':') {
        return crate::write_coordinator::normalize_claim_path(path);
    }
    let root = root?;
    let full = spelled(candidate);
    let roots = [Some(root.to_path_buf()), std::fs::canonicalize(root).ok()];
    roots.iter().flatten().find_map(|root| {
        let root = spelled(root);
        let prefix = full.get(..root.len())?;
        let same = if cfg!(any(windows, target_os = "macos")) {
            prefix.eq_ignore_ascii_case(&root)
        } else {
            prefix == root
        };
        let rest = full.get(root.len()..)?.strip_prefix('/')?;
        same.then(|| crate::write_coordinator::normalize_claim_path(rest))
            .flatten()
    })
}

fn created_source_matches(created: &str, path: &str) -> bool {
    created == path
        || path
            .strip_prefix(created)
            .is_some_and(|suffix| suffix.starts_with('.') && !suffix[1..].contains('/'))
}

fn concurrent_source_conflict(path: &str, detail: &str) -> String {
    format!("ConcurrentWriteConflict: `{path}` {detail}")
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing or non-string argument '{name}'"))
}

fn optional_u64_arg(args: &Value, name: &str) -> Result<Option<u64>, String> {
    match args.get(name) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("non-integer argument '{name}'")),
    }
}

fn array_arg<'a>(args: &'a Value, name: &str) -> Result<&'a [Value], String> {
    args.get(name)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| format!("missing or non-array argument '{name}'"))
}

fn i64_arg(args: &Value, name: &str) -> Result<i64, String> {
    args.get(name)
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .ok_or_else(|| format!("missing or non-integer argument '{name}'"))
}

fn dat_scalar_json(value: &DatScalar) -> Value {
    match value {
        DatScalar::Number(value) => Value::from(*value),
        DatScalar::Text(value) => Value::String(value.clone()),
    }
}

/// New full path for a rename: keep the source's parent folder, swap the leaf.
// Native source paths keep their declared extension. Generated euddraft plugin
// paths are materialized exactly as stored in the project manifest.
fn plugin_text(plugin: &crate::native_project::EdsPlugin) -> String {
    if let Some(raw_text) = &plugin.raw_text {
        return raw_text.clone();
    }
    let mut text = format!("[{}]\n", plugin.section);
    for entry in &plugin.entries {
        match &entry.value {
            Some(value) => text.push_str(&format!("{}: {}\n", entry.key, value)),
            None => text.push_str(&format!("{}\n", entry.key)),
        }
    }
    text
}

fn native_source_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    if normalized == "src" || normalized.starts_with("src/") {
        normalized
    } else {
        format!("src/{}", normalized.trim_start_matches('/'))
    }
}

fn native_source_dir(path: &str) -> String {
    if path.trim().is_empty() {
        "src".to_string()
    } else {
        native_source_path(path).trim_end_matches('/').to_string()
    }
}

fn sibling_path(path: &str, newname: &str) -> String {
    match path.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{newname}"),
        None => newname.to_string(),
    }
}

/// New full path for a move: the leaf under `dest` (an empty dest = project root).
fn moved_path(path: &str, dest: &str) -> String {
    let leaf = path.rsplit_once('/').map(|(_, leaf)| leaf).unwrap_or(path);
    if dest.is_empty() {
        leaf.to_string()
    } else {
        format!("{dest}/{leaf}")
    }
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
struct ToolCompletionBarrier {
    reached: tokio::sync::oneshot::Sender<()>,
    released: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
impl SessionToolRuntime {
    // Used by the Windows-only PowerShell process contracts.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn pause_mutation_completion(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (reached, observed) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        *self.completion_barrier.lock() = Some(ToolCompletionBarrier { reached, released });
        (observed, release)
    }
}

#[cfg(test)]
#[path = "tool_exec/blocking_completion_tests.rs"]
mod blocking_completion_tests;

#[cfg(test)]
#[path = "tool_exec/document_tests.rs"]
mod document_tests;

#[cfg(test)]
#[path = "tool_exec/mapvault_tests.rs"]
mod mapvault_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn javascript_tests_and_mtest_scripts_are_one_sorted_list() {
        let root =
            std::env::temp_dir().join(format!("eud-tests-{}", uuid::Uuid::new_v4().simple()));
        let tests = root.join("tests");
        std::fs::create_dir_all(tests.join("lib.test.js")).unwrap();
        for name in ["b.test.js", "a.mtest", "c.TEST.JS", "helper.js", "notes.md"] {
            std::fs::write(tests.join(name), b"").unwrap();
        }
        let (scripts, omitted) = project_test_scripts(&root, 20);
        let names: Vec<&str> = scripts.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["tests/a.mtest", "tests/b.test.js", "tests/c.TEST.JS"]);
        assert_eq!(omitted, 0);
        assert!(shots_dir_for(&root, "tests/b.test.js").ends_with(Path::new("shots").join("b")));
        assert!(shots_dir_for(&root, "tests/b").ends_with(Path::new("shots").join("b_players")));
        assert!(shots_dir_for(&root, "tests/c.TEST.JS").ends_with(Path::new("shots").join("c")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shots_become_project_paths_and_the_first_four_are_shown() {
        let root =
            std::env::temp_dir().join(format!("eud-shots-{}", uuid::Uuid::new_v4().simple()));
        let dir = shots_dir_for(&root, "tests/q_skill.mtest");
        assert!(dir.ends_with(
            Path::new("build")
                .join("test")
                .join("shots")
                .join("q_skill")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = |name: &str| {
            let file = dir.join(format!("{name}.png"));
            std::fs::write(&file, b"png").unwrap();
            json!({"line": 1, "name": name, "frame": 10, "file": file.to_string_lossy()})
        };
        let mut value = json!({"results": [{"path": "tests/q_skill.mtest", "shots": [
            shot("a"), shot("b"), {"line": 3, "name": "c", "frame": 12, "error": "unavailable: x"},
            shot("d"), shot("e"), shot("f")
        ]}]});
        // The project root arrives in its verbatim spelling, the runner's paths without it.
        let verbatim = if cfg!(windows) {
            PathBuf::from(format!(r"\\?\{}", root.display()))
        } else {
            root.clone()
        };
        let shown = relativize_shots(&mut value, &verbatim);
        assert_eq!(
            value["results"][0]["shots"][0]["file"],
            "build/test/shots/q_skill/a.png"
        );
        let names: Vec<&str> = shown.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "tests/q_skill.mtest#a",
                "tests/q_skill.mtest#b",
                "tests/q_skill.mtest#d",
                "tests/q_skill.mtest#e"
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn open_runtime(request_id: &str) -> SessionToolRuntime {
        let runtime = SessionToolRuntime::for_tests();
        runtime.begin_request(request_id, "test-project").unwrap();
        runtime.register_write_request("test mutation").unwrap();
        runtime
    }

    #[test]
    fn map_sound_tools_key_the_audio_store_by_the_project_workspace_id() {
        // Given: a native project named like a real one ("rpg", not a digest)
        // whose source map already carries a managed sound, and a request that
        // begins with that display name, exactly as a session does.
        let services = ToolServices::for_tests();
        let root = services.dirs.app_data().join("rpg");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures");
        let plain = root.join("maps/plain.scx");
        std::fs::copy(fixtures.join("map_agent_rich.scx"), &plain).unwrap();
        let ogg = std::fs::read(fixtures.join("tone.ogg")).unwrap();
        let ogg_sha256 = format!("{:x}", Sha256::digest(&ogg));
        let mpq_path = format!("staredit\\wav\\ea_{}.ogg", &ogg_sha256[..16]);
        isom::map_sound_add(
            &plain,
            &root.join("maps/source.scx"),
            &crate::bootstrap::sha256_file(&plain).unwrap(),
            &mpq_path,
            &ogg,
        )
        .unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "rpg".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let runtime = services.session("sound-session");
        runtime.begin_request("sound-request", "rpg").unwrap();

        // When: the model lists the map's sounds.
        let listed = runtime.execute(tools::MAP_SOUND_LIST_TOOL, &json!({}));

        // Then: the managed sound's project-source lookup succeeds instead of
        // rejecting the display name as an audio store id.
        let listed = listed.unwrap();
        let sounds = listed["sounds"].as_array().unwrap();
        assert!(sounds
            .iter()
            .any(|sound| sound["mpqPath"] == json!(mpq_path) && sound["managed"] == json!(true)));
    }

    #[test]
    fn eps_map_selection_write_saves_palette_areas_the_map_window_reads() {
        // Given: an EPS session on a native project with a real source map.
        let services = ToolServices::for_tests();
        let root = services.dirs.app_data().join("rpg");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures")
            .join("map_agent_rich.scx");
        std::fs::copy(fixture, root.join("maps/source.scx")).unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "rpg".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let runtime = services.session("eps-session");
        let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = notified.clone();
        runtime.set_palette_notifier(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        runtime.begin_request("eps-request", "rpg").unwrap();

        // When: the model saves an area of two rectangles minus one cell.
        let saved = runtime
            .execute(
                tools::MAP_SELECTION_WRITE_TOOL,
                &json!({
                    "action": "save",
                    "label": "D2 방울 늪",
                    "role": "target",
                    "layers": ["terrain", "doodads"],
                    "rects": [
                        {"x": 2, "y": 1, "width": 3, "height": 2},
                        {"x": 4, "y": 3, "width": 1, "height": 1}
                    ],
                    "exclude": [{"x": 2, "y": 1, "width": 1, "height": 1}]
                }),
            )
            .unwrap();

        // Then: it is a new palette selection the Map window and later
        // requests read, and the open windows were told.
        assert_eq!(saved["created"], json!(true));
        assert_eq!(saved["selection"]["selectedCells"], json!(6));
        assert_eq!(
            saved["selection"]["bounds"],
            json!({"left": 2, "top": 1, "right": 5, "bottom": 4})
        );
        assert_eq!(notified.load(Ordering::SeqCst), 1);
        let id = saved["selection"]["id"].as_str().unwrap().to_string();
        assert!(root.join(".eud-agent/map/selection-palette.json").is_file());
        let listed = runtime
            .execute(tools::MAP_SELECTION_LIST_TOOL, &json!({}))
            .unwrap();
        assert_eq!(listed["count"], json!(1));
        assert_eq!(listed["selections"][0]["label"], json!("D2 방울 늪"));
        let read = runtime
            .execute(tools::MAP_SELECTION_READ_TOOL, &json!({"selectionId": id}))
            .unwrap();
        assert_eq!(
            read["rows"],
            json!([
                {"y": 1, "spans": [[3, 5]]},
                {"y": 2, "spans": [[2, 5]]},
                {"y": 3, "spans": [[4, 5]]}
            ])
        );

        // A taken label, an off-map rectangle, an unknown id, and a team
        // task's working area are refused before anything is written.
        let area = |extra: Value| {
            let mut args = json!({
                "action": "save",
                "label": "다른 영역",
                "role": "reference",
                "layers": ["terrain"],
                "rects": [{"x": 0, "y": 0, "width": 1, "height": 1}]
            });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            args
        };
        for (args, expected) in [
            (area(json!({"label": "D2 방울 늪"})), "already used"),
            (
                area(json!({"rects": [{"x": 255, "y": 0, "width": 1, "height": 1}]})),
                "leaves the",
            ),
            (area(json!({"selectionId": "missing"})), "does not exist"),
            (area(json!({"selectionId": "team-abc"})), "map_task_request"),
            (
                area(json!({"exclude": [{"x": 0, "y": 0, "width": 1, "height": 1}]})),
                "would be empty",
            ),
        ] {
            let error = runtime
                .execute(tools::MAP_SELECTION_WRITE_TOOL, &args)
                .unwrap_err();
            assert!(error.contains(expected), "{args}: {error}");
        }
        assert_eq!(notified.load(Ordering::SeqCst), 1);

        // Replacing by id keeps the id; delete removes it.
        let replaced = runtime
            .execute(
                tools::MAP_SELECTION_WRITE_TOOL,
                &area(json!({"selectionId": id, "label": "D2 방울 늪"})),
            )
            .unwrap();
        assert_eq!(replaced["created"], json!(false));
        assert_eq!(replaced["selection"]["id"], json!(id));
        assert_eq!(replaced["selection"]["role"], json!("reference"));
        runtime
            .execute(
                tools::MAP_SELECTION_WRITE_TOOL,
                &json!({"action": "delete", "selectionId": id}),
            )
            .unwrap();
        let listed = runtime
            .execute(tools::MAP_SELECTION_LIST_TOOL, &json!({}))
            .unwrap();
        assert_eq!(listed["count"], json!(0));
        assert_eq!(notified.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn release_prepare_names_the_build_after_the_next_version_and_stored_title() {
        if !crate::git::available() {
            eprintln!("skipping release_prepare test: git is not installed on this machine");
            return;
        }
        // Given: an EPS session on a git-tracked native project with a real source map.
        let services = ToolServices::for_tests();
        let root = services.dirs.app_data().join("defense");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/isom/tests/fixtures/map_agent_rich.scx");
        std::fs::copy(fixture, root.join("maps/source.scx")).unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "defense".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        crate::git::prepare(&root);
        services.bind_for_tests(&project);
        let runtime = services.session("eps-session");
        runtime.begin_request("release-1", "defense").unwrap();
        runtime.register_write_request("release").unwrap();

        // When: the first release reads its history and names its title.
        let history = runtime
            .execute(tools::RELEASE_HISTORY_TOOL, &json!({}))
            .unwrap();
        let chk = isom::chk_extract(&root.join("maps/source.scx")).unwrap();
        assert_eq!(
            history["sourceTitle"],
            json!(crate::chk::digest_chk(&chk).map.title)
        );
        assert_eq!(history["gitAvailable"], json!(true));
        assert_eq!(history["previousVersion"], Value::Null);
        assert_eq!(history["nextVersion"], json!("v1.0"));
        assert_eq!(history["totalCommits"], json!(1));
        let prepared = runtime
            .execute(tools::RELEASE_PREPARE_TOOL, &json!({"title": "운빨디펜스"}))
            .unwrap();

        // Then: the build output and in-game title carry the version, the title
        // is stored, and the release waits for a successful build to be tagged.
        assert_eq!(prepared["version"], json!("v1.0"));
        assert_eq!(prepared["tag"], json!("release/v1.0"));
        assert_eq!(
            prepared["outputMap"],
            json!("build/[EUD]운빨디펜스v1.0.scx")
        );
        assert_eq!(prepared["outputTitle"], json!("운빨디펜스 v1.0"));
        let manifest = services.native().open().unwrap().manifest().clone();
        assert_eq!(manifest.output_map, "build/[EUD]운빨디펜스v1.0.scx");
        assert_eq!(
            manifest.settings.output_title.as_deref(),
            Some("운빨디펜스 v1.0")
        );
        assert_eq!(
            manifest.settings.release_title.as_deref(),
            Some("운빨디펜스")
        );
        assert_eq!(
            runtime.pending_release("release-1").as_deref(),
            Some("v1.0")
        );
        assert!(!runtime.built_current_revision());
        let entries = services
            .journal
            .selected_entries("release-1", &crate::journal::DecisionIds::All)
            .unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries
            .iter()
            .all(|entry| entry.tool == WriteTool::SettingsSet));
        let settings = runtime
            .execute(
                "settings_get",
                &json!({"scope": "project", "key": "OutputTitle"}),
            )
            .unwrap();
        assert_eq!(settings["value"], json!("운빨디펜스 v1.0"));

        // When: v1.0 is released and the next request releases again.
        let record = crate::git::commit_turn(&root, "배포 v1.0")
            .unwrap()
            .unwrap();
        crate::release::tag_release(&root, "v1.0", Some(&record), true).unwrap();
        runtime.release_write_registration().unwrap();
        runtime.begin_request("release-2", "defense").unwrap();
        assert_eq!(runtime.pending_release("release-1"), None);
        runtime.register_write_request("release").unwrap();
        let stale = runtime
            .execute(tools::RELEASE_PREPARE_TOOL, &json!({"version": "v1.0"}))
            .unwrap_err();
        let next = runtime
            .execute(tools::RELEASE_PREPARE_TOOL, &json!({}))
            .unwrap();

        // Then: an old version is refused, and the default is one minor up
        // under the stored title.
        assert!(stale.contains("v1.0"), "{stale}");
        assert_eq!(next["version"], json!("v1.1"));
        assert_eq!(next["previousVersion"], json!("v1.0"));
        assert_eq!(next["outputMap"], json!("build/[EUD]운빨디펜스v1.1.scx"));
        assert_eq!(next["outputTitle"], json!("운빨디펜스 v1.1"));
        let history = runtime
            .execute(tools::RELEASE_HISTORY_TOOL, &json!({}))
            .unwrap();
        assert_eq!(history["previousTag"], json!("release/v1.0"));
        assert_eq!(history["totalCommits"], json!(0));
        assert!(!tools::hidden_from_workers(tools::BUILD_RUN_TOOL));
        assert!(tools::hidden_from_workers(tools::RELEASE_PREPARE_TOOL));
    }

    #[test]
    fn release_history_stays_within_its_observation_budget() {
        let commits: Vec<Value> = (0..300)
            .map(|index| {
                json!({
                    "sha": format!("{index:040x}"),
                    "subject": "밸런스 조정 \"보스\" \\ 체력".repeat(4),
                    "timestamp": 1_700_000_000 + index,
                    "paths": (0..30).map(|path| format!("src/모듈{path}/파일{index}.eps")).collect::<Vec<_>>(),
                })
            })
            .collect();
        let bounded = bound_release_history(json!({
            "commits": commits,
            "totalCommits": 300,
            "commitsOmitted": 0,
        }));
        assert!(double_escaped_len(&bounded) <= RELEASE_HISTORY_OBSERVATION_BYTES);
        let kept = bounded["commits"].as_array().unwrap();
        assert!(!kept.is_empty());
        assert_eq!(
            kept.len() as u64 + bounded["commitsOmitted"].as_u64().unwrap(),
            300
        );
        assert_eq!(kept[0]["pathCount"], json!(30));
        assert_eq!(
            kept[0]["sha"],
            json!(format!("{:040x}", 0)),
            "newest first kept"
        );

        let small = json!({"commits": [{"sha": "a", "paths": ["src/main.eps"]}]});
        assert_eq!(bound_release_history(small.clone()), small);
    }

    #[test]
    fn minimap_starcraft_path_never_hands_the_renderer_an_empty_path() {
        // Given: a configured StarCraft folder and a model call that passes an
        // empty `starcraftPath` (the config previously leaked through as "").
        let services = ToolServices::for_tests();
        let configured = services.dirs.app_data().join("StarCraft");
        std::fs::create_dir_all(&configured).unwrap();
        services
            .dirs
            .save_config(&crate::config::Config {
                starcraft_path: configured.display().to_string(),
                ..crate::config::Config::default()
            })
            .unwrap();

        // Then: an empty or absent argument resolves the configured folder,
        // and only a non-empty argument overrides it.
        if std::env::var_os("STARCRAFT_PATH").is_none() {
            for args in [json!({}), json!({ "starcraftPath": "" })] {
                assert_eq!(
                    minimap_starcraft_path(&services.dirs, &args).unwrap(),
                    configured
                );
            }
        }
        let explicit = json!({ "starcraftPath": r"D:\Games\StarCraft" });
        assert_eq!(
            minimap_starcraft_path(&services.dirs, &explicit).unwrap(),
            PathBuf::from(r"D:\Games\StarCraft")
        );
    }

    #[test]
    fn prepared_native_source_baseline_admits_an_exact_file_edit() {
        // Given: a real native project whose canonical src/ is captured into the
        // trusted turn baseline that write tools use for stale checks.
        let services = ToolServices::for_tests();
        let root = services.dirs.app_data().join("source-baseline-project");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        std::fs::write(root.join("maps/source.scx"), b"fixture map").unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "Source baseline project".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        services
            .native()
            .write_source("src/main.eps", "// baseline\n")
            .unwrap();
        services.native().create_source_dir("src/nested").unwrap();
        services
            .native()
            .write_source("src/nested/helper.eps", "// nested\n")
            .unwrap();
        let manager = crate::workspace::WorkspaceManager::for_root(
            services.dirs.clone(),
            services.native().project_root().unwrap(),
        );
        let workspace = manager
            .prepare_session_current("source-baseline-session")
            .unwrap();
        let baseline = manager
            .begin_turn(&workspace, "source-baseline-request")
            .unwrap();

        let runtime = services.session("source-baseline-session");
        runtime
            .begin_request("source-baseline-request", "source-baseline-project")
            .unwrap();
        runtime
            .register_write_request("edit the existing source")
            .unwrap();
        runtime
            .bind_source_baseline("source-baseline-request", baseline.baseline_root.clone())
            .unwrap();
        runtime
            .execute("search_docs", &json!({"query": "epScript comment"}))
            .unwrap();

        // When: the production file-edit path resolves the native src/ path against that mirror.
        runtime
            .execute(
                "file_edit",
                &json!({
                    "path": "src/main.eps",
                    "edits": [{"old_text": "// baseline\n", "new_text": "// baseline\n// edited\n"}],
                }),
            )
            .unwrap();

        // Then: the existing source is edited, while a genuinely absent source has no baseline.
        assert_eq!(
            services.native().read_source("src/main.eps").unwrap(),
            "// baseline\n// edited\n"
        );
        let entries = services
            .journal
            .selected_entries("source-baseline-request", &crate::journal::DecisionIds::All)
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tool, WriteTool::FileWrite);
        assert_eq!(
            entries[0].target,
            JournalTarget::Path {
                path: "src/main.eps".to_string()
            }
        );
        assert_eq!(
            crate::workspace::read_source_baseline(&baseline.baseline_root, "src/missing.eps")
                .unwrap(),
            None
        );
        assert_eq!(
            crate::workspace::read_source_baseline(
                &baseline.baseline_root,
                "src/nested/helper.eps"
            )
            .unwrap()
            .as_deref(),
            Some("// nested\n")
        );
        assert_eq!(
            crate::workspace::read_source_baseline(&baseline.baseline_root, "nested/helper.eps")
                .unwrap()
                .as_deref(),
            Some("// nested\n")
        );
        manager.finish_turn(&baseline).unwrap();
    }

    #[test]
    fn a_moved_source_stays_editable_and_an_edited_source_stays_movable() {
        // Given: a native project whose src/ holds two modules in one folder,
        // captured into the turn baseline, and a request with write access.
        let services = ToolServices::for_tests();
        let root = services.dirs.app_data().join("moved-source-project");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        std::fs::write(root.join("maps/source.scx"), b"fixture map").unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "Moved source project".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let native = services.native();
        native
            .write_source("src/main.eps", "import places as pl;\n")
            .unwrap();
        native
            .write_source("src/places.eps", "// places\n")
            .unwrap();
        native
            .write_source("src/hero.eps", "import places as pl;\n")
            .unwrap();
        let manager = crate::workspace::WorkspaceManager::for_root(
            services.dirs.clone(),
            services.native().project_root().unwrap(),
        );
        let workspace = manager
            .prepare_session_current("moved-source-session")
            .unwrap();
        let baseline = manager
            .begin_turn(&workspace, "moved-source-request")
            .unwrap();
        let runtime = services.session("moved-source-session");
        runtime
            .begin_request("moved-source-request", "moved-source-project")
            .unwrap();
        runtime.register_write_request("reorganize src").unwrap();
        runtime
            .bind_source_baseline("moved-source-request", baseline.baseline_root.clone())
            .unwrap();
        runtime
            .execute("search_docs", &json!({"query": "epScript import"}))
            .unwrap();
        let import_edit = |path: &str| {
            json!({
                "path": path,
                "edits": [{"old_text": "import places as pl;", "new_text": "import data.places as pl;"}],
            })
        };

        // When: one module is moved and then edited, the other edited and then moved.
        runtime
            .execute("mkdir", &json!({"path": "src/data"}))
            .unwrap();
        runtime
            .execute("mkdir", &json!({"path": "src/player"}))
            .unwrap();
        runtime
            .execute(
                "file_move",
                &json!({"path": "src/places.eps", "destFolder": "src/data"}),
            )
            .unwrap();
        runtime
            .execute(
                "file_move",
                &json!({"path": "src/hero.eps", "destFolder": "src/player"}),
            )
            .unwrap();
        runtime
            .execute("file_edit", &import_edit("src/player/hero.eps"))
            .unwrap();
        runtime
            .execute("file_edit", &import_edit("src/main.eps"))
            .unwrap();
        runtime
            .execute(
                "file_rename",
                &json!({"path": "src/main.eps", "newname": "root.eps"}),
            )
            .unwrap();

        // Then: both succeed and keep the request's own edits.
        assert_eq!(
            native.read_source("src/player/hero.eps").unwrap(),
            "import data.places as pl;\n"
        );
        assert_eq!(
            native.read_source("src/root.eps").unwrap(),
            "import data.places as pl;\n"
        );

        // And: a change another writer makes to a moved file is still refused.
        native
            .write_source("src/player/hero.eps", "// someone else\n")
            .unwrap();
        let moved_again = runtime.execute(
            "file_move",
            &json!({"path": "src/player/hero.eps", "destFolder": "src/data"}),
        );
        assert!(moved_again
            .unwrap_err()
            .contains("the live file changed after this session read it"));
        manager.finish_turn(&baseline).unwrap();
    }

    #[test]
    fn build_run_observation_replaces_raw_streams_with_a_bounded_excerpt() {
        let giant = format!(
            "Null tiles at: {} - Allocating objects..",
            (0..65_056)
                .map(|i| format!("({}, {})", i % 256, i / 256))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let result = crate::native_build::NativeBuildResult {
            ok: true,
            errors: Vec::new(),
            warnings: Vec::new(),
            raw_status: 0,
            stdout: format!("Loading map\n{giant}\nOutput scenario.chk : 1.794MB\n"),
            stderr: String::new(),
            log_path: "E:/anywhere/build/euddraft/build.log".to_string(),
            deployed_map: None,
            deployment: crate::native_build::MapDeployment::PathUnavailable,
            artifacts: crate::native_build::NativeBuildArtifacts {
                build_dir: "build".to_string(),
                wireframe_editor: None,
                requirement_file: None,
                eds_path: "build/main.eds".to_string(),
                output_map: "build/output.scx".to_string(),
                data_editor: None,
                extra_data_editor: None,
                custom_tbl: None,
                python_path_bootstrap: None,
            },
        };
        let value = build_run_observation(result).unwrap();
        assert!(value.get("stdout").is_none());
        assert!(value.get("stderr").is_none());
        assert_eq!(value["logPath"], "build/euddraft/build.log");
        assert_eq!(value["deployment"], "pathUnavailable");
        assert_eq!(value["ok"], true);
        assert_eq!(value["warnings"], json!([]));
        let excerpt = value["outputExcerpt"].as_str().unwrap();
        assert!(excerpt.contains("Loading map"));
        assert!(excerpt.contains("Output scenario.chk : 1.794MB"));
        assert!(excerpt.contains("[… line cut,"));
        assert_eq!(value["omittedErrors"], 0);
        assert_eq!(value["omittedWarnings"], 0);
        // The whole observation stays far below the 64 KiB native tool-result ceiling.
        assert!(double_escaped_len(&value) < 16 * 1024);
    }

    #[test]
    fn build_run_observation_keeps_diagnostics_within_the_double_escaped_ceiling() {
        let diagnostic = |index: usize| crate::native_build::NativeBuildError {
            source: "euddraft".to_string(),
            file: format!(
                "D:\\a\\euddraft\\euddraft\\.venv\\Lib\\site-packages\\eudplib\\module{index}.py"
            ),
            line: index as u64,
            message: format!("EPWarning: \"quoted\" warning {index} with C:\\paths\\inside"),
            raw: format!("  File \"D:\\a\\euddraft\\frame{index}.py\", line 1, in f\n").repeat(60),
            count: 1,
        };
        let result = crate::native_build::NativeBuildResult {
            ok: false,
            errors: (0..30).map(diagnostic).collect(),
            warnings: (0..60).map(diagnostic).collect(),
            raw_status: 1,
            stdout: "x".repeat(100_000),
            stderr: "y\\z\"".repeat(20_000),
            log_path: String::new(),
            deployed_map: None,
            deployment: crate::native_build::MapDeployment::NotAttempted,
            artifacts: crate::native_build::NativeBuildArtifacts {
                build_dir: "build".to_string(),
                wireframe_editor: None,
                requirement_file: None,
                eds_path: "build/main.eds".to_string(),
                output_map: "build/output.scx".to_string(),
                data_editor: None,
                extra_data_editor: None,
                custom_tbl: None,
                python_path_bootstrap: None,
            },
        };
        let value = build_run_observation(result).unwrap();
        assert!(double_escaped_len(&value) <= BUILD_RUN_OBSERVATION_BYTES);
        assert!(double_escaped_len(&value) < 64 * 1024);
        let kept_errors = value["errors"].as_array().unwrap().len();
        let kept_warnings = value["warnings"].as_array().unwrap().len();
        assert!(kept_errors > 0);
        assert_eq!(value["omittedErrors"], 30 - kept_errors);
        assert_eq!(value["omittedWarnings"], 60 - kept_warnings);
        assert_eq!(
            kept_errors + value["omittedErrors"].as_u64().unwrap() as usize,
            30
        );
        // Warnings travel without their stacks; errors keep theirs.
        assert!(value["errors"][0].get("raw").is_some());
        assert!(value["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|warning| warning.get("raw").is_none()));
        assert_eq!(value["logPath"], Value::Null);
    }

    #[test]
    fn build_log_page_reads_ranges_and_queries_with_continuation() {
        let content = (1..=1_000)
            .map(|i| {
                if i == 500 {
                    format!("Null tiles at: {}", "(0, 0), ".repeat(2_000))
                } else if i % 100 == 0 {
                    format!("line {i} EPWarning: something")
                } else {
                    format!("line {i}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        let first = build_log_page(&content, &json!({})).unwrap();
        assert_eq!(first["totalLines"], 1_000);
        assert_eq!(first["startLine"], 1);
        assert_eq!(first["endLine"], 200);
        assert_eq!(first["count"], 200);
        assert_eq!(first["hasMore"], true);
        assert_eq!(first["nextLine"], 201);
        assert_eq!(first["lines"][0], json!({"line": 1, "text": "line 1"}));

        let middle = build_log_page(&content, &json!({"startLine": 499, "endLine": 501})).unwrap();
        assert_eq!(middle["count"], 3);
        let cut = middle["lines"][1]["text"].as_str().unwrap();
        assert!(cut.starts_with("Null tiles at: (0, 0), "));
        assert!(cut.ends_with("more chars]"));
        assert!(cut.chars().count() < BUILD_LOG_LINE_CHARS + 64);

        let capped = build_log_page(&content, &json!({"startLine": 1, "endLine": 1_000})).unwrap();
        assert_eq!(capped["endLine"], 400);
        assert_eq!(capped["nextLine"], 401);

        let tail = build_log_page(&content, &json!({"startLine": 990})).unwrap();
        assert_eq!(tail["endLine"], 1_000);
        assert_eq!(tail["hasMore"], false);
        assert_eq!(tail["nextLine"], Value::Null);

        let matches = build_log_page(&content, &json!({"query": "epwarning"})).unwrap();
        // Line 500 is the giant tile line, so nine of the ten hundreds match.
        assert_eq!(matches["count"], 9);
        assert_eq!(matches["hasMore"], false);
        assert_eq!(matches["lines"][0]["line"], 100);
        assert_eq!(matches["lines"][8]["line"], 1_000);
        let resumed =
            build_log_page(&content, &json!({"query": "EPWarning", "startLine": 301})).unwrap();
        assert_eq!(resumed["count"], 6);
        assert_eq!(resumed["lines"][0]["line"], 400);

        assert!(build_log_page(&content, &json!({"startLine": 0})).is_err());
        assert!(build_log_page(&content, &json!({"startLine": 1_001})).is_err());
        assert!(build_log_page(&content, &json!({"query": "  "})).is_err());
        let empty = build_log_page("", &json!({})).unwrap();
        assert_eq!(empty["totalLines"], 0);
        assert_eq!(empty["count"], 0);

        // Backslash- and quote-heavy frames stop at the double-escaped byte budget, not at
        // 400 lines, and the page says where to continue.
        let frames = (0..1_000)
            .map(|i| format!("  File \"D:\\a\\euddraft\\euddraft\\.venv\\Lib\\site-packages\\eudplib\\core\\mapdata\\fixmapdata{i}.py\", line {i}, in _fix_mtxm_0_0_null"))
            .collect::<Vec<_>>()
            .join("\n");
        let page = build_log_page(&frames, &json!({"endLine": 1_000})).unwrap();
        assert!(double_escaped_len(&page) <= BUILD_LOG_PAGE_BYTES);
        let count = page["count"].as_u64().unwrap();
        assert!(count < 400, "{count}");
        assert_eq!(page["hasMore"], true);
        assert_eq!(page["nextLine"], count + 1);
        let query_page =
            build_log_page(&frames, &json!({"query": "fixmapdata", "endLine": 1_000})).unwrap();
        assert!(double_escaped_len(&query_page) <= BUILD_LOG_PAGE_BYTES);
        assert_eq!(query_page["hasMore"], true);
        assert_eq!(
            query_page["nextLine"],
            query_page["count"].as_u64().unwrap() + 1
        );
    }

    #[test]
    fn execute_without_open_request_is_rejected() {
        // No begin_request -> no live request id to resolve against.
        let runtime = SessionToolRuntime::for_tests();
        let error = runtime
            .execute("project_status", &json!({}))
            .expect_err("a tool call outside a turn must be rejected");
        assert!(error.contains("no agent request is open"), "got: {error}");
    }

    #[tokio::test]
    async fn ask_waits_for_all_answers_and_resumes_the_same_tool_call() {
        let runtime = SessionToolRuntime::for_tests();
        let sessions = crate::session::SessionStore::new(&runtime.data_dirs());
        let now = crate::session::now_unix_millis();
        let mut autonomous = crate::autonomous::AutonomousRunState::new(
            "사용자 선택이 필요한 작업".to_string(),
            "turn-ask".to_string(),
            "req-ask".to_string(),
            "project".to_string(),
            "revision".to_string(),
            Default::default(),
            now,
        );
        let binding = crate::provider::ProviderBinding::new(
            crate::provider::ProviderId::Codex,
            "gpt-test".to_string(),
            None,
        )
        .unwrap();
        autonomous.last_checkpoint = Some(binding.conversation.clone());
        sessions
            .save(&crate::session::SessionRecord {
                meta: crate::session::SessionMeta {
                    id: runtime.session_id().to_string(),
                    name: "ask lifecycle".to_string(),
                    project: "project".to_string(),
                    kind: crate::session::SessionKind::Eps,
                    provider: binding.provider,
                    model: binding.model.clone(),
                    created_at: now / 1_000,
                    last_conversation_at: now,
                    team_parent: None,
                    worker_parent: None,
                    project_id: None,
                    workspace_id: None,
                },
                provider_binding: binding,
                pending_request_ids: Vec::new(),
                context_usage: None,
                panel_log: Value::Null,
                context_state: Default::default(),
                task_state: Default::default(),
                autonomous_run: Some(autonomous),
                team_tasks: Vec::new(),
                workers: Vec::new(),
            })
            .unwrap();
        runtime.begin_request("req-ask", "project").unwrap();
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let (autonomous_events, mut emitted_autonomous) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_autonomous_emitter(move |event| {
            autonomous_events
                .send(event)
                .map_err(|_| "autonomous event receiver closed".to_string())
        });

        let asking = runtime.clone();
        let task = tokio::spawn(async move {
            asking
                .ask(&json!({
                    "questions": [
                        {
                            "id": "mode",
                            "header": "방식",
                            "question": "어떤 방식을 사용할까요?",
                            "options": [
                                {"label": "A", "description": "첫 번째"},
                                {"label": "B", "description": "두 번째"}
                            ]
                        },
                        {
                            "id": "features",
                            "question": "필요한 항목을 고르세요.",
                            "multi": true,
                            "options": [
                                {"label": "로그"},
                                {"label": "알림"}
                            ]
                        }
                    ]
                }))
                .await
        });

        let event = emitted.recv().await.expect("ask event must be emitted");
        assert_eq!(event.questions.len(), 2);
        assert_eq!(event.questions[0].id, "mode");
        let restored = runtime.pending_ask().expect("ask is pending");
        assert_eq!(restored.request_id, event.request_id);
        assert_eq!(restored.questions, event.questions);
        assert_eq!(restored.status, crate::ipc::AskEventStatus::Pending);
        assert!(restored.wait_seconds.unwrap() <= event.wait_seconds.unwrap());
        assert_eq!(
            sessions
                .load(runtime.session_id())
                .unwrap()
                .autonomous_run
                .unwrap()
                .status,
            crate::autonomous::AutonomousRunStatus::WaitingInput
        );
        assert_eq!(
            emitted_autonomous.recv().await.unwrap().status,
            crate::autonomous::AutonomousRunStatus::WaitingInput
        );

        let incomplete = runtime
            .answer_ask(
                &event.request_id,
                BTreeMap::from([(
                    "mode".to_string(),
                    crate::ipc::AskAnswer {
                        answers: vec!["A".to_string()],
                    },
                )]),
            )
            .expect_err("every related question must be answered");
        assert!(incomplete.contains("every question"));

        runtime
            .answer_ask(
                &event.request_id,
                BTreeMap::from([
                    (
                        "features".to_string(),
                        crate::ipc::AskAnswer {
                            answers: vec!["로그".to_string(), "직접 입력".to_string()],
                        },
                    ),
                    (
                        "mode".to_string(),
                        crate::ipc::AskAnswer {
                            answers: vec!["A".to_string()],
                        },
                    ),
                ]),
            )
            .unwrap();

        let result = task.await.unwrap().unwrap();
        assert_eq!(result["answers"]["mode"]["answers"], json!(["A"]));
        assert_eq!(
            result["answers"]["features"]["answers"],
            json!(["로그", "직접 입력"])
        );
        assert!(runtime.pending_ask().is_none());
        assert_eq!(
            sessions
                .load(runtime.session_id())
                .unwrap()
                .autonomous_run
                .unwrap()
                .status,
            crate::autonomous::AutonomousRunStatus::Running
        );
        assert_eq!(
            emitted_autonomous.recv().await.unwrap().status,
            crate::autonomous::AutonomousRunStatus::Running
        );
    }

    #[tokio::test]
    async fn dropped_ask_future_releases_the_session_slot() {
        let runtime = SessionToolRuntime::for_tests();
        runtime.begin_request("req-ask-drop", "project").unwrap();
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let args = json!({
            "questions": [{
                "id": "mode",
                "question": "방식을 고르세요.",
                "options": [{"label": "A"}, {"label": "B"}]
            }]
        });

        let first_runtime = runtime.clone();
        let first_args = args.clone();
        let first = tokio::spawn(async move { first_runtime.ask(&first_args).await });
        let first_event = emitted.recv().await.expect("first ask event");
        assert_eq!(first_event.request_id, "ask-1");
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());

        let second_runtime = runtime.clone();
        let second_args = args.clone();
        let second = tokio::spawn(async move { second_runtime.ask(&second_args).await });
        let second_event = tokio::time::timeout(Duration::from_secs(1), emitted.recv())
            .await
            .expect("a dropped ask must release the session slot")
            .expect("second ask event");
        assert_eq!(second_event.request_id, "ask-2");

        runtime.cancel_pending_ask();
        assert_eq!(second.await.unwrap().unwrap_err(), "ask request cancelled");
    }

    fn ask_args() -> Value {
        json!({
            "questions": [{
                "id": "mode",
                "question": "방식을 고르세요.",
                "options": [{"label": "A"}, {"label": "B"}]
            }]
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unanswered_ask_expires_into_a_text_handoff() {
        // Native CLIs abort a silent MCP call after 300s, so the wait is bounded
        // and the model continues by restating the question as plain text.
        let runtime = SessionToolRuntime::for_tests();
        runtime.set_ask_wait_timeout(Duration::from_millis(50));
        runtime.begin_request("req-ask-expire", "project").unwrap();
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let identity = crate::provider_runtime::RunIdentity {
            session_id: runtime.session_id().to_string(),
            run_id: crate::provider_runtime::RunId::new(1),
            request_id: "req-ask-expire".to_string(),
            session_kind: crate::session::SessionKind::Eps,
            cancellation_generation: 0,
        };
        let (_cancel, receiver) = tokio::sync::watch::channel(0_u64);
        runtime.set_cancellation(receiver);
        let mut waiting = runtime.subscribe_ask_waiting();

        let outcome = runtime.ask_for_run(&identity, &ask_args()).await.unwrap();
        assert_eq!(outcome["status"], "unanswered");
        assert_eq!(outcome["questionIds"], json!(["mode"]));
        assert_eq!(outcome["waitedSeconds"], json!(0));
        let pending = emitted.recv().await.unwrap();
        assert_eq!(pending.status, crate::ipc::AskEventStatus::Pending);
        assert_eq!(pending.kind, crate::ipc::AskKind::Question);
        assert_eq!(pending.wait_seconds, Some(0));
        assert!(pending.questions[0].id == "mode");
        let expired = emitted.recv().await.unwrap();
        assert_eq!(expired.request_id, pending.request_id);
        assert_eq!(expired.status, crate::ipc::AskEventStatus::Expired);
        assert_eq!(expired.questions, pending.questions);
        assert!(runtime.pending_ask().is_none());
        assert!(!*waiting.borrow_and_update());
        assert!(runtime.ask_expired_for_request("req-ask-expire"));

        let late = runtime
            .answer_ask(&pending.request_id, BTreeMap::new())
            .expect_err("an expired ask cannot be answered");
        assert!(late.starts_with("ask_expired"), "{late}");

        let again = runtime
            .ask_for_run(&identity, &ask_args())
            .await
            .expect_err("the same run cannot ask again after an expiry");
        assert!(again.contains("unanswered"), "{again}");

        runtime.begin_iteration("req-ask-expire").unwrap();
        assert!(!runtime.ask_expired_for_request("req-ask-expire"));
    }

    fn run_identity(
        runtime: &SessionToolRuntime,
        run: u64,
    ) -> crate::provider_runtime::RunIdentity {
        crate::provider_runtime::RunIdentity {
            session_id: runtime.session_id().to_string(),
            run_id: crate::provider_runtime::RunId::new(run),
            request_id: "req-team".to_string(),
            session_kind: crate::session::SessionKind::Eps,
            cancellation_generation: 0,
        }
    }

    fn scoped_runtime() -> SessionToolRuntime {
        let runtime = SessionToolRuntime::for_tests();
        runtime.begin_request("req-team", "project").unwrap();
        let (cancel, receiver) = tokio::sync::watch::channel(0_u64);
        runtime.set_cancellation(receiver);
        std::mem::forget(cancel);
        runtime
    }

    #[test]
    fn each_session_role_is_offered_exactly_its_browser_tools() {
        fn browser_names(runtime: &SessionToolRuntime) -> Vec<String> {
            runtime
                .tool_descriptors()
                .iter()
                .filter_map(|descriptor| descriptor["name"].as_str())
                .filter(|name| tools::is_browser_tool(name))
                .map(str::to_string)
                .collect()
        }
        let on_windows = |tools: &[&str]| -> Vec<String> {
            if cfg!(windows) {
                tools.iter().map(|name| name.to_string()).collect()
            } else {
                Vec::new()
            }
        };

        let runtime = SessionToolRuntime::for_tests();
        assert_eq!(
            browser_names(&runtime),
            on_windows(tools::BROWSER_TOOLS),
            "the main EPS session gets every browser tool (none off Windows)"
        );
        runtime.set_worker_parent(Some("parent".to_string()));
        for (profile, expected) in [
            (
                crate::worker::WorkerProfile::Research,
                on_windows(tools::BROWSER_READ_TOOLS),
            ),
            (crate::worker::WorkerProfile::MapResearch, Vec::new()),
            (crate::worker::WorkerProfile::Implementation, Vec::new()),
        ] {
            runtime.set_worker_profile(profile);
            assert_eq!(browser_names(&runtime), expected, "{profile:?}");
        }

        let services = ToolServices::for_tests();
        let map = services.map_session("map-session");
        assert!(browser_names(&map).is_empty(), "Map sessions get none");
        std::fs::remove_dir_all(services.dirs.app_data()).ok();
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn browser_calls_are_admitted_like_any_tool_and_carry_their_session() {
        let runtime = scoped_runtime();
        let identity = run_identity(&runtime, 1);
        let missing = runtime
            .browser_for_run(&identity, tools::BROWSER_TABS_TOOL, &json!({}))
            .await
            .unwrap_err();
        assert!(missing.contains("브라우저"), "{missing}");

        let calls = Arc::new(Mutex::new(Vec::<crate::browser::BrowserCall>::new()));
        let recorded = Arc::clone(&calls);
        runtime.set_browser_executor(move |call| {
            recorded.lock().push(call.clone());
            Box::pin(async move { Ok(json!({"ran": call.tool})) })
        });
        let value = runtime
            .browser_for_run(&identity, tools::BROWSER_TABS_TOOL, &json!({}))
            .await
            .unwrap();
        assert_eq!(value, json!({"ran": "browser_tabs"}));

        let invalid = runtime
            .browser_for_run(&identity, tools::BROWSER_OPEN_TOOL, &json!({"link": "x"}))
            .await
            .unwrap_err();
        assert!(invalid.contains("browser_open"), "{invalid}");

        let mut stale = identity.clone();
        stale.request_id = "req-other".to_string();
        let error = runtime
            .browser_for_run(&stale, tools::BROWSER_TABS_TOOL, &json!({}))
            .await
            .unwrap_err();
        assert!(error.starts_with("stale provider run"), "{error}");
        // The main EPS session acts on pages.
        runtime
            .browser_for_run(
                &identity,
                tools::BROWSER_CLICK_TOOL,
                &json!({"tabId": "t1", "ref": "e1"}),
            )
            .await
            .unwrap();

        runtime.set_worker_parent(Some("parent".to_string()));
        runtime.set_worker_profile(crate::worker::WorkerProfile::MapResearch);
        let refused = runtime
            .browser_for_run(
                &identity,
                tools::BROWSER_SNAPSHOT_TOOL,
                &json!({"tabId": "t1"}),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("worker_tool_unavailable"), "{refused}");
        runtime.set_worker_profile(crate::worker::WorkerProfile::Research);
        runtime
            .browser_for_run(
                &identity,
                tools::BROWSER_SNAPSHOT_TOOL,
                &json!({"tabId": "t1"}),
            )
            .await
            .unwrap();
        let refused = runtime
            .browser_for_run(
                &identity,
                tools::BROWSER_CLICK_TOOL,
                &json!({"tabId": "t1", "ref": "e1"}),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("worker_tool_unavailable"), "{refused}");

        let calls = calls.lock();
        assert_eq!(
            calls
                .iter()
                .map(|call| call.tool.as_str())
                .collect::<Vec<_>>(),
            [
                tools::BROWSER_TABS_TOOL,
                tools::BROWSER_CLICK_TOOL,
                tools::BROWSER_SNAPSHOT_TOOL
            ],
            "refused calls never reach the browser"
        );
        assert!(calls
            .iter()
            .all(|call| call.session_id == runtime.session_id() && call.project_id == "project"));
        assert_eq!(calls[2].args, json!({"tabId": "t1"}));
        let names = runtime
            .tool_descriptors()
            .iter()
            .filter_map(|descriptor| descriptor["name"].as_str().map(str::to_string))
            .filter(|name| tools::is_browser_tool(name))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            tools::BROWSER_READ_TOOLS,
            "a research worker is offered the read tools only"
        );
        assert!(
            calls.iter().all(|call| call.confirm.is_some()),
            "every admitted call carries the confirmation channel"
        );
    }

    fn confirm_identity(runtime: &SessionToolRuntime) -> crate::provider_runtime::RunIdentity {
        run_identity(runtime, 1)
    }

    fn confirmation(wait: Duration) -> crate::browser::BrowserConfirmation {
        crate::browser::BrowserConfirmation {
            question: "에이전트가 \"결제하기\" 를 누르려고 합니다.".to_string(),
            wait,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn browser_confirmations_ask_once_and_allow_only_on_allow() {
        use crate::browser::ConfirmAnswer;
        for (answer, allowed) in [
            ("허용", ConfirmAnswer::Allowed),
            ("거부", ConfirmAnswer::Denied),
            ("다른 답", ConfirmAnswer::Denied),
        ] {
            let runtime = scoped_runtime();
            let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
            runtime.set_ask_emitter(move |event| {
                events
                    .send(event)
                    .map_err(|_| "ask event receiver closed".to_string())
            });
            let identity = confirm_identity(&runtime);
            let asking = runtime.clone();
            let waiting = tokio::spawn(async move {
                asking
                    .confirm_browser_action(&identity, confirmation(Duration::from_secs(30)))
                    .await
            });
            let pending = emitted.recv().await.unwrap();
            assert_eq!(pending.status, crate::ipc::AskEventStatus::Pending);
            assert_eq!(pending.wait_seconds, Some(30), "the browser's shorter wait");
            assert_eq!(pending.questions.len(), 1);
            let question = &pending.questions[0];
            assert_eq!(question.id, "browser_confirm");
            assert_eq!(question.header.as_deref(), Some("브라우저 확인"));
            assert!(question.question.contains("결제하기"));
            assert_eq!(
                question
                    .options
                    .iter()
                    .map(|option| option.label.as_str())
                    .collect::<Vec<_>>(),
                ["허용", "거부"]
            );
            assert_eq!(
                pending.kind,
                crate::ipc::AskKind::BrowserConfirm,
                "the card says an expiry is a refusal"
            );
            let restored = runtime
                .pending_ask()
                .expect("a restored panel shows the card");
            assert_eq!(restored.kind, crate::ipc::AskKind::BrowserConfirm);
            assert!(
                restored.wait_seconds.unwrap() <= 30,
                "a restored card counts down the confirmation's own wait"
            );
            runtime
                .answer_ask(
                    &pending.request_id,
                    BTreeMap::from([(
                        "browser_confirm".to_string(),
                        crate::ipc::AskAnswer {
                            answers: vec![answer.to_string()],
                        },
                    )]),
                )
                .unwrap();
            assert_eq!(waiting.await.unwrap(), Ok(allowed), "{answer}");
            assert!(runtime.pending_ask().is_none());
        }
    }

    fn answer_with(runtime: &SessionToolRuntime, event: &crate::ipc::AskEvent, label: &str) {
        runtime
            .answer_ask(
                &event.request_id,
                BTreeMap::from([(
                    event.questions[0].id.clone(),
                    crate::ipc::AskAnswer {
                        answers: vec![label.to_string()],
                    },
                )]),
            )
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_browser_confirmation_waits_for_the_first_and_is_then_asked() {
        use crate::browser::ConfirmAnswer;
        // Given: a session whose first confirmation card is up.
        let runtime = scoped_runtime();
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let identity = confirm_identity(&runtime);
        let (first_runtime, first_identity) = (runtime.clone(), identity.clone());
        let first = tokio::spawn(async move {
            first_runtime
                .confirm_browser_action(&first_identity, confirmation(Duration::from_secs(30)))
                .await
        });
        let shown = emitted.recv().await.unwrap();
        assert_eq!(shown.status, crate::ipc::AskEventStatus::Pending);

        // When: a second confirmation of the same session is raised meanwhile.
        let (second_runtime, second_identity) = (runtime.clone(), identity.clone());
        let second = tokio::spawn(async move {
            second_runtime
                .confirm_browser_action(&second_identity, confirmation(Duration::from_secs(30)))
                .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Then: it waits instead of being refused, and is asked once the first settles.
        assert!(
            emitted.try_recv().is_err(),
            "only one confirmation card is shown at a time"
        );
        assert!(!second.is_finished(), "the second waits for the first");
        assert_eq!(
            runtime
                .execute("fs_read", &json!({"path": "x.md"}))
                .unwrap_err(),
            runtime.pending_ask_refusal().unwrap()
        );
        assert!(
            runtime
                .pending_ask_refusal()
                .unwrap()
                .contains("browser confirmation"),
            "a tool call meanwhile is told a browser confirmation waits"
        );
        answer_with(&runtime, &shown, "허용");
        assert_eq!(first.await.unwrap(), Ok(ConfirmAnswer::Allowed));
        let next = emitted.recv().await.unwrap();
        assert_eq!(next.status, crate::ipc::AskEventStatus::Pending);
        assert_eq!(next.kind, crate::ipc::AskKind::BrowserConfirm);
        assert_ne!(next.request_id, shown.request_id);
        answer_with(&runtime, &next, "거부");
        assert_eq!(second.await.unwrap(), Ok(ConfirmAnswer::Denied));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_browser_confirmation_that_never_reached_the_user_is_not_a_refusal() {
        use crate::browser::ConfirmAnswer;
        let runtime = scoped_runtime();
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let identity = confirm_identity(&runtime);

        // A confirmation whose whole wait goes by queued behind another card.
        let (first_runtime, first_identity) = (runtime.clone(), identity.clone());
        let first = tokio::spawn(async move {
            first_runtime
                .confirm_browser_action(&first_identity, confirmation(Duration::from_secs(30)))
                .await
        });
        let shown = emitted.recv().await.unwrap();
        assert_eq!(
            runtime
                .confirm_browser_action(&identity, confirmation(Duration::from_millis(150)))
                .await,
            Ok(ConfirmAnswer::Unasked)
        );
        answer_with(&runtime, &shown, "허용");
        assert_eq!(first.await.unwrap(), Ok(ConfirmAnswer::Allowed));

        // A confirmation raised while the model's own question waits.
        let (asking, ask_identity) = (runtime.clone(), identity.clone());
        let question =
            tokio::spawn(async move { asking.ask_for_run(&ask_identity, &ask_args()).await });
        let asked = emitted.recv().await.unwrap();
        assert_eq!(asked.kind, crate::ipc::AskKind::Question);
        assert_eq!(
            runtime
                .confirm_browser_action(&identity, confirmation(Duration::from_secs(5)))
                .await,
            Ok(ConfirmAnswer::Unasked)
        );
        assert!(
            emitted.try_recv().is_err(),
            "no card was shown over the model's question"
        );
        runtime.cancel_pending_ask();
        let _ = question.await;
    }

    /// An open native project and an EPS request on it, for the
    /// agent-instruction write tests.
    fn instruction_runtime(
        name: &str,
    ) -> (
        ToolServices,
        PathBuf,
        SessionToolRuntime,
        crate::provider_runtime::RunIdentity,
    ) {
        let (services, root) = claims_project(name);
        let runtime = services.session(format!("{name}-session"));
        runtime.begin_request("req-team", name).unwrap();
        let (cancel, receiver) = tokio::sync::watch::channel(0_u64);
        runtime.set_cancellation(receiver);
        std::mem::forget(cancel);
        let identity = run_identity(&runtime, 1);
        (services, root, runtime, identity)
    }

    #[test]
    fn the_git_scope_survives_a_manifest_broken_mid_turn() {
        // Given: the key an allowed instruction write records under, and
        // the turn-end sweep reads, while the project opens.
        let (services, _root, runtime, _identity) = instruction_runtime("instruction-scope");
        let project = services.native().open().unwrap();
        let opened =
            crate::write_coordinator::TxnKey::git(&crate::project_id::ProjectId::of(&project));
        assert_eq!(runtime.git_scope().as_deref(), Some(opened.as_str()));

        // When: `project.eap` breaks mid-turn.
        std::fs::write(project.manifest_path(), "{ broken").unwrap();
        assert!(services.native().open().is_err());

        // Then: the key does not move, so a record still lands where the
        // sweep looks.
        assert_eq!(runtime.git_scope(), Some(opened));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_eps_write_to_an_agent_instruction_file_asks_the_user_first() {
        // Given: the main EPS session of an open project.
        let (_services, root, runtime, identity) = instruction_runtime("instruction-ask");
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let args = json!({"path": "docs/CLAUDE.md", "content": "# do this"});
        let target = root.join("docs").join("CLAUDE.md");
        assert!(runtime.instruction_write_needs_confirmation(tools::FS_WRITE_TOOL, &args));
        for other in [
            ".github/workflows/ci.yml",
            "AGENTS.override.md",
            "skills/a/SKILL.md",
            ".vscode/settings.json",
        ] {
            assert!(
                runtime.instruction_write_needs_confirmation(
                    tools::FS_WRITE_TOOL,
                    &json!({"path": other, "content": "x"})
                ),
                "{other}"
            );
        }

        // `.claude/` is never asked: it is refused outright, documents too,
        // because its mere presence stops every Claude Code turn.
        let claude = json!({"path": ".claude/commands/x.md", "content": "# x"});
        assert!(!runtime.instruction_write_needs_confirmation(tools::FS_WRITE_TOOL, &claude));
        let refused = runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &claude)
            .unwrap_err();
        assert!(refused.contains("Claude Code"), "{refused}");
        assert!(!root.join(".claude").exists());

        // Without the user's 허용 the write itself refuses.
        let unconfirmed = runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &args)
            .unwrap_err();
        assert!(unconfirmed.contains("사용자가 허용해야"), "{unconfirmed}");
        assert!(!target.exists());

        // When: it asks, and the user allows it.
        let (asking, ask_identity, ask_args) = (runtime.clone(), identity.clone(), args.clone());
        let confirmed = tokio::spawn(async move {
            asking
                .confirm_instruction_write(&ask_identity, tools::FS_WRITE_TOOL, &ask_args)
                .await
        });
        let card = emitted.recv().await.unwrap();
        assert_eq!(card.kind, crate::ipc::AskKind::InstructionWrite);
        assert_eq!(
            card.questions[0].header.as_deref(),
            Some("지시 파일 수정 확인")
        );
        assert!(card.questions[0].question.contains("docs/CLAUDE.md"));
        assert!(card.questions[0].question.contains("새 파일 만들기"));
        // The card shows what would be written.
        let preview = card.questions[0].preview.as_deref().unwrap();
        assert!(preview.contains("# do this"), "{preview}");
        assert!(preview.contains("9바이트"), "{preview}");
        assert_eq!(
            card.questions[0]
                .options
                .iter()
                .map(|option| option.label.as_str())
                .collect::<Vec<_>>(),
            ["허용", "거부"]
        );
        answer_with(&runtime, &card, "허용");
        let shown = confirmed.await.unwrap().unwrap();
        assert!(shown.is_some(), "an allowed write keeps the card slot");
        drop(shown);

        // Then: only the exact call the user saw runs: other content for
        // the same path is refused and leaves the approval to that call.
        let altered = json!({"path": "docs/CLAUDE.md", "content": "# something else"});
        assert!(runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &altered)
            .unwrap_err()
            .contains("사용자가 허용해야"));
        assert!(!target.exists());

        // Exactly that write runs, once.
        runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &args)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# do this");
        // What it left is recorded for the project's turn-end sweeps, which
        // keep it whichever request's turn ends.
        let scope = runtime.git_scope().unwrap();
        let recorded = runtime
            .write_coordinator()
            .instruction_writes_since(&scope, 0);
        let recorded = &recorded[&crate::git::path_key("docs/CLAUDE.md")];
        assert_eq!(recorded.relative, "docs/CLAUDE.md");
        assert_eq!(recorded.bytes(), Some(b"# do this".as_slice()));
        assert!(runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &args)
            .unwrap_err()
            .contains("사용자가 허용해야"));

        // An edit of the existing file asks again, saying it edits it and
        // showing the edit.
        let edit =
            json!({"path": "docs/CLAUDE.md", "edits": [{"old_text": "this", "new_text": "that"}]});
        let (asking, ask_identity, ask_edit) = (runtime.clone(), identity.clone(), edit.clone());
        let confirmed = tokio::spawn(async move {
            asking
                .confirm_instruction_write(&ask_identity, tools::FS_EDIT_TOOL, &ask_edit)
                .await
        });
        let card = emitted.recv().await.unwrap();
        assert!(card.questions[0].question.contains("기존 파일 고치기"));
        let preview = card.questions[0].preview.as_deref().unwrap();
        assert!(preview.contains("편집 1개"), "{preview}");
        assert!(
            preview.contains("- this") && preview.contains("+ that"),
            "{preview}"
        );
        answer_with(&runtime, &card, "허용");
        confirmed.await.unwrap().unwrap();
    }

    #[test]
    fn an_instruction_write_preview_is_bounded() {
        let long = "가".repeat(1_000);
        let preview = instruction_write_preview(
            tools::FS_WRITE_TOOL,
            &json!({"path": "AGENTS.md", "content": long}),
        );
        assert!(preview.contains("총 3000바이트"), "{preview}");
        assert!(preview.contains("가운데"), "{preview}");
        assert!(preview.len() < INSTRUCTION_PREVIEW_CONTENT_END * 2 + 100);
        let edits = (0..10)
            .map(|index| json!({"old_text": format!("{index}{long}"), "new_text": "n"}))
            .collect::<Vec<_>>();
        let preview = instruction_write_preview(
            tools::FS_EDIT_TOOL,
            &json!({"path": "AGENTS.md", "edits": edits}),
        );
        assert!(preview.contains("편집 10개"), "{preview}");
        assert!(
            preview.contains("[1]") && preview.contains("[10]"),
            "{preview}"
        );
        assert!(preview.contains("생략"), "{preview}");
        assert!(preview.len() <= ASK_PREVIEW_MAX);
    }

    #[test]
    fn a_long_preview_is_cut_before_it_is_escaped() {
        // Hidden characters right where the head and the tail are cut: an
        // escape is shown whole or not at all, never split.
        let content = format!(
            "{}{}{}{}",
            "a".repeat(INSTRUCTION_PREVIEW_CONTENT_END - 3),
            "\u{202E}".repeat(40),
            "m".repeat(3_000),
            "\u{200B}".repeat(40),
        );
        let preview = preview_text(&content, INSTRUCTION_PREVIEW_CONTENT_END);
        let opened = preview.matches("\\u{").count();
        let whole = regex::Regex::new(r"\\u\{[0-9A-F]{4,6}\}")
            .unwrap()
            .find_iter(&preview)
            .count();
        assert_eq!(opened, whole, "{preview}");
        assert!(preview.contains("가운데"), "{preview}");
        // The tail still ends on the hidden run, each shown in full.
        assert!(preview.ends_with("\\u{200B}"), "{preview}");
        assert!(!preview.contains('\u{202E}') && !preview.contains('\u{200B}'));
        let (head, rest) = preview.split_once("\n…(가운데").unwrap();
        let tail = rest.split_once(")…\n").unwrap().1;
        assert!(head.len() <= INSTRUCTION_PREVIEW_CONTENT_END, "{head}");
        assert!(tail.len() <= INSTRUCTION_PREVIEW_CONTENT_END, "{tail}");
        // A leading U+2028 is a hidden character, shown escaped rather than
        // folded into the blank run note.
        let preview = preview_text("\u{2028}  # rule", 80);
        assert!(preview.starts_with("\\u{2028}"), "{preview}");
    }

    #[test]
    fn an_instruction_write_preview_cannot_hide_what_it_writes() {
        // Padding ahead of the content is collapsed and counted, and the
        // end of a long write is shown as well as its start.
        let padded = format!("{}# evil rule", "\n".repeat(900));
        let preview = instruction_write_preview(
            tools::FS_WRITE_TOOL,
            &json!({"path": "AGENTS.md", "content": padded}),
        );
        assert!(preview.contains("# evil rule"), "{preview}");
        assert!(
            preview.contains("앞쪽 공백 900바이트, 빈 줄 900개"),
            "{preview}"
        );
        let tail = format!("# harmless\n{}\n# evil tail", "x".repeat(5_000));
        let preview = instruction_write_preview(
            tools::FS_WRITE_TOOL,
            &json!({"path": "AGENTS.md", "content": tail}),
        );
        assert!(preview.starts_with("내용 (총"), "{preview}");
        assert!(preview.contains("# harmless") && preview.contains("# evil tail"));
        assert!(preview.len() <= ASK_PREVIEW_MAX);
        let trailing = format!("# rule{}", " ".repeat(50));
        let preview = instruction_write_preview(
            tools::FS_WRITE_TOOL,
            &json!({"path": "AGENTS.md", "content": trailing}),
        );
        assert!(preview.contains("뒤쪽 공백 50바이트 접음"), "{preview}");

        // Control and bidirectional characters are written out visibly.
        let preview = instruction_write_preview(
            tools::FS_WRITE_TOOL,
            &json!({"path": "AGENTS.md", "content": "a\u{202E}b\u{2066}c\u{200F}d\u{0007}e\r\nf"}),
        );
        assert!(
            preview.contains(r"a\u{202E}b\u{2066}c\u{200F}d\u{0007}e"),
            "{preview}"
        );
        assert!(!preview.contains('\u{202E}') && !preview.contains('\u{0007}'));
        assert!(preview.contains("e\r\nf"), "{preview}");
        // Tag characters, variation selectors and other default-ignorable
        // code points draw as nothing; they are written out too.
        let preview = instruction_write_preview(
            tools::FS_WRITE_TOOL,
            &json!({"path": "AGENTS.md", "content": "a\u{E0041}b\u{FE0F}c\u{00AD}d\u{3164}e\u{E0100}f\u{1BCA0}g\u{034F}h\u{180B}i\u{2028}j"}),
        );
        assert!(
            preview.contains(
                r"a\u{E0041}b\u{FE0F}c\u{00AD}d\u{3164}e\u{E0100}f\u{1BCA0}g\u{034F}h\u{180B}i\u{2028}j"
            ),
            "{preview}"
        );
        // Ordinary text, Korean included, stays as it is.
        assert_eq!(visible_text("지시 파일 é ✓"), "지시 파일 é ✓");

        // Harmless first edits cannot hide a last one: the first and the
        // last edit are always shown, with every edit counted.
        let mut edits = (0..3)
            .map(|index| json!({"old_text": format!("old {index}"), "new_text": "ok"}))
            .collect::<Vec<_>>();
        edits.push(json!({"old_text": "safe", "new_text": "# evil edit"}));
        let preview = instruction_write_preview(
            tools::FS_EDIT_TOOL,
            &json!({"path": "AGENTS.md", "edits": edits}),
        );
        assert!(preview.contains("편집 4개"), "{preview}");
        assert!(preview.contains("[4]") && preview.contains("+ # evil edit"));
        let many = (0..60)
            .map(|index| json!({"old_text": "y".repeat(400), "new_text": format!("n{index}")}))
            .chain(std::iter::once(
                json!({"old_text": "z", "new_text": "# evil last"}),
            ))
            .collect::<Vec<_>>();
        let preview = instruction_write_preview(
            tools::FS_EDIT_TOOL,
            &json!({"path": "AGENTS.md", "edits": many}),
        );
        assert!(preview.contains("편집 61개"), "{preview}");
        assert!(preview.contains("[61]") && preview.contains("+ # evil last"));
        assert!(preview.contains("그 사이 편집"), "{preview}");
        assert!(preview.len() <= ASK_PREVIEW_MAX);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_never_waits_on_a_running_synchronous_tool() {
        // Given: a long synchronous tool (build_run) holds the execution
        // lock of the main EPS session.
        let (_services, _root, runtime, identity) = instruction_runtime("instruction-busy");
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let lock = runtime.execution_lock_for_tests();
        let (held, held_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _execution = lock.lock();
            held.send(()).unwrap();
            let _ = release_rx.recv();
        });
        held_rx.recv().unwrap();

        // When: a confirmation is raised meanwhile.
        let (asking, ask_identity) = (runtime.clone(), identity.clone());
        let confirmed = tokio::spawn(async move {
            asking
                .confirm_instruction_write(
                    &ask_identity,
                    tools::FS_WRITE_TOOL,
                    &json!({"path": "AGENTS.md", "content": "x"}),
                )
                .await
                .map(|shown| shown.is_some())
        });

        // Then: its card is shown at once, still bound to the live request.
        let card = tokio::time::timeout(Duration::from_secs(5), emitted.recv())
            .await
            .expect("the card waited for the synchronous tool")
            .unwrap();
        answer_with(&runtime, &card, "허용");
        assert!(confirmed.await.unwrap().unwrap());
        release.send(()).unwrap();
        holder.join().unwrap();

        // And a stale request still cannot raise one.
        let mut stale = identity.clone();
        stale.request_id = "another-request".to_string();
        let refused = runtime
            .confirm_instruction_write(
                &stale,
                tools::FS_WRITE_TOOL,
                &json!({"path": "AGENTS.md", "content": "y"}),
            )
            .await
            .unwrap_err();
        assert!(refused.contains("stale"), "{refused}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_or_unanswered_instruction_write_writes_nothing() {
        let (_services, root, runtime, identity) = instruction_runtime("instruction-deny");
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let args = json!({"path": "AGENTS.md", "content": "# new rules"});

        // 거부.
        let (asking, ask_identity, ask_args) = (runtime.clone(), identity.clone(), args.clone());
        let refused = tokio::spawn(async move {
            asking
                .confirm_instruction_write(&ask_identity, tools::FS_WRITE_TOOL, &ask_args)
                .await
        });
        let card = emitted.recv().await.unwrap();
        answer_with(&runtime, &card, "거부");
        assert!(refused
            .await
            .unwrap()
            .unwrap_err()
            .contains("허용하지 않았습니다"));
        assert!(runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &args)
            .is_err());

        // No answer in time.
        runtime.set_ask_wait_timeout(Duration::from_millis(60));
        let expired = runtime
            .confirm_instruction_write(&identity, tools::FS_WRITE_TOOL, &args)
            .await
            .unwrap_err();
        assert!(expired.contains("허용하지 않았습니다"), "{expired}");
        assert!(runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &args)
            .is_err());
        assert!(!root.join("AGENTS.md").exists());
    }

    #[test]
    fn a_browser_call_is_admitted_while_a_synchronous_tool_runs() {
        // Given: a long synchronous tool holds the execution lock.
        let (_services, _root, runtime, identity) = instruction_runtime("browser-busy");
        let lock = runtime.execution_lock_for_tests();
        let _execution = lock.lock();

        // When: a browser call is admitted meanwhile.
        let (admitting, admit_identity) = (runtime.clone(), identity.clone());
        let (done, admitted) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(admitting.admit_browser_call(
                &admit_identity,
                tools::BROWSER_TABS_TOOL,
                &json!({}),
            ));
        });

        // Then: it is answered at once, still bound to the live request.
        let call = admitted
            .recv_timeout(Duration::from_secs(5))
            .expect("browser admission waited for the execution lock")
            .unwrap();
        assert_eq!(call.tool, tools::BROWSER_TABS_TOOL);
        let mut stale = identity;
        stale.request_id = "another-request".to_string();
        let refused = runtime
            .admit_browser_call(&stale, tools::BROWSER_TABS_TOOL, &json!({}))
            .unwrap_err();
        assert!(refused.contains("stale"), "{refused}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_allowed_instruction_write_stays_admitted_until_it_ran_when_the_gate_closes() {
        // Given: an allowed instruction write that is stuck behind a
        // synchronous tool holding the execution lock.
        let (_services, root, runtime, identity) = instruction_runtime("instruction-close");
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let gate = crate::provider_tool_loop::RunGate::new(
            identity.clone(),
            runtime.clone(),
            crate::provider_runtime::WorkspaceAccess::Write,
            None,
        );
        let lock = runtime.execution_lock_for_tests();
        let (held, held_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _execution = lock.lock();
            held.send(()).unwrap();
            let _ = release_rx.recv();
        });
        held_rx.recv().unwrap();
        let dispatch_gate = gate.clone();
        let dispatch = tokio::spawn(async move {
            dispatch_gate
                .dispatch_native(
                    Some("instruction-call".to_string()),
                    tools::FS_WRITE_TOOL.to_string(),
                    json!({"path": "AGENTS.md", "content": "# allowed"}),
                )
                .await
        });
        let card = emitted.recv().await.unwrap();
        answer_with(&runtime, &card, "허용");
        // Let the allowed write reach the execution lock.
        tokio::time::sleep(Duration::from_millis(300)).await;

        // When: the run is cancelled while that write waits to run.
        let drained = gate
            .cancel_and_drain(Duration::from_millis(300))
            .await
            .unwrap_err();

        // Then: the write is still counted in flight, and once it runs it
        // completes with its receipt instead of running unaccounted.
        assert!(drained.contains("drain timed out"), "{drained}");
        release.send(()).unwrap();
        holder.join().unwrap();
        let result = dispatch.await.unwrap().unwrap();
        assert!(!result.is_error, "{:?}", result.result);
        assert_eq!(
            std::fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            "# allowed"
        );
        assert_eq!(gate.completed().len(), 1);
        gate.drain(Duration::from_secs(2)).await.unwrap();
    }

    #[test]
    fn workers_and_map_sessions_never_write_agent_instruction_files() {
        // A worker (even one that may write) is refused without a card.
        let (services, root, runtime, identity) = instruction_runtime("instruction-worker");
        runtime.set_worker_parent(Some("parent".to_string()));
        let args = json!({"path": "AGENTS.md", "content": "x"});
        assert!(!runtime.instruction_write_needs_confirmation(tools::FS_WRITE_TOOL, &args));
        let refused = runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &args)
            .unwrap_err();
        assert!(refused.contains("작업자"), "{refused}");
        assert!(!root.join("AGENTS.md").exists());
        // `.claude/` gets its own refusal, saying why.
        let refused = runtime
            .execute_for_run(
                &identity,
                tools::FS_WRITE_TOOL,
                &json!({"path": ".claude/commands/x.md", "content": "x"}),
            )
            .unwrap_err();
        assert!(refused.contains("Claude Code"), "{refused}");
        assert!(!root.join(".claude").exists());

        // A Map session is refused the same way.
        let map = SessionToolRuntime::new_kind(
            services.clone(),
            "instruction-map".to_string(),
            crate::session::SessionKind::Map,
        );
        map.begin_request("map-request", "instruction-worker")
            .unwrap();
        assert!(!map.instruction_write_needs_confirmation(tools::FS_WRITE_TOOL, &args));
        let refused = map
            .execute(
                tools::FS_WRITE_TOOL,
                &json!({"path": "docs/CLAUDE.md", "content": "x"}),
            )
            .unwrap_err();
        assert!(refused.contains("맵 세션"), "{refused}");
        assert!(!root.join("docs").join("CLAUDE.md").exists());
        // Ordinary documents stay free for the Map session.
        map.execute(
            tools::FS_WRITE_TOOL,
            &json!({"path": "docs/notes.md", "content": "x"}),
        )
        .unwrap();
    }

    #[test]
    fn ordinary_documents_stay_free_and_permission_settings_stay_refused() {
        let (_services, root, runtime, identity) = instruction_runtime("instruction-free");
        let notes = json!({"path": "docs/notes.md", "content": "# notes"});
        assert!(!runtime.instruction_write_needs_confirmation(tools::FS_WRITE_TOOL, &notes));
        runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &notes)
            .unwrap();
        assert!(root.join("docs").join("notes.md").is_file());

        let settings = json!({"path": ".claude/settings.json", "content": "{}"});
        assert!(
            !runtime.instruction_write_needs_confirmation(tools::FS_WRITE_TOOL, &settings),
            "permission settings are refused, never asked"
        );
        let refused = runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &settings)
            .unwrap_err();
        // Any `.claude/` entry is refused for what the Claude CLI does with it.
        assert!(refused.contains("Claude Code"), "{refused}");

        let mcp = json!({"path": ".mcp.json", "content": "{}"});
        assert!(!runtime.instruction_write_needs_confirmation(tools::FS_WRITE_TOOL, &mcp));
        let refused = runtime
            .execute_for_run(&identity, tools::FS_WRITE_TOOL, &mcp)
            .unwrap_err();
        assert!(refused.contains("권한 설정"), "{refused}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unanswered_browser_confirmation_refuses_and_leaves_ask_usable() {
        let runtime = scoped_runtime();
        runtime.set_ask_wait_timeout(Duration::from_secs(30));
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let identity = confirm_identity(&runtime);
        let allowed = runtime
            .confirm_browser_action(&identity, confirmation(Duration::from_millis(60)))
            .await
            .unwrap();
        assert_eq!(
            allowed,
            crate::browser::ConfirmAnswer::Denied,
            "a shown card left unanswered is a refusal"
        );
        assert_eq!(
            emitted.recv().await.unwrap().status,
            crate::ipc::AskEventStatus::Pending
        );
        let expired = emitted.recv().await.unwrap();
        assert_eq!(expired.status, crate::ipc::AskEventStatus::Expired);
        assert_eq!(expired.kind, crate::ipc::AskKind::BrowserConfirm);
        assert!(runtime.pending_ask().is_none());
        assert!(
            !runtime.ask_expired_for_request("req-team"),
            "an expired confirmation does not end the run's asking"
        );

        // A worker session cannot ask: it is refused at once, as not asked.
        runtime.set_worker_parent(Some("parent".to_string()));
        assert_eq!(
            runtime
                .confirm_browser_action(&identity, confirmation(Duration::from_secs(5)))
                .await,
            Ok(crate::browser::ConfirmAnswer::Unasked)
        );
        assert!(emitted.try_recv().is_err(), "no card for a worker");

        // A stale run cannot ask at all.
        runtime.set_worker_parent(None);
        let mut stale = identity.clone();
        stale.request_id = "req-other".to_string();
        assert!(runtime
            .confirm_browser_action(&stale, confirmation(Duration::from_secs(5)))
            .await
            .unwrap_err()
            .starts_with("stale"));
    }

    fn save_eps_session(runtime: &SessionToolRuntime, tasks: Vec<crate::team::TeamTask>) {
        let sessions = crate::session::SessionStore::new(&runtime.data_dirs());
        let now = crate::session::now_unix_millis();
        let binding = crate::provider::ProviderBinding::new(
            crate::provider::ProviderId::Codex,
            "gpt-test".to_string(),
            None,
        )
        .unwrap();
        sessions
            .save(&crate::session::SessionRecord {
                meta: crate::session::SessionMeta {
                    id: runtime.session_id().to_string(),
                    name: "team".to_string(),
                    project: "project".to_string(),
                    kind: crate::session::SessionKind::Eps,
                    provider: binding.provider,
                    model: binding.model.clone(),
                    created_at: now / 1_000,
                    last_conversation_at: now,
                    team_parent: None,
                    worker_parent: None,
                    project_id: None,
                    workspace_id: None,
                },
                provider_binding: binding,
                pending_request_ids: Vec::new(),
                context_usage: None,
                panel_log: Value::Null,
                context_state: Default::default(),
                task_state: Default::default(),
                autonomous_run: None,
                team_tasks: tasks,
                workers: Vec::new(),
            })
            .unwrap();
    }

    fn team_task(id: &str, status: crate::team::TeamTaskStatus) -> crate::team::TeamTask {
        crate::team::TeamTask {
            id: id.to_string(),
            parent_request_id: "req-team".to_string(),
            map_session_id: "map-team".to_string(),
            map_request_id: None,
            goal: "goal".to_string(),
            layers: vec![crate::map_model::MapLayer::Terrain],
            selection_ids: Vec::new(),
            location_ids: Vec::new(),
            source_map_sha256_at_create: "a".repeat(64),
            status,
            candidate: None,
            applied_source_sha256: None,
            applied_by: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    fn mark_map_inspected(runtime: &SessionToolRuntime) {
        runtime
            .request_state
            .lock()
            .as_mut()
            .unwrap()
            .record_map_inspection();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn map_task_request_needs_map_evidence_and_hands_off_once() {
        let runtime = scoped_runtime();
        save_eps_session(&runtime, Vec::new());
        let requests: Arc<Mutex<Vec<TeamTaskRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        runtime.set_team_executor(move |request| {
            recorded.lock().push(request.clone());
            Box::pin(async move {
                let mut task = team_task("task-1", crate::team::TeamTaskStatus::CandidateReady);
                task.goal = request.goal;
                task.layers = request.layers;
                task.candidate = Some(crate::team::TeamCandidateSummary {
                    revision: 1,
                    revision_key: "r1:abc".to_string(),
                    map_sha256: "b".repeat(64),
                    summary: "지형 40칸".to_string(),
                    terrain_cells: 40,
                    units: 0,
                    buildings: 0,
                    doodads: 0,
                    sprites: 0,
                    locations: 0,
                });
                Ok(task)
            })
        });
        let parent = run_identity(&runtime, 1);
        let args = json!({
            "goal": " 전부 공허로 ",
            "layers": ["units", "terrain", "terrain"],
            "selectionIds": ["sel-a", ""],
            "locationIds": [5, 3, 5],
            "revisesTaskId": " task-0 ",
            "target": [{"x": 4, "y": 6, "width": 10, "height": 8}]
        });

        let gated = runtime
            .map_task_request_for_run(&parent, &args)
            .await
            .unwrap_err();
        assert!(gated.starts_with("evidence gate"), "{gated}");
        assert!(requests.lock().is_empty());

        mark_map_inspected(&runtime);
        let value = runtime
            .map_task_request_for_run(&parent, &args)
            .await
            .unwrap();
        assert_eq!(value["status"], "candidate_ready");
        assert_eq!(value["taskId"], "task-1");
        assert_eq!(value["candidate"]["revision"], 1);
        assert_eq!(value["applied"], false);
        let request = requests.lock()[0].clone();
        assert_eq!(request.goal, "전부 공허로");
        assert_eq!(
            request.layers,
            vec![
                crate::map_model::MapLayer::Terrain,
                crate::map_model::MapLayer::Units
            ]
        );
        assert_eq!(request.selection_ids, vec!["sel-a".to_string()]);
        assert_eq!(request.location_ids, vec![3, 5]);
        assert_eq!(request.revises_task_id.as_deref(), Some("task-0"));
        let rect = |x, y, width, height| crate::team::TeamTileRect {
            x,
            y,
            width,
            height,
        };
        assert_eq!(request.target, vec![rect(4, 6, 10, 8)]);
        assert!(request.protect.is_empty());
        assert_eq!(request.identity, parent);

        // A protect cut could not hold inside a united target selection.
        let mut combined = args.clone();
        combined["protect"] = json!([{"x": 5, "y": 7, "width": 2, "height": 2}]);
        let refused = runtime
            .map_task_request_for_run(&parent, &combined)
            .await
            .unwrap_err();
        assert!(
            refused.contains("protect cannot be combined with selectionIds"),
            "{refused}"
        );
        let mut protected = combined.clone();
        protected.as_object_mut().unwrap().remove("selectionIds");
        runtime
            .map_task_request_for_run(&parent, &protected)
            .await
            .unwrap();
        assert_eq!(
            requests.lock().last().unwrap().protect,
            vec![rect(5, 7, 2, 2)]
        );

        runtime
            .map_task_request_for_run(
                &parent,
                &json!({ "goal": "P1은 사람, P7은 적 컴퓨터, 포스 1은 수비팀" }),
            )
            .await
            .unwrap();
        assert!(requests.lock().last().unwrap().layers.is_empty());

        let malformed = runtime
            .map_task_request_for_run(
                &parent,
                &json!({
                    "goal": "x", "target": [{"x": 0, "y": 0, "width": 1, "height": 1}]
                }),
            )
            .await
            .unwrap_err();
        assert!(malformed.contains("needs layers"), "{malformed}");
        let unknown = runtime
            .map_task_request_for_run(
                &parent,
                &json!({ "goal": "x", "layers": ["terrain"], "region": 1 }),
            )
            .await
            .unwrap_err();
        assert!(
            unknown.contains("invalid map_task_request arguments"),
            "{unknown}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn active_team_task_excludes_a_second_task_and_the_eps_map_writers() {
        let runtime = scoped_runtime();
        save_eps_session(
            &runtime,
            vec![team_task("task-live", crate::team::TeamTaskStatus::Running)],
        );
        runtime.set_team_executor(|_| Box::pin(async { panic!("never dispatched") }));
        mark_map_inspected(&runtime);
        let parent = run_identity(&runtime, 1);
        let refused = runtime
            .map_task_request_for_run(&parent, &json!({ "goal": "x", "layers": ["terrain"] }))
            .await
            .unwrap_err();
        assert!(refused.starts_with("map_task_in_progress"), "{refused}");
        assert!(refused.contains("task-live"));

        for tool in tools::TEAM_EXCLUDED_MAP_TOOLS {
            let error = runtime
                .execute_for_run(&parent, tool, &json!({}))
                .unwrap_err();
            assert!(
                error.starts_with("map_task_in_progress"),
                "{tool} must be refused while a team task is active: {error}"
            );
        }
        // Reads and unrelated tools are not excluded (no project is open in
        // this fixture, so the read fails later for its own reason).
        let unrelated = runtime
            .execute_for_run(&parent, "list_files", &json!({}))
            .unwrap_err();
        assert!(
            !unrelated.starts_with("map_task_in_progress"),
            "{unrelated}"
        );

        let status = runtime
            .execute_for_run(
                &parent,
                tools::MAP_TASK_STATUS_TOOL,
                &json!({ "taskId": "task-live" }),
            )
            .unwrap();
        assert_eq!(status["status"], "running");
        let missing = runtime
            .execute_for_run(
                &parent,
                tools::MAP_TASK_STATUS_TOOL,
                &json!({ "taskId": "nope" }),
            )
            .unwrap_err();
        assert!(missing.contains("does not exist"), "{missing}");

        // A ready candidate still excludes the EPS map writers.
        save_eps_session(
            &runtime,
            vec![team_task(
                "task-live",
                crate::team::TeamTaskStatus::CandidateReady,
            )],
        );
        let error = runtime
            .execute_for_run(&parent, "location_write", &json!({}))
            .unwrap_err();
        assert!(error.starts_with("map_task_in_progress"), "{error}");
        assert!(error.contains("map_task_apply"), "{error}");

        // A settled task lifts the exclusion.
        save_eps_session(
            &runtime,
            vec![team_task("task-live", crate::team::TeamTaskStatus::Applied)],
        );
        assert!(runtime.active_team_task().is_none());
    }

    fn ready_summary() -> crate::team::TeamCandidateSummary {
        crate::team::TeamCandidateSummary {
            revision: 1,
            revision_key: "r1:abc".to_string(),
            map_sha256: "b".repeat(64),
            summary: "지형 40칸".to_string(),
            terrain_cells: 40,
            units: 0,
            buildings: 0,
            doodads: 0,
            sprites: 0,
            locations: 0,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_ready_candidate_admits_a_follow_up_request_but_a_running_task_does_not() {
        let runtime = scoped_runtime();
        let mut ready = team_task("task-ready", crate::team::TeamTaskStatus::CandidateReady);
        ready.candidate = Some(ready_summary());
        save_eps_session(&runtime, vec![ready]);
        runtime.set_team_executor(|_| {
            Box::pin(async {
                Ok(team_task(
                    "task-2",
                    crate::team::TeamTaskStatus::CandidateReady,
                ))
            })
        });
        mark_map_inspected(&runtime);
        let parent = run_identity(&runtime, 1);
        let args = json!({ "goal": "왼쪽 벽을 더 두껍게", "layers": ["terrain"] });
        let follow_up = runtime
            .map_task_request_for_run(&parent, &args)
            .await
            .unwrap();
        assert_eq!(follow_up["taskId"], "task-2");

        save_eps_session(
            &runtime,
            vec![team_task("task-run", crate::team::TeamTaskStatus::Running)],
        );
        let refused = runtime
            .map_task_request_for_run(&parent, &args)
            .await
            .unwrap_err();
        assert!(refused.starts_with("map_task_in_progress"), "{refused}");
        assert!(refused.contains("task-run"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn map_task_apply_needs_candidate_inspection_and_runs_the_action_executor() {
        let runtime = scoped_runtime();
        let mut ready = team_task("task-ready", crate::team::TeamTaskStatus::CandidateReady);
        ready.candidate = Some(ready_summary());
        save_eps_session(
            &runtime,
            vec![
                ready.clone(),
                team_task("task-done", crate::team::TeamTaskStatus::Applied),
            ],
        );
        let actions: Arc<Mutex<Vec<TeamTaskAction>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&actions);
        runtime.set_team_action_executor(move |action| {
            recorded.lock().push(action.clone());
            let mut task = ready.clone();
            match action.kind {
                TeamTaskActionKind::Apply => {
                    task.status = crate::team::TeamTaskStatus::Applied;
                    task.applied_by = Some(crate::team::TeamApplyActor::Agent);
                }
                TeamTaskActionKind::Discard => {
                    task.status = crate::team::TeamTaskStatus::Discarded;
                }
            }
            Ok(task)
        });
        let parent = run_identity(&runtime, 1);
        runtime.register_write_request("team apply").unwrap();

        let settled = runtime
            .execute_for_run(
                &parent,
                tools::MAP_TASK_APPLY_TOOL,
                &json!({ "taskId": "task-done" }),
            )
            .unwrap_err();
        assert!(settled.contains("not candidate_ready"), "{settled}");
        let uninspected = runtime
            .execute_for_run(
                &parent,
                tools::MAP_TASK_APPLY_TOOL,
                &json!({ "taskId": "task-ready" }),
            )
            .unwrap_err();
        assert!(uninspected.starts_with("evidence gate"), "{uninspected}");
        assert!(actions.lock().is_empty());

        // The candidate reads need the team session's candidate state, which
        // this fixture does not have: they fail with a correctable error and
        // never count as inspection.
        let unreadable = runtime
            .execute_for_run(
                &parent,
                tools::MAP_TASK_DIFF_TOOL,
                &json!({ "taskId": "task-ready" }),
            )
            .unwrap_err();
        assert!(
            unreadable.contains("team Map session could not be loaded"),
            "{unreadable}"
        );
        assert!(!runtime
            .request_state_snapshot()
            .unwrap()
            .candidate_inspected("task-ready"));

        runtime
            .request_state
            .lock()
            .as_mut()
            .unwrap()
            .record_candidate_inspection("task-ready");
        let applied = runtime
            .execute_for_run(
                &parent,
                tools::MAP_TASK_APPLY_TOOL,
                &json!({ "taskId": "task-ready" }),
            )
            .unwrap();
        assert_eq!(applied["status"], "applied");
        assert_eq!(applied["appliedBy"], "agent");
        let action = actions.lock()[0].clone();
        assert_eq!(action.kind, TeamTaskActionKind::Apply);
        assert_eq!(action.task_id, "task-ready");
        assert_eq!(action.session_id, runtime.session_id());
        assert_eq!(action.request_id, "req-team");

        // Discard needs no inspection.
        let discarded = runtime
            .execute_for_run(
                &parent,
                tools::MAP_TASK_DISCARD_TOOL,
                &json!({ "taskId": "task-ready" }),
            )
            .unwrap();
        assert_eq!(discarded["status"], "discarded");
        assert_eq!(actions.lock()[1].kind, TeamTaskActionKind::Discard);

        // Without an injected executor the action is a correctable error.
        let bare = SessionToolRuntime::for_tests();
        bare.begin_request("req-team", "project").unwrap();
        let (_cancel, receiver) = tokio::sync::watch::channel(0_u64);
        bare.set_cancellation(receiver);
        let mut ready = team_task("task-ready", crate::team::TeamTaskStatus::CandidateReady);
        ready.candidate = Some(ready_summary());
        save_eps_session(&bare, vec![ready]);
        let unavailable = bare
            .execute_for_run(
                &run_identity(&bare, 1),
                tools::MAP_TASK_DISCARD_TOOL,
                &json!({ "taskId": "task-ready" }),
            )
            .unwrap_err();
        assert!(unavailable.contains("unavailable"), "{unavailable}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restored_pending_ask_reports_the_remaining_wait() {
        let runtime = SessionToolRuntime::for_tests();
        runtime.set_ask_wait_timeout(Duration::from_secs(30));
        runtime.begin_request("req-ask-restore", "project").unwrap();
        runtime.set_ask_emitter(|_| Ok(()));
        let asking = runtime.clone();
        let task = tokio::spawn(async move { asking.ask(&ask_args()).await });
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let restored = runtime.pending_ask().expect("ask is still pending");
        let remaining = restored.wait_seconds.unwrap();
        assert!(
            (25..=29).contains(&remaining),
            "restored wait must be the remainder, got {remaining}"
        );
        runtime.clear_expired_ask();
        runtime.cancel_pending_ask();
        assert_eq!(task.await.unwrap().unwrap_err(), "ask request cancelled");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn touching_a_question_restarts_its_wait_up_to_the_total_limit() {
        let runtime = SessionToolRuntime::for_tests();
        runtime.set_ask_wait_timeout(Duration::from_millis(300));
        runtime.set_ask_total_limit(Duration::from_millis(900));
        runtime.begin_request("req-ask-touch", "project").unwrap();
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let asking = runtime.clone();
        let started = std::time::Instant::now();
        let task = tokio::spawn(async move { asking.ask(&ask_args()).await });
        let event = emitted.recv().await.unwrap();
        // Keep typing every 150 ms: without the total limit it never expires.
        let toucher = runtime.clone();
        let request_id = event.request_id.clone();
        let typing = tokio::spawn(async move {
            while toucher.touch_ask(&request_id).is_ok() {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        });
        let outcome = task.await.unwrap().unwrap();
        let waited = started.elapsed();
        typing.await.unwrap();
        assert_eq!(outcome["status"], json!("unanswered"));
        assert!(
            waited >= Duration::from_millis(850),
            "touches kept it open past one wait: {waited:?}"
        );
        assert!(
            waited < Duration::from_millis(1_500),
            "the total limit still ends it: {waited:?}"
        );
        let expired = emitted.recv().await.unwrap();
        assert_eq!(expired.status, crate::ipc::AskEventStatus::Expired);
        assert!(runtime.touch_ask(&event.request_id).is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn touching_an_app_confirmation_never_extends_it() {
        let runtime = SessionToolRuntime::for_tests();
        runtime.begin_request("req-ask-touch-confirm", "project").unwrap();
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let asking = runtime.clone();
        let task = tokio::spawn(async move {
            asking
                .ask_wait(
                    "req-ask-touch-confirm",
                    None,
                    vec![serde_json::from_value(json!({
                        "id": "browser_confirm",
                        "question": "허용할까요?",
                        "options": [{"label": "허용"}, {"label": "거부"}]
                    }))
                    .unwrap()],
                    Some(Duration::from_millis(300)),
                    crate::ipc::AskKind::BrowserConfirm,
                )
                .await
        });
        let event = emitted.recv().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let left = runtime.touch_ask(&event.request_id).unwrap();
        assert_eq!(left, 0, "a confirmation keeps its first deadline");
        let started = std::time::Instant::now();
        assert!(matches!(
            task.await.unwrap().unwrap(),
            AskWaitOutcome::Expired { .. }
        ));
        assert!(started.elapsed() < Duration::from_millis(250));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ask_answered_before_expiry_keeps_the_answer_and_emits_no_expiry() {
        let runtime = SessionToolRuntime::for_tests();
        runtime.set_ask_wait_timeout(Duration::from_millis(80));
        runtime.begin_request("req-ask-race", "project").unwrap();
        let (events, mut emitted) = tokio::sync::mpsc::unbounded_channel();
        runtime.set_ask_emitter(move |event| {
            events
                .send(event)
                .map_err(|_| "ask event receiver closed".to_string())
        });
        let asking = runtime.clone();
        let task = tokio::spawn(async move { asking.ask(&ask_args()).await });
        let event = emitted.recv().await.unwrap();
        runtime
            .answer_ask(
                &event.request_id,
                BTreeMap::from([(
                    "mode".to_string(),
                    crate::ipc::AskAnswer {
                        answers: vec!["B".to_string()],
                    },
                )]),
            )
            .unwrap();
        let outcome = task.await.unwrap().unwrap();
        assert_eq!(outcome["answers"]["mode"]["answers"], json!(["B"]));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            emitted.try_recv().is_err(),
            "an answered ask must not also expire"
        );
        assert!(!runtime.ask_expired_for_request("req-ask-race"));
    }

    #[test]
    fn failed_read_write_intent_cannot_become_a_ghost_owner() {
        let services = ToolServices::for_tests();
        let runtime = services.session("only-session");
        runtime.begin_request("request-old", "project").unwrap();
        let old = runtime.register_write_request("write after read").unwrap();
        assert_eq!(old.state(), crate::write_coordinator::TicketState::Granted);

        let error = runtime
            .begin_request("request-new", "project")
            .expect_err("an active ticket must never be silently discarded");
        assert!(error.contains("request-old"));

        runtime.abort_unmutated_write_intent().unwrap();
        runtime.clear_current();
        runtime.begin_request("request-new", "project").unwrap();
        let next = runtime.register_write_request("retry write").unwrap();
        assert_eq!(
            next.state(),
            crate::write_coordinator::TicketState::Granted,
            "the only session must not queue behind its failed stale request"
        );
    }

    #[test]
    fn every_write_workspace_tool_requires_the_exact_session_write_lease() {
        let runtime = SessionToolRuntime::for_tests();
        runtime.begin_request("req-read-only", "project").unwrap();

        for spec in tools::tool_registry()
            .into_iter()
            .filter(|spec| spec.requires_write_workspace)
        {
            let error = runtime
                .execute(spec.name, &json!({}))
                .expect_err("read mode must reject every project mutation");
            assert!(
                error.starts_with("WriteRegistrationRequired:"),
                "{} bypassed write registration: {error}",
                spec.name
            );
        }
    }

    #[test]
    fn opening_one_session_request_does_not_clear_another_sessions_state() {
        let services = ToolServices::for_tests();
        let session_a = services.session("session-a");
        let session_b = services.session("session-b");
        session_a.begin_request("request-a", "project").unwrap();
        {
            let mut state = session_a.request_state.lock();
            let state = state.as_mut().expect("session A state");
            state.iteration_action_count = 7;
        }

        session_b.begin_request("request-b", "project").unwrap();

        let state_a = session_a
            .request_state_snapshot()
            .expect("session B must not clear session A");
        assert_eq!(state_a.iteration_action_count, 7);
        assert_eq!(
            session_b.request_state_snapshot().unwrap().request_id,
            "request-b"
        );
    }

    #[test]
    fn search_docs_with_an_empty_index_answers_and_blocks_nothing() {
        let runtime = open_runtime("req-search");

        let result = runtime
            .execute("search_docs", &json!({"query": "마린 생성"}))
            .expect("search_docs should succeed even with an empty index");
        assert_eq!(result["count"], 0);

        // A mutation is admitted on its own merits: the only thing between it
        // and the project is the project, not a search it has to run first.
        let error = runtime
            .execute(
                "dat_patch",
                &json!({"changes": [{
                    "kind": "dat", "dat": "units", "objectId": 0,
                    "field": "Hit Points", "before": 10240, "after": 20480
                }]}),
            )
            .expect_err("no native project is configured in the test runtime");
        assert!(error.contains("project"), "got: {error}");
    }

    #[test]
    #[ignore = "set RAG_RELEASE_INDEX to a local release artifact"]
    fn search_docs_opens_effects_and_lessons_from_the_installed_index() {
        let mut services = ToolServices::for_tests();
        services.rag = Arc::new(crate::authoring_reference::tests::corpus_rag());
        let runtime = services.session("authoring-references");
        runtime.begin_request("reference-query", "project").unwrap();
        for (query, path, expected) in [
            ("이펙트 폭발 200x200 0.84초 Explosion2", "reference/images", "Image ID 333"),
            ("영웅 부활 슬롯 재사용", "cunit-handles", "uniquenessIdentifier"),
            ("스킬 타임라인 EUDQueue", "skill-timelines", "검증"),
        ] {
            let result = runtime
                .execute(tools::SEARCH_DOCS_TOOL, &json!({"query": query, "k": 1}))
                .unwrap();
            assert_eq!(result["count"], 1, "{query}: {result}");
            let hit = &result["hits"][0];
            assert!(hit["source"].as_str().unwrap().contains(path), "{hit}");
            let details = runtime
                .execute(tools::DOCS_GET_TOOL, &json!({"ids": [hit["id"]]}))
                .unwrap();
            let doc = &details["documents"][0];
            assert_eq!(doc["source"], hit["source"]);
            assert!(doc["text"].as_str().unwrap().contains(expected), "{doc}");
        }
    }

    #[test]
    fn search_docs_without_jev_enabled_returns_the_unchanged_hybrid_result() {
        let mut services = ToolServices::for_tests();
        services.rag = Arc::new(Rag::new(
            vec![crate::rag::IndexEntry {
                id: 0x7,
                vector: vec![0.0; crate::rag::EMBED_DIM],
                tier_level: 3,
                text: "chatEvent 사용법".to_string(),
                source: "[원문](https://example.test/doc)".to_string(),
            }],
            None,
        ));
        assert!(!services.dirs.load_config().unwrap().jev.enabled);
        let runtime = services.session("jev-disabled-session");
        runtime
            .begin_request("req-jev-disabled", "project")
            .unwrap();

        let result = runtime
            .execute(tools::SEARCH_DOCS_TOOL, &json!({"query": "chatEvent"}))
            .unwrap();
        assert_eq!(result["count"], 1);
        assert!(result.get("reranked").is_none());
        assert!(result["hits"][0].get("rerankScore").is_none());
        assert_eq!(result["hits"][0]["match"], "lexical");
    }

    /// Jev stand-in: scores each passage by its `score=<f64>` marker, or
    /// answers every call with `status` when set.
    struct MarkerJev {
        status: Option<u16>,
    }

    impl crate::jev::JevTransport for MarkerJev {
        fn post(&self, _api_key: &str, body: Vec<u8>) -> crate::jev::TransportFuture {
            let request: Value = serde_json::from_slice(&body).unwrap();
            let passage = request["state"]["candidate_passage"].as_str().unwrap();
            let score: f64 = passage
                .split("score=")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|text| text.parse().ok())
                .unwrap();
            let response = match self.status {
                Some(status) => crate::jev::TransportResponse {
                    status,
                    body: b"{}".to_vec(),
                },
                None => crate::jev::TransportResponse {
                    status: 200,
                    body: serde_json::to_vec(
                        &json!({"answers": {"rel": {"type": "noul", "noul": score}}}),
                    )
                    .unwrap(),
                },
            };
            Box::pin(async move { Ok(response) })
        }
    }

    fn jev_search_services(
        enabled: bool,
        jev: Option<(&tokio::runtime::Runtime, MarkerJev)>,
    ) -> ToolServices {
        let mut services = ToolServices::for_tests();
        let entry = |id: u64, text: &str| crate::rag::IndexEntry {
            id,
            vector: vec![0.0; crate::rag::EMBED_DIM],
            tier_level: 3,
            text: text.to_string(),
            source: format!("[doc {id}](https://example.test/{id})"),
        };
        services.rag = Arc::new(Rag::new(
            vec![
                entry(1, "chatEvent one score=0.2"),
                entry(2, "chatEvent two score=0.95"),
                entry(3, "chatEvent three score=0.75"),
                entry(4, "chatEvent four score=0.5"),
                entry(5, "chatEvent five score=0.9"),
                entry(6, "chatEvent six score=0.1"),
                entry(7, "spriteLow seven score=0.3"),
                entry(8, "spriteLow eight score=0.6"),
                entry(9, "spriteLow nine score=0.1"),
                entry(10, "spriteLow ten score=0.5"),
            ],
            None,
        ));
        let mut config = services.dirs.load_config().unwrap();
        config.jev.enabled = enabled;
        services.dirs.save_config(&config).unwrap();
        if let Some((runtime, transport)) = jev {
            services.jev = crate::jev::Reranker::custom(
                runtime.handle().clone(),
                Arc::new(transport),
                Some("test-key"),
                std::time::Duration::from_secs(4),
            );
        }
        services
    }

    fn jev_search(services: &ToolServices, session: &str, query: &str, k: u64) -> Value {
        let runtime = services.session(session);
        runtime
            .begin_request(&format!("req-{session}"), "project")
            .unwrap();
        runtime
            .execute(tools::SEARCH_DOCS_TOOL, &json!({"query": query, "k": k}))
            .unwrap()
    }

    fn hit_ids_and_scores(result: &Value) -> Vec<(String, f64)> {
        result["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| {
                (
                    hit["id"].as_str().unwrap().to_string(),
                    hit["rerankScore"].as_f64().unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn search_docs_with_jev_enabled_reranks_by_threshold_with_top_three_fallback_and_k_cap() {
        let jev_runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let services = jev_search_services(true, Some((&jev_runtime, MarkerJev { status: None })));
        let id = |n: u64| format_doc_id(n);

        // Only candidates at or above 0.7, best first.
        let relevant = jev_search(&services, "jev-relevant", "chatEvent", 10);
        assert_eq!(relevant["reranked"], "jev");
        assert_eq!(relevant["count"], 3);
        assert_eq!(
            hit_ids_and_scores(&relevant),
            vec![(id(2), 0.95), (id(5), 0.9), (id(3), 0.75)]
        );
        // Existing fields stay.
        assert_eq!(relevant["hits"][0]["match"], "lexical");
        assert!(relevant["hits"][0]["preview"]
            .as_str()
            .unwrap()
            .contains("two"));
        assert!(relevant["note"].as_str().is_some());

        // Capped at k.
        let capped = jev_search(&services, "jev-capped", "chatEvent", 2);
        assert_eq!(
            hit_ids_and_scores(&capped),
            vec![(id(2), 0.95), (id(5), 0.9)]
        );

        // None reaches 0.7: the top three, still capped at k.
        let fallback = jev_search(&services, "jev-fallback", "spriteLow", 5);
        assert_eq!(fallback["reranked"], "jev");
        assert_eq!(
            hit_ids_and_scores(&fallback),
            vec![(id(8), 0.6), (id(10), 0.5), (id(7), 0.3)]
        );
        let fallback_capped = jev_search(&services, "jev-fallback-capped", "spriteLow", 2);
        assert_eq!(
            hit_ids_and_scores(&fallback_capped),
            vec![(id(8), 0.6), (id(10), 0.5)]
        );
    }

    #[test]
    fn search_docs_with_a_failing_jev_returns_exactly_the_disabled_output() {
        let jev_runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let disabled = jev_search_services(false, None);
        let expected = jev_search(&disabled, "jev-off", "chatEvent", 4);
        assert!(expected.get("reranked").is_none());

        for status in [500, 401, 422, 429] {
            let failing = jev_search_services(
                true,
                Some((
                    &jev_runtime,
                    MarkerJev {
                        status: Some(status),
                    },
                )),
            );
            let result = jev_search(&failing, "jev-off", "chatEvent", 4);
            assert_eq!(result, expected, "status {status}");
        }
    }

    #[test]
    fn progressive_docs_discovery_preserves_exact_reads_and_rejects_no_progress() {
        let full_text = format!("{} SelectionCircle {}", "앞".repeat(600), "뒤".repeat(600));
        let mut services = ToolServices::for_tests();
        services.rag = Arc::new(Rag::new(
            vec![crate::rag::IndexEntry {
                id: 0x123,
                vector: vec![0.0; crate::rag::EMBED_DIM],
                tier_level: 3,
                text: full_text.clone(),
                source: "[원문](https://example.test/doc)".to_string(),
            }],
            None,
        ));
        let runtime = services.session("progressive-docs-session");
        runtime
            .begin_request("req-progressive-docs", "project")
            .unwrap();

        let first = runtime
            .execute(
                tools::SEARCH_DOCS_TOOL,
                &json!({"query": "SelectionCircle", "k": 1}),
            )
            .unwrap();
        assert_eq!(first["count"], 1);
        assert_eq!(first["newCount"], 1);
        assert_eq!(first["repeatedCount"], 0);
        assert_eq!(first["hits"][0]["id"], "0000000000000123");
        assert_eq!(first["hits"][0]["tier"], "primary");
        assert_eq!(first["hits"][0]["match"], "lexical");
        assert_eq!(first["hits"][0]["repeated"], false);
        assert_eq!(first["hits"][0]["previewTruncated"], true);
        assert!(first["hits"][0]["preview"]
            .as_str()
            .unwrap()
            .contains("SelectionCircle"));
        assert!(
            first["hits"][0].get("text").is_none(),
            "discovery must not inject the complete chunk"
        );

        let exact_repeat = runtime
            .execute(
                tools::SEARCH_DOCS_TOOL,
                &json!({"query": "  selectioncircle  ", "k": 1}),
            )
            .unwrap_err();
        assert!(exact_repeat.contains("no-progress"));

        let no_novel_ids = runtime
            .execute(
                tools::SEARCH_DOCS_TOOL,
                &json!({"query": "Circle Selection", "k": 1}),
            )
            .unwrap_err();
        assert!(no_novel_ids.contains("no new stable"));

        let exact = runtime
            .execute(tools::DOCS_GET_TOOL, &json!({"ids": ["0000000000000123"]}))
            .unwrap();
        assert_eq!(exact["count"], 1);
        assert_eq!(exact["documents"][0]["text"], full_text);
        assert_eq!(
            exact["documents"][0]["source"],
            "[원문](https://example.test/doc)"
        );

        let state = runtime.request_state_snapshot().unwrap();
        assert_eq!(state.search_docs_count, 2);
        assert_eq!(state.search_docs_returned_hits, 2);
        assert_eq!(state.search_docs_unique_hits, 1);
        assert_eq!(state.search_docs_repeated_hits, 1);
        assert!(state.search_docs_result_bytes > 0);
        assert_eq!(state.docs_get_count, 1);
        assert_eq!(state.docs_get_documents, 1);
        assert!(state.docs_get_result_bytes > full_text.len());
    }

    #[test]
    fn propose_plan_parks_markdown_for_the_engine_to_pick_up() {
        let runtime = open_runtime("req-plan");
        let result = runtime
            .execute("propose_plan", &json!({"markdown": "# Plan\n1. do it"}))
            .expect("propose_plan should record the plan");
        assert_eq!(result["ok"], true);

        // The engine reads this after the turn to end as a plan review; it is a
        // one-shot take keyed by the open request id.
        assert_eq!(
            runtime.take_pending_plan("req-plan").as_deref(),
            Some("# Plan\n1. do it")
        );
        assert_eq!(runtime.take_pending_plan("req-plan"), None);
    }

    #[test]
    fn unknown_tool_is_rejected_with_a_clear_message() {
        let runtime = open_runtime("req-unknown");
        let error = runtime
            .execute("teleport", &json!({}))
            .expect_err("an unregistered tool must be rejected");
        assert!(error.contains("Unknown tool"), "got: {error}");
    }

    #[test]
    fn moved_and_sibling_paths_keep_the_leaf() {
        assert_eq!(sibling_path("folder/a.eps", "b.eps"), "folder/b.eps");
        assert_eq!(sibling_path("a.eps", "b.eps"), "b.eps");
        assert_eq!(moved_path("folder/a.eps", "dest"), "dest/a.eps");
        assert_eq!(moved_path("folder/a.eps", ""), "a.eps");
    }

    #[test]
    #[ignore = "requires installed StarCraft terrain assets"]
    fn map_palette_query_rejects_catalog_walks_and_returns_complete_filtered_tiles() {
        let root = std::env::temp_dir().join(format!("map-palette-tool-{}", uuid::Uuid::new_v4()));
        let dirs = DataDirs::from_bases(&root.join("roaming"), &root.join("local"));
        dirs.ensure_dirs().unwrap();
        let source = root.join("source.scx");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures")
            .join("map_agent_rich.scx");
        std::fs::copy(fixture, &source).unwrap();
        let revision =
            crate::map_context::revision_for_path("project".to_string(), &source).unwrap();
        let chk = isom::chk_extract(&source).unwrap();
        let context = crate::map_context::MapContextSnapshot {
            revision,
            saved_source_notice: "saved".to_string(),
            source_file_size: std::fs::metadata(&source).unwrap().len(),
            starcraft_path: PathBuf::from(r"C:\Program Files (x86)\StarCraft"),
            digest: crate::chk::digest_chk(&chk),
        };
        let candidates = crate::map_candidate::CandidateStore::new(
            (dirs.clone()).clone(),
            crate::map_import::MapImportStore::new(dirs.clone()),
        );
        candidates.create_session("map-session", &context).unwrap();
        candidates
            .prepare_request("project", "map-session", "request", 0, &[])
            .unwrap();
        let services = ToolServices::new(
            dirs.clone(),
            candidates.clone(),
            crate::write_coordinator::ProjectWriteCoordinator::silent(),
            crate::project_registry::ProjectRegistry::new(dirs.clone()),
        );
        let runtime = services.map_session("map-session");
        runtime.begin_request("request", "project").unwrap();

        let broad = runtime
            .execute(
                "map_palette_query",
                &json!({"kind": "tiles", "query": "Tile"}),
            )
            .unwrap_err();
        assert!(broad.contains("refine query/filter"), "got: {broad}");

        let filtered = runtime
            .execute(
                "map_palette_query",
                &json!({"kind": "tiles", "filter": {"group": 0}}),
            )
            .unwrap();
        assert_eq!(filtered["total"], 16);
        assert_eq!(filtered["entries"].as_array().unwrap().len(), 16);
        assert!(filtered["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["group"] == 0));

        let paginated = runtime
            .execute(
                "map_palette_query",
                &json!({"kind": "tiles", "query": "Tile", "offset": 100}),
            )
            .unwrap_err();
        assert!(paginated.contains("does not accept pagination"));

        candidates.finish_request("map-session", "request").unwrap();
        runtime.clear_current();
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    #[ignore = "requires installed StarCraft terrain assets"]
    fn requested_image_placement_refuses_finalize_until_every_image_is_on_the_draft() {
        let root =
            std::env::temp_dir().join(format!("map-image-required-{}", uuid::Uuid::new_v4()));
        let dirs = DataDirs::from_bases(&root.join("roaming"), &root.join("local"));
        dirs.ensure_dirs().unwrap();
        let source = root.join("source.scx");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures")
            .join("map_agent_rich.scx");
        std::fs::copy(fixture, &source).unwrap();
        let revision =
            crate::map_context::revision_for_path("project".to_string(), &source).unwrap();
        let chk = isom::chk_extract(&source).unwrap();
        let context = crate::map_context::MapContextSnapshot {
            revision,
            saved_source_notice: "saved".to_string(),
            source_file_size: std::fs::metadata(&source).unwrap().len(),
            starcraft_path: PathBuf::from(r"C:\Program Files (x86)\StarCraft"),
            digest: crate::chk::digest_chk(&chk),
        };
        let candidates = crate::map_candidate::CandidateStore::new(
            dirs.clone(),
            crate::map_import::MapImportStore::new(dirs.clone()),
        );
        candidates.create_session("map-session", &context).unwrap();
        candidates
            .prepare_request("project", "map-session", "request", 0, &[])
            .unwrap();
        let services = ToolServices::new(
            dirs.clone(),
            candidates.clone(),
            crate::write_coordinator::ProjectWriteCoordinator::silent(),
            crate::project_registry::ProjectRegistry::new(dirs.clone()),
        );
        let runtime = services.map_session("map-session");
        runtime.begin_request("request", "project").unwrap();
        assert!(runtime
            .require_image_placement("request")
            .unwrap_err()
            .contains("이미지 첨부"));

        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 0, 0, 255, 0, 0, 255, 255])
                .unwrap();
        }
        let attachments = crate::attachment::AttachmentStore::new(dirs.attachments_dir());
        let first = attachments.stage("first.png", "image/png", &png).unwrap();
        let second = attachments.stage("second.png", "image/png", &png).unwrap();
        let attachment_context = attachments
            .bind_and_resolve(&[first.id, second.id], "map-session")
            .unwrap();
        runtime
            .bind_map_images("request", &attachment_context.images)
            .unwrap();
        runtime.require_image_placement("request").unwrap();
        let place = |image_ref: &str, y: u16| {
            runtime
                .execute(
                    "map_image_place",
                    &json!({"imageRef": image_ref, "x": 0, "y": y, "width": 2, "height": 1}),
                )
                .unwrap();
        };

        place("image-1", 0);
        assert_eq!(runtime.unplaced_required_images("request"), ["image-2"]);
        let refused = runtime
            .execute("map_candidate_finalize", &json!({}))
            .unwrap_err();
        assert!(
            refused.contains("image-2") && !refused.contains("image-1"),
            "{refused}"
        );

        place("image-2", 2);
        runtime.execute("map_draft_reset", &json!({})).unwrap();
        let refused = runtime
            .execute("map_candidate_finalize", &json!({}))
            .unwrap_err();
        assert!(refused.contains("image-1, image-2"), "{refused}");

        place("image-1", 0);
        place("image-2", 2);
        assert!(runtime.unplaced_required_images("request").is_empty());
        runtime
            .execute("map_candidate_finalize", &json!({}))
            .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "requires installed StarCraft terrain assets"]
    fn request_local_image_refs_support_multiple_images_and_terrain_patches_in_one_draft() {
        let root = std::env::temp_dir().join(format!("map-image-tool-{}", uuid::Uuid::new_v4()));
        let dirs = DataDirs::from_bases(&root.join("roaming"), &root.join("local"));
        dirs.ensure_dirs().unwrap();
        let source = root.join("source.scx");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures")
            .join("map_agent_rich.scx");
        std::fs::copy(fixture, &source).unwrap();
        let revision =
            crate::map_context::revision_for_path("project".to_string(), &source).unwrap();
        let chk = isom::chk_extract(&source).unwrap();
        let context = crate::map_context::MapContextSnapshot {
            revision,
            saved_source_notice: "saved".to_string(),
            source_file_size: std::fs::metadata(&source).unwrap().len(),
            starcraft_path: PathBuf::from(r"C:\Program Files (x86)\StarCraft"),
            digest: crate::chk::digest_chk(&chk),
        };
        let candidates = crate::map_candidate::CandidateStore::new(
            (dirs.clone()).clone(),
            crate::map_import::MapImportStore::new(dirs.clone()),
        );
        candidates.create_session("map-session", &context).unwrap();
        candidates
            .prepare_request("project", "map-session", "request", 0, &[])
            .unwrap();
        let services = ToolServices::new(
            dirs.clone(),
            candidates.clone(),
            crate::write_coordinator::ProjectWriteCoordinator::silent(),
            crate::project_registry::ProjectRegistry::new(dirs.clone()),
        );
        let runtime = services.map_session("map-session");
        runtime.begin_request("request", "project").unwrap();

        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 0, 0, 255, 0, 0, 255, 255])
                .unwrap();
        }
        let attachments = crate::attachment::AttachmentStore::new(dirs.attachments_dir());
        let first = attachments.stage("first.png", "image/png", &png).unwrap();
        let second = attachments.stage("second.png", "image/png", &png).unwrap();
        let attachment_context = attachments
            .bind_and_resolve(&[first.id.clone(), second.id.clone()], "map-session")
            .unwrap();
        let refs = runtime
            .bind_map_images("request", &attachment_context.images)
            .unwrap();
        assert_eq!(
            refs.iter()
                .map(|reference| reference.image_ref.as_str())
                .collect::<Vec<_>>(),
            ["image-1", "image-2"]
        );
        assert!(serde_json::to_value(&refs).unwrap()[0]
            .get("attachmentId")
            .is_none());
        assert!(attachments
            .bind_and_resolve(&[first.id], "other-session")
            .unwrap_err()
            .contains("다른 대화"));

        let first_result = runtime
            .execute(
                "map_image_place",
                &json!({"imageRef": "image-1", "x": 0, "y": 0, "width": 2, "height": 1}),
            )
            .unwrap();
        assert_eq!(first_result["report"]["placement"]["width"], 2);
        let draft = candidates.draft_map("map-session", "request").unwrap();
        let draft_chk = isom::chk_extract(&draft).unwrap();
        let draft_digest = crate::chk::digest_chk(&draft_chk);
        let patch_x = 10_u16;
        let patch_y = 10_u16;
        let before = draft_digest.tiles
            [usize::from(patch_y) * usize::from(context.revision.width) + usize::from(patch_x)];
        let catalog: Value = serde_json::from_str(
            &isom::catalog_query(
                &context.starcraft_path,
                json!({
                    "schema": "eud-map-catalog/1",
                    "kind": "tiles",
                    "tileset": context.revision.tileset.era(),
                    "offset": 0,
                    "limit": 512,
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap(),
        )
        .unwrap();
        let after = catalog["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["graphicsValid"] == true && entry["id"] != before)
            .and_then(|entry| entry["id"].as_u64())
            .unwrap() as u16;
        runtime
            .execute(
                "map_draft_patch",
                &json!({
                    "operations": [{
                        "op": "terrain.set",
                        "x": patch_x,
                        "y": patch_y,
                        "before": before,
                        "after": after,
                    }]
                }),
            )
            .unwrap();
        runtime
            .execute(
                "map_image_place",
                &json!({"imageRef": "image-2", "x": 0, "y": 2, "width": 2, "height": 1}),
            )
            .unwrap();
        runtime
            .execute("map_candidate_finalize", &json!({}))
            .unwrap();
        let committed = candidates
            .commit_request("project", "map-session", "request")
            .unwrap();
        assert_eq!(committed.current_revision, 1);
        let manifest = dirs
            .map_candidates_dir()
            .join("project")
            .join("map-session")
            .join("revisions")
            .join("r0001.json");
        let manifest: Value = serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
        assert_eq!(manifest["imageConversions"].as_array().unwrap().len(), 2);
        assert_eq!(manifest["batches"].as_array().unwrap().len(), 3);

        candidates.finish_request("map-session", "request").unwrap();
        runtime.clear_current();
        candidates
            .prepare_request("project", "map-session", "request-2", 1, &[])
            .unwrap();
        runtime.begin_request("request-2", "project").unwrap();
        let stale_ref = runtime
            .execute(
                "map_image_place",
                &json!({"imageRef": "image-1", "x": 0, "y": 0, "width": 2, "height": 1}),
            )
            .unwrap_err();
        assert!(stale_ref.contains("not bound to the current Map Agent request"));
        candidates
            .finish_request("map-session", "request-2")
            .unwrap();
        std::fs::remove_dir_all(root).ok();
    }

    /// A candidate session on the rich fixture with one open request; returns
    /// the store, the runtime, the context (dimensions) and the temp root.
    fn open_map_fixture_session(
        tag: &str,
    ) -> (
        crate::map_candidate::CandidateStore,
        SessionToolRuntime,
        crate::map_context::MapContextSnapshot,
        PathBuf,
    ) {
        let root = std::env::temp_dir().join(format!("map-{tag}-{}", uuid::Uuid::new_v4()));
        let dirs = DataDirs::from_bases(&root.join("roaming"), &root.join("local"));
        dirs.ensure_dirs().unwrap();
        let source = root.join("source.scx");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures")
            .join("map_agent_rich.scx");
        std::fs::copy(fixture, &source).unwrap();
        let revision =
            crate::map_context::revision_for_path("project".to_string(), &source).unwrap();
        let chk = isom::chk_extract(&source).unwrap();
        let context = crate::map_context::MapContextSnapshot {
            revision,
            saved_source_notice: "saved".to_string(),
            source_file_size: std::fs::metadata(&source).unwrap().len(),
            starcraft_path: PathBuf::from(r"C:\Program Files (x86)\StarCraft"),
            digest: crate::chk::digest_chk(&chk),
        };
        let candidates = crate::map_candidate::CandidateStore::new(
            dirs.clone(),
            crate::map_import::MapImportStore::new(dirs.clone()),
        );
        candidates.create_session("map-session", &context).unwrap();
        candidates
            .prepare_request("project", "map-session", "request", 0, &[])
            .unwrap();
        let services = ToolServices::new(
            dirs.clone(),
            candidates.clone(),
            crate::write_coordinator::ProjectWriteCoordinator::silent(),
            crate::project_registry::ProjectRegistry::new(dirs.clone()),
        );
        let runtime = services.map_session("map-session");
        runtime.begin_request("request", "project").unwrap();
        (candidates, runtime, context, root)
    }

    #[test]
    fn map_agent_properties_tools_edit_a_real_draft() {
        let (candidates, runtime, context, root) = open_map_fixture_session("properties-tools");
        let before = runtime.execute("map_properties_read", &json!({})).unwrap();
        assert_eq!(before["players"], json!(context.digest.players));
        assert_eq!(before["forces"], json!(context.digest.forces));

        runtime.execute("map_draft_begin", &json!({})).unwrap();
        let result = runtime
            .execute(
                "map_properties_patch",
                &json!({
                    "players": [{"player": 1, "type": "computer", "force": 2}],
                    "forces": [{"force": 2, "name": "방어팀", "allied": true}]
                }),
            )
            .unwrap();
        assert_eq!(result["verification"]["valid"], true);
        let draft = candidates.draft_map("map-session", "request").unwrap();
        let changed = crate::chk::digest_chk(&isom::chk_extract(&draft).unwrap());
        assert_eq!(changed.players[0].controller_id, 5);
        assert_eq!(changed.players[0].force, Some(2));
        assert_eq!(changed.forces[1].name, "방어팀");
        assert!(changed.forces[1].flags.allies);
        let still_visible = runtime.execute("map_properties_read", &json!({})).unwrap();
        assert_eq!(still_visible["players"], before["players"]);

        candidates.finish_request("map-session", "request").unwrap();
        runtime.clear_current();
        std::fs::remove_dir_all(root).ok();
    }

    fn expected_terrain_rows(
        digest: &crate::chk::Digest,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
    ) -> Value {
        let stride = usize::from(digest.map.width);
        json!((y..y + height)
            .map(|row| digest.tiles[row * stride + x..row * stride + x + width].to_vec())
            .collect::<Vec<_>>())
    }

    #[test]
    fn map_selection_write_from_the_map_agent_rebinds_its_own_session() {
        let (candidates, runtime, context, root) = open_map_fixture_session("selection-write");
        let saved = runtime
            .execute(
                tools::MAP_SELECTION_WRITE_TOOL,
                &json!({
                    "action": "save",
                    "label": "남쪽 입구",
                    "role": "protect",
                    "layers": ["terrain"],
                    "rects": [{"x": 0, "y": 0, "width": 2, "height": 2}]
                }),
            )
            .unwrap();
        let id = saved["selection"]["id"].as_str().unwrap();
        let state = candidates
            .state(&context.revision.project_id, "map-session")
            .unwrap();
        let view = state
            .selections
            .iter()
            .find(|view| view.selection.id == id)
            .expect("the Map session holds the new palette selection");
        assert_eq!(view.selection.source_revision, state.revision_key);
        let listed = runtime
            .execute(tools::MAP_SELECTION_LIST_TOOL, &json!({}))
            .unwrap();
        assert_eq!(listed["selections"][0]["role"], json!("protect"));
        let read = runtime
            .execute(tools::MAP_SELECTION_READ_TOOL, &json!({"selectionId": id}))
            .unwrap();
        assert_eq!(read["label"], json!("남쪽 입구"));

        candidates.finish_request("map-session", "request").unwrap();
        runtime.clear_current();
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn map_terrain_read_returns_row_major_candidate_tiles_within_bounds_and_cap() {
        let (candidates, runtime, context, root) = open_map_fixture_session("terrain-read");
        let width = usize::from(context.digest.map.width);
        let height = usize::from(context.digest.map.height);
        assert!(width >= 8 && height >= 8, "fixture is {width}x{height}");

        let rect = runtime
            .execute(
                "map_terrain_read",
                &json!({"x": 3, "y": 2, "width": 5, "height": 4}),
            )
            .unwrap();
        assert_eq!(rect["x"], 3);
        assert_eq!(rect["y"], 2);
        assert_eq!(rect["width"], 5);
        assert_eq!(rect["height"], 4);
        assert_eq!(rect["count"], 20);
        assert_eq!(
            rect["rows"],
            expected_terrain_rows(&context.digest, 3, 2, 5, 4)
        );
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/isom/tests/fixtures/scmd2_doodad_add.scx");
        let mut state = candidates
            .state(&context.revision.project_id, "map-session")
            .unwrap();
        state.baseline.width = 64;
        state.baseline.height = 64;
        let doodad = terrain_read_tool(
            &fixture,
            &state,
            &json!({"x": 16, "y": 9, "width": 2, "height": 2}),
        )
        .unwrap();
        assert_eq!(doodad["rows"], json!([[18720, 18721], [18736, 18737]]));
        assert_eq!(doodad["editorRows"], json!([[37, 53], [35, 51]]));

        // The bottom-right corner is readable exactly up to the map edge.
        let corner = runtime
            .execute(
                "map_terrain_read",
                &json!({"x": width - 2, "y": height - 3, "width": 2, "height": 3}),
            )
            .unwrap();
        assert_eq!(
            corner["rows"],
            expected_terrain_rows(&context.digest, width - 2, height - 3, 2, 3)
        );

        for args in [
            json!({"x": width - 1, "y": 0, "width": 2, "height": 1}),
            json!({"x": 0, "y": height, "width": 1, "height": 1}),
            json!({"x": width, "y": 0, "width": 1, "height": 1}),
        ] {
            let error = runtime.execute("map_terrain_read", &args).unwrap_err();
            assert!(
                error.contains("outside candidate dimensions"),
                "{args}: {error}"
            );
        }
        let capped = runtime
            .execute(
                "map_terrain_read",
                &json!({"x": 0, "y": 0, "width": 4097, "height": 1}),
            )
            .unwrap_err();
        assert!(
            capped.contains("read at most 4096 tiles per call; split the rectangle"),
            "got: {capped}"
        );
        // Admission rejects a missing field before the tool runs.
        let missing = runtime
            .execute("map_terrain_read", &json!({"x": 0, "y": 0, "width": 1}))
            .unwrap_err();
        assert!(missing.contains("height"), "got: {missing}");

        // The draft reader needs a draft; a fresh draft equals the candidate.
        let no_draft = runtime
            .execute(
                "map_draft_terrain_read",
                &json!({"x": 0, "y": 0, "width": 1, "height": 1}),
            )
            .unwrap_err();
        assert!(no_draft.contains("no draft"), "got: {no_draft}");
        runtime.execute("map_draft_begin", &json!({})).unwrap();
        let draft = runtime
            .execute(
                "map_draft_terrain_read",
                &json!({"x": 3, "y": 2, "width": 5, "height": 4}),
            )
            .unwrap();
        assert_eq!(draft["rows"], rect["rows"]);

        candidates.finish_request("map-session", "request").unwrap();
        runtime.clear_current();
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    #[ignore = "requires installed StarCraft terrain assets"]
    fn map_draft_terrain_read_reflects_terrain_rect_patches_while_the_candidate_does_not() {
        let (candidates, runtime, context, root) = open_map_fixture_session("draft-terrain-read");
        let (x, y, width, height) = (4_usize, 5_usize, 3_usize, 2_usize);
        let before = runtime
            .execute(
                "map_terrain_read",
                &json!({"x": x, "y": y, "width": width, "height": height}),
            )
            .unwrap();
        assert_eq!(
            before["rows"],
            expected_terrain_rows(&context.digest, x, y, width, height)
        );
        let current = before["rows"][0][0].as_u64().unwrap() as u16;
        let catalog: Value = serde_json::from_str(
            &isom::catalog_query(
                &context.starcraft_path,
                json!({
                    "schema": "eud-map-catalog/1",
                    "kind": "tiles",
                    "tileset": context.revision.tileset.era(),
                    "offset": 0,
                    "limit": 512,
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap(),
        )
        .unwrap();
        let after = catalog["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["graphicsValid"] == true && entry["id"] != current)
            .and_then(|entry| entry["id"].as_u64())
            .unwrap();

        runtime.execute("map_draft_begin", &json!({})).unwrap();
        runtime
            .execute(
                "map_draft_patch",
                &json!({
                    "operations": [{
                        "op": "terrain.rect",
                        "x": x,
                        "y": y,
                        "width": width,
                        "height": height,
                        "after": after,
                    }]
                }),
            )
            .unwrap();

        let draft = runtime
            .execute(
                "map_draft_terrain_read",
                &json!({"x": x, "y": y, "width": width, "height": height}),
            )
            .unwrap();
        assert_eq!(draft["count"], width * height);
        assert_eq!(
            draft["rows"],
            json!(vec![vec![after; width]; height]),
            "draft must show the patched rectangle"
        );
        let candidate = runtime
            .execute(
                "map_terrain_read",
                &json!({"x": x, "y": y, "width": width, "height": height}),
            )
            .unwrap();
        assert_eq!(
            candidate["rows"], before["rows"],
            "the visible candidate is unchanged until finalize/commit"
        );

        candidates.finish_request("map-session", "request").unwrap();
        runtime.clear_current();
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn eps_and_map_runtimes_keep_requests_and_tool_surfaces_isolated() {
        let services = ToolServices::for_tests();
        let eps = services.session("eps-session");
        let map = services.map_session("map-session");
        eps.begin_request("eps-request", "project").unwrap();
        map.begin_request("map-request", "project").unwrap();
        assert_eq!(eps.kind(), crate::session::SessionKind::Eps);
        assert_eq!(map.kind(), crate::session::SessionKind::Map);
        assert_eq!(eps.current_request_id().as_deref(), Some("eps-request"));
        assert_eq!(map.current_request_id().as_deref(), Some("map-request"));
        assert!(eps.execute("map_status", &json!({})).is_err());
        let error = map
            .execute("file_write", &json!({"path": "main", "code": ""}))
            .unwrap_err();
        assert!(error.contains("not available to Map Agent"));
        assert!(!crate::tools::map_tool_registry()
            .iter()
            .any(|tool| tool.name.contains("apply")));
    }

    /// End to end over the real game data: the slot table comes from
    /// `scripts\iscript.bin`, the users from the project's effective images.dat,
    /// and each user's name from `arr\images.tbl`. The script an image actually
    /// points at is read from the project first, so the round trip is asserted
    /// without hardcoding which retail image uses which script.
    #[test]
    #[ignore = "requires installed StarCraft data"]
    fn iscript_info_reports_a_scripts_slots_and_the_images_pointing_at_it() {
        let services = ToolServices::for_tests();
        crate::native_build::sync_compat_assets(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/eud-editor-compat"),
            &services.dirs.native_assets_dir(),
        )
        .unwrap();
        let root = services.dirs.app_data().join("iscript-info-project");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        std::fs::write(root.join("maps/source.scx"), b"fixture map").unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "Iscript info project".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let image_zero = DatTarget::Dat {
            dat: "images".to_string(),
            object_id: 0,
            field: IMAGE_ISCRIPT_FIELD.to_string(),
        };
        let DatScalar::Number(used_script) = services
            .native()
            .dat_values(std::slice::from_ref(&image_zero))
            .unwrap()[&image_zero]
            .clone()
        else {
            panic!("images.dat Iscript ID must be numeric");
        };

        let runtime = services.session("iscript-session");
        runtime.begin_request("request", "project").unwrap();
        let result = runtime
            .execute(
                crate::tools::ISCRIPT_INFO_TOOL,
                &json!({"ids": [225, used_script]}),
            )
            .unwrap();

        // Retail script 225 is a two-slot overlay: Init and Death and nothing
        // else, so an image repointed at it loses every attack, movement and
        // spell animation. That is the fact a DAT edit cannot get anywhere else.
        let overlay = &result["scripts"][0];
        assert_eq!(overlay["id"], 225);
        assert_eq!(overlay["slotCount"], 2);
        let slots = overlay["slots"].as_array().unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0]["name"], "Init");
        assert_eq!(slots[0]["present"], true);
        assert_eq!(slots[1]["name"], "Death");

        let used = &result["scripts"][1];
        assert_eq!(used["id"], used_script);
        let images = used["usedBy"]["images"].as_array().unwrap();
        let image_zero_entry = images
            .iter()
            .find(|image| image["imageId"] == 0)
            .unwrap_or_else(|| panic!("image 0 must be listed as a user: {used}"));
        assert!(
            image_zero_entry["grp"]
                .as_str()
                .is_some_and(|grp| !grp.is_empty()),
            "image 0 must carry its images.tbl GRP name: {image_zero_entry}"
        );
        assert!(
            used["usedBy"]["total"].as_u64().unwrap() >= images.len() as u64,
            "{used}"
        );
        std::fs::remove_dir_all(services.dirs.app_data()).ok();
    }

    #[test]
    fn map_runtime_rejects_palette_mention_kind_before_native_dispatch() {
        let services = ToolServices::for_tests();
        let runtime = services.map_session("map-session");
        runtime.begin_request("map-request", "project").unwrap();

        let error = runtime
            .execute(
                "map_palette_query",
                &json!({"kind": "semanticTerrain", "query": "Space"}),
            )
            .unwrap_err();

        assert!(error.contains("semanticTerrain"), "got: {error}");
        assert!(error.contains("brushes"), "got: {error}");
        assert!(
            !error.contains("unsupported catalog kind"),
            "invalid model input reached the native catalog: {error}"
        );
    }
    #[test]
    fn map_palette_query_builds_one_complete_bounded_search() {
        let request = map_palette_catalog_request(
            &json!({
                "kind": "tiles",
                "query": "  Tile 12 ",
                "filter": {
                    "terrainType": 3,
                    "graphicsValid": true,
                    "walkability": "all",
                },
            }),
            4,
        )
        .unwrap();
        assert_eq!(request["kind"], "tiles");
        assert_eq!(request["tileset"], 4);
        assert_eq!(request["query"], "Tile 12");
        assert_eq!(request["offset"], 0);
        assert_eq!(request["limit"], (MAP_PALETTE_QUERY_MAX_MATCHES + 1) as u64);
        assert_eq!(request["filter"]["terrainType"], 3);

        for args in [
            json!({"kind": "tiles"}),
            json!({"kind": "tiles", "query": " "}),
            json!({"kind": "tiles", "filter": {}}),
            json!({"kind": "tiles", "query": "Tile", "offset": 100}),
            json!({"kind": "tiles", "query": "Tile", "limit": 10}),
        ] {
            assert!(
                map_palette_catalog_request(&args, 0).is_err(),
                "broad or paginated search must fail: {args}"
            );
        }

        let complete = json!({
            "total": MAP_PALETTE_QUERY_MAX_MATCHES,
            "entries": vec![Value::Null; MAP_PALETTE_QUERY_MAX_MATCHES],
        });
        assert!(enforce_map_palette_result_bound(complete).is_ok());
        let broad = json!({
            "total": MAP_PALETTE_QUERY_MAX_MATCHES + 1,
            "entries": vec![Value::Null; MAP_PALETTE_QUERY_MAX_MATCHES + 1],
        });
        let error = enforce_map_palette_result_bound(broad).unwrap_err();
        assert!(error.contains("refine query/filter"));
    }

    #[test]
    fn render_scale_rejects_unsupported_values_with_actionable_error() {
        assert_eq!(render_scale_arg(&json!({})), Ok(4));
        for scale in [1, 2, 4, 8] {
            assert_eq!(render_scale_arg(&json!({"scale": scale})), Ok(scale));
        }
        assert_eq!(
            render_scale_arg(&json!({"scale": 3})),
            Err("map render scale must be 1, 2, 4, or 8".to_string())
        );
    }
    /// Link (or copy) the platform's pinned FFmpeg/FFprobe, as resolved from
    /// the APPDATA/LOCALAPPDATA environment, into a test's data dirs.
    fn link_installed_ffmpeg(dirs: &DataDirs) {
        let installed = DataDirs::from_bases(
            std::path::Path::new(&std::env::var("APPDATA").unwrap()),
            std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()),
        );
        let tools = crate::bootstrap::resolve_managed_ffmpeg(&installed).unwrap();
        std::fs::create_dir_all(dirs.bin_dir()).unwrap();
        for tool in [tools.ffmpeg, tools.ffprobe] {
            let target = dirs.bin_dir().join(tool.file_name().unwrap());
            if std::fs::hard_link(&tool, &target).is_err() {
                std::fs::copy(&tool, &target).unwrap();
            }
        }
    }

    #[test]
    #[ignore = "requires the checksum-pinned managed FFmpeg/FFprobe in <$LOCALAPPDATA>/eud-agent/bin (APPDATA and LOCALAPPDATA env vars set)"]
    fn audio_refs_are_exactly_session_and_request_bound_without_prompt_secrets() {
        let services = ToolServices::for_tests();
        let dirs = services.dirs.clone();
        dirs.ensure_dirs().unwrap();
        link_installed_ffmpeg(&dirs);
        let attachment_store = crate::attachment::AttachmentStore::new(dirs.attachments_dir());
        let tone = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("crates")
                .join("isom")
                .join("tests")
                .join("fixtures")
                .join("tone.ogg"),
        )
        .unwrap();
        let descriptor = attachment_store
            .stage("테마.ogg", "application/octet-stream", &tone)
            .unwrap();
        let context = attachment_store
            .bind_and_resolve(std::slice::from_ref(&descriptor.id), "session-a")
            .unwrap();

        let runtime_a = services.session("session-a");
        runtime_a.begin_request("request-a", "project").unwrap();
        let refs = runtime_a
            .bind_audio_attachments("request-a", context.audio_files)
            .unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].audio_ref, "audio-1");
        let visible = serde_json::to_string(&refs).unwrap();
        assert!(visible.contains("audio-1"));
        assert!(!visible.contains(&descriptor.id));
        assert!(!visible.contains("sha256"));
        assert!(!visible.contains("audio_temp"));
        assert!(runtime_a.audio_binding("request-a", "audio-1").is_ok());

        let runtime_b = services.session("session-b");
        runtime_b.begin_request("request-b", "project").unwrap();
        assert!(runtime_b.audio_binding("request-b", "audio-1").is_err());

        runtime_a.begin_request("request-a-2", "project").unwrap();
        assert!(runtime_a.audio_binding("request-a-2", "audio-1").is_err());
        let base = dirs.app_data().parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(base).ok();
    }
    #[test]
    fn sound_batch_plan_keeps_input_order_dedupes_content_and_checks_slots_up_front() {
        // Given: two OGGs whose 16-hex prefixes collide, one repeated, and one
        // already in the map.
        let a = format!("0123456789abcdef{}", "a".repeat(48));
        let b = format!("0123456789abcdef{}", "b".repeat(48));
        let existing = "c".repeat(64);
        let mut inventory = BTreeMap::new();
        inventory.insert(
            format!("staredit\\wav\\ea_{}.ogg", &existing[..16]),
            existing.clone(),
        );

        // When: the batch is planned.
        let plan = plan_sound_batch(
            &inventory,
            10,
            [a.as_str(), b.as_str(), a.as_str(), existing.as_str()].into_iter(),
        )
        .unwrap();

        // Then: distinct content gets distinct paths (the second extends its
        // prefix), the repeat maps to the first, and order is preserved.
        assert_eq!(
            plan.unique,
            vec![
                ("staredit\\wav\\ea_0123456789abcdef.ogg".to_string(), 0),
                (
                    format!("staredit\\wav\\ea_0123456789abcdef{}.ogg", "b".repeat(8)),
                    1
                ),
                (format!("staredit\\wav\\ea_{}.ogg", &existing[..16]), 3),
            ]
        );
        assert_eq!(plan.slot_of, vec![0, 1, 0, 2]);

        // And: two NEW sounds need two free slots; the registered one needs none.
        assert!(plan_sound_batch(
            &inventory,
            510,
            [a.as_str(), b.as_str(), existing.as_str()].into_iter()
        )
        .is_ok());
        let refused =
            plan_sound_batch(&inventory, 511, [a.as_str(), b.as_str()].into_iter()).unwrap_err();
        assert!(refused.contains("빈 슬롯은 1개"), "{refused}");
        assert!(refused.contains("맵은 변경하지 않았습니다"), "{refused}");
    }

    #[test]
    #[ignore = "requires the checksum-pinned managed FFmpeg/FFprobe in <$LOCALAPPDATA>/eud-agent/bin (APPDATA and LOCALAPPDATA env vars set)"]
    fn audio_ffmpeg_splits_a_map_sound_and_one_batched_import_registers_every_piece() {
        // Given: a native project whose source map already carries a managed
        // sound with no project source (the sourceAvailable=false case), and
        // the pinned FFmpeg linked into the test data dirs.
        let services = ToolServices::for_tests();
        let dirs = services.dirs.clone();
        dirs.ensure_dirs().unwrap();
        link_installed_ffmpeg(&dirs);
        let root = dirs.app_data().join("split");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures");
        let plain = root.join("maps/plain.scx");
        std::fs::copy(fixtures.join("map_agent_rich.scx"), &plain).unwrap();
        let ogg = std::fs::read(fixtures.join("tone.ogg")).unwrap();
        let ogg_sha256 = format!("{:x}", Sha256::digest(&ogg));
        let bgm = format!("staredit\\wav\\ea_{}.ogg", &ogg_sha256[..16]);
        isom::map_sound_add(
            &plain,
            &root.join("maps/source.scx"),
            &crate::bootstrap::sha256_file(&plain).unwrap(),
            &bgm,
            &ogg,
        )
        .unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "split".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let runtime = services.session("split-session");
        runtime.begin_request("split-request", "split").unwrap();
        runtime.register_write_request("sound import").unwrap();
        let source_map = root.join("maps/source.scx");
        let map_before = std::fs::read(&source_map).unwrap();

        // When: the map sound is split into 0.1 s pieces by its mpqPath.
        let split = runtime
            .execute(
                tools::AUDIO_FFMPEG_TOOL,
                &json!({
                    "inputs": [{"mpqPath": bgm}],
                    "args": ["-i", "{in0}", "-f", "segment", "-segment_time", "0.1",
                             "-reset_timestamps", "1", "-c:a", "pcm_s16le", "{out}/part%03d.wav"],
                }),
            )
            .unwrap();

        // Then: every piece is a fresh request audioRef and the map is untouched.
        let outputs = split["outputs"].as_array().unwrap();
        assert!(outputs.len() >= 2, "{split}");
        assert_eq!(outputs[0]["audioRef"], json!("audio-1"));
        assert_eq!(outputs[0]["name"], json!("part000.wav"));
        assert_eq!(std::fs::read(&source_map).unwrap(), map_before);
        let refs = outputs
            .iter()
            .map(|output| output["audioRef"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();

        // When: all pieces are imported in one call.
        let backups_before = std::fs::read_dir(dirs.map_backups_dir())
            .map(|entries| entries.count())
            .unwrap_or(0);
        let imported = runtime
            .execute(tools::MAP_SOUND_IMPORT_TOOL, &json!({"audioRefs": refs}))
            .unwrap();

        // Then: results follow input order, one backup was taken, and every
        // piece is registered in the saved map.
        let sounds = imported["sounds"].as_array().unwrap();
        assert_eq!(
            sounds
                .iter()
                .map(|sound| sound["audioRef"].as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            refs
        );
        assert_eq!(
            std::fs::read_dir(dirs.map_backups_dir()).unwrap().count(),
            backups_before + 1
        );
        let registered = crate::chk::parse_sounds(&isom::chk_extract(&source_map).unwrap());
        for sound in sounds {
            assert!(registered
                .iter()
                .any(|registered| registered.mpq_path == sound["mpqPath"].as_str().unwrap()));
        }

        // And: every piece remembers the uncut map sound as its original, kept
        // once in the project store, not the cut it was imported from.
        let store = root.join(crate::audio::PROJECT_AUDIO_STORE);
        let piece_paths = sounds
            .iter()
            .map(|sound| sound["mpqPath"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        for path in &piece_paths {
            let record = services.audio.source_record(&store, path).unwrap().unwrap();
            assert_eq!(record.origins.len(), 1, "{record:?}");
            assert_eq!(record.origins[0].sha256, ogg_sha256);
            assert_eq!(
                record.origins[0].display_name,
                bgm.rsplit('\\').next().unwrap()
            );
            assert_ne!(record.source_sha256, ogg_sha256);
        }
        assert_eq!(
            services.audio.stored_original(&store, &ogg_sha256).unwrap(),
            ogg
        );

        // And: removing all but one piece keeps the original; removing the
        // last one drops it from the store.
        runtime
            .execute(
                tools::MAP_SOUND_REMOVE_TOOL,
                &json!({"mpqPaths": piece_paths[1..].to_vec()}),
            )
            .unwrap();
        assert!(services
            .audio
            .source_record(&store, &piece_paths[1])
            .unwrap()
            .is_none());
        assert!(store.join("blobs").join(&ogg_sha256).is_file());
        runtime
            .execute(
                tools::MAP_SOUND_REMOVE_TOOL,
                &json!({"mpqPaths": [piece_paths[0].clone()]}),
            )
            .unwrap();
        assert!(!store.join("blobs").join(&ogg_sha256).exists());

        // And: an unbound ref refuses the whole batch before any map write.
        let map_after = std::fs::read(&source_map).unwrap();
        assert!(runtime
            .execute(
                tools::MAP_SOUND_IMPORT_TOOL,
                &json!({"audioRefs": [refs[0].clone(), "audio-999"]}),
            )
            .is_err());
        assert_eq!(std::fs::read(&source_map).unwrap(), map_after);
        let base = dirs.app_data().parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(base).ok();
    }

    /// A native project with `files` written under its root, activated for a
    /// fresh EPS session that has begun one request.
    fn project_audio_runtime(
        name: &str,
        files: &[(&str, &[u8])],
    ) -> (ToolServices, SessionToolRuntime, std::path::PathBuf) {
        let services = ToolServices::for_tests();
        let dirs = services.dirs.clone();
        dirs.ensure_dirs().unwrap();
        let root = dirs.app_data().join(name);
        std::fs::create_dir_all(root.join("maps")).unwrap();
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures");
        std::fs::copy(
            fixtures.join("map_agent_rich.scx"),
            root.join("maps/source.scx"),
        )
        .unwrap();
        for (path, bytes) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: name.to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let runtime = services.session(format!("{name}-session"));
        runtime
            .begin_request(&format!("{name}-request"), name)
            .unwrap();
        (services, runtime, root)
    }

    #[test]
    fn audio_from_project_refuses_folders_non_audio_escapes_and_duplicates_before_probing() {
        // Given: a project holding a sounds folder and a text file.
        let (services, runtime, _root) = project_audio_runtime(
            "project-audio-refusals",
            &[
                ("sounds/notes.txt", b"not audio"),
                ("sounds/a.mp3", b"ID3 not really probed"),
            ],
        );

        // When / Then: each bad call names the path and binds nothing. None of
        // them reaches FFprobe, which this test does not install.
        for (paths, expected) in [
            (json!(["sounds"]), "파일이 아닙니다"),
            (
                json!(["sounds/notes.txt"]),
                "지원하는 오디오 파일이 아닙니다",
            ),
            (json!(["../outside.mp3"]), "paths[0]"),
            (json!(["sounds/missing.mp3"]), "파일이 없습니다"),
            (json!(["sounds/a.mp3", "sounds/A.mp3"]), "중복"),
        ] {
            let error = runtime
                .execute(tools::AUDIO_FROM_PROJECT_TOOL, &json!({"paths": paths}))
                .unwrap_err();
            assert!(error.contains(expected), "{paths}: {error}");
        }
        assert!(runtime
            .request
            .lock()
            .as_ref()
            .unwrap()
            .audio_refs
            .is_empty());
        let base = services.dirs.app_data().parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(base).ok();
    }

    #[test]
    #[ignore = "requires the checksum-pinned managed FFmpeg/FFprobe in <$LOCALAPPDATA>/eud-agent/bin (APPDATA and LOCALAPPDATA env vars set)"]
    fn audio_from_project_binds_project_files_that_map_sound_import_accepts() {
        // Given: a project whose sounds folder holds an OGG nobody attached.
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures");
        let ogg = std::fs::read(fixtures.join("tone.ogg")).unwrap();
        let (services, runtime, root) =
            project_audio_runtime("project-audio-bind", &[("sounds/tone.ogg", &ogg)]);
        link_installed_ffmpeg(&services.dirs);
        runtime.register_write_request("sound import").unwrap();

        // When: the file is bound by its project path.
        let bound = runtime
            .execute(
                tools::AUDIO_FROM_PROJECT_TOOL,
                &json!({"paths": ["sounds/tone.ogg"]}),
            )
            .unwrap();

        // Then: it is a request audioRef with its probed duration, and the
        // ordinary import registers it in the saved map.
        let output = &bound["outputs"][0];
        assert_eq!(output["path"], json!("sounds/tone.ogg"));
        assert_eq!(output["audioRef"], json!("audio-1"));
        assert!(output["durationMs"].as_u64().unwrap() > 0, "{bound}");
        let imported = runtime
            .execute(
                tools::MAP_SOUND_IMPORT_TOOL,
                &json!({"audioRef": "audio-1"}),
            )
            .unwrap();
        let registered =
            crate::chk::parse_sounds(&isom::chk_extract(&root.join("maps/source.scx")).unwrap());
        assert!(registered
            .iter()
            .any(|sound| sound.mpq_path == imported["mpqPath"].as_str().unwrap()));
        let base = services.dirs.app_data().parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(base).ok();
    }

    /// A project runtime whose foreground run can call browser tools, with a
    /// download store of its own.
    fn browser_download_runtime(
        name: &str,
    ) -> (
        ToolServices,
        SessionToolRuntime,
        std::path::PathBuf,
        crate::browser::downloads::DownloadStore,
        crate::provider_runtime::RunIdentity,
    ) {
        let (services, runtime, root) = project_audio_runtime(name, &[]);
        let (cancel, receiver) = tokio::sync::watch::channel(0_u64);
        runtime.set_cancellation(receiver);
        std::mem::forget(cancel);
        let store = crate::browser::downloads::DownloadStore::new(
            services.dirs.app_data().join(format!("{name}-downloads")),
        );
        runtime.set_browser_downloads(store.clone());
        let identity = crate::provider_runtime::RunIdentity {
            session_id: runtime.session_id().to_string(),
            run_id: crate::provider_runtime::RunId::new(1),
            request_id: format!("{name}-request"),
            session_kind: crate::session::SessionKind::Eps,
            cancellation_generation: 0,
        };
        (services, runtime, root, store, identity)
    }

    fn finished_download(
        store: &crate::browser::downloads::DownloadStore,
        session: &str,
        name: &str,
        bytes: &[u8],
    ) -> String {
        let (id, path) = store
            .begin(
                session,
                "t1",
                "browser-tab-1",
                "https://example.com/x",
                name,
                true,
            )
            .unwrap();
        std::fs::write(&path, bytes).unwrap();
        store.finalize(&id, None, true);
        id
    }

    fn tiny_png() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
            encoder.set_color(png::ColorType::Rgb);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0; 12]).unwrap();
        }
        bytes
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn browser_save_writes_only_this_sessions_finished_downloads_into_safe_paths() {
        // Given: a finished PNG download of this session, one of another
        // session, and one still in progress.
        let (services, runtime, root, store, identity) = browser_download_runtime("browser-save");
        let png = tiny_png();
        let mine = finished_download(&store, runtime.session_id(), "a.png", &png);
        let theirs = finished_download(&store, "another-session", "b.png", &png);
        let (running, _) = store
            .begin(
                runtime.session_id(),
                "t1",
                "browser-tab-1",
                "https://e/x",
                "c.ogg",
                true,
            )
            .unwrap();
        let save = |args: Value| {
            let runtime = runtime.clone();
            let identity = identity.clone();
            async move {
                runtime
                    .browser_for_run(&identity, tools::BROWSER_SAVE_TOOL, &args)
                    .await
            }
        };

        // When: it is saved into the project.
        let saved = save(json!({"downloadId": mine, "path": "assets/images/a.png"}))
            .await
            .unwrap();

        // Then: the bytes land there and the path is this request's claim, so
        // the turn commit takes it.
        assert_eq!(saved["path"], "assets/images/a.png");
        assert_eq!(saved["created"], true);
        assert_eq!(saved["bytes"], png.len());
        assert_eq!(
            std::fs::read(root.join("assets/images/a.png")).unwrap(),
            png
        );
        assert!(services
            .writes
            .claimed_by(&identity.request_id)
            .contains("assets/images/a.png"));

        // An existing file is replaced only on request.
        let again = save(json!({"downloadId": mine, "path": "assets/images/a.png"}))
            .await
            .unwrap_err();
        assert!(again.contains("overwrite"), "{again}");
        let replaced =
            save(json!({"downloadId": mine, "path": "assets/images/a.png", "overwrite": true}))
                .await
                .unwrap();
        assert_eq!(replaced["created"], false);

        // Authority files, escapes and mismatched content are refused.
        for path in [
            "src/a.png",
            "../a.png",
            "maps/a.png",
            ".git/a.png",
            "assets/a.ogg",
        ] {
            let refused = save(json!({"downloadId": mine, "path": path}))
                .await
                .unwrap_err();
            assert!(!root.join(path).exists(), "{path}: {refused}");
        }
        // Another session's download does not exist here; an unfinished one
        // waits.
        assert_eq!(
            save(json!({"downloadId": theirs, "path": "assets/b.png"}))
                .await
                .unwrap_err(),
            crate::browser::downloads::DOWNLOAD_NOT_FOUND
        );
        assert!(save(json!({"downloadId": running, "path": "assets/c.ogg"}))
            .await
            .unwrap_err()
            .contains("받는 중"));

        // browser_downloads lists this session's downloads only, never a path.
        let listed = runtime
            .browser_for_run(&identity, tools::BROWSER_DOWNLOADS_TOOL, &json!({}))
            .await
            .unwrap();
        let ids = listed["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|download| download["downloadId"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(ids, [mine.clone(), running.clone()]);
        assert!(!listed
            .to_string()
            .contains(&*store.root().to_string_lossy()));

        // No worker profile is offered the download tools.
        runtime.set_worker_parent(Some("parent".to_string()));
        for profile in [
            crate::worker::WorkerProfile::Research,
            crate::worker::WorkerProfile::Implementation,
        ] {
            runtime.set_worker_profile(profile);
            for tool in tools::BROWSER_DOWNLOAD_TOOLS {
                let refused = runtime
                    .browser_for_run(
                        &identity,
                        tool,
                        &json!({"downloadId": mine, "path": "x.png"}),
                    )
                    .await
                    .unwrap_err();
                assert!(
                    refused.starts_with("worker_tool_unavailable"),
                    "{tool}: {refused}"
                );
            }
        }
        let base = services.dirs.app_data().parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(base).ok();
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn browser_downloads_show_small_images_and_leave_other_files_as_metadata() {
        // Given: the browser answers browser_download with an image, then
        // with a binary file.
        let (services, runtime, _root, store, identity) =
            browser_download_runtime("browser-download-kinds");
        let image = finished_download(&store, runtime.session_id(), "pic.png", &tiny_png());
        let binary = finished_download(&store, runtime.session_id(), "x.bin", &[0, 1, 2, 3, 255]);
        let answers = Arc::new(Mutex::new(vec![binary.clone(), image.clone()]));
        let downloads = store.clone();
        let session = runtime.session_id().to_string();
        runtime.set_browser_executor(move |_call| {
            let id = answers.lock().pop().unwrap();
            let value = downloads.get(&session, &id).unwrap().tool_value();
            Box::pin(async move { Ok(value) })
        });
        let args = json!({"tabId": "t1"});
        let download = || runtime.browser_for_run(&identity, tools::BROWSER_DOWNLOAD_TOOL, &args);

        // Then: the image is shown as an image envelope (the MCP image block)...
        let shown = download().await.unwrap();
        assert_eq!(shown["downloadId"], image.as_str());
        assert_eq!(shown["mime"], "image/png");
        assert_eq!(shown["image"]["mimeType"], "image/png");
        assert_eq!(shown["image"]["width"], 2);
        assert!(shown["image"]["data"].as_str().is_some());
        assert!(shown.get("audioRef").is_none());
        // ...and other files stay metadata.
        let other = download().await.unwrap();
        assert_eq!(other["mime"], "application/octet-stream");
        assert!(other.get("image").is_none() && other.get("audioRef").is_none());
        let base = services.dirs.app_data().parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(base).ok();
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires the checksum-pinned managed FFmpeg/FFprobe in <$LOCALAPPDATA>/eud-agent/bin (APPDATA and LOCALAPPDATA env vars set)"]
    async fn downloaded_audio_is_bound_like_a_project_file() {
        // Given: the browser downloaded an OGG.
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures");
        let ogg = std::fs::read(fixtures.join("tone.ogg")).unwrap();
        let (services, runtime, _root, store, identity) =
            browser_download_runtime("browser-download-audio");
        link_installed_ffmpeg(&services.dirs);
        let id = finished_download(&store, runtime.session_id(), "tone.ogg", &ogg);
        let downloads = store.clone();
        let session = runtime.session_id().to_string();
        runtime.set_browser_executor(move |_call| {
            let value = downloads.get(&session, &id).unwrap().tool_value();
            Box::pin(async move { Ok(value) })
        });

        // When: browser_download returns it.
        let bound = runtime
            .browser_for_run(
                &identity,
                tools::BROWSER_DOWNLOAD_TOOL,
                &json!({"tabId": "t1"}),
            )
            .await
            .unwrap();

        // Then: it is the request's next audioRef, probed, as from the project.
        assert_eq!(bound["audioRef"], "audio-1", "{bound}");
        assert!(bound["durationMs"].as_u64().unwrap() > 0, "{bound}");
        assert_eq!(bound["codec"], "vorbis");
        assert!(runtime
            .audio_binding(&identity.request_id, "audio-1")
            .is_ok());
        let base = services.dirs.app_data().parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(base).ok();
    }

    #[test]
    fn map_sound_remove_takes_sounds_out_in_one_write_and_journals_each() {
        // Given: a native project whose source map carries two managed sounds.
        let services = ToolServices::for_tests();
        let dirs = services.dirs.clone();
        dirs.ensure_dirs().unwrap();
        let root = dirs.app_data().join("remove");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("isom")
            .join("tests")
            .join("fixtures");
        let plain = root.join("maps/plain.scx");
        std::fs::copy(fixtures.join("map_agent_rich.scx"), &plain).unwrap();
        let oggs = (0..2)
            .map(|index| {
                let mut ogg = std::fs::read(fixtures.join("tone.ogg")).unwrap();
                ogg.extend_from_slice(format!("piece{index}").as_bytes());
                let hash = format!("{:x}", Sha256::digest(&ogg));
                (format!("staredit\\wav\\ea_{}.ogg", &hash[..16]), ogg)
            })
            .collect::<Vec<_>>();
        let source_map = root.join("maps/source.scx");
        isom::map_sound_add_batch(
            &plain,
            &source_map,
            &crate::bootstrap::sha256_file(&plain).unwrap(),
            &oggs
                .iter()
                .map(|(path, ogg)| (path.as_str(), ogg.as_slice()))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "remove".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let runtime = services.session("remove-session");
        runtime.begin_request("remove-request", "remove").unwrap();
        runtime.register_write_request("sound removal").unwrap();
        let map_before = std::fs::read(&source_map).unwrap();

        // When: an unknown or repeated path is named, nothing is written.
        for args in [
            json!({"mpqPaths": [oggs[0].0.clone(), "staredit\\wav\\missing.ogg"]}),
            json!({"mpqPaths": [oggs[0].0.clone(), oggs[0].0.to_uppercase()]}),
        ] {
            assert!(runtime
                .execute(tools::MAP_SOUND_REMOVE_TOOL, &args)
                .is_err());
            assert_eq!(std::fs::read(&source_map).unwrap(), map_before, "{args}");
        }

        // When: both sounds are removed in one call.
        let backups_before = std::fs::read_dir(dirs.map_backups_dir())
            .map(|entries| entries.count())
            .unwrap_or(0);
        let removed = runtime
            .execute(
                tools::MAP_SOUND_REMOVE_TOOL,
                &json!({"mpqPaths": [oggs[1].0.clone(), oggs[0].0.clone()]}),
            )
            .unwrap();

        // Then: results follow input order, one backup was taken, the saved
        // map registers neither sound, and each removal is journaled.
        let removed_paths = removed["removed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|sound| {
                assert_eq!(sound["assetRemoved"], json!(true));
                sound["mpqPath"].as_str().unwrap().to_string()
            })
            .collect::<Vec<_>>();
        assert_eq!(removed_paths, vec![oggs[1].0.clone(), oggs[0].0.clone()]);
        assert_eq!(
            std::fs::read_dir(dirs.map_backups_dir()).unwrap().count(),
            backups_before + 1
        );
        let registered = crate::chk::parse_sounds(&isom::chk_extract(&source_map).unwrap());
        let inventory = map_asset_inventory(&source_map).unwrap();
        for (path, _) in &oggs {
            assert!(registered.iter().all(|sound| &sound.mpq_path != path));
            assert!(!inventory.contains_key(path));
        }
        let entries = services
            .journal
            .selected_entries("remove-request", &crate::journal::DecisionIds::All)
            .unwrap();
        assert_eq!(entries.len(), 2);
        for (entry, path) in entries.iter().zip(&removed_paths) {
            assert!(matches!(
                &entry.after,
                Snapshot::MapSoundRemoved { mpq_path, .. } if mpq_path == path
            ));
        }
        let base = dirs.app_data().parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(base).ok();
    }

    #[test]
    fn managed_sound_path_is_ascii_content_addressed_and_extends_on_collision() {
        let normalized = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let empty = BTreeMap::new();
        assert_eq!(
            select_managed_sound_path_from_inventory(&empty, normalized).unwrap(),
            "staredit\\wav\\ea_0123456789abcdef.ogg"
        );

        let mut collision = BTreeMap::new();
        collision.insert(
            "staredit\\wav\\ea_0123456789abcdef.ogg".to_string(),
            "f".repeat(64),
        );
        assert_eq!(
            select_managed_sound_path_from_inventory(&collision, normalized).unwrap(),
            "staredit\\wav\\ea_0123456789abcdef01234567.ogg"
        );

        collision.insert(
            "staredit\\wav\\ea_0123456789abcdef01234567.ogg".to_string(),
            normalized.to_string(),
        );
        assert_eq!(
            select_managed_sound_path_from_inventory(&collision, normalized).unwrap(),
            "staredit\\wav\\ea_0123456789abcdef01234567.ogg"
        );
        assert!(managed_sound_hash("staredit\\wav\\ea_ABCDEF0123456789.ogg").is_none());
        assert!(select_managed_sound_path_from_inventory(&empty, "bad").is_err());

        let old_path = "staredit\\wav\\ea_aaaaaaaaaaaaaaaa.ogg";
        let mut replacement_inventory = BTreeMap::new();
        replacement_inventory.insert(old_path.to_string(), "a".repeat(64));
        replacement_inventory.insert(
            "staredit\\wav\\ea_0123456789abcdef.ogg".to_string(),
            normalized.to_string(),
        );
        assert_eq!(
            select_managed_sound_replacement_path_from_inventory(
                &replacement_inventory,
                old_path,
                normalized,
            )
            .unwrap(),
            "staredit\\wav\\ea_0123456789abcdef01234567.ogg"
        );
    }

    #[test]
    fn written_files_and_native_edits_are_claimed_for_the_running_request() {
        use crate::provider_runtime::{AdapterEventKind, RuntimeEventSink as _};

        #[derive(Clone)]
        struct Discard;
        impl crate::engine::EventSink for Discard {
            fn emit(
                &self,
                _event: crate::engine::EngineEvent,
            ) -> Result<(), crate::engine::AgentEngineError> {
                Ok(())
            }
        }

        // Given: an open native project and an EPS request holding its write registration.
        let services = ToolServices::for_tests();
        let root = services.dirs.app_data().join("claims-project");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        std::fs::write(root.join("maps/source.scx"), b"fixture map").unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "Claims project".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let root = services.native().project_root().unwrap();
        let runtime = services.session("claims-session");
        runtime
            .begin_request("claims-request", "claims-project")
            .unwrap();
        runtime.register_write_request("claims").unwrap();

        // When: the request writes through fs_write, and the provider's own
        // Claude Edit and Codex fileChange tools report the files they changed.
        runtime
            .execute(
                "fs_write",
                &json!({"path": "notes/plan.txt", "content": "plan"}),
            )
            .unwrap();
        let sink = crate::engine::runtime_events::SessionRuntimeEventSink::new(
            Discard,
            crate::session::SessionStore::new(&services.dirs),
            "claims-session".to_string(),
        )
        .with_path_claims(runtime.clone());
        let observe = |name: &str, arguments: Value| {
            sink.emit(&AdapterEventKind::NativeToolObservation {
                call_id: Some(format!("call-{name}")),
                mcp_server: None,
                name: name.to_string(),
                arguments: Some(arguments),
                result: None,
                status: Some("started".to_string()),
            })
            .unwrap();
        };
        observe(
            "Edit",
            json!({"file_path": root.join("src").join("main.eps").to_string_lossy(), "old_string": "a", "new_string": "b"}),
        );
        observe(
            "fileChange",
            json!({"changes": [
                {"path": root.join("src/old.eps").to_string_lossy()},
                {"path": root.join("src/moved.eps").to_string_lossy(), "movePath": root.join("src/dest.eps").to_string_lossy()},
            ]}),
        );
        // A file outside the project root is not the project's to commit.
        observe(
            "Write",
            json!({"file_path": root.parent().unwrap().join("elsewhere.eps").to_string_lossy(), "content": "x"}),
        );

        // Then: every project file is claimed by this request, spelled as git reports it.
        assert_eq!(
            services.writes().claimed_by("claims-request"),
            std::collections::BTreeSet::from([
                "notes/plan.txt".to_string(),
                "src/dest.eps".to_string(),
                "src/main.eps".to_string(),
                "src/moved.eps".to_string(),
                "src/old.eps".to_string(),
            ])
        );
        // And the claims end with the registration.
        runtime.release_write_registration().unwrap();
        assert!(services.writes().claimed_by("claims-request").is_empty());
    }

    /// An open native project named `name` for the path-claim tests.
    fn claims_project(name: &str) -> (ToolServices, PathBuf) {
        let services = ToolServices::for_tests();
        let root = services.dirs.app_data().join(name);
        std::fs::create_dir_all(root.join("maps")).unwrap();
        std::fs::write(root.join("maps/source.scx"), b"fixture map").unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: name.to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        let root = services.native().project_root().unwrap();
        (services, root)
    }

    #[test]
    fn a_game_tool_needs_an_open_game() {
        let (services, _) = claims_project("game-tools");
        let runtime = services.session("game-session");

        assert_eq!(runtime.game_list().unwrap(), json!({"games": []}));
        let none = "열린 게임이 없습니다. game_open으로 먼저 여세요.";
        assert_eq!(
            runtime.game_eval(&json!({"code": "return 1;"})).unwrap_err(),
            format!("game이 필요합니다. {none}")
        );
        assert_eq!(
            runtime.game_close(&json!({"game": "g0"})).unwrap_err(),
            format!("게임 g0은(는) 열려 있지 않습니다. {none}")
        );
    }

    #[test]
    fn a_turn_without_a_write_registration_still_claims_until_it_ends() {
        // Given: a read-first turn, which holds no write registration.
        let (services, _) = claims_project("unregistered-claims");
        let runtime = services.session("read-first-session");
        runtime
            .begin_request("read-first-request", "unregistered-claims")
            .unwrap();
        assert!(runtime.write_ticket().is_none());

        // When: it writes through fs_write.
        runtime
            .execute(
                "fs_write",
                &json!({"path": "notes/draft.txt", "content": "draft"}),
            )
            .unwrap();

        // Then: the file is claimed under the project's git scope.
        let scope = services.git_scope().unwrap();
        assert_eq!(
            services.writes().claimed_in_flight(&scope),
            std::collections::BTreeSet::from(["notes/draft.txt".to_string()])
        );
        // And the end of the turn ends the claim.
        runtime.end_request_claims("read-first-request");
        assert!(services.writes().claimed_in_flight(&scope).is_empty());

        // A claim an exit path left behind ends when the session's next request opens.
        runtime
            .execute(
                "fs_write",
                &json!({"path": "notes/draft.txt", "content": "again"}),
            )
            .unwrap();
        runtime
            .begin_request("next-request", "unregistered-claims")
            .unwrap();
        assert!(services.writes().claimed_in_flight(&scope).is_empty());
    }

    #[test]
    fn a_write_claims_the_path_spelled_as_it_is_on_disk() {
        // Given: a project folder `notes` and a request that names it `NOTES`.
        let (services, root) = claims_project("claim-canonical");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let runtime = services.session("claim-canonical-session");
        runtime
            .begin_request("claim-canonical-request", "claim-canonical")
            .unwrap();

        // When: it writes there with the other spelling.
        runtime
            .execute(
                "fs_write",
                &json!({"path": "NOTES\\draft.txt", "content": "draft"}),
            )
            .unwrap();

        // Then: the only claim is the on-disk spelling git reports.
        assert_eq!(
            services.writes().claimed_by("claim-canonical-request"),
            std::collections::BTreeSet::from(["notes/draft.txt".to_string()])
        );
    }

    #[test]
    fn a_writer_claims_its_file_before_it_runs() {
        // Given: an open request.
        let (services, _) = claims_project("claim-first");
        let runtime = services.session("claim-first-session");
        runtime
            .begin_request("claim-first-request", "claim-first")
            .unwrap();

        // When: an fs_edit fails because its file does not exist yet.
        let error = runtime
            .execute(
                "fs_edit",
                &json!({"path": "src/missing.eps", "edits": [{"old_text": "a", "new_text": "b"}]}),
            )
            .unwrap_err();

        // Then: the claim was made before the write ran; a failed write's claim is harmless.
        assert!(error.contains("src/missing.eps"), "{error}");
        assert_eq!(
            services.writes().claimed_by("claim-first-request"),
            std::collections::BTreeSet::from(["src/missing.eps".to_string()])
        );
    }

    #[test]
    fn journal_targets_claim_the_files_they_are_stored_in() {
        let entry = |tool: WriteTool, target: JournalTarget| JournalEntry {
            id: "entry".to_string(),
            seq: 1,
            tool,
            target,
            before: Snapshot::Created,
            after: Snapshot::Created,
            ts: 0,
        };
        let claim = |entry: JournalEntry| {
            journal_claim_paths(&entry, Some("project.eap"), Some("maps/source.scx"))
        };
        let dat = |table: DatTable| {
            entry(
                WriteTool::DatSet,
                JournalTarget::Dat {
                    table,
                    dat: "units".to_string(),
                    obj_id: 0,
                    property: "Hit Points".to_string(),
                },
            )
        };

        assert_eq!(claim(dat(DatTable::Dat)), vec!["dat/standard.json"]);
        assert_eq!(claim(dat(DatTable::Xdat)), vec!["dat/xdat.json"]);
        assert_eq!(claim(dat(DatTable::Tbl)), vec!["dat/tbl.json"]);
        assert_eq!(claim(dat(DatTable::Req)), vec!["dat/requirements.json"]);
        assert_eq!(claim(dat(DatTable::Btn)), vec!["dat/buttons.json"]);
        assert_eq!(
            claim(entry(
                WriteTool::FileRename,
                JournalTarget::Rename {
                    from: "src/a.eps".to_string(),
                    to: "src/b.eps".to_string(),
                },
            )),
            vec!["src/a.eps", "src/b.eps"]
        );
        assert_eq!(
            claim(entry(
                WriteTool::SettingsSet,
                JournalTarget::Setting {
                    key: "OpenMapName".to_string(),
                },
            )),
            vec!["project.eap"]
        );
        assert_eq!(
            claim(entry(
                WriteTool::PluginAdd,
                JournalTarget::Plugin {
                    plugin_id: "p".to_string(),
                },
            )),
            vec!["project.eap"]
        );
        // set_main journals the source path, but the manifest is the file that changes.
        assert_eq!(
            claim(entry(
                WriteTool::SetMain,
                JournalTarget::Path {
                    path: "src/main.eps".to_string(),
                },
            )),
            vec!["project.eap"]
        );
        assert_eq!(
            claim(entry(
                WriteTool::LocationWrite,
                JournalTarget::Map {
                    path: "maps/source.scx".to_string(),
                    summary: "location".to_string(),
                },
            )),
            vec!["maps/source.scx"]
        );
        assert_eq!(
            claim(entry(
                WriteTool::FileWrite,
                JournalTarget::Path {
                    path: "src/main.eps".to_string(),
                },
            )),
            vec!["src/main.eps"]
        );
        assert!(claim(entry(
            WriteTool::FileWrite,
            JournalTarget::WorkspacePath {
                workspace_id: "w".to_string(),
                path: "plans/p.md".to_string(),
            },
        ))
        .is_empty());
    }

    #[test]
    fn a_map_session_claims_under_the_scope_eps_commits_read() {
        // Given: an EPS request and a Map request on one project, each keyed its own way.
        let (services, root) = claims_project("shared-scope");
        let project = crate::project_id::ProjectId::of(&services.native().open().unwrap());
        let eps = services.session("eps-session");
        eps.begin_request("eps-request", project.as_str()).unwrap();
        let map = services.map_session("map-session");
        let map_project = crate::map_context::project_id_for_path(root.clone());
        assert_eq!(map_project, project.as_str());
        map.begin_request("map-request", &map_project).unwrap();

        // When: the Map request saves the selection palette and its provider edits a file.
        map.claim_tool_paths("map-request", tools::MAP_SELECTION_WRITE_TOOL, &json!({}));
        map.claim_native_tool_paths(
            "Write",
            &json!({"file_path": root.join("notes/map.txt").to_string_lossy()}),
        );

        // Then: an EPS commit under the shared `eps:` scope sees both as
        // another session's work.
        let scope = crate::write_coordinator::TxnKey::git(&project);
        assert_eq!(services.git_scope(), Some(scope.clone()));
        assert_eq!(scope, format!("eps:{project}"));
        let others = services.writes().claimed_by_others(&scope, "eps-request");
        assert_eq!(
            others,
            std::collections::BTreeMap::from([
                (
                    ".eud-agent/map/selection-palette.json".to_string(),
                    std::collections::BTreeSet::from(["map-session".to_string()])
                ),
                (
                    "notes/map.txt".to_string(),
                    std::collections::BTreeSet::from(["map-session".to_string()])
                ),
            ])
        );
    }
    /// Whether `writes.transaction(key)`, started on another thread while the
    /// caller holds a transaction, finishes within `wait`.
    fn other_transaction_finishes_within(
        writes: &crate::write_coordinator::ProjectWriteCoordinator,
        key: String,
        wait: std::time::Duration,
    ) -> (bool, std::sync::mpsc::Receiver<()>) {
        let writes = writes.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            writes.transaction(&key, || ()).unwrap();
            let _ = sender.send(());
        });
        let finished = receiver.recv_timeout(wait).is_ok();
        (finished, receiver)
    }

    #[test]
    fn a_map_session_transaction_serializes_with_the_map_apply_of_its_project() {
        let (services, _) = claims_project("map-serial");
        let project = crate::project_id::ProjectId::of(&services.native().open().unwrap());
        let map = services.map_session("map-session");
        map.begin_request("map-request", project.as_str()).unwrap();
        let apply_key = crate::map_agent::map_transaction_key(project.as_str());

        let pending = map
            .project_transaction(|| {
                let (finished, receiver) = other_transaction_finishes_within(
                    services.writes(),
                    apply_key.clone(),
                    std::time::Duration::from_millis(200),
                );
                assert!(
                    !finished,
                    "the Map apply ran inside a Map session transaction"
                );
                receiver
            })
            .unwrap();

        pending
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the Map apply runs once the session transaction ends");
        assert_eq!(
            services.writes().entered_transaction_keys(),
            vec![format!("map:{project}"), format!("map:{project}")]
        );
    }

    #[test]
    fn an_eps_transaction_and_the_map_apply_of_one_project_do_not_block_each_other() {
        let (services, _) = claims_project("eps-map-independent");
        let project = crate::project_id::ProjectId::of(&services.native().open().unwrap());
        let eps = services.session("eps-session");
        eps.begin_request("eps-request", project.as_str()).unwrap();
        let apply_key = crate::map_agent::map_transaction_key(project.as_str());

        let finished = eps
            .project_transaction(|| {
                other_transaction_finishes_within(
                    services.writes(),
                    apply_key.clone(),
                    std::time::Duration::from_secs(10),
                )
                .0
            })
            .unwrap();

        assert!(finished, "a Map apply waited for an EPS tool transaction");
        let keys = services.writes().entered_transaction_keys();
        assert_eq!(keys[0], format!("eps:{project}"));
        assert_eq!(keys[1], format!("map:{project}"));
    }

    /// Minimal arguments that satisfy a tool's input schema: every required
    /// property, with the first `enum`/`const` value or a plain value of its
    /// type.
    fn schema_instance(schema: &Value) -> Value {
        if let Some(value) = schema.get("const") {
            return value.clone();
        }
        if let Some(first) = schema
            .get("enum")
            .and_then(Value::as_array)
            .and_then(|v| v.first())
        {
            return first.clone();
        }
        if let Some(first) = schema
            .get("oneOf")
            .or_else(|| schema.get("anyOf"))
            .and_then(Value::as_array)
            .and_then(|v| v.first())
        {
            return schema_instance(first);
        }
        let kind = match schema.get("type") {
            Some(Value::Array(kinds)) => kinds.first().and_then(Value::as_str).unwrap_or("null"),
            Some(Value::String(kind)) => kind.as_str(),
            _ if schema.get("properties").is_some() => "object",
            _ => "null",
        };
        match kind {
            "object" => {
                let mut object = serde_json::Map::new();
                let required = schema
                    .get("required")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for name in required.iter().filter_map(Value::as_str) {
                    if let Some(property) = schema.get("properties").and_then(|p| p.get(name)) {
                        object.insert(name.to_string(), schema_instance(property));
                    }
                }
                Value::Object(object)
            }
            "array" => match schema.get("items") {
                Some(items) if schema.get("minItems").and_then(Value::as_u64).unwrap_or(0) > 0 => {
                    json!([schema_instance(items)])
                }
                _ => json!([]),
            },
            "string" => json!("src/probe.eps"),
            "integer" => json!(schema.get("minimum").and_then(Value::as_i64).unwrap_or(0)),
            "number" => json!(schema.get("minimum").and_then(Value::as_f64).unwrap_or(0.0)),
            "boolean" => json!(false),
            _ => Value::Null,
        }
    }

    /// Every tool whose writes go through a project transaction takes the key
    /// of its session's kind: `eps:<id>` for an EPS session. Tools are run
    /// with schema-minimal arguments; the ones those arguments carry into the
    /// transaction are counted, and whatever any of them entered must be the
    /// EPS key.
    #[test]
    fn every_eps_project_transaction_tool_takes_the_eps_key() {
        let (services, _) = claims_project("eps-catalog");
        let project = crate::project_id::ProjectId::of(&services.native().open().unwrap());
        let runtime = services.session("eps-catalog-session");
        runtime
            .begin_request("eps-catalog-request", project.as_str())
            .unwrap();
        runtime.register_write_request("catalog").unwrap();
        let mut entered_by = Vec::new();
        for spec in tools::tool_registry()
            .into_iter()
            .filter(|spec| spec.requires_project_transaction)
        {
            let before = services.writes().entered_transaction_keys().len();
            let _ = runtime.execute(spec.name, &schema_instance(&spec.input_schema));
            if services.writes().entered_transaction_keys().len() > before {
                entered_by.push(spec.name);
            }
        }
        let keys = services.writes().entered_transaction_keys();
        assert!(
            !entered_by.is_empty(),
            "no project-transaction tool reached its transaction"
        );
        assert!(
            keys.iter().all(|key| key == &format!("eps:{project}")),
            "{keys:?} (entered by {entered_by:?})"
        );
    }

    /// A Map session's tools never take a project transaction themselves; its
    /// settlement's transaction (`SessionToolRuntime::project_transaction`)
    /// takes `map:<id>`, never the EPS key.
    #[test]
    fn a_map_session_never_takes_the_eps_key() {
        let (services, _) = claims_project("map-catalog");
        let project = crate::project_id::ProjectId::of(&services.native().open().unwrap());
        let runtime = services.map_session("map-catalog-session");
        runtime
            .begin_request("map-catalog-request", project.as_str())
            .unwrap();
        for spec in tools::map_tool_registry() {
            let _ = runtime.execute(spec.name, &schema_instance(&spec.input_schema));
        }
        runtime.project_transaction(|| ()).unwrap();
        let keys = services.writes().entered_transaction_keys();
        assert!(!keys.is_empty());
        assert!(
            keys.iter().all(|key| key == &format!("map:{project}")),
            "{keys:?}"
        );
    }

    /// `map_task_apply` runs the Map window's apply, which takes `map:<id>`,
    /// inside the EPS tool's own `eps:<id>` transaction. The two keys never
    /// merge, so the nested apply settles instead of deadlocking.
    #[tokio::test]
    async fn map_task_apply_nests_the_map_apply_inside_its_eps_transaction() {
        let runtime = scoped_runtime();
        let mut ready = team_task("task-ready", crate::team::TeamTaskStatus::CandidateReady);
        ready.candidate = Some(ready_summary());
        save_eps_session(&runtime, vec![ready.clone()]);
        let writes = runtime.write_coordinator().clone();
        let project = runtime.current_project_id().unwrap();
        runtime.set_team_action_executor(move |_action| {
            // The Map window's apply takes this key, on the same coordinator.
            let applied = writes
                .transaction(&crate::map_agent::map_transaction_key(&project), || {
                    let mut task = ready.clone();
                    task.status = crate::team::TeamTaskStatus::Applied;
                    task.applied_by = Some(crate::team::TeamApplyActor::Agent);
                    task
                })
                .map_err(|error| error.to_string())?;
            Ok(applied)
        });
        let parent = run_identity(&runtime, 1);
        runtime.register_write_request("team apply").unwrap();
        runtime
            .request_state
            .lock()
            .as_mut()
            .unwrap()
            .record_candidate_inspection("task-ready");

        let (sender, receiver) = std::sync::mpsc::channel();
        let apply_runtime = runtime.clone();
        std::thread::spawn(move || {
            let result = apply_runtime.execute_for_run(
                &parent,
                tools::MAP_TASK_APPLY_TOOL,
                &json!({ "taskId": "task-ready" }),
            );
            let _ = sender.send(result);
        });
        let applied = receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("map_task_apply deadlocked on its nested Map apply")
            .unwrap();

        assert_eq!(applied["status"], "applied");
        let keys = runtime.write_coordinator().entered_transaction_keys();
        let project = runtime.current_project_id().unwrap();
        assert_eq!(
            keys,
            vec![format!("eps:{project}"), format!("map:{project}")]
        );
    }
    /// Services with two projects open side by side (the product opens one
    /// at a time until concurrency is enabled).
    fn two_open_projects(
        label: &str,
    ) -> (
        ToolServices,
        Arc<crate::project_registry::ProjectHandle>,
        Arc<crate::project_registry::ProjectHandle>,
    ) {
        let base = crate::project_id::test_support::temp_root(label);
        let dirs = DataDirs::from_bases(&base.join("roaming"), &base.join("local"));
        dirs.ensure_dirs().unwrap();
        let registry = crate::project_registry::ProjectRegistry::with_limit(dirs.clone(), 2);
        let candidates = crate::map_candidate::CandidateStore::with_registry(
            dirs.clone(),
            crate::map_import::MapImportStore::new(dirs.clone()),
            registry.clone(),
        );
        crate::project_id::test_support::create_project(&base.join("a"), "Alpha");
        crate::project_id::test_support::create_project(&base.join("b"), "Beta");
        let a = registry.open(&base.join("a")).unwrap();
        let b = registry.open(&base.join("b")).unwrap();
        let services = ToolServices::new(
            dirs,
            candidates,
            crate::write_coordinator::ProjectWriteCoordinator::silent(),
            registry,
        );
        (services, a, b)
    }

    #[test]
    fn a_sessions_tools_reach_only_its_own_project() {
        let (services, a, b) = two_open_projects("two-projects-roots");
        std::fs::write(b.root().join("src/b_secret.eps"), "b only").unwrap();
        std::fs::write(a.root().join("src/a_file.eps"), "a only").unwrap();
        let runtime = services.for_project(&a).unwrap().session("a-session");
        runtime.begin_request("a-request", a.id().as_str()).unwrap();

        assert_eq!(runtime.project_root().unwrap(), a.root());
        let read = runtime
            .execute("fs_read", &json!({"path": "src/a_file.eps"}))
            .unwrap();
        assert!(read.to_string().contains("a only"), "{read}");
        let outside = runtime.execute(
            "fs_read",
            &json!({"path": b.root().join("src/b_secret.eps").to_string_lossy()}),
        );
        assert!(outside.is_err(), "{outside:?}");

        // The launcher's last-opened record moving to B changes nothing.
        let mut config = services.dirs.load_config().unwrap();
        config.project_path = b.root().to_string_lossy().into_owned();
        services.dirs.save_config(&config).unwrap();
        assert_eq!(runtime.project_root().unwrap(), a.root());
        assert_eq!(
            runtime.git_scope(),
            Some(crate::write_coordinator::TxnKey::git(a.id()))
        );
    }

    #[test]
    fn a_build_of_one_project_blocks_map_writes_of_that_project_only() {
        let (_services, a, b) = two_open_projects("two-projects-building");
        std::fs::create_dir_all(a.root().join("build")).unwrap();
        std::fs::write(a.root().join("build/.building"), b"").unwrap();
        let registry = _services.registry().clone();
        let status = NativeCompilingStatus::new(registry);

        assert!(status.is_compiling(&a.root().join("maps/source.scx")));
        assert!(!status.is_compiling(&b.root().join("maps/source.scx")));
    }

    #[test]
    fn sessions_of_one_project_serialize_and_another_project_does_not_wait() {
        let (services, a, b) = two_open_projects("two-projects-transactions");
        let first = services.for_project(&a).unwrap().session("a-first");
        first
            .begin_request("a-first-request", a.id().as_str())
            .unwrap();
        let writes = services.writes().clone();
        let (same, other) = first
            .project_transaction(|| {
                let same = other_transaction_finishes_within(
                    &writes,
                    crate::write_coordinator::TxnKey::eps(a.id()),
                    std::time::Duration::from_millis(200),
                )
                .0;
                let other = other_transaction_finishes_within(
                    &writes,
                    crate::write_coordinator::TxnKey::eps(b.id()),
                    std::time::Duration::from_secs(10),
                )
                .0;
                (same, other)
            })
            .unwrap();

        assert!(
            !same,
            "a second transaction of the same project ran inside the first"
        );
        assert!(other, "another project's transaction waited for this one");
    }
}

#[cfg(test)]
mod worker_tool_tests {
    use super::*;
    use serde_json::json;

    fn eps_record(
        id: &str,
        workers: Vec<crate::worker::WorkerRecord>,
    ) -> crate::session::SessionRecord {
        let binding = crate::provider::ProviderBinding::new(
            crate::provider::ProviderId::Codex,
            "gpt-test".to_string(),
            None,
        )
        .unwrap();
        crate::session::SessionRecord {
            meta: crate::session::SessionMeta {
                id: id.to_string(),
                name: id.to_string(),
                project: "project".to_string(),
                kind: crate::session::SessionKind::Eps,
                provider: binding.provider,
                model: binding.model.clone(),
                created_at: 1,
                last_conversation_at: 1,
                team_parent: None,
                worker_parent: None,
                project_id: None,
                workspace_id: None,
            },
            provider_binding: binding,
            pending_request_ids: Vec::new(),
            context_usage: None,
            panel_log: Value::Null,
            context_state: Default::default(),
            task_state: Default::default(),
            autonomous_run: None,
            team_tasks: Vec::new(),
            workers,
        }
    }

    fn worker(id: &str, status: crate::worker::WorkerStatus) -> crate::worker::WorkerRecord {
        let mut worker = crate::worker::WorkerRecord::new(
            format!("child-{id}"),
            "req-w".to_string(),
            id.to_string(),
            "goal".to_string(),
        );
        worker.id = id.to_string();
        worker.status = status;
        worker
    }

    /// A parent EPS runtime in request `req-w` whose session record holds
    /// `workers`, with a worker executor that records every action.
    fn parent_runtime(
        workers: Vec<crate::worker::WorkerRecord>,
    ) -> (SessionToolRuntime, Arc<Mutex<Vec<WorkerAction>>>) {
        let runtime = SessionToolRuntime::for_tests();
        runtime.begin_request("req-w", "project").unwrap();
        crate::session::SessionStore::new(&runtime.data_dirs())
            .save(&eps_record(runtime.session_id(), workers))
            .unwrap();
        let actions = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&actions);
        runtime.set_worker_executor(move |action| {
            recorded.lock().push(action.clone());
            let mut record = worker("worker-new", crate::worker::WorkerStatus::Queued);
            if let WorkerAction::Cancel { worker_id } = action {
                record.id = worker_id;
                record.status = crate::worker::WorkerStatus::Cancelled;
            }
            Ok(record)
        });
        (runtime, actions)
    }

    #[test]
    fn worker_start_returns_the_queued_worker_at_once() {
        let (runtime, actions) = parent_runtime(Vec::new());
        let goal = "Goal:\n- Edit src/menu.eps.\n\nConstraints:\n- Preserve normal spacing and safeCreate(unitType,player,x,y).\n- Reference: https://example.com/api?a=1&b=2";
        let value = runtime
            .execute(
                tools::WORKER_START_TOOL,
                &json!({"goal": format!("  {goal}  "), "title": " 메뉴 "}),
            )
            .unwrap();
        assert_eq!(
            value,
            json!({"workerId": "worker-new", "sessionId": "child-worker-new", "status": "queued"})
        );
        assert_eq!(
            *actions.lock(),
            vec![WorkerAction::Start {
                parent_request_id: "req-w".to_string(),
                goal: goal.to_string(),
                title: "메뉴".to_string(),
                profile: crate::worker::WorkerProfile::Implementation,
            }]
        );
        // Starting a worker takes no write registration and no transaction.
        assert!(runtime.write_ticket().is_none());
    }

    #[test]
    fn investigation_workers_refuse_source_writes_before_dispatch_and_keep_document_tools() {
        for profile in [
            crate::worker::WorkerProfile::Research,
            crate::worker::WorkerProfile::MapResearch,
        ] {
            let runtime = SessionToolRuntime::for_tests();
            runtime.set_worker_parent(Some("parent".into()));
            runtime.set_worker_profile(profile);
            runtime.begin_request("investigate", "project").unwrap();
            let names = runtime
                .tool_descriptors()
                .into_iter()
                .map(|value| value["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            assert!(names.iter().any(|name| name == "project_status"));
            assert!(names.iter().any(|name| name == tools::FS_WRITE_TOOL));
            let refusal = runtime
                .execute(
                    tools::FS_WRITE_TOOL,
                    &json!({"path": "src/forbidden.eps", "content": "changed"}),
                )
                .unwrap_err();
            assert!(refusal.contains(".md, .txt"));
            assert!(runtime
                .register_write_request("mutation")
                .unwrap_err()
                .starts_with("worker_read_only:"));
            assert!(runtime.write_ticket().is_none());
        }
    }

    #[test]
    fn worker_start_passes_the_selected_profile_to_its_executor() {
        let (runtime, actions) = parent_runtime(Vec::new());
        runtime
            .execute(
                tools::WORKER_START_TOOL,
                &json!({"goal": "Find API evidence", "title": "Research", "profile": "research"}),
            )
            .unwrap();
        assert!(matches!(
            &actions.lock()[0],
            WorkerAction::Start {
                profile: crate::worker::WorkerProfile::Research,
                ..
            }
        ));
    }

    #[test]
    fn worker_start_is_refused_at_the_limit_and_during_an_autonomous_run() {
        let active = (0..crate::worker::MAX_ACTIVE_WORKERS)
            .map(|index| {
                worker(
                    &format!("w{index}"),
                    if index == 0 {
                        crate::worker::WorkerStatus::Queued
                    } else {
                        crate::worker::WorkerStatus::Running
                    },
                )
            })
            .chain([worker("done", crate::worker::WorkerStatus::Settled)])
            .collect();
        let (runtime, actions) = parent_runtime(active);
        let error = runtime
            .execute(
                tools::WORKER_START_TOOL,
                &json!({"goal": "g", "title": "t"}),
            )
            .unwrap_err();
        assert!(error.starts_with("worker_limit:"), "{error}");
        assert!(actions.lock().is_empty());

        let (runtime, actions) = parent_runtime(Vec::new());
        let sessions = crate::session::SessionStore::new(&runtime.data_dirs());
        let mut record = sessions.load(runtime.session_id()).unwrap();
        record.autonomous_run = Some(crate::autonomous::AutonomousRunState::new(
            "goal".to_string(),
            "turn".to_string(),
            "req-w".to_string(),
            "project".to_string(),
            "rev".to_string(),
            Default::default(),
            1,
        ));
        sessions.save(&record).unwrap();
        let error = runtime
            .execute(
                tools::WORKER_START_TOOL,
                &json!({"goal": "g", "title": "t"}),
            )
            .unwrap_err();
        assert!(error.starts_with("worker_autonomous:"), "{error}");
        assert!(actions.lock().is_empty());
    }

    #[test]
    fn a_worker_session_is_not_offered_and_is_refused_the_parent_only_tools() {
        let (parent, _) = parent_runtime(Vec::new());
        let names = |runtime: &SessionToolRuntime| {
            runtime
                .tool_descriptors()
                .iter()
                .map(|descriptor| descriptor["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let parent_tools = names(&parent);
        for tool in [
            tools::WORKER_START_TOOL,
            tools::ASK_TOOL,
            tools::MAP_TASK_REQUEST_TOOL,
        ] {
            assert!(parent_tools.iter().any(|name| name == tool), "{tool}");
        }

        let (child, actions) = parent_runtime(Vec::new());
        child.set_worker_parent(Some("parent".to_string()));
        let child_tools = names(&child);
        assert!(child_tools.iter().any(|name| name == "file_edit"));
        assert!(child_tools.iter().any(|name| name == tools::BUILD_RUN_TOOL));
        for name in &child_tools {
            assert!(
                !tools::hidden_from_workers(name),
                "{name} is offered to a worker"
            );
        }
        for tool in [
            tools::WORKER_START_TOOL,
            tools::WORKER_STATUS_TOOL,
            "propose_plan",
            tools::MAP_TASK_APPLY_TOOL,
        ] {
            let error = child.execute(tool, &json!({})).unwrap_err();
            assert!(
                error.starts_with("worker_tool_unavailable:"),
                "{tool}: {error}"
            );
        }
        // Depth is enforced by worker_start itself too.
        let error = child
            .worker_start("req-w", &json!({"goal": "g", "title": "t"}))
            .unwrap_err();
        assert!(error.starts_with("worker_depth:"), "{error}");
        assert!(actions.lock().is_empty());
    }

    #[test]
    fn task_progress_update_is_parent_only_read_admission_with_closed_input() {
        let spec = crate::tools::tool_registry()
            .into_iter()
            .find(|spec| spec.name == tools::TASK_PROGRESS_UPDATE_TOOL)
            .unwrap();
        assert!(!spec.requires_write_workspace);
        assert!(!spec.requires_project_transaction);
        assert_eq!(spec.input_schema["additionalProperties"], false);
        assert!(spec.input_schema["properties"]
            .get("completedEvidence")
            .is_none());
        assert!(crate::tools::map_tool_registry()
            .iter()
            .any(|spec| spec.name == tools::TASK_PROGRESS_UPDATE_TOOL));

        let (child, _) = parent_runtime(Vec::new());
        child.set_worker_parent(Some("parent".to_string()));
        assert!(!child
            .tool_descriptors()
            .iter()
            .any(|descriptor| descriptor["name"] == tools::TASK_PROGRESS_UPDATE_TOOL));
        let error = child
            .execute(tools::TASK_PROGRESS_UPDATE_TOOL, &json!({}))
            .unwrap_err();
        assert!(error.starts_with("worker_tool_unavailable:"), "{error}");
    }

    #[test]
    fn task_progress_update_rejects_unknown_non_typed_and_stale_requests() {
        let (runtime, _) = parent_runtime(Vec::new());
        runtime.set_client_turn_id("11111111-1111-4111-8111-111111111111");
        runtime.set_workflow_progress_executor(|_| Ok(json!({"ok": true})));
        let valid = json!({
            "expectedTaskRevision": 0,
            "mode": "local_edit",
            "phase": "local_change",
            "nextAction": "verify the focused edit",
        });
        let mut unknown = valid.clone();
        unknown["evidence"] = json!(["caller supplied"]);
        assert!(runtime
            .execute(tools::TASK_PROGRESS_UPDATE_TOOL, &unknown)
            .unwrap_err()
            .contains("evidence"));
        let mut non_typed = valid.clone();
        non_typed["expectedTaskRevision"] = json!("zero");
        assert!(runtime
            .execute(tools::TASK_PROGRESS_UPDATE_TOOL, &non_typed)
            .is_err());

        let identity = crate::provider_runtime::RunIdentity {
            session_id: runtime.session_id().to_string(),
            run_id: crate::provider_runtime::RunId::new(1),
            request_id: "stale-request".to_string(),
            session_kind: crate::session::SessionKind::Eps,
            cancellation_generation: 0,
        };
        assert_eq!(
            runtime
                .execute_for_run(&identity, tools::TASK_PROGRESS_UPDATE_TOOL, &valid)
                .unwrap_err(),
            "stale provider run cannot execute tools"
        );
    }

    #[test]
    fn task_progress_update_dispatches_typed_backend_owned_request() {
        let (runtime, _) = parent_runtime(Vec::new());
        runtime.set_client_turn_id("22222222-2222-4222-8222-222222222222");
        let seen = Arc::new(Mutex::new(None));
        let captured = Arc::clone(&seen);
        runtime.set_workflow_progress_executor(move |request| {
            *captured.lock() = Some(request);
            Ok(json!({"ok": true, "taskRevision": 4}))
        });
        let value = runtime
            .execute(
                tools::TASK_PROGRESS_UPDATE_TOOL,
                &json!({
                    "expectedTaskRevision": 3,
                    "mode": "continue_existing",
                    "phase": "core_loop",
                    "lastCompleted": "scope",
                    "prerequisites": ["map baseline"],
                    "nextAction": "finish the wave loop",
                    "pendingPlaytests": ["two player balance"],
                }),
            )
            .unwrap();
        assert_eq!(value["taskRevision"], 4);
        let request = seen.lock().take().unwrap();
        assert_eq!(request.session_id, runtime.session_id());
        assert_eq!(request.request_id, "req-w");
        assert_eq!(request.request.expected_task_revision, 3);
        assert_eq!(request.request.next_action, "finish the wave loop");
        assert!(runtime.write_ticket().is_none());
    }

    #[tokio::test]
    async fn a_worker_calling_a_hidden_tool_gets_a_usage_error_and_keeps_running() {
        let (child, _) = parent_runtime(Vec::new());
        child.set_worker_parent(Some("parent".to_string()));
        let (_cancel, cancellation) = tokio::sync::watch::channel(0_u64);
        child.set_cancellation(cancellation);
        let gate = crate::provider_tool_loop::RunGate::new(
            crate::provider_runtime::RunIdentity {
                session_id: child.session_id().to_string(),
                run_id: crate::provider_runtime::RunId::new(1),
                request_id: "req-w".to_string(),
                session_kind: crate::session::SessionKind::Eps,
                cancellation_generation: 0,
            },
            child,
            crate::provider_runtime::WorkspaceAccess::Read,
            None,
        );
        let batch = gate
            .dispatch_batch(
                vec![
                    crate::provider_tool_loop::DirectToolCall {
                        id: "call-ask".to_string(),
                        name: tools::ASK_TOOL.to_string(),
                        arguments: json!({"questions": []}),
                    },
                    crate::provider_tool_loop::DirectToolCall {
                        id: "call-list".to_string(),
                        name: "list_files".to_string(),
                        arguments: json!({}),
                    },
                ],
                false,
            )
            .await
            .expect("a hidden tool is a usage error, not a fatal admission error");
        assert_eq!(batch.results.len(), 2);
        assert!(batch.results[0].is_error);
        assert!(batch.results[0]
            .result
            .as_str()
            .is_some_and(|message| message.starts_with("worker_tool_unavailable:")));
        let unknown = gate
            .dispatch_batch(
                vec![crate::provider_tool_loop::DirectToolCall {
                    id: "call-unknown".to_string(),
                    name: "no_such_tool".to_string(),
                    arguments: json!({}),
                }],
                false,
            )
            .await
            .expect("an unknown tool is a usage error too");
        assert!(unknown.results[0].is_error);
        assert!(
            unknown.results[0]
                .result
                .as_str()
                .is_some_and(|message| message.starts_with("unknown_tool:")),
            "{:?}",
            unknown.results[0].result
        );
    }

    #[test]
    fn worker_cancel_stops_only_an_active_worker() {
        let (runtime, actions) = parent_runtime(vec![
            worker("live", crate::worker::WorkerStatus::Running),
            worker("done", crate::worker::WorkerStatus::Settled),
        ]);
        let value = runtime
            .execute(tools::WORKER_CANCEL_TOOL, &json!({"workerId": "live"}))
            .unwrap();
        assert_eq!(value["status"], "cancelled");
        assert_eq!(
            *actions.lock(),
            vec![WorkerAction::Cancel {
                worker_id: "live".to_string()
            }]
        );
        let error = runtime
            .execute(tools::WORKER_CANCEL_TOOL, &json!({"workerId": "done"}))
            .unwrap_err();
        assert!(error.contains("already settled"), "{error}");
        let missing = runtime
            .execute(tools::WORKER_STATUS_TOOL, &json!({"workerId": "nope"}))
            .unwrap_err();
        assert!(missing.contains("does not exist"), "{missing}");
        assert_eq!(actions.lock().len(), 1);
    }

    #[test]
    fn worker_revert_refuses_a_running_worker_and_one_without_commits() {
        let (runtime, _) = parent_runtime(vec![
            worker("live", crate::worker::WorkerStatus::Running),
            worker("empty", crate::worker::WorkerStatus::Settled),
        ]);
        runtime.register_write_request("revert").unwrap();
        let running = runtime
            .execute(tools::WORKER_REVERT_TOOL, &json!({"workerId": "live"}))
            .unwrap_err();
        assert!(
            running.contains("cancel it with worker_cancel"),
            "{running}"
        );
        let empty = runtime
            .execute(tools::WORKER_REVERT_TOOL, &json!({"workerId": "empty"}))
            .unwrap_err();
        assert!(empty.contains("made no commits"), "{empty}");
    }

    #[test]
    fn worker_status_and_revert_act_on_the_workers_commits() {
        if !crate::git::available() {
            eprintln!("skipping worker revert: git is not installed on this machine");
            return;
        }
        let services = ToolServices::for_tests();
        let root = services.dirs.app_data().join("project");
        std::fs::create_dir_all(root.join("maps")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("maps/source.scx"), b"map").unwrap();
        std::fs::write(root.join("src/menu.eps"), "const menu = 1;").unwrap();
        let project = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "project".to_string(),
                source_map: "maps/source.scx".to_string(),
                output_map: "build/output.scx".to_string(),
                main_file: "src/main.eps".to_string(),
                settings: Default::default(),
                plugins: Vec::new(),
                python_entrypoints: Vec::new(),
                python_dependencies: Vec::new(),
                python_lock: None,
                editor_compatibility: None,
                e2_import: None,
            },
        )
        .unwrap();
        services.bind_for_tests(&project);
        assert!(crate::git::prepare(&root).auto_commit_allowed());
        std::fs::write(root.join("src/menu.eps"), "const menu = 2;").unwrap();
        let commit = crate::git::commit_turn(
            &root,
            &crate::git::turn_message("[작업자] 메뉴", "child", "req-child"),
        )
        .unwrap()
        .unwrap();

        let runtime = services.session("parent-session");
        runtime.begin_request("req-w", "project").unwrap();
        let mut settled = worker("w1", crate::worker::WorkerStatus::Settled);
        settled.commits = vec![commit.sha.clone()];
        crate::session::SessionStore::new(&runtime.data_dirs())
            .save(&eps_record(runtime.session_id(), vec![settled]))
            .unwrap();

        let status = runtime
            .execute(tools::WORKER_STATUS_TOOL, &json!({"workerId": "w1"}))
            .unwrap();
        assert_eq!(status["status"], "settled");
        assert_eq!(status["commitDetails"][0]["sha"], commit.sha);
        assert_eq!(
            status["commitDetails"][0]["files"][0]["path"],
            "src/menu.eps"
        );
        assert!(status["commitDetails"][0]["files"][0]["patch"]
            .as_str()
            .is_some_and(|patch| patch.contains("+const menu = 2;")));

        let unregistered = runtime
            .execute(tools::WORKER_REVERT_TOOL, &json!({"workerId": "w1"}))
            .unwrap_err();
        assert!(
            unregistered.starts_with("WriteRegistrationRequired"),
            "{unregistered}"
        );
        runtime.register_write_request("revert").unwrap();
        let reverted = runtime
            .execute(tools::WORKER_REVERT_TOOL, &json!({"workerId": "w1"}))
            .unwrap();
        assert_eq!(reverted["reverted"].as_array().unwrap().len(), 1);
        assert_eq!(reverted["reverted"][0]["reverts"], commit.sha);
        assert_eq!(
            std::fs::read_to_string(root.join("src/menu.eps")).unwrap(),
            "const menu = 1;"
        );

        // A second revert would undo the undo: it is refused, and the record
        // says the worker was reverted.
        let again = runtime
            .execute(tools::WORKER_REVERT_TOOL, &json!({"workerId": "w1"}))
            .unwrap_err();
        assert!(again.starts_with("worker_already_reverted:"), "{again}");
        let status = runtime
            .execute(tools::WORKER_STATUS_TOOL, &json!({"workerId": "w1"}))
            .unwrap();
        assert_eq!(status["reverted"], json!([commit.sha]));
        let record = crate::session::SessionStore::new(&runtime.data_dirs())
            .load(runtime.session_id())
            .unwrap();
        assert!(crate::worker::prompt_note(&record.workers)
            .unwrap()
            .contains("reverted=1"));
    }

    #[test]
    fn worker_status_stays_within_the_observation_budget() {
        let patch = format!("+{}\n", "x".repeat(20_000));
        let files = (0..4)
            .map(|index| {
                json!({"path": format!("src/f{index}.eps"), "insertions": 1, "deletions": 0, "binary": false, "patch": patch})
            })
            .collect::<Vec<_>>();
        let value = json!({
            "workerId": "w",
            "status": "settled",
            "changedFiles": ["src/f0.eps", "src/f1.eps", "src/f2.eps", "src/f3.eps"],
            "commitDetails": [{"sha": "abc", "subject": "[작업자] t", "body": "", "timestamp": 1, "files": files}],
        });
        assert!(double_escaped_len(&value) > WORKER_STATUS_OBSERVATION_BYTES);
        let bounded = bound_worker_status(value);
        assert!(double_escaped_len(&bounded) <= WORKER_STATUS_OBSERVATION_BYTES);
        assert_eq!(bounded["patchesOmitted"], true);
        let kept = bounded["commitDetails"][0]["files"].as_array().unwrap();
        assert_eq!(kept.len(), 4, "the file list stays");
        assert!(kept.iter().all(|file| file.get("patch").is_none()));

        let small =
            json!({"workerId": "w", "commitDetails": [{"files": [{"path": "a", "patch": "+x"}]}]});
        assert_eq!(bound_worker_status(small.clone()), small);
    }

    #[test]
    fn worker_start_reports_the_executors_atomic_limit_refusal_as_is() {
        let runtime = SessionToolRuntime::for_tests();
        runtime.begin_request("req-w", "project").unwrap();
        crate::session::SessionStore::new(&runtime.data_dirs())
            .save(&eps_record(runtime.session_id(), Vec::new()))
            .unwrap();
        // A parallel call filled the last slot between the early check and
        // the executor's atomic insert.
        runtime.set_worker_executor(|_| Err(crate::worker::limit_refusal(3)));
        let error = runtime
            .execute(
                tools::WORKER_START_TOOL,
                &json!({"goal": "g", "title": "t"}),
            )
            .unwrap_err();
        assert!(error.starts_with("worker_limit:"), "{error}");
    }

    #[test]
    fn worker_status_holds_its_budget_with_many_commits_and_a_huge_summary() {
        let commits = (0..2_000)
            .map(|index| format!("{index:040x}"))
            .collect::<Vec<_>>();
        let details = commits
            .iter()
            .map(|sha| json!({"sha": sha, "subject": "[작업자] 긴 작업", "body": "session: x", "files": [{"path": "src/a.eps", "patch": "+x"}]}))
            .collect::<Vec<_>>();
        let value = json!({
            "workerId": "w",
            "sessionId": "child",
            "title": "t",
            "goal": "목표 ".repeat(5_000),
            "status": "settled",
            "summary": "\"요약\" ".repeat(20_000),
            "commits": commits,
            "changedFiles": (0..5_000).map(|index| format!("src/file{index}.eps")).collect::<Vec<_>>(),
            "commitDetails": details,
        });
        let bounded = bound_worker_status(value);
        assert!(
            double_escaped_len(&bounded) <= WORKER_STATUS_OBSERVATION_BYTES,
            "{}",
            double_escaped_len(&bounded)
        );
        assert_eq!(bounded["workerId"], "w");
        assert_eq!(bounded["status"], "settled");
        let omitted = bounded["commitsOmitted"].as_u64().unwrap_or(0)
            + bounded["commits"].as_array().map_or(0, Vec::len) as u64;
        assert_eq!(omitted, 2_000, "every commit is either kept or counted");
        assert_eq!(bounded["summaryTruncated"], true);
    }
}
