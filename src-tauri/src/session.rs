//! Named conversation sessions that survive a full app restart.
//!
//! Rust owns every session file (feature: session restore, decision A): a session
//! is auto-created on a conversation's first turn (no save button) and its log is
//! pushed by the panel via `session_update_log` after each turn; the panel never
//! touches the filesystem. Files live under
//! `%appdata%\eud-agent\sessions\` (Roaming, decision D — small, user-owned, preserved
//! by the self-update). Every file is written via [`crate::memory::write_atomic_bytes`]
//! (temp + rename, UTF-8 **without BOM**), the same write semantics as memory/wiki.
//!
//! `index.json` drives the list UI (ordered by the latest submitted user
//! conversation); one `<session-id>.json` record holds the full session.
//! The `panelLog` blob is opaque to Rust and stored/returned verbatim as a
//! [`serde_json::Value`]; its schema is owned
//! solely by the panel. A corrupt/missing `index.json` yields an empty list (never
//! crash startup); a corrupt `<id>.json` on open is a graceful `Err` surfaced to the
//! panel.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize};

use crate::config::DataDirs;
use crate::memory::write_atomic_bytes;

mod recovery;

// Startup spans several store calls, including Map callbacks. Hold this outer
// gate across them while retaining the ordinary per-operation write lock.
pub(crate) static STARTUP_GATE: parking_lot::ReentrantMutex<()> =
    parking_lot::const_reentrant_mutex(());

const SCHEMA_VERSION: u32 = 5;
const INDEX_FILE: &str = "index.json";
static SESSION_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionKind {
    #[default]
    Eps,
    Map,
}

/// What startup team-task recovery changed.
#[derive(Debug, Default)]
pub struct TeamTaskRecovery {
    /// Tasks whose status changed (interrupted or discarded).
    pub changed: usize,
    /// The tasks that became `interrupted`; their team Map sessions hold a
    /// native run that died with the process.
    pub interrupted: Vec<crate::team::TeamTask>,
}

/// Session list-entry metadata (drives the list UI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub id: String,
    pub name: String,
    pub project: String,
    #[serde(default)]
    pub kind: SessionKind,
    pub created_at: u64,
    #[serde(default = "legacy_provider")]
    pub provider: crate::provider::ProviderId,
    #[serde(default)]
    pub model: String,
    #[serde(
        alias = "updatedAt",
        deserialize_with = "deserialize_last_conversation_at"
    )]
    pub last_conversation_at: u64,
    /// For a team Map session: the EPS session that owns it. Team sessions are
    /// listed with a parent badge and are deleted with their parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_parent: Option<String>,
    /// For a worker session: the EPS session whose `worker_start` created it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_parent: Option<String>,
    /// The [`crate::project_id::ProjectId`] this session belongs to. `None`
    /// only on a session written before project ids existed, until it is
    /// backfilled under the store lock ([`SessionStore::update_project_id`]).
    /// `project` stays the display/legacy key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// The project-local workspace ID (`.eud-agent/state/workspace.json`),
    /// which survives a folder move while `project_id` does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// The project a new session is created in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionProject {
    /// The live manifest name, which an EPS session keeps as `project`.
    pub name: String,
    pub id: crate::project_id::ProjectId,
    pub workspace_id: Option<String>,
}

impl SessionProject {
    /// The project of an explicitly opened native project, with its
    /// workspace ID created if it had none. A workspace state that cannot be
    /// read or written leaves the ID unknown instead of failing: sessions
    /// still open, and only a folder-move rebind (which needs the ID) is
    /// skipped until the state is repaired.
    pub fn of_opened(dirs: &DataDirs, project: &crate::native_project::NativeProject) -> Self {
        let workspace_id = match crate::workspace::WorkspaceManager::new(dirs.clone())
            .ensure_project_workspace_id(project)
        {
            Ok(id) => Some(id),
            Err(error) => {
                eprintln!(
                    "eud-agent: workspace ID of '{}' is unavailable: {error}",
                    project.root().display()
                );
                None
            }
        };
        Self {
            name: project.manifest().name.clone(),
            id: crate::project_id::ProjectId::of(project),
            workspace_id,
        }
    }
}

impl SessionMeta {
    /// The metadata of a new session of `kind`. A session made from another
    /// one (a worker from its parent, a team Map session from its EPS
    /// session) inherits that one's project; any other takes `project`'s.
    /// An EPS session keeps the manifest name as `project`, a Map session its
    /// project id, as they always have.
    pub fn new_for(
        kind: SessionKind,
        name: impl Into<String>,
        binding: &crate::provider::ProviderBinding,
        project: &SessionProject,
        parent: Option<&SessionMeta>,
    ) -> Self {
        let inherited = parent.filter(|parent| parent.project_id.is_some());
        let project_id = inherited
            .and_then(|parent| parent.project_id.clone())
            .unwrap_or_else(|| project.id.as_str().to_string());
        let workspace_id = match inherited {
            Some(parent) => parent.workspace_id.clone(),
            None => project.workspace_id.clone(),
        };
        let display = match kind {
            SessionKind::Eps => parent
                .filter(|parent| parent.kind == SessionKind::Eps)
                .map(|parent| parent.project.clone())
                .unwrap_or_else(|| project.name.clone()),
            SessionKind::Map => project_id.clone(),
        };
        Self {
            id: new_session_id(),
            name: name.into(),
            project: display,
            kind,
            created_at: now_unix_seconds(),
            provider: binding.provider,
            model: binding.model.clone(),
            last_conversation_at: now_unix_millis(),
            team_parent: None,
            worker_parent: None,
            project_id: Some(project_id),
            workspace_id,
        }
    }

    /// The metadata of an EPS session started from `parent` (a background
    /// worker): the parent's project, project id, and workspace ID. A parent
    /// that predates project ids passes that on, and the child is backfilled
    /// like any legacy session when it first runs.
    pub fn eps_child_of(
        name: impl Into<String>,
        binding: &crate::provider::ProviderBinding,
        parent: &SessionMeta,
    ) -> Self {
        Self {
            id: new_session_id(),
            name: name.into(),
            project: parent.project.clone(),
            kind: SessionKind::Eps,
            created_at: now_unix_seconds(),
            provider: binding.provider,
            model: binding.model.clone(),
            last_conversation_at: now_unix_millis(),
            team_parent: None,
            worker_parent: None,
            project_id: parent.project_id.clone(),
            workspace_id: parent.workspace_id.clone(),
        }
    }

    /// The id this session's project is keyed by: its `project_id`, or for a
    /// session that predates ids and has not been backfilled, `project`.
    pub fn project_key(&self) -> &str {
        self.project_id.as_deref().unwrap_or(&self.project)
    }
}

fn deserialize_last_conversation_at<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let timestamp = u64::deserialize(deserializer)?;
    Ok(if timestamp < 10_000_000_000 {
        timestamp.saturating_mul(1_000)
    } else {
        timestamp
    })
}
const fn legacy_provider() -> crate::provider::ProviderId {
    crate::provider::ProviderId::Codex
}

/// One full session record with an immutable provider binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    #[serde(flatten)]
    pub meta: SessionMeta,
    pub provider_binding: crate::provider::ProviderBinding,
    pub pending_request_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<crate::ipc::ContextUsage>,
    pub panel_log: serde_json::Value,
    #[serde(default)]
    pub context_state: crate::context_state::SessionContextState,
    #[serde(default)]
    pub task_state: crate::task_state::SessionTaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomous_run: Option<crate::autonomous::AutonomousRunState>,
    /// EPS → Map team handoffs this (EPS) session created, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub team_tasks: Vec<crate::team::TeamTask>,
    /// Background workers this (EPS) session started, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workers: Vec<crate::worker::WorkerRecord>,
}

/// Only the project binding of a stored record, read before every save.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectBindingWire {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    workspace_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionRecordWire {
    #[serde(flatten)]
    meta: SessionMeta,
    #[serde(default)]
    provider_binding: Option<crate::provider::ProviderBinding>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    pending_request_ids: Vec<String>,
    #[serde(default)]
    context_usage: Option<crate::ipc::ContextUsage>,
    #[serde(default)]
    panel_log: serde_json::Value,
    #[serde(default)]
    context_state: crate::context_state::SessionContextState,
    #[serde(default)]
    task_state: crate::task_state::SessionTaskState,
    #[serde(default)]
    autonomous_run: Option<crate::autonomous::AutonomousRunState>,
    #[serde(default)]
    team_tasks: Vec<crate::team::TeamTask>,
    #[serde(default)]
    workers: Vec<crate::worker::WorkerRecord>,
}

/// The on-disk `index.json` shape: latest-conversation-first metadata rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionIndex {
    schema_version: u32,
    sessions: Vec<SessionMeta>,
}

impl Default for SessionIndex {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            sessions: Vec::new(),
        }
    }
}

/// Transactional import guard for legacy E3S-backed session history.
///
/// The guard owns only the records and index entries it published. Dropping or
/// rolling it back removes those entries only while their bytes are unchanged,
/// so a concurrent edit is never overwritten.
#[derive(Debug)]
pub(crate) struct LegacySessionImport {
    owned_records: Vec<(PathBuf, Vec<u8>)>,
    owned_meta: Vec<SessionMeta>,
    committed: bool,
}

impl LegacySessionImport {
    pub(crate) fn commit(mut self) {
        self.committed = true;
    }

    pub(crate) fn rollback(mut self) -> anyhow::Result<()> {
        self.rollback_inner()
    }

    fn rollback_inner(&mut self) -> anyhow::Result<()> {
        if self.committed {
            return Ok(());
        }
        let _startup = STARTUP_GATE.lock();
        let _guard = SESSION_WRITE_LOCK
            .lock()
            .map_err(|_| anyhow::anyhow!("session store lock poisoned"))?;
        self.rollback_inner_locked()
    }

    fn rollback_inner_locked(&mut self) -> anyhow::Result<()> {
        if self.committed {
            return Ok(());
        }
        let mut first_error = None;
        let mut removable_ids = BTreeSet::new();
        for (path, bytes) in self.owned_records.iter().rev() {
            match fs::read(path) {
                Ok(current) if current.as_slice() == bytes.as_slice() => {
                    let removed = match fs::remove_file(path) {
                        Ok(()) => true,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(anyhow::Error::from(error));
                            }
                            false
                        }
                    };
                    if removed {
                        if let Some(id) = path.file_stem().and_then(|value| value.to_str()) {
                            removable_ids.insert(id.to_string());
                        }
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) if first_error.is_none() => {
                    first_error = Some(anyhow::Error::from(error));
                }
                Err(_) => {}
            }
        }

        let store_dir = self
            .owned_records
            .first()
            .and_then(|(path, _)| path.parent().map(Path::to_path_buf));
        if let Some(store_dir) = store_dir {
            let index_path = store_dir.join(INDEX_FILE);
            match read_strict_index_from(&index_path) {
                Ok(mut index) => {
                    let before = index.sessions.len();
                    index.sessions.retain(|meta| {
                        !removable_ids.contains(&meta.id) || !self.owned_meta.contains(meta)
                    });
                    if index.sessions.len() != before {
                        sort_sessions(&mut index.sessions);
                        if let Err(error) = write_index_at(&index_path, &index) {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) if first_error.is_none() => {
                    first_error = Some(error.into());
                }
                Err(_) => {}
            }
        }
        self.committed = true;
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for LegacySessionImport {
    fn drop(&mut self) {
        let _ = self.rollback_inner();
    }
}

fn abort_import(
    owned_records: Vec<(PathBuf, Vec<u8>)>,
    owned_meta: Vec<SessionMeta>,
    error: anyhow::Error,
) -> anyhow::Error {
    let mut rollback = LegacySessionImport {
        owned_records,
        owned_meta,
        committed: false,
    };
    match rollback.rollback_inner_locked() {
        Ok(()) => error,
        Err(rollback_error) => anyhow::anyhow!("{error}; rollback failed: {rollback_error}"),
    }
}

fn empty_session_import() -> LegacySessionImport {
    LegacySessionImport {
        owned_records: Vec::new(),
        owned_meta: Vec::new(),
        committed: true,
    }
}

/// Reads/writes named session records under `%appdata%\eud-agent\sessions\`.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dirs: DataDirs,
    sessions_dir: PathBuf,
}

impl SessionStore {
    /// Construct the store and perform the one-time v3 clean cutover.
    ///
    /// Existing names and panel conversation logs survive. Codex threads, context
    /// snapshots, pending review ids, unaccepted journals, session workspaces, and
    /// interrupted harness jobs are reset so the post-acceptance harness state
    /// machine never inherits ambiguous legacy ownership.
    pub fn new(dirs: &DataDirs) -> Self {
        let store = Self {
            dirs: dirs.clone(),
            sessions_dir: dirs.sessions_dir(),
        };
        if let Err(error) = store.migrate_legacy_sessions() {
            eprintln!("eud-agent: legacy session migration failed: {error}");
        }
        store
    }
    /// Prepare legacy E3S session history before native project activation.
    ///
    /// Legacy EPS rows are keyed by the quoted full E3S path. Legacy Map rows
    /// use the historical SHA-256 of that same normalized full path. No
    /// basename or guessed directory is considered. Unavailable matching rows
    /// are reported in `issues` and do not prevent healthy rows from importing.
    /// The returned guard owns only the fresh native rows until `commit`.
    pub(crate) fn import_legacy_harness(
        dirs: &DataDirs,
        source_e3s: &Path,
        source_project: &str,
        target: &crate::native_project::NativeProject,
        issues: &mut Vec<crate::harness_import::HarnessImportIssue>,
    ) -> anyhow::Result<LegacySessionImport> {
        validate_source_e3s(source_e3s)?;
        let store = Self {
            dirs: dirs.clone(),
            sessions_dir: dirs.sessions_dir(),
        };
        let _guard = store.lock()?;
        if let Err(error) = ensure_session_directory(&store.sessions_dir) {
            issues.push(crate::harness_import::HarnessImportIssue::new(
                "sessions",
                store.sessions_dir.to_string_lossy().into_owned(),
                format!("session store is unavailable: {error}"),
            ));
            return Ok(empty_session_import());
        }

        let index_path = store.sessions_dir.join(INDEX_FILE);
        let mut index = match read_strict_index_from(&index_path) {
            Ok(index) => index,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => SessionIndex::default(),
            Err(error) => {
                issues.push(crate::harness_import::HarnessImportIssue::new(
                    "sessions",
                    index_path.to_string_lossy().into_owned(),
                    format!("session index is unavailable: {error}"),
                ));
                return Ok(empty_session_import());
            }
        };
        if let Err(error) = validate_index_entries(&index) {
            issues.push(crate::harness_import::HarnessImportIssue::new(
                "sessions",
                index_path.to_string_lossy().into_owned(),
                format!("session index is unsafe to merge: {error}"),
            ));
            return Ok(empty_session_import());
        }

        let source_key = legacy_path_key(source_project).ok_or_else(|| {
            anyhow::anyhow!("legacy E3S source project must be an absolute full path")
        })?;
        let legacy_map_id = legacy_map_project_id(source_project);
        let target_eps = target.manifest().name.clone();
        let target_map = crate::project_id::ProjectId::of(target).into_string();

        let eps_occupied = index
            .sessions
            .iter()
            .any(|meta| meta.kind == SessionKind::Eps && meta.project == target_eps);
        let map_occupied = index
            .sessions
            .iter()
            .any(|meta| meta.kind == SessionKind::Map && meta.project == target_map);

        let mut matches = Vec::new();
        for meta in &index.sessions {
            let is_match = match meta.kind {
                SessionKind::Eps => {
                    legacy_path_key(&meta.project).is_some_and(|key| key == source_key)
                }
                SessionKind::Map => legacy_map_id.as_ref().is_some_and(|id| id == &meta.project),
            };
            if !is_match {
                continue;
            }
            let record_path = store.record_path(&meta.id);
            if (meta.kind == SessionKind::Eps && eps_occupied)
                || (meta.kind == SessionKind::Map && map_occupied)
            {
                issues.push(crate::harness_import::HarnessImportIssue::new(
                    "sessions",
                    record_path.to_string_lossy(),
                    crate::tr!("session.import.conflict"),
                ));
                continue;
            }
            if let Err(error) = validate_session_id(&meta.id) {
                issues.push(crate::harness_import::HarnessImportIssue::new(
                    "sessions",
                    record_path.to_string_lossy().into_owned(),
                    format!("matching session record has an unsafe id: {error}"),
                ));
                continue;
            }
            let record = match store.load_unlocked_strict(&meta.id) {
                Ok(record) => record,
                Err(error) => {
                    issues.push(crate::harness_import::HarnessImportIssue::new(
                        "sessions",
                        record_path.to_string_lossy().into_owned(),
                        format!("matching session record is unavailable: {error}"),
                    ));
                    continue;
                }
            };
            if let Err(error) = validate_index_record(meta, &record) {
                issues.push(crate::harness_import::HarnessImportIssue::new(
                    "sessions",
                    record_path.to_string_lossy().into_owned(),
                    format!("matching session record metadata is unsafe: {error}"),
                ));
                continue;
            }
            matches.push(record);
        }
        if matches.is_empty() {
            if legacy_map_id.is_none() {
                eprintln!(
                    "eud-agent: legacy map history was not imported; source project identity is not linkable"
                );
            }
            return Ok(empty_session_import());
        }

        let mut owned_records = Vec::with_capacity(matches.len());
        let mut owned_meta = Vec::with_capacity(matches.len());
        let mut used_ids = index
            .sessions
            .iter()
            .map(|meta| meta.id.clone())
            .collect::<BTreeSet<_>>();
        for mut source in matches {
            let meta_source_id = source.meta.id.clone();
            let id = loop {
                let id = new_session_id();
                validate_session_id(&id)?;
                if used_ids.insert(id.clone()) && !path_exists_any(&store.record_path(&id)) {
                    break id;
                }
            };
            let kind = source.meta.kind;
            source.meta.id = id;
            source.meta.project = if kind == SessionKind::Eps {
                target_eps.clone()
            } else {
                target_map.clone()
            };
            // The copy belongs to the imported project by id; its workspace
            // ID is taken when that project is first opened.
            source.meta.project_id = Some(target_map.clone());
            source.meta.workspace_id = None;
            source.provider_binding.conversation =
                crate::provider::ProviderConversationState::empty(source.provider_binding.provider);
            source.pending_request_ids.clear();
            source.context_usage = None;
            source.context_state = Default::default();
            source.task_state = Default::default();
            source.autonomous_run = None;
            source.meta.provider = source.provider_binding.provider;
            source.meta.model = source.provider_binding.model.clone();
            let bytes = match serde_json::to_vec_pretty(&source) {
                Ok(bytes) => bytes,
                Err(error) => {
                    return Err(abort_import(owned_records, owned_meta, error.into()));
                }
            };
            let path = store.record_path(&source.meta.id);
            let mut file = match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) => {
                    issues.push(crate::harness_import::HarnessImportIssue::new(
                        "sessions",
                        store.record_path(&meta_source_id).to_string_lossy(),
                        crate::tr!("session.import.copy_failed", error = error),
                    ));
                    continue;
                }
            };
            // New IDs are invisible to consumers until the index is published.
            // Exclusive creation prevents replacing a concurrently created record.
            use std::io::Write;
            if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
                drop(file);
                if let Err(cleanup) = fs::remove_file(&path) {
                    return Err(abort_import(
                        owned_records,
                        owned_meta,
                        anyhow::anyhow!("{error}; incomplete session cleanup failed: {cleanup}"),
                    ));
                }
                issues.push(crate::harness_import::HarnessImportIssue::new(
                    "sessions",
                    store.record_path(&meta_source_id).to_string_lossy(),
                    crate::tr!("session.import.save_failed", error = error),
                ));
                continue;
            }
            owned_records.push((path, bytes));
            owned_meta.push(source.meta.clone());
            index.sessions.push(source.meta);
        }
        if owned_records.is_empty() {
            return Ok(empty_session_import());
        }
        index.schema_version = SCHEMA_VERSION;
        sort_sessions(&mut index.sessions);
        if let Err(error) = write_index_at(&index_path, &index) {
            let mut rollback = LegacySessionImport {
                owned_records,
                owned_meta,
                committed: false,
            };
            return match rollback.rollback_inner_locked() {
                Ok(()) => {
                    issues.push(crate::harness_import::HarnessImportIssue::new(
                        "sessions",
                        index_path.to_string_lossy().into_owned(),
                        format!("session index publication failed: {error}"),
                    ));
                    Ok(empty_session_import())
                }
                Err(rollback_error) => Err(anyhow::anyhow!(
                    "{error}; rollback failed: {rollback_error}"
                )),
            };
        }
        Ok(LegacySessionImport {
            owned_records,
            owned_meta,
            committed: false,
        })
    }

    /// The session list, sorted by the latest user conversation. A missing or
    /// corrupt `index.json` yields `[]` (never crash startup).
    pub fn list(&self) -> anyhow::Result<Vec<SessionMeta>> {
        let _guard = self.lock()?;
        let mut sessions = self.read_index().sessions;
        sort_sessions(&mut sessions);
        Ok(sessions)
    }
    pub fn list_kind(&self, kind: SessionKind) -> anyhow::Result<Vec<SessionMeta>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|session| session.kind == kind)
            .collect())
    }

    /// Load one full record by id. A corrupt/missing record is a graceful `Err`.
    pub fn load(&self, id: &str) -> anyhow::Result<SessionRecord> {
        let _guard = self.lock()?;
        self.load_unlocked(id)
    }

    /// Write the `<id>.json` record and rewrite the latest-conversation-first
    /// `index.json`. Both via [`write_atomic_bytes`] (temp + rename, UTF-8 no BOM).
    ///
    /// Each write is individually atomic but the pair is not transactional: if the
    /// index rewrite fails after the record write succeeds, the record exists but is
    /// not listed (an invisible orphan). The shared store lock serializes the engine
    /// and panel-side session commands; the next successful save self-heals the index.
    pub fn save(&self, rec: &SessionRecord) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        self.save_unlocked(rec)
    }

    /// Append or replace one team task on its EPS session (matched by id).
    pub fn upsert_team_task(&self, id: &str, task: crate::team::TeamTask) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        if record.meta.kind != SessionKind::Eps {
            anyhow::bail!("team tasks belong to EPS sessions only");
        }
        match record
            .team_tasks
            .iter_mut()
            .find(|existing| existing.id == task.id)
        {
            Some(existing) => *existing = task,
            None => record.team_tasks.push(task),
        }
        self.save_unlocked(&record)
    }

    /// Update one team task in place and return the new record. `update`
    /// returns whether it changed anything; an unchanged task is not rewritten.
    pub fn update_team_task(
        &self,
        id: &str,
        task_id: &str,
        update: impl FnOnce(&mut crate::team::TeamTask) -> bool,
    ) -> anyhow::Result<Option<crate::team::TeamTask>> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let Some(task) = record
            .team_tasks
            .iter_mut()
            .find(|existing| existing.id == task_id)
        else {
            return Ok(None);
        };
        if !update(task) {
            return Ok(Some(task.clone()));
        }
        task.updated_at = now_unix_millis();
        let updated = task.clone();
        self.save_unlocked(&record)?;
        Ok(Some(updated))
    }

    /// Append a new worker to its parent EPS session unless the parent already
    /// has `max_active` queued or running workers. The count and the insert
    /// happen under one store lock, so parallel `worker_start` calls can never
    /// exceed the limit. `Ok(Err(active))` is a refusal at the limit.
    pub fn add_worker(
        &self,
        parent: &str,
        worker: crate::worker::WorkerRecord,
        max_active: usize,
    ) -> anyhow::Result<Result<(), usize>> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(parent)?;
        if record.meta.kind != SessionKind::Eps {
            anyhow::bail!("workers belong to EPS sessions only");
        }
        let active = record
            .workers
            .iter()
            .filter(|existing| existing.status.is_active())
            .count();
        if active >= max_active {
            return Ok(Err(active));
        }
        record.workers.push(worker);
        self.save_unlocked(&record)?;
        Ok(Ok(()))
    }

    /// Update one worker in place and return it. `update` returns whether it
    /// changed anything; an unchanged worker is not rewritten.
    pub fn update_worker(
        &self,
        parent: &str,
        worker_id: &str,
        update: impl FnOnce(&mut crate::worker::WorkerRecord) -> bool,
    ) -> anyhow::Result<Option<crate::worker::WorkerRecord>> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(parent)?;
        let Some(worker) = record
            .workers
            .iter_mut()
            .find(|existing| existing.id == worker_id)
        else {
            return Ok(None);
        };
        if !update(worker) {
            return Ok(Some(worker.clone()));
        }
        worker.updated_at = now_unix_millis();
        let updated = worker.clone();
        self.save_unlocked(&record)?;
        Ok(Some(updated))
    }

    /// Mark the finished workers `ids` of `parent` reported: a parent turn
    /// that showed their settlement in `[workers]` succeeded.
    pub fn mark_workers_reported(&self, parent: &str, ids: &[String]) -> anyhow::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(parent)?;
        let mut changed = false;
        for worker in &mut record.workers {
            if ids.contains(&worker.id) && !worker.status.is_active() && !worker.reported {
                worker.reported = true;
                changed = true;
            }
        }
        if changed {
            self.save_unlocked(&record)?;
        }
        Ok(())
    }

    /// Mark every queued or running worker of `parent` cancelled and return
    /// them as they were before (their status says which had a running turn
    /// to stop). Used when the parent's turn is cancelled.
    pub fn cancel_active_workers(
        &self,
        parent: &str,
    ) -> anyhow::Result<Vec<crate::worker::WorkerRecord>> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(parent)?;
        let now = now_unix_millis();
        let mut cancelled = Vec::new();
        for worker in &mut record.workers {
            if worker.status.is_active() {
                cancelled.push(worker.clone());
                worker.status = crate::worker::WorkerStatus::Cancelled;
                worker.updated_at = now;
            }
        }
        if !cancelled.is_empty() {
            self.save_unlocked(&record)?;
        }
        Ok(cancelled)
    }

    /// Startup mapping for workers: a queued or running worker's turn died
    /// with the process, so it is `interrupted`. Its uncommitted edits become
    /// the next turn's external-edit commit. Returns how many changed.
    pub fn recover_interrupted_workers(&self) -> anyhow::Result<usize> {
        let _startup = STARTUP_GATE.lock();
        self.recover_workers(&self.recovery_plan().workers)
    }

    pub(crate) fn recover_workers(&self, ids: &[String]) -> anyhow::Result<usize> {
        let _guard = self.lock()?;
        let now = now_unix_millis();
        let mut changed = 0;
        for id in ids {
            let mut record = self.load_unlocked(id)?;
            let mut dirty = false;
            for worker in &mut record.workers {
                if worker.status.is_active() {
                    worker.status = crate::worker::WorkerStatus::Interrupted;
                    worker.updated_at = now;
                    dirty = true;
                    changed += 1;
                }
            }
            if dirty {
                self.save_unlocked(&record)?;
            }
        }
        Ok(changed)
    }

    /// Every EPS session task that targets `map_session_id`, with its owning
    /// session id. Used by the Map window's Apply/discard/undo hooks.
    pub fn team_tasks_for_map_session(
        &self,
        map_session_id: &str,
    ) -> anyhow::Result<Vec<(String, crate::team::TeamTask)>> {
        let _guard = self.lock()?;
        let mut found = Vec::new();
        for meta in self.read_index().sessions {
            if meta.kind != SessionKind::Eps {
                continue;
            }
            let record = self.load_unlocked(&meta.id)?;
            for task in record.team_tasks {
                if task.map_session_id == map_session_id {
                    found.push((meta.id.clone(), task));
                }
            }
        }
        Ok(found)
    }

    /// The newest team Map session owned by EPS session `parent`, if one exists.
    pub fn team_session_of(&self, parent: &str) -> anyhow::Result<Option<SessionMeta>> {
        Ok(self.team_sessions_of(parent)?.into_iter().next())
    }

    /// Every team Map session owned by EPS session `parent`, newest first.
    /// A map task runs in a fresh team session unless it revises an earlier
    /// task; a fresh task retires the earlier sessions except one whose apply
    /// the Map window can still undo.
    pub fn team_sessions_of(&self, parent: &str) -> anyhow::Result<Vec<SessionMeta>> {
        let mut sessions = self
            .read_index()
            .sessions
            .into_iter()
            .filter(|meta| {
                meta.kind == SessionKind::Map && meta.team_parent.as_deref() == Some(parent)
            })
            .collect::<Vec<_>>();
        sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(sessions)
    }

    /// Startup mapping for team tasks: a running Map request died with the
    /// process, so it is `interrupted`; a ready candidate stays only when
    /// `candidate_valid` confirms the Map session still holds that revision.
    /// Returns every task that changed and, separately, the interrupted ones
    /// so the caller can reset their team Map sessions.
    ///
    /// The store lock is held for the whole pass, so the task's Map session
    /// record is loaded here and handed to `candidate_valid`; the callback
    /// must not read the store itself (the lock is not re-entrant). A task
    /// whose Map session no longer loads is discarded without a callback.
    pub fn recover_interrupted_team_tasks(
        &self,
        candidate_valid: impl Fn(&crate::team::TeamTask, &SessionRecord) -> bool,
    ) -> anyhow::Result<TeamTaskRecovery> {
        let _startup = STARTUP_GATE.lock();
        self.recover_team_records(&self.recovery_plan().teams, candidate_valid)
    }

    pub(crate) fn recover_team_records(
        &self,
        ids: &[String],
        candidate_valid: impl Fn(&crate::team::TeamTask, &SessionRecord) -> bool,
    ) -> anyhow::Result<TeamTaskRecovery> {
        use crate::team::TeamTaskStatus;
        let _guard = self.lock()?;
        let now = now_unix_millis();
        let mut recovery = TeamTaskRecovery::default();
        for id in ids {
            let mut record = self.load_unlocked(id)?;
            let mut changed = false;
            for task in &mut record.team_tasks {
                let next = match task.status {
                    TeamTaskStatus::Queued | TeamTaskStatus::Running => {
                        Some(TeamTaskStatus::Interrupted)
                    }
                    TeamTaskStatus::CandidateReady => {
                        let valid = self
                            .load_unlocked(&task.map_session_id)
                            .is_ok_and(|map_session| candidate_valid(task, &map_session));
                        (!valid).then_some(TeamTaskStatus::Discarded)
                    }
                    _ => None,
                };
                if let Some(next) = next {
                    task.status = next;
                    task.updated_at = now;
                    changed = true;
                    recovery.changed += 1;
                    if task.status == TeamTaskStatus::Interrupted {
                        recovery.interrupted.push(task.clone());
                    }
                }
            }
            if changed {
                self.save_unlocked(&record)?;
            }
        }
        Ok(recovery)
    }

    /// Forget a session's persisted provider conversation so its next turn
    /// starts a fresh native thread; the panel log, candidate, and task state
    /// are untouched. Startup uses it for a team Map session whose request
    /// died with the process, mirroring the window's "대화 초기화".
    pub fn reset_provider_conversation(&self, id: &str) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let provider = record.provider_binding.provider;
        record.provider_binding.conversation =
            crate::provider::ProviderConversationState::empty(provider);
        self.save_unlocked(&record)
    }

    /// Atomically replace only the durable autonomous lifecycle projection.
    pub fn set_autonomous_run(
        &self,
        id: &str,
        run: Option<crate::autonomous::AutonomousRunState>,
    ) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        record.autonomous_run = run;
        self.save_unlocked(&record)
    }

    pub fn update_autonomous_status(
        &self,
        id: &str,
        status: crate::autonomous::AutonomousRunStatus,
        pause_reason: Option<crate::autonomous::AutonomousPauseReason>,
        blocker: Option<String>,
    ) -> anyhow::Result<Option<crate::autonomous::AutonomousRunState>> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let Some(run) = record.autonomous_run.as_mut() else {
            return Ok(None);
        };
        let now = now_unix_millis();
        if matches!(
            status,
            crate::autonomous::AutonomousRunStatus::Running
                | crate::autonomous::AutonomousRunStatus::Pausing
        ) {
            run.active_started_at.get_or_insert(now);
        } else if let Some(active_started_at) = run.active_started_at.take() {
            run.progress.elapsed_active_millis = run
                .progress
                .elapsed_active_millis
                .saturating_add(now.saturating_sub(active_started_at));
        }
        run.status = status;
        run.pause_reason = pause_reason;
        run.blocker = blocker;
        run.updated_at = now;
        let run = run.clone();
        self.save_unlocked(&record)?;
        Ok(Some(run))
    }

    /// Persist an autonomous checkpoint and its provider continuation atomically.
    pub fn set_autonomous_checkpoint(
        &self,
        id: &str,
        conversation: crate::provider::ProviderConversationState,
        run: crate::autonomous::AutonomousRunState,
    ) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        if conversation.provider() != record.provider_binding.provider {
            anyhow::bail!("autonomous checkpoint provider does not match the session binding");
        }
        record.provider_binding.conversation = conversation;
        record.autonomous_run = Some(run);
        self.save_unlocked(&record)
    }
    /// Convert interrupted active work into an explicit restart pause.
    ///
    /// This is called once by application startup, never by ordinary store construction.
    pub fn recover_interrupted_autonomous_runs(&self) -> anyhow::Result<usize> {
        let _startup = STARTUP_GATE.lock();
        self.recover_autonomous(&self.recovery_plan().autonomous)
    }

    pub(crate) fn recover_autonomous(&self, ids: &[String]) -> anyhow::Result<usize> {
        let _guard = self.lock()?;
        let mut recovered = 0_usize;
        for id in ids {
            let mut record = self.load_unlocked(id)?;
            let Some(run) = record.autonomous_run.as_mut() else {
                continue;
            };
            if matches!(
                run.status,
                crate::autonomous::AutonomousRunStatus::Running
                    | crate::autonomous::AutonomousRunStatus::Pausing
                    | crate::autonomous::AutonomousRunStatus::WaitingInput
            ) {
                let now = now_unix_millis();
                if let Some(active_started_at) = run.active_started_at.take() {
                    run.progress.elapsed_active_millis = run
                        .progress
                        .elapsed_active_millis
                        .saturating_add(now.saturating_sub(active_started_at));
                }
                run.status = crate::autonomous::AutonomousRunStatus::PausedAfterRestart;
                run.pause_reason = Some(crate::autonomous::AutonomousPauseReason::Restart);
                run.updated_at = now;
                if run.blocker.is_none() {
                    run.blocker = Some(crate::tr!("engine.autonomous.restart_blocker").to_string());
                }
                self.save_unlocked(&record)?;
                recovered = recovered.saturating_add(1);
            }
        }
        Ok(recovered)
    }

    /// Delete the record file and remove it from the index. A missing record file is
    /// tolerated (the index entry is still dropped).
    pub fn delete(&self, id: &str) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let path = self.record_path(id);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let mut index = self.read_index();
        index.sessions.retain(|meta| meta.id != id);
        self.write_index(&index)
    }

    /// Rename a session without changing its conversation recency.
    pub fn rename(&self, id: &str, name: &str) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        record.meta.name = name.to_string();
        self.save_unlocked(&record)
    }

    /// Replace one session's opaque panel log without changing its conversation
    /// recency. Multi-session tabs autosave independently while another turn runs.
    /// A session deleted underneath a window (a retired team session the Map
    /// window still shows) drops its late log instead of failing the window's
    /// switch away from it; a log write never resurrects a deleted session.
    pub fn update_panel_log(&self, id: &str, panel_log: serde_json::Value) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        if !self.record_path(id).exists()
            && !self.read_index().sessions.iter().any(|meta| meta.id == id)
        {
            return Ok(());
        }
        let mut record = self.load_unlocked(id)?;
        record.panel_log = panel_log;
        self.save_unlocked(&record)
    }

    /// Mark a newly submitted user conversation and return its Unix-millisecond
    /// timestamp. The timestamp advances past every indexed session so the touched
    /// row sorts first even when multiple submissions share one wall-clock tick.
    pub fn touch_conversation(&self, id: &str) -> anyhow::Result<u64> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let indexed_next = self
            .read_index()
            .sessions
            .iter()
            .map(|meta| meta.last_conversation_at)
            .max()
            .unwrap_or_default()
            .saturating_add(1);
        let timestamp = now_unix_millis().max(indexed_next);
        record.meta.last_conversation_at = timestamp;
        self.save_unlocked(&record)?;
        Ok(timestamp)
    }

    /// Persist the latest provider context snapshot without changing the panel log.
    pub fn update_context_usage(
        &self,
        id: &str,
        mut context_usage: crate::ipc::ContextUsage,
    ) -> anyhow::Result<crate::ipc::ContextUsage> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        // Claude launches a new CLI process per turn. Its result.usage
        // covers that invocation, while Codex already reports thread totals.
        if record.provider_binding.provider == crate::provider::ProviderId::ClaudeCode {
            if let Some(previous) = &record.context_usage {
                Self::add_tokens(&mut context_usage.total, &previous.total);
            }
        }
        record.context_usage = Some(context_usage.clone());
        self.save_unlocked(&record)?;
        Ok(context_usage)
    }
    /// Fold a `delegate_read` child's provider usage into the session's
    /// cumulative `total` without touching `last`, which stays the parent's own
    /// latest context. Returns the persisted usage so the panel can be told.
    pub fn add_delegated_context_usage(
        &self,
        id: &str,
        child: &crate::ipc::ContextUsage,
    ) -> anyhow::Result<crate::ipc::ContextUsage> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let mut usage = record
            .context_usage
            .take()
            .unwrap_or_else(|| crate::ipc::ContextUsage {
                last: crate::ipc::TokenUsageBreakdown::default(),
                total: crate::ipc::TokenUsageBreakdown::default(),
                model_context_window: child.model_context_window,
            });
        Self::add_tokens(&mut usage.total, &child.total);
        record.context_usage = Some(usage.clone());
        self.save_unlocked(&record)?;
        Ok(usage)
    }

    fn add_tokens(
        total: &mut crate::ipc::TokenUsageBreakdown,
        add: &crate::ipc::TokenUsageBreakdown,
    ) {
        total.input_tokens = total.input_tokens.saturating_add(add.input_tokens);
        total.cached_input_tokens = total
            .cached_input_tokens
            .saturating_add(add.cached_input_tokens);
        total.cache_write_input_tokens = total
            .cache_write_input_tokens
            .saturating_add(add.cache_write_input_tokens);
        total.output_tokens = total.output_tokens.saturating_add(add.output_tokens);
        total.reasoning_output_tokens = total
            .reasoning_output_tokens
            .saturating_add(add.reasoning_output_tokens);
        total.total_tokens = total.total_tokens.saturating_add(add.total_tokens);
    }
    /// Atomically persist provider conversation state and pending review ownership.
    pub fn update_runtime_state(
        &self,
        id: &str,
        conversation: crate::provider::ProviderConversationState,
        pending_request_ids: Vec<String>,
    ) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        if conversation.provider() != record.provider_binding.provider {
            anyhow::bail!("provider conversation does not match immutable session binding");
        }
        record.provider_binding.conversation = conversation;
        record.pending_request_ids = pending_request_ids;
        self.save_unlocked(&record)
    }
    pub fn update_model_settings(
        &self,
        id: &str,
        provider: crate::provider::ProviderId,
        model: String,
        reasoning: Option<crate::provider::ReasoningSelection>,
        base_url: Option<String>,
    ) -> anyhow::Result<SessionRecord> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        if provider != record.provider_binding.provider {
            if !record.pending_request_ids.is_empty()
                || record
                    .autonomous_run
                    .as_ref()
                    .is_some_and(|run| !run.status.is_terminal())
            {
                anyhow::bail!("provider_busy");
            }
            // Preserve the durable transcript and task state, never a foreign continuation.
            record.provider_binding = crate::provider::ProviderBinding::new_with_base_url(
                provider, model, reasoning, base_url,
            )
            .map_err(anyhow::Error::msg)?;
            record.meta.provider = provider;
            record.context_usage = None;
            record.context_state = crate::context_state::SessionContextState {
                instruction_epoch: record.context_state.instruction_epoch.saturating_add(1),
                delivered: crate::context_state::ModelContextCursor {
                    provider,
                    ..Default::default()
                },
                ..Default::default()
            };
        } else {
            record.provider_binding.model = model;
            record.provider_binding.reasoning = reasoning;
        }
        record.meta.model = record.provider_binding.model.clone();
        record
            .provider_binding
            .validate()
            .map_err(anyhow::Error::msg)?;
        self.save_unlocked(&record)?;
        Ok(record)
    }

    pub fn drop_pending_request(&self, id: &str, request_id: &str) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        record
            .pending_request_ids
            .retain(|pending| pending != request_id);
        self.save_unlocked(&record)
    }

    /// Initialize defaulted context fields without resetting a resumable conversation.
    pub fn initialize_context_state(
        &self,
        id: &str,
        static_baseline: &str,
        wiki: Option<&str>,
    ) -> anyhow::Result<crate::context_state::SessionContextState> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let before = record.context_state.clone();
        if record.context_state.static_prompt_fingerprint.is_empty() {
            if let Some(key) = record.provider_binding.conversation.conversation_key() {
                record.context_state.adopt_legacy_thread(
                    static_baseline,
                    key,
                    wiki,
                    record.task_state.projection.revision,
                );
            } else {
                record.context_state.initialize_baseline(static_baseline);
            }
        }
        if record.context_state != before {
            self.save_unlocked(&record)?;
        }
        Ok(record.context_state)
    }

    /// Start a new instruction epoch and optionally clear the provider conversation.
    pub fn reset_context_epoch(
        &self,
        id: &str,
        static_baseline: &str,
        clear_conversation: bool,
    ) -> anyhow::Result<u64> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let epoch = record
            .context_state
            .reset_epoch(static_baseline, record.provider_binding.provider);
        if clear_conversation {
            record.provider_binding.conversation =
                crate::provider::ProviderConversationState::empty(record.provider_binding.provider);
            record.context_usage = None;
        }
        self.save_unlocked(&record)?;
        Ok(epoch)
    }

    /// Commit a successful model delivery iff the prepared epoch is still current.
    pub fn commit_context_delivery(
        &self,
        id: &str,
        expected_epoch: u64,
        cursor: crate::context_state::ModelContextCursor,
    ) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        if record.context_state.instruction_epoch != expected_epoch {
            anyhow::bail!("instruction epoch changed before delivery commit");
        }
        if cursor.epoch != expected_epoch {
            anyhow::bail!("delivery cursor epoch does not match expected epoch");
        }
        record.context_state.delivered = cursor;
        self.save_unlocked(&record)
    }

    /// Append one event against the exact current branch leaf.
    pub fn append_task_event(
        &self,
        id: &str,
        expected_leaf: Option<&str>,
        event: crate::task_state::TaskStateEvent,
    ) -> anyhow::Result<crate::task_state::SessionTaskState> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        record
            .task_state
            .append_event(expected_leaf, event)
            .map_err(anyhow::Error::msg)?;
        let state = record.task_state.clone();
        self.save_unlocked(&record)?;
        Ok(state)
    }

    pub(crate) fn append_compiler_event(
        &self,
        id: &str,
        base: &crate::provider_runtime::JobBase,
        event: crate::task_state::TaskStateEvent,
    ) -> anyhow::Result<bool> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let state = &mut record.task_state;
        if record.meta.id != id
            || record.context_state.instruction_epoch != base.instruction_epoch
            || state.leaf_id != base.branch
            || state.projection.revision != base.revision
            || !state.projection.last_turn.as_ref().is_some_and(|turn| {
                Some(&turn.request_id) == event.request_id.as_ref()
                    && Some(&turn.client_turn_id) == event.client_turn_id.as_ref()
            })
        {
            return Ok(false);
        }
        state
            .append_event(base.branch.as_deref(), event)
            .map_err(anyhow::Error::msg)?;
        self.save_unlocked(&record)?;
        Ok(true)
    }

    pub fn set_task_skill_selection(
        &self,
        id: &str,
        client_turn_id: &str,
        skill: &str,
        enabled: bool,
    ) -> anyhow::Result<crate::task_state::SessionTaskState> {
        self.set_task_skill_selections(id, client_turn_id, [(skill, enabled)])
    }

    /// Records every selection of one client turn or none: a conflict on any
    /// skill leaves the saved session unchanged.
    pub fn set_task_skill_selections<'a>(
        &self,
        id: &str,
        client_turn_id: &str,
        selections: impl IntoIterator<Item = (&'a str, bool)>,
    ) -> anyhow::Result<crate::task_state::SessionTaskState> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let mut changed = false;
        for (skill, enabled) in selections {
            changed |= record
                .task_state
                .set_skill_selection(client_turn_id, skill, enabled)
                .map_err(anyhow::Error::msg)?;
        }
        let state = record.task_state.clone();
        if changed {
            self.save_unlocked(&record)?;
        }
        Ok(state)
    }

    pub fn replace_task_workflow_progress(
        &self,
        id: &str,
        update: crate::task_state::WorkflowProgressUpdate,
    ) -> anyhow::Result<crate::task_state::SessionTaskState> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        record
            .task_state
            .replace_workflow_progress(update)
            .map_err(anyhow::Error::msg)?;
        let state = record.task_state.clone();
        self.save_unlocked(&record)?;
        Ok(state)
    }

    pub fn replace_task_workflow_progress_batch(
        &self,
        id: &str,
        updates: Vec<crate::task_state::WorkflowProgressUpdate>,
    ) -> anyhow::Result<crate::task_state::SessionTaskState> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        for update in updates {
            record
                .task_state
                .replace_workflow_progress(update)
                .map_err(anyhow::Error::msg)?;
        }
        let state = record.task_state.clone();
        self.save_unlocked(&record)?;
        Ok(state)
    }

    /// Atomically rewind the panel log, task branch, and instruction delivery.
    pub fn move_task_leaf_for_rewind(
        &self,
        id: &str,
        panel_log: serde_json::Value,
    ) -> anyhow::Result<Option<String>> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let last_you = last_you_entry(&panel_log);
        let client_turn_id = last_you
            .and_then(|entry| uuid_field(entry, "clientTurnId"))
            .or_else(|| {
                let request_id = last_you.and_then(|entry| entry.get("requestId")?.as_str())?;
                record.task_state.client_turn_for_request(request_id)
            });
        record
            .task_state
            .move_leaf_to_client_turn(client_turn_id.as_deref())
            .map_err(anyhow::Error::msg)?;
        record.provider_binding.conversation =
            crate::provider::ProviderConversationState::empty(record.provider_binding.provider);
        record.pending_request_ids.clear();
        record.context_usage = None;
        record.panel_log = panel_log;
        record.context_state.instruction_epoch = record
            .context_state
            .instruction_epoch
            .max(1)
            .saturating_add(1);
        record.context_state.delivered = crate::context_state::ModelContextCursor::default();
        self.save_unlocked(&record)?;
        Ok(client_turn_id)
    }

    /// Reset delivery after compaction and retain an auditable branch boundary.
    pub fn record_compaction_boundary(
        &self,
        id: &str,
        static_baseline: &str,
    ) -> anyhow::Result<u64> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let epoch = record
            .context_state
            .reset_epoch(static_baseline, record.provider_binding.provider);
        let expected_leaf = record.task_state.leaf_id.clone();
        record
            .task_state
            .append_event(
                expected_leaf.as_deref(),
                crate::task_state::TaskStateEvent::new(
                    None,
                    None,
                    crate::task_state::TaskStateEventKind::CompactionBoundary {
                        instruction_epoch: epoch,
                    },
                ),
            )
            .map_err(anyhow::Error::msg)?;
        self.save_unlocked(&record)?;
        Ok(epoch)
    }

    /// Persist promotion audit independently; mutate the current projection only
    /// when the source event remains on the active branch.
    pub fn record_task_promotion(
        &self,
        id: &str,
        audit: crate::task_state::TaskStatePromotionAudit,
    ) -> anyhow::Result<bool> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        let attached = record
            .task_state
            .is_current_ancestor(&audit.source_event_id);
        record.task_state.promotion_audits.push(audit.clone());
        if attached {
            let expected_leaf = record.task_state.leaf_id.clone();
            let kind = if audit.accepted {
                crate::task_state::TaskStateEventKind::PromotionAccepted {
                    harness_job_id: audit.harness_job_id.clone(),
                    fact_ids: audit.fact_ids.clone(),
                    document_refs: audit.document_refs.clone(),
                    memory_refs: audit.memory_refs.clone(),
                }
            } else {
                crate::task_state::TaskStateEventKind::PromotionRejected {
                    harness_job_id: audit.harness_job_id.clone(),
                }
            };
            record
                .task_state
                .append_event(
                    expected_leaf.as_deref(),
                    crate::task_state::TaskStateEvent::new(None, None, kind),
                )
                .map_err(anyhow::Error::msg)?;
        }
        self.save_unlocked(&record)?;
        Ok(attached)
    }

    fn lock(
        &self,
    ) -> anyhow::Result<(
        parking_lot::ReentrantMutexGuard<'static, ()>,
        MutexGuard<'static, ()>,
    )> {
        let startup = STARTUP_GATE.lock();
        let guard = SESSION_WRITE_LOCK
            .lock()
            .map_err(|_| anyhow::anyhow!("session store lock poisoned"))?;
        Ok((startup, guard))
    }

    fn load_unlocked(&self, id: &str) -> anyhow::Result<SessionRecord> {
        let path = self.record_path(id);
        let bytes = std::fs::read(&path)
            .map_err(|err| anyhow::anyhow!("session '{id}' not found: {err}"))?;
        self.decode_record(id, &bytes, true)
    }

    fn load_unlocked_strict(&self, id: &str) -> anyhow::Result<SessionRecord> {
        let path = self.record_path(id);
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || crate::memory::is_reparse_point(&metadata)
        {
            anyhow::bail!("session '{id}' is not a regular non-symlink file");
        }
        let bytes = std::fs::read(&path)
            .map_err(|err| anyhow::anyhow!("session '{id}' not found: {err}"))?;
        self.decode_record(id, &bytes, false)
    }

    fn decode_record(
        &self,
        id: &str,
        bytes: &[u8],
        repair_task_state: bool,
    ) -> anyhow::Result<SessionRecord> {
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let wire: SessionRecordWire = serde_json::from_slice(bytes)
            .map_err(|err| anyhow::anyhow!("session '{id}' is corrupt: {err}"))?;
        let fallback_model = self
            .dirs
            .load_config()
            .ok()
            .and_then(|config| config.providers.codex.default_model)
            .filter(|model| !model.trim().is_empty())
            .unwrap_or_else(|| "default".to_string());
        let binding = match wire.provider_binding {
            Some(binding) => {
                if wire.thread_id.is_some() {
                    anyhow::bail!("session '{id}' contains ambiguous conversation state");
                }
                binding
            }
            None => crate::provider::ProviderBinding {
                provider: crate::provider::ProviderId::Codex,
                model: if wire.meta.model.trim().is_empty() {
                    fallback_model
                } else {
                    wire.meta.model.clone()
                },
                reasoning: None,
                base_url: None,
                conversation: crate::provider::ProviderConversationState::Codex {
                    thread_id: wire.thread_id,
                },
            },
        };
        binding
            .validate()
            .map_err(|error| anyhow::anyhow!("session '{id}' binding is invalid: {error}"))?;
        let mut meta = wire.meta;
        if meta.model.trim().is_empty() {
            meta.model = binding.model.clone();
        }
        if meta.provider != binding.provider || meta.model != binding.model {
            anyhow::bail!("session '{id}' metadata does not match its provider binding");
        }
        let mut record = SessionRecord {
            meta,
            provider_binding: binding,
            pending_request_ids: wire.pending_request_ids,
            context_usage: wire.context_usage,
            panel_log: wire.panel_log,
            context_state: wire.context_state,
            task_state: wire.task_state,
            autonomous_run: wire.autonomous_run,
            team_tasks: wire.team_tasks,
            workers: wire.workers,
        };
        if let Err(error) = record.task_state.repair_cache() {
            if !repair_task_state {
                anyhow::bail!("session '{id}' task state is corrupt: {error}");
            }
            eprintln!("eud-agent: session '{id}' task-state replay failed: {error}");
            let events = std::mem::take(&mut record.task_state.events);
            let audits = std::mem::take(&mut record.task_state.promotion_audits);
            record.task_state = crate::task_state::SessionTaskState::default();
            record.task_state.events = events;
            record.task_state.promotion_audits = audits;
            record.task_state.compilation_stale = true;
        }
        Ok(record)
    }

    fn save_unlocked(&self, rec: &SessionRecord) -> anyhow::Result<()> {
        // A record loaded before a backfill or rebind must not undo it: the
        // project binding on disk wins over an older in-memory `None`, and
        // only `update_project_id`/`rebind_project` change a bound value.
        let mut preserved = None;
        if let Ok(bytes) = std::fs::read(self.record_path(&rec.meta.id)) {
            let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
            if let Ok(disk) = serde_json::from_slice::<ProjectBindingWire>(bytes) {
                let project_id = match (&rec.meta.project_id, &disk.project_id) {
                    (None, Some(bound)) => Some(bound.clone()),
                    (Some(incoming), Some(bound)) if incoming != bound => {
                        anyhow::bail!(
                            "session '{}' belongs to project {bound}; only a rebind changes it",
                            rec.meta.id
                        );
                    }
                    _ => None,
                };
                let workspace_id = match (&rec.meta.workspace_id, &disk.workspace_id) {
                    (None, Some(bound)) => Some(bound.clone()),
                    _ => None,
                };
                if project_id.is_some() || workspace_id.is_some() {
                    let mut record = rec.clone();
                    if let Some(project_id) = project_id {
                        record.meta.project_id = Some(project_id);
                    }
                    if let Some(workspace_id) = workspace_id {
                        record.meta.workspace_id = Some(workspace_id);
                    }
                    preserved = Some(record);
                }
            }
        }
        self.write_record_and_index(preserved.as_ref().unwrap_or(rec))
    }

    fn write_record_and_index(&self, rec: &SessionRecord) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec_pretty(rec)?;
        write_atomic_bytes(&self.record_path(&rec.meta.id), &bytes)?;
        self.upsert_index(rec.meta.clone())
    }

    /// Move an EPS session bound to `old` onto `new` after its project folder
    /// moved: the session's `projectId`, its autonomous run's project id, and
    /// every absolute path its pending-review journals recorded under the old
    /// root, in one read-modify-write under the store lock. Each file is
    /// replaced atomically; when any write fails, the files already replaced
    /// get their original bytes back and the error is returned.
    ///
    /// The caller has established that the old folder is gone; this rechecks
    /// only what the record itself says (bound to `old`, same workspace ID).
    pub(crate) fn rebind_project(
        &self,
        id: &str,
        old: &crate::project_id::ProjectId,
        new: &crate::project_id::ProjectId,
        workspace_id: &str,
        rewrite: Option<&crate::project_rebind::PathRewrite>,
    ) -> anyhow::Result<SessionRecord> {
        let _guard = self.lock()?;
        let record_path = self.record_path(id);
        let original_record = std::fs::read(&record_path)?;
        let mut record = self.decode_record(id, &original_record, false)?;
        if record.meta.kind == SessionKind::Eps
            && record.meta.project_id.as_deref() == Some(new.as_str())
            && record.meta.workspace_id.as_deref() == Some(workspace_id)
        {
            // Another pass rebound it first.
            return Ok(record);
        }
        if record.meta.kind != SessionKind::Eps
            || record.meta.project_id.as_deref() != Some(old.as_str())
            || record.meta.workspace_id.as_deref() != Some(workspace_id)
        {
            anyhow::bail!("session '{id}' is not a session of the moved project");
        }
        let mut journals = Vec::new();
        if let Some(rewrite) = rewrite {
            for request_id in &record.pending_request_ids {
                let path = self
                    .dirs
                    .app_data()
                    .join("journal")
                    .join(format!("{request_id}.json"));
                let bytes = match std::fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                let text = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
                let mut journal: crate::journal::Journal = serde_json::from_slice(text)?;
                if crate::project_rebind::rewrite_journal(&mut journal, rewrite) > 0 {
                    journals.push((path, bytes, serde_json::to_vec_pretty(&journal)?));
                }
            }
        }
        record.meta.project_id = Some(new.as_str().to_string());
        if let Some(run) = record.autonomous_run.as_mut() {
            if run.project_id == old.as_str() {
                run.project_id = new.as_str().to_string();
            }
        }
        let index_path = self.sessions_dir.join(INDEX_FILE);
        let original_index = std::fs::read(&index_path).ok();
        let mut written: Vec<(&Path, &[u8])> = Vec::new();
        let mut result = Ok(());
        for (path, original, rewritten) in &journals {
            if let Err(error) = write_atomic_bytes(path, rewritten) {
                result = Err(error);
                break;
            }
            written.push((path.as_path(), original.as_slice()));
        }
        if result.is_ok() {
            result = self.write_record_and_index(&record);
        }
        if let Err(error) = result {
            let mut restore_errors = Vec::new();
            for (path, original) in written {
                if let Err(restore) = write_atomic_bytes(path, original) {
                    restore_errors.push(format!("{}: {restore}", path.display()));
                }
            }
            if let Err(restore) = write_atomic_bytes(&record_path, &original_record) {
                restore_errors.push(format!("{}: {restore}", record_path.display()));
            }
            match original_index {
                Some(index) => {
                    if let Err(restore) = write_atomic_bytes(&index_path, &index) {
                        restore_errors.push(format!("{}: {restore}", index_path.display()));
                    }
                }
                None if index_path.is_file() => {
                    if let Err(restore) = std::fs::remove_file(&index_path) {
                        restore_errors.push(format!("{}: {restore}", index_path.display()));
                    }
                }
                None => {}
            }
            if restore_errors.is_empty() {
                return Err(error);
            }
            anyhow::bail!(
                "{error}; restoring the original files failed: {}",
                restore_errors.join("; ")
            );
        }
        Ok(record)
    }

    /// Bind a session that has no project id yet (and, when it has none, its
    /// workspace ID) under the store lock: read the record from disk, set the
    /// fields, write it back. A session already bound to another project is
    /// refused; binding it again to the same project only fills a missing
    /// workspace ID.
    pub fn update_project_id(
        &self,
        id: &str,
        project_id: &crate::project_id::ProjectId,
        workspace_id: Option<&str>,
    ) -> anyhow::Result<SessionRecord> {
        let _guard = self.lock()?;
        let mut record = self.load_unlocked(id)?;
        if let Some(bound) = record.meta.project_id.as_deref() {
            if bound != project_id.as_str() {
                anyhow::bail!("session '{id}' already belongs to project {bound}");
            }
            if record.meta.workspace_id.is_some() || workspace_id.is_none() {
                return Ok(record);
            }
        }
        record.meta.project_id = Some(project_id.as_str().to_string());
        if record.meta.workspace_id.is_none() {
            record.meta.workspace_id = workspace_id.map(str::to_string);
        }
        self.write_record_and_index(&record)?;
        Ok(record)
    }

    /// Read `index.json`, yielding [`SessionIndex::default`] on any missing/corrupt
    /// content (never crash startup).
    fn read_index(&self) -> SessionIndex {
        let path = self.sessions_dir.join(INDEX_FILE);
        let Ok(bytes) = std::fs::read(&path) else {
            return SessionIndex::default();
        };
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
        serde_json::from_slice(bytes).unwrap_or_default()
    }

    fn write_index(&self, index: &SessionIndex) -> anyhow::Result<()> {
        write_index_at(&self.sessions_dir.join(INDEX_FILE), index)
    }

    /// Upsert `meta` and retain latest-conversation-first index ordering.
    fn upsert_index(&self, meta: SessionMeta) -> anyhow::Result<()> {
        let mut index = self.read_index();
        index.schema_version = SCHEMA_VERSION;
        index.sessions.retain(|existing| existing.id != meta.id);
        index.sessions.push(meta);
        sort_sessions(&mut index.sessions);
        self.write_index(&index)
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.dirs.sessions_dir().join(format!("{id}.json"))
    }

    fn migrate_legacy_sessions(&self) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let mut index = self.read_index();
        if index.schema_version >= SCHEMA_VERSION {
            return Ok(());
        }

        let records = index
            .sessions
            .iter()
            .map(|meta| self.load_unlocked(&meta.id))
            .collect::<anyhow::Result<Vec<_>>>()?;
        for record in &records {
            let bytes = serde_json::to_vec_pretty(record)?;
            write_atomic_bytes(&self.record_path(&record.meta.id), &bytes)?;
        }
        index.sessions = records.into_iter().map(|record| record.meta).collect();
        sort_sessions(&mut index.sessions);
        index.schema_version = SCHEMA_VERSION;
        self.write_index(&index)
    }
}

fn write_index_at(path: &Path, index: &SessionIndex) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(index)?;
    write_atomic_bytes(path, &bytes)?;
    Ok(())
}

fn read_strict_index_from(path: &Path) -> std::io::Result<SessionIndex> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || crate::memory::is_reparse_point(&metadata)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "session index must be a regular non-symlink file",
        ));
    }
    let bytes = fs::read(path)?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let index: SessionIndex = serde_json::from_slice(bytes).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("session index is corrupt: {error}"),
        )
    })?;
    if index.schema_version > SCHEMA_VERSION {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "session index schema is newer than this application",
        ));
    }
    Ok(index)
}

fn validate_index_entries(index: &SessionIndex) -> anyhow::Result<()> {
    let mut ids = BTreeSet::new();
    for meta in &index.sessions {
        validate_session_id(&meta.id)?;
        if !ids.insert(meta.id.clone()) {
            anyhow::bail!("session index contains duplicate ids");
        }
    }
    Ok(())
}

fn validate_index_record(meta: &SessionMeta, record: &SessionRecord) -> anyhow::Result<()> {
    if meta.id != record.meta.id
        || meta.name != record.meta.name
        || meta.project != record.meta.project
        || meta.kind != record.meta.kind
        || meta.created_at != record.meta.created_at
        || meta.last_conversation_at != record.meta.last_conversation_at
        || (meta.provider != record.meta.provider && !meta.model.is_empty())
        || (!meta.model.is_empty() && meta.model != record.meta.model)
    {
        anyhow::bail!("legacy session index metadata does not match its record");
    }
    Ok(())
}

fn validate_session_id(id: &str) -> anyhow::Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        anyhow::bail!("session id is not a safe path component");
    }
    Ok(())
}

fn path_exists_any(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn ensure_session_directory(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || crate::memory::is_reparse_point(&metadata)
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "session store path is not a plain directory",
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                ensure_session_directory(parent)?;
            }
            fs::create_dir(path)
        }
        Err(error) => Err(error),
    }
}

fn unquote_legacy_path(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .map(str::trim)
        .unwrap_or(value)
}

fn is_absolute_path_like(value: &str) -> bool {
    let path = Path::new(value);
    path.is_absolute()
        || value.starts_with('/')
        || value.starts_with('\\')
        || value.as_bytes().get(1).is_some_and(|byte| *byte == b':')
}

fn legacy_path_key(value: &str) -> Option<String> {
    let value = unquote_legacy_path(value);
    if value.is_empty() || !is_absolute_path_like(value) {
        return None;
    }
    let path = PathBuf::from(value);
    let path = fs::canonicalize(&path).unwrap_or(path);
    Some(crate::config::RecentProjectRecord::key(
        path.to_string_lossy().as_ref(),
    ))
}

fn legacy_map_project_id(source_project: &str) -> Option<String> {
    let value = unquote_legacy_path(source_project);
    if value.is_empty() || !is_absolute_path_like(value) {
        return None;
    }
    let path = PathBuf::from(value);
    let path = fs::canonicalize(&path).unwrap_or(path);
    let identity = path.to_string_lossy().to_lowercase();
    Some(crate::map_model::hex_sha256(identity.as_bytes()))
}

fn validate_source_e3s(path: &Path) -> anyhow::Result<()> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| anyhow::anyhow!("legacy E3S source is unavailable: {error}"))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || crate::memory::is_reparse_point(&metadata)
    {
        anyhow::bail!("legacy E3S source must be a regular non-symlink file");
    }
    Ok(())
}

fn last_you_entry(panel_log: &serde_json::Value) -> Option<&serde_json::Value> {
    panel_log
        .get("log")
        .and_then(serde_json::Value::as_array)?
        .iter()
        .rev()
        .find(|entry| entry.get("kind").and_then(serde_json::Value::as_str) == Some("you"))
}

fn uuid_field(entry: &serde_json::Value, field: &str) -> Option<String> {
    entry
        .get(field)
        .and_then(serde_json::Value::as_str)
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .map(str::to_string)
}

fn sort_sessions(sessions: &mut [SessionMeta]) {
    sessions.sort_by(|left, right| {
        right
            .last_conversation_at
            .cmp(&left.last_conversation_at)
            .then_with(|| right.created_at.cmp(&left.created_at))
            .then_with(|| left.id.cmp(&right.id))
    });
}

/// Mint a v4-style UUID string in Rust (decision: never panel-side / `Math.random`).
///
/// The project carries no `uuid` crate; this composes 128 bits from the wall clock,
/// the process id, and a monotonic counter, then formats them with the version-4 +
/// RFC-4122 variant nibbles set so the id is a well-formed v4 UUID string.
///
/// The high word is multiplied by an odd constant so the clock's fast-changing
/// low bits and the counter reach the leading hex digits: the panel and team
/// prompts quote only [`short_session_id`], which must differ between sessions
/// created seconds apart.
pub fn new_session_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;

    let hi =
        (nanos ^ pid.rotate_left(32) ^ counter.rotate_left(40)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let lo = counter.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17) ^ nanos.rotate_right(13);

    // version 4 (nibble 13) and RFC-4122 variant (nibble 17).
    let time_hi_and_version = ((hi >> 48) as u16 & 0x0FFF) | 0x4000;
    let clock_seq = ((lo >> 48) as u16 & 0x3FFF) | 0x8000;

    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (hi >> 32) as u32,
        (hi >> 16) as u16,
        time_hi_and_version,
        clock_seq,
        lo & 0x0000_FFFF_FFFF_FFFF,
    )
}

/// The leading eight characters of a session id: the handle the panel shows
/// beside each session and team prompts quote for the parent EPS session, so
/// a person can name one session unambiguously without the full UUID.
pub fn short_session_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// Current Unix time in seconds (0 if the clock is before the epoch).
pub fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

/// Current Unix time in milliseconds (0 if the clock is before the epoch).
pub fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{ContextUsage, TokenUsageBreakdown};
    use serde_json::json;
    use std::fs;
    use std::sync::Arc;

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("eud-agent-session-test-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn store(tag: &str) -> (PathBuf, SessionStore) {
        let base = unique_temp_dir(tag);
        let dirs = DataDirs::from_bases(&base.join("roaming"), &base.join("local"));
        (base, SessionStore::new(&dirs))
    }

    fn sample_record(id: &str, name: &str) -> SessionRecord {
        SessionRecord {
            meta: SessionMeta {
                id: id.to_string(),
                name: name.to_string(),
                project: "mymap".to_string(),
                kind: SessionKind::Eps,
                provider: crate::provider::ProviderId::Codex,
                model: "gpt-test".to_string(),
                created_at: 1_718_000_000,
                last_conversation_at: 1_718_000_000_000,
                team_parent: None,
                worker_parent: None,
                project_id: None,
                workspace_id: None,
            },
            provider_binding: crate::provider::ProviderBinding {
                provider: crate::provider::ProviderId::Codex,
                model: "gpt-test".to_string(),
                reasoning: Some(crate::provider::ReasoningSelection {
                    level: "medium".to_string(),
                }),
                base_url: None,
                conversation: crate::provider::ProviderConversationState::Codex {
                    thread_id: Some("019ece1c-thread".to_string()),
                },
            },
            pending_request_ids: vec!["req-1a2b3c4d".to_string()],
            context_usage: None,
            panel_log: json!({
                "schemaVersion": 1,
                "logSeq": 2,
                "log": [
                    { "id": 1, "kind": "you", "text": "유닛 HP 올려줘" },
                    { "id": 2, "kind": "agent", "text": "...markdown..." }
                ]
            }),
            context_state: Default::default(),
            task_state: Default::default(),
            autonomous_run: None,

            team_tasks: Vec::new(),
            workers: Vec::new(),
        }
    }
    fn import_fixture(
        tag: &str,
    ) -> (
        PathBuf,
        SessionStore,
        PathBuf,
        crate::native_project::NativeProject,
    ) {
        let (base, store) = store(tag);
        let source = base.join("legacy.e3s");
        fs::write(&source, b"legacy source").unwrap();
        let root = base.join("native");
        fs::create_dir_all(root.join("maps")).unwrap();
        fs::write(root.join("maps/source.scx"), b"map").unwrap();
        let target = crate::native_project::NativeProject::create(
            &root,
            crate::native_project::ProjectManifest {
                schema_version: crate::native_project::PROJECT_SCHEMA_VERSION,
                name: "Imported".to_string(),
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
        (base, store, source, target)
    }

    #[test]
    fn legacy_import_preserves_eps_and_map_history_without_runtime_or_other_projects() {
        let (base, store, source, target) = import_fixture("import-history");
        let source_name = source.to_string_lossy();
        let mut eps = sample_record(&new_session_id(), "기존 대화");
        eps.meta.project = format!("'{source_name}'");
        eps.context_usage = Some(sample_usage());
        eps.context_state.instruction_epoch = 42;
        store.save(&eps).unwrap();
        let mut map = eps.clone();
        map.meta.id = new_session_id();
        map.meta.name = "기존 맵 대화".to_string();
        map.meta.kind = SessionKind::Map;
        let canonical = source
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .to_lowercase();
        map.meta.project = crate::map_model::hex_sha256(canonical.as_bytes());
        store.save(&map).unwrap();
        let mut unrelated = eps.clone();
        unrelated.meta.id = new_session_id();
        unrelated.meta.project = format!("'{}'", base.join("other/legacy.e3s").display());
        store.save(&unrelated).unwrap();
        let originals = [&eps, &map, &unrelated].map(|record| {
            (
                store.record_path(&record.meta.id),
                fs::read(store.record_path(&record.meta.id)).unwrap(),
            )
        });

        let mut issues = Vec::new();
        SessionStore::import_legacy_harness(
            &store.dirs,
            &source,
            &source_name,
            &target,
            &mut issues,
        )
        .unwrap()
        .commit();
        assert!(issues.is_empty());
        let target_map = crate::map_context::project_id_for_path(target.root().to_path_buf());
        let imported = store
            .list()
            .unwrap()
            .into_iter()
            .filter(|meta| meta.project == "Imported" || meta.project == target_map)
            .collect::<Vec<_>>();
        assert_eq!(imported.len(), 2);
        for meta in imported {
            let copied = store.load(&meta.id).unwrap();
            let original = if meta.kind == SessionKind::Eps {
                &eps
            } else {
                &map
            };
            assert_ne!(meta.id, original.meta.id);
            assert_eq!(meta.name, original.meta.name);
            assert_eq!(
                meta.last_conversation_at,
                original.meta.last_conversation_at
            );
            assert_eq!(copied.panel_log, original.panel_log);
            // The copy belongs to the imported project by id; its workspace
            // ID comes when that project is first opened.
            assert_eq!(copied.meta.project_id.as_deref(), Some(target_map.as_str()));
            assert_eq!(copied.meta.workspace_id, None);
            let mut binding = original.provider_binding.clone();
            binding.conversation =
                crate::provider::ProviderConversationState::empty(binding.provider);
            assert_eq!(copied.provider_binding, binding);
            assert!(copied.pending_request_ids.is_empty());
            assert!(copied.context_usage.is_none());
            assert_eq!(copied.context_state, Default::default());
            assert_eq!(copied.task_state, Default::default());
        }
        for (path, bytes) in originals {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn occupied_eps_history_does_not_block_importable_map_history() {
        let (base, store, source, target) = import_fixture("occupied-eps");
        let source_name = source.to_string_lossy();
        let mut eps = sample_record(&new_session_id(), "원본 EPS 대화");
        eps.meta.project = source_name.to_string();
        store.save(&eps).unwrap();
        let mut map = eps.clone();
        map.meta.id = new_session_id();
        map.meta.kind = SessionKind::Map;
        map.meta.project = legacy_map_project_id(&source_name).unwrap();
        store.save(&map).unwrap();
        let mut existing = sample_record(&new_session_id(), "기존 대상 대화");
        existing.meta.project = target.manifest().name.clone();
        store.save(&existing).unwrap();
        let original = fs::read(store.record_path(&existing.meta.id)).unwrap();
        let mut issues = Vec::new();
        SessionStore::import_legacy_harness(
            &store.dirs,
            &source,
            &source_name,
            &target,
            &mut issues,
        )
        .unwrap()
        .commit();
        assert_eq!(issues.len(), 1);
        assert_eq!(
            issues[0].path,
            store.record_path(&eps.meta.id).to_string_lossy()
        );
        let target_map = crate::map_context::project_id_for_path(target.root().to_path_buf());
        let copied = store
            .list()
            .unwrap()
            .into_iter()
            .find(|meta| meta.kind == SessionKind::Map && meta.project == target_map)
            .unwrap();
        assert_eq!(store.load(&copied.id).unwrap().panel_log, map.panel_log);
        assert_eq!(
            fs::read(store.record_path(&existing.meta.id)).unwrap(),
            original
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn legacy_import_rollback_preserves_concurrent_history_and_partial_corruption() {
        let (base, store, source, target) = import_fixture("import-rollback");
        let source_name = source.to_string_lossy();
        let mut record = sample_record(&new_session_id(), "원본");
        record.meta.project = format!("'{source_name}'");
        store.save(&record).unwrap();
        let original = fs::read(store.record_path(&record.meta.id)).unwrap();
        let mut issues = Vec::new();
        let guard = SessionStore::import_legacy_harness(
            &store.dirs,
            &source,
            &source_name,
            &target,
            &mut issues,
        )
        .unwrap();
        assert!(issues.is_empty());
        let copied_ids = store
            .list()
            .unwrap()
            .into_iter()
            .filter(|meta| meta.project == "Imported")
            .map(|meta| meta.id)
            .collect::<Vec<_>>();
        assert_eq!(copied_ids.len(), 1);
        let concurrent = sample_record(&new_session_id(), "다른 프로젝트 대화");
        store.save(&concurrent).unwrap();
        guard.rollback().unwrap();
        assert!(copied_ids.iter().all(|id| !store.record_path(id).exists()));
        assert_eq!(store.list().unwrap().len(), 2);
        assert_eq!(store.load(&concurrent.meta.id).unwrap(), concurrent);
        assert_eq!(
            fs::read(store.record_path(&record.meta.id)).unwrap(),
            original
        );
        fs::write(store.record_path(&record.meta.id), b"not json").unwrap();
        let mut healthy = sample_record(&new_session_id(), "건강한 형제");
        healthy.meta.project = format!("'{source_name}'");
        store.save(&healthy).unwrap();
        let healthy_original = fs::read(store.record_path(&healthy.meta.id)).unwrap();

        let mut issues = Vec::new();
        SessionStore::import_legacy_harness(
            &store.dirs,
            &source,
            &source_name,
            &target,
            &mut issues,
        )
        .unwrap()
        .commit();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].scope, "sessions");
        assert_eq!(
            issues[0].path,
            store.record_path(&record.meta.id).to_string_lossy()
        );
        let imported_ids = store
            .list()
            .unwrap()
            .into_iter()
            .filter(|meta| meta.project == "Imported")
            .map(|meta| meta.id)
            .collect::<Vec<_>>();
        assert_eq!(imported_ids.len(), 1);
        assert_eq!(
            store.load(&imported_ids[0]).unwrap().panel_log,
            healthy.panel_log
        );
        assert_eq!(
            fs::read(store.record_path(&record.meta.id)).unwrap(),
            b"not json"
        );
        assert_eq!(store.load(&healthy.meta.id).unwrap(), healthy);
        assert_eq!(
            fs::read(store.record_path(&healthy.meta.id)).unwrap(),
            healthy_original
        );

        assert_eq!(store.list().unwrap().len(), 4);
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn legacy_import_index_publication_failure_removes_copies_without_deadlocking() {
        use std::os::windows::fs::OpenOptionsExt;
        let (base, store, source, target) = import_fixture("import-index-locked");
        let source_name = source.to_string_lossy();
        let mut record = sample_record(&new_session_id(), "원본");
        record.meta.project = format!("'{source_name}'");
        store.save(&record).unwrap();
        let index_path = store.sessions_dir.join(INDEX_FILE);
        let original_index = fs::read(&index_path).unwrap();
        let original_record = fs::read(store.record_path(&record.meta.id)).unwrap();
        let index_handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&index_path)
            .unwrap();
        let mut issues = Vec::new();
        SessionStore::import_legacy_harness(
            &store.dirs,
            &source,
            &source_name,
            &target,
            &mut issues,
        )
        .unwrap()
        .commit();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].scope, "sessions");
        assert_eq!(issues[0].path, index_path.to_string_lossy());
        assert_eq!(fs::read(&index_path).unwrap(), original_index);
        assert_eq!(
            fs::read(store.record_path(&record.meta.id)).unwrap(),
            original_record
        );
        assert_eq!(store.list().unwrap(), vec![record.meta]);
        assert_eq!(fs::read_dir(&store.sessions_dir).unwrap().count(), 2);
        drop(index_handle);
        fs::remove_dir_all(base).unwrap();
    }

    fn sample_usage() -> ContextUsage {
        ContextUsage {
            last: TokenUsageBreakdown {
                input_tokens: 30,
                cached_input_tokens: 20,
                cache_write_input_tokens: 0,
                output_tokens: 5,
                reasoning_output_tokens: 2,
                total_tokens: 35,
            },
            total: TokenUsageBreakdown {
                input_tokens: 50,
                cached_input_tokens: 40,
                cache_write_input_tokens: 1,
                output_tokens: 8,
                reasoning_output_tokens: 3,
                total_tokens: 58,
            },
            model_context_window: Some(128_000),
        }
    }

    fn semantic_goal_event(
        turn_id: &str,
        request_id: &str,
        base_revision: u64,
        fact_id: &str,
    ) -> crate::task_state::TaskStateEvent {
        crate::task_state::TaskStateEvent::new(
            Some(turn_id.to_string()),
            Some(request_id.to_string()),
            crate::task_state::TaskStateEventKind::SemanticDelta {
                delta: crate::task_state::TaskStateDelta {
                    base_revision,
                    operations: vec![crate::task_state::TaskStateOperation::Upsert {
                        entity: crate::task_state::TaskStateEntity::Goal {
                            fact: crate::task_state::StateFact {
                                id: fact_id.to_string(),
                                status: crate::task_state::FactStatus::Active,
                                text: "goal".to_string(),
                                provenance: vec![crate::task_state::Provenance::UserTurn {
                                    client_turn_id: turn_id.to_string(),
                                    exact_quote: "goal".to_string(),
                                }],
                            },
                        },
                    }],
                },
            },
        )
    }

    #[test]
    fn model_switch_preserves_history_and_resets_only_foreign_threads() {
        use crate::provider::{ProviderConversationState, ProviderId};
        let (base, store) = store("model-switch");
        let id = new_session_id();
        let mut record = sample_record(&id, "switch");
        record.pending_request_ids.clear();
        store.save(&record).unwrap();
        let same = store
            .update_model_settings(&id, ProviderId::Codex, "gpt-fast".into(), None, None)
            .unwrap();
        assert_eq!(
            same.provider_binding.conversation,
            record.provider_binding.conversation
        );
        assert!(store
            .update_model_settings(&id, ProviderId::Ollama, "local".into(), None, None)
            .is_err());
        assert_eq!(store.load(&id).unwrap().meta.provider, ProviderId::Codex);
        store
            .update_model_settings(&id, ProviderId::ClaudeCode, "opus".into(), None, None)
            .unwrap();
        let saved = store.load(&id).unwrap();
        assert_eq!(saved.meta.provider, ProviderId::ClaudeCode);
        assert_eq!(saved.meta.model, "opus");
        assert_eq!(saved.panel_log, record.panel_log);
        assert_eq!(
            saved.provider_binding.conversation,
            ProviderConversationState::empty(ProviderId::ClaudeCode)
        );
        assert!(saved.context_state.instruction_epoch > record.context_state.instruction_epoch);
        assert_eq!(
            saved.context_state.delivered.provider,
            ProviderId::ClaudeCode
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn save_list_load_rename_delete_round_trip() {
        let (base, store) = store("round-trip");

        // Empty store yields [].
        assert!(store.list().unwrap().is_empty());

        let first = sample_record(&new_session_id(), "유닛 HP 작업");
        store.save(&first).unwrap();

        // A second session with a newer conversation sorts first.
        let mut second = sample_record(&new_session_id(), "무기 데미지");
        second.meta.last_conversation_at = 1_718_009_999_000;
        store.save(&second).unwrap();

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, second.meta.id);
        assert_eq!(listed[1].id, first.meta.id);

        // Load returns the full record verbatim, including the opaque panelLog.
        let loaded = store.load(&first.meta.id).unwrap();
        assert_eq!(loaded, first);
        assert_eq!(loaded.panel_log["logSeq"], json!(2));

        // Rename updates only the name and leaves conversation order untouched.
        store.rename(&first.meta.id, "유닛 HP 완료").unwrap();
        let reloaded = store.load(&first.meta.id).unwrap();
        assert_eq!(reloaded.meta.name, "유닛 HP 완료");
        assert_eq!(
            reloaded.meta.last_conversation_at,
            first.meta.last_conversation_at
        );
        assert_eq!(store.list().unwrap()[0].id, second.meta.id);

        // Log autosave is also recency-neutral; a new user turn advances and promotes.
        store
            .update_panel_log(&first.meta.id, json!({ "schemaVersion": 2, "log": [] }))
            .unwrap();
        assert_eq!(store.list().unwrap()[0].id, second.meta.id);
        let touched = store.touch_conversation(&first.meta.id).unwrap();
        assert!(touched > second.meta.last_conversation_at);
        assert_eq!(store.list().unwrap()[0].id, first.meta.id);

        // Delete removes the record file AND the index entry.
        store.delete(&first.meta.id).unwrap();
        assert!(store.load(&first.meta.id).is_err());
        let after = store.list().unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, second.meta.id);
        // A late autosave from a window still showing the deleted session is
        // dropped: it neither fails the window nor resurrects the session.
        store
            .update_panel_log(&first.meta.id, json!({ "schemaVersion": 2, "log": [] }))
            .unwrap();
        assert!(store.load(&first.meta.id).is_err());
        assert_eq!(store.list().unwrap().len(), 1);

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn session_kind_lists_keep_eps_and_map_surfaces_isolated() {
        let (base, store) = store("kind-isolation");
        let eps = sample_record(&new_session_id(), "EPS");
        let mut map = sample_record(&new_session_id(), "Map");
        map.meta.kind = SessionKind::Map;
        store.save(&eps).unwrap();
        store.save(&map).unwrap();
        assert_eq!(store.list_kind(SessionKind::Eps).unwrap(), vec![eps.meta]);
        assert_eq!(store.list_kind(SessionKind::Map).unwrap(), vec![map.meta]);
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn claude_context_accumulates_turns_but_replaces_current_usage() {
        let (base, store) = store("claude-context");
        let mut record = sample_record(&new_session_id(), "Claude");
        record.meta.provider = crate::provider::ProviderId::ClaudeCode;
        record.meta.model = "claude-sonnet-4-6".into();
        record.provider_binding = crate::provider::ProviderBinding::new(
            record.meta.provider,
            record.meta.model.clone(),
            None,
        )
        .unwrap();
        store.save(&record).unwrap();
        let id = &record.meta.id;
        store.update_context_usage(id, sample_usage()).unwrap();
        let mut next = sample_usage();
        next.last.total_tokens = 5;
        store.update_context_usage(id, next.clone()).unwrap();
        let saved = store.load(id).unwrap().context_usage.unwrap();
        assert_eq!(saved.last, next.last);
        assert_eq!(saved.total.total_tokens, 116);
        assert_eq!(saved.total.cache_write_input_tokens, 2);
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn context_usage_update_preserves_the_panel_log() {
        let (base, store) = store("context-usage");
        let record = sample_record(&new_session_id(), "토큰 사용량");
        let original_log = record.panel_log.clone();
        store.save(&record).unwrap();

        let usage = sample_usage();
        store
            .update_context_usage(&record.meta.id, usage.clone())
            .unwrap();

        let loaded = store.load(&record.meta.id).unwrap();
        assert_eq!(loaded.context_usage, Some(usage));
        assert_eq!(loaded.panel_log, original_log);

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn session_files_are_valid_utf8_without_bom() {
        let (base, store) = store("no-bom");
        let record = sample_record(&new_session_id(), "한글 이름");
        store.save(&record).unwrap();

        let dirs_root = store.sessions_dir.clone();
        let index_bytes = fs::read(dirs_root.join(INDEX_FILE)).unwrap();
        let record_bytes = fs::read(dirs_root.join(format!("{}.json", record.meta.id))).unwrap();

        for (label, bytes) in [("index.json", &index_bytes), ("record.json", &record_bytes)] {
            assert!(
                !bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
                "{label} must not have a BOM"
            );
            assert!(
                std::str::from_utf8(bytes).is_ok(),
                "{label} must be valid UTF-8"
            );
        }

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn legacy_updated_at_seconds_migrates_to_last_conversation_millis() {
        let (base, store) = store("legacy-updated-at");
        fs::create_dir_all(&store.sessions_dir).unwrap();
        let id = new_session_id();
        let legacy = json!({
            "id": id,
            "name": "기존 세션",
            "project": "mymap",
            "createdAt": 1_718_000_000_u64,
            "updatedAt": 1_718_009_999_u64,
            "threadId": null,
            "pendingRequestIds": [],
            "panelLog": null
        });
        fs::write(store.record_path(&id), serde_json::to_vec(&legacy).unwrap()).unwrap();

        let loaded = store.load(&id).unwrap();
        assert_eq!(loaded.meta.last_conversation_at, 1_718_009_999_000);
        assert_eq!(loaded.meta.kind, SessionKind::Eps);
        assert_eq!(
            loaded.context_state,
            crate::context_state::SessionContextState::default()
        );
        assert_eq!(
            loaded.task_state,
            crate::task_state::SessionTaskState::default()
        );
        store.save(&loaded).unwrap();
        let migrated: serde_json::Value =
            serde_json::from_slice(&fs::read(store.record_path(&id)).unwrap()).unwrap();
        assert_eq!(migrated["lastConversationAt"], json!(1_718_009_999_000_u64));
        assert_eq!(migrated["kind"], json!("eps"));
        assert!(migrated.get("updatedAt").is_none());

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn corrupt_index_yields_empty_list() {
        let (base, store) = store("corrupt-index");
        fs::create_dir_all(&store.sessions_dir).unwrap();
        fs::write(store.sessions_dir.join(INDEX_FILE), b"not json {{{").unwrap();

        // Never crash startup: corrupt index -> [].
        assert!(store.list().unwrap().is_empty());

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn corrupt_record_is_a_graceful_err() {
        let (base, store) = store("corrupt-record");
        fs::create_dir_all(&store.sessions_dir).unwrap();
        let id = new_session_id();
        fs::write(store.record_path(&id), b"{ broken").unwrap();

        assert!(store.load(&id).is_err());

        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn v4_migration_preserves_provider_conversation_and_execution_state() {
        let base = unique_temp_dir("v3-cutover");
        let dirs = DataDirs::from_bases(&base.join("roaming"), &base.join("local"));
        dirs.ensure_dirs().unwrap();
        let record = sample_record(&new_session_id(), "보존할 대화");
        let index = json!({
            "schemaVersion": 3,
            "sessions": [record.meta.clone()]
        });
        fs::write(
            dirs.sessions_dir().join(INDEX_FILE),
            serde_json::to_vec_pretty(&index).unwrap(),
        )
        .unwrap();
        fs::write(
            dirs.sessions_dir().join(format!("{}.json", record.meta.id)),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
        fs::write(dirs.journal_dir().join("req-pending.json"), b"pending").unwrap();
        fs::create_dir_all(dirs.journal_dir().join("accepted")).unwrap();
        fs::write(
            dirs.journal_dir()
                .join("accepted")
                .join("req-accepted.json"),
            b"accepted",
        )
        .unwrap();
        let legacy_sessions = dirs.workspaces_dir().join(".sessions");
        fs::create_dir_all(legacy_sessions.join("project/session")).unwrap();
        fs::write(legacy_sessions.join("project/session/spec.md"), b"stale").unwrap();

        let migrated = SessionStore::new(&dirs);
        let loaded = migrated.load(&record.meta.id).unwrap();
        assert_eq!(loaded.meta, record.meta);
        assert_eq!(loaded.panel_log, record.panel_log);
        assert_eq!(
            loaded.provider_binding.conversation,
            crate::provider::ProviderConversationState::Codex {
                thread_id: Some("019ece1c-thread".to_string())
            }
        );
        assert_eq!(loaded.pending_request_ids, record.pending_request_ids);
        assert!(loaded.context_usage.is_none());
        assert!(dirs.journal_dir().join("req-pending.json").is_file());
        assert!(dirs
            .journal_dir()
            .join("accepted")
            .join("req-accepted.json")
            .is_file());
        assert!(legacy_sessions.join("project/session/spec.md").is_file());
        let migrated_index: serde_json::Value =
            serde_json::from_slice(&fs::read(dirs.sessions_dir().join(INDEX_FILE)).unwrap())
                .unwrap();
        assert_eq!(migrated_index["schemaVersion"], json!(SCHEMA_VERSION));

        fs::remove_dir_all(base).ok();
    }
    #[test]
    fn legacy_thread_id_migrates_losslessly_to_codex_binding() {
        let base = unique_temp_dir("legacy-provider-binding");
        let dirs = DataDirs::from_bases(&base.join("roaming"), &base.join("local"));
        dirs.ensure_dirs().unwrap();
        let mut config = crate::config::Config::default();
        config.providers.codex.default_model = Some("gpt-legacy".to_string());
        dirs.save_config(&config).unwrap();
        let id = new_session_id();
        let mut record = serde_json::to_value(sample_record(&id, "legacy")).unwrap();
        let object = record.as_object_mut().unwrap();
        object.remove("providerBinding");
        object.remove("provider");
        object.remove("model");
        object.insert("threadId".to_string(), json!("thread-legacy"));
        let mut meta = record.clone();
        let meta = meta.as_object_mut().unwrap();
        for field in [
            "threadId",
            "pendingRequestIds",
            "contextUsage",
            "panelLog",
            "contextState",
            "taskState",
        ] {
            meta.remove(field);
        }
        fs::write(
            dirs.sessions_dir().join(format!("{id}.json")),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
        fs::write(
            dirs.sessions_dir().join(INDEX_FILE),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 3,
                "sessions": [meta]
            }))
            .unwrap(),
        )
        .unwrap();

        let migrated = SessionStore::new(&dirs).load(&id).unwrap();
        assert_eq!(migrated.meta.provider, crate::provider::ProviderId::Codex);
        assert_eq!(migrated.meta.model, "gpt-legacy");
        assert_eq!(
            migrated.provider_binding.conversation,
            crate::provider::ProviderConversationState::Codex {
                thread_id: Some("thread-legacy".to_string())
            }
        );
        assert_eq!(migrated.provider_binding.model, "gpt-legacy");
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn new_task_and_context_state_round_trip_and_repair_cached_projection() {
        let (base, store) = store("task-state-round-trip");
        let record = sample_record(&new_session_id(), "state");
        store.save(&record).unwrap();
        let turn = "11111111-1111-4111-8111-111111111111";
        let state = store
            .append_task_event(
                &record.meta.id,
                None,
                semantic_goal_event(turn, "req-1", 0, "goal-1"),
            )
            .unwrap();
        assert_eq!(state.projection.goals.len(), 1);

        let mut corrupt = store.load(&record.meta.id).unwrap();
        corrupt.task_state.projection_checksum = "corrupt".to_string();
        store.save(&corrupt).unwrap();
        let repaired = store.load(&record.meta.id).unwrap();
        assert_eq!(repaired.task_state.projection.goals[0].id, "goal-1");
        assert_ne!(repaired.task_state.projection_checksum, "corrupt");
        assert_eq!(
            repaired.context_state,
            crate::context_state::SessionContextState::default()
        );
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn full_task_state_schema_one_session_loads_and_ordinary_save_writes_schema_two() {
        let (base, store) = store("task-state-schema-one");
        let mut record = sample_record(&new_session_id(), "legacy task state");
        record.pending_request_ids = vec!["pending-request".to_string()];
        record.workers.push(crate::worker::WorkerRecord::new(
            "worker".to_string(),
            "request".to_string(),
            "title".to_string(),
            "goal".to_string(),
        ));
        store.save(&record).unwrap();

        let mut legacy = serde_json::to_value(&record).unwrap();
        legacy["taskState"]["schemaVersion"] = json!(1);
        legacy["taskState"]["projection"]
            .as_object_mut()
            .unwrap()
            .remove("workflow");
        fs::write(
            store.record_path(&record.meta.id),
            serde_json::to_vec_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let loaded = store.load(&record.meta.id).unwrap();
        assert_eq!(
            loaded.task_state.schema_version,
            crate::task_state::TASK_STATE_SCHEMA_VERSION
        );
        assert_eq!(loaded.pending_request_ids, record.pending_request_ids);
        assert_eq!(loaded.workers, record.workers);
        store.save(&loaded).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(store.record_path(&record.meta.id)).unwrap()).unwrap();
        assert_eq!(saved["taskState"]["schemaVersion"], json!(2));
        assert_eq!(
            saved["taskState"]["projection"]["workflow"]["skillEnabled"],
            json!(false)
        );
        println!(
            "persistedTaskState={}",
            serde_json::to_string(&saved["taskState"]).unwrap()
        );
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn workflow_store_helpers_are_idempotent_and_reject_stale_progress() {
        let (base, store) = store("workflow-store-cas");
        let record = sample_record(&new_session_id(), "workflow");
        let id = record.meta.id.clone();
        store.save(&record).unwrap();
        let turn = "77777777-7777-4777-8777-777777777777";

        let partial = store
            .set_task_skill_selections(
                &id,
                "88888888-8888-4888-8888-888888888888",
                [("map-capacity", true), (crate::skills::LUCK_DEFENSE, true)],
            )
            .unwrap();
        assert_eq!(
            partial.explicit_skill_selection("map-capacity").unwrap(),
            Some(true)
        );
        let before_partial_conflict = store.load(&id).unwrap().task_state;
        assert!(store
            .set_task_skill_selections(
                &id,
                "88888888-8888-4888-8888-888888888888",
                [("written-before-conflict", true), ("map-capacity", false),]
            )
            .is_err());
        assert_eq!(store.load(&id).unwrap().task_state, before_partial_conflict);

        let first = store
            .set_task_skill_selection(&id, turn, crate::skills::LUCK_DEFENSE, true)
            .unwrap();
        let retry = store
            .set_task_skill_selection(&id, turn, crate::skills::LUCK_DEFENSE, true)
            .unwrap();
        assert_eq!(first, retry);
        let before_conflict = store.load(&id).unwrap().task_state;
        assert!(store
            .set_task_skill_selection(&id, turn, crate::skills::LUCK_DEFENSE, false)
            .is_err());
        assert_eq!(store.load(&id).unwrap().task_state, before_conflict);

        let before = store.load(&id).unwrap().task_state;
        let error = store
            .replace_task_workflow_progress(
                &id,
                crate::task_state::WorkflowProgressUpdate {
                    expected_task_revision: 0,
                    client_turn_id: Some(turn.to_string()),
                    request_id: Some("request".to_string()),
                    progress: crate::task_state::WorkflowProgress {
                        mode: crate::task_state::WorkflowMode::LocalEdit,
                        phase: crate::task_state::WorkflowPhase::LocalChange,
                        last_completed: None,
                        prerequisites: Vec::new(),
                        next_action: "Change the requested probability".to_string(),
                        pending_playtests: vec!["Verify the probability in game".to_string()],
                    },
                    completed_evidence: Vec::new(),
                    provenance: crate::task_state::WorkflowProvenance::local(),
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("expected task revision 0"));
        assert_eq!(store.load(&id).unwrap().task_state, before);
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn runtime_and_task_updates_do_not_overwrite_each_other() {
        let (base, store) = store("runtime-task-atomic");
        let record = sample_record(&new_session_id(), "atomic");
        let id = record.meta.id.clone();
        store.save(&record).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let runtime_store = store.clone();
        let runtime_id = id.clone();
        let runtime_barrier = Arc::clone(&barrier);
        let runtime = std::thread::spawn(move || {
            runtime_barrier.wait();
            runtime_store
                .update_runtime_state(
                    &runtime_id,
                    crate::provider::ProviderConversationState::Codex {
                        thread_id: Some("thread-new".to_string()),
                    },
                    vec!["req-pending".to_string()],
                )
                .unwrap();
        });
        let task_store = store.clone();
        let task_id = id.clone();
        let task_barrier = Arc::clone(&barrier);
        let task = std::thread::spawn(move || {
            task_barrier.wait();
            task_store
                .append_task_event(
                    &task_id,
                    None,
                    semantic_goal_event(
                        "22222222-2222-4222-8222-222222222222",
                        "req-2",
                        0,
                        "goal-2",
                    ),
                )
                .unwrap();
        });
        barrier.wait();
        runtime.join().unwrap();
        task.join().unwrap();

        let loaded = store.load(&id).unwrap();
        assert_eq!(
            loaded.provider_binding.conversation,
            crate::provider::ProviderConversationState::Codex {
                thread_id: Some("thread-new".to_string())
            }
        );
        assert_eq!(loaded.pending_request_ids, vec!["req-pending"]);
        assert_eq!(loaded.task_state.projection.goals[0].id, "goal-2");
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn panel_log_and_detached_promotion_updates_do_not_overwrite_each_other() {
        let (base, store) = store("panel-promotion-atomic");
        let record = sample_record(&new_session_id(), "atomic");
        let id = record.meta.id.clone();
        store.save(&record).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let panel_store = store.clone();
        let panel_id = id.clone();
        let panel_barrier = Arc::clone(&barrier);
        let panel = std::thread::spawn(move || {
            panel_barrier.wait();
            panel_store
                .update_panel_log(
                    &panel_id,
                    json!({"schemaVersion": 2, "logSeq": 1, "log": [
                        {"id": 1, "kind": "you", "text": "new"}
                    ]}),
                )
                .unwrap();
        });
        let promotion_store = store.clone();
        let promotion_id = id.clone();
        let promotion_barrier = Arc::clone(&barrier);
        let promotion = std::thread::spawn(move || {
            promotion_barrier.wait();
            assert!(!promotion_store
                .record_task_promotion(
                    &promotion_id,
                    crate::task_state::TaskStatePromotionAudit {
                        harness_job_id: "harness-detached".to_string(),
                        source_event_id: "detached-event".to_string(),
                        fact_ids: Vec::new(),
                        accepted: true,
                        document_refs: Vec::new(),
                        memory_refs: Vec::new(),
                        timestamp: 1,
                    },
                )
                .unwrap());
        });
        barrier.wait();
        panel.join().unwrap();
        promotion.join().unwrap();

        let loaded = store.load(&id).unwrap();
        assert_eq!(loaded.panel_log["log"][0]["text"], "new");
        assert_eq!(loaded.task_state.promotion_audits.len(), 1);
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn rewind_uses_client_turn_anchor_and_legacy_prefix_fails_closed() {
        let (base, store) = store("rewind-anchor");
        let record = sample_record(&new_session_id(), "rewind");
        let id = record.meta.id.clone();
        store.save(&record).unwrap();
        let first_turn = "33333333-3333-4333-8333-333333333333";
        let second_turn = "44444444-4444-4444-8444-444444444444";
        let first = store
            .append_task_event(
                &id,
                None,
                semantic_goal_event(first_turn, "req-first", 0, "first"),
            )
            .unwrap();
        store
            .append_task_event(
                &id,
                first.leaf_id.as_deref(),
                semantic_goal_event(second_turn, "req-second", 1, "second"),
            )
            .unwrap();

        store
            .move_task_leaf_for_rewind(
                &id,
                json!({"schemaVersion": 2, "logSeq": 1, "log": [{
                    "id": 1,
                    "kind": "you",
                    "text": "first",
                    "clientTurnId": first_turn
                }]}),
            )
            .unwrap();
        let rewound = store.load(&id).unwrap();
        assert_eq!(rewound.task_state.events.len(), 2);
        assert_eq!(rewound.task_state.projection.goals.len(), 1);
        assert_eq!(rewound.task_state.projection.goals[0].id, "first");
        assert_eq!(
            rewound.provider_binding.conversation,
            crate::provider::ProviderConversationState::Codex { thread_id: None }
        );
        assert!(rewound.pending_request_ids.is_empty());
        assert!(rewound.context_state.instruction_epoch >= 2);

        store
            .move_task_leaf_for_rewind(
                &id,
                json!({"schemaVersion": 2, "logSeq": 1, "log": [{
                    "id": 1, "kind": "you", "text": "legacy"
                }]}),
            )
            .unwrap();
        let legacy = store.load(&id).unwrap();
        assert!(legacy.task_state.leaf_id.is_none());
        assert_eq!(
            legacy.task_state.projection,
            crate::task_state::ActiveTaskProjection::default()
        );
        assert_eq!(legacy.task_state.events.len(), 2);
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn rewind_anchors_a_map_request_id_to_its_native_client_turn() {
        let (base, store) = store("rewind-map-request");
        let record = sample_record(&new_session_id(), "map rewind");
        let id = record.meta.id.clone();
        store.save(&record).unwrap();
        let first_turn = "55555555-5555-4555-8555-555555555555";
        let second_turn = "66666666-6666-4666-8666-666666666666";
        let first = store
            .append_task_event(
                &id,
                None,
                semantic_goal_event(first_turn, "map-first", 0, "first"),
            )
            .unwrap();
        store
            .append_task_event(
                &id,
                first.leaf_id.as_deref(),
                semantic_goal_event(second_turn, "map-second", 1, "second"),
            )
            .unwrap();

        // Map "you" rows carry only the request id the run started with.
        store
            .move_task_leaf_for_rewind(
                &id,
                json!({"schemaVersion": 2, "logSeq": 1, "log": [{
                    "id": 1,
                    "kind": "you",
                    "text": "first",
                    "requestId": "map-first"
                }]}),
            )
            .unwrap();
        let rewound = store.load(&id).unwrap();
        assert_eq!(rewound.task_state.events.len(), 2);
        assert_eq!(rewound.task_state.projection.goals.len(), 1);
        assert_eq!(rewound.task_state.projection.goals[0].id, "first");

        // An unknown request id (a run that never compiled task state) fails
        // closed like a legacy prefix instead of guessing a branch.
        store
            .move_task_leaf_for_rewind(
                &id,
                json!({"schemaVersion": 2, "logSeq": 1, "log": [{
                    "id": 1,
                    "kind": "you",
                    "text": "first",
                    "requestId": "map-unknown"
                }]}),
            )
            .unwrap();
        let unknown = store.load(&id).unwrap();
        assert!(unknown.task_state.leaf_id.is_none());
        assert_eq!(
            unknown.task_state.projection,
            crate::task_state::ActiveTaskProjection::default()
        );
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn restart_recovery_pauses_active_autonomous_runs_without_changing_checkpoint() {
        let (base, store) = store("autonomous-restart");
        let mut record = sample_record(&new_session_id(), "장시간 작업");
        let checkpoint = crate::provider::ProviderConversationState::Codex {
            thread_id: Some("thread-confirmed".to_string()),
        };
        record.provider_binding.conversation = checkpoint.clone();
        let mut run = crate::autonomous::AutonomousRunState::new(
            "긴 작업".to_string(),
            "turn-1".to_string(),
            "req-auto".to_string(),
            record.meta.project.clone(),
            "revision-1".to_string(),
            Default::default(),
            now_unix_millis(),
        );
        run.last_checkpoint = Some(checkpoint.clone());
        record.autonomous_run = Some(run);
        store.save(&record).unwrap();

        assert_eq!(store.recover_interrupted_autonomous_runs().unwrap(), 1);

        let recovered = store.load(&record.meta.id).unwrap();
        let run = recovered.autonomous_run.unwrap();
        assert_eq!(
            run.status,
            crate::autonomous::AutonomousRunStatus::PausedAfterRestart
        );
        assert_eq!(
            run.pause_reason,
            Some(crate::autonomous::AutonomousPauseReason::Restart)
        );
        assert_eq!(run.last_checkpoint, Some(checkpoint.clone()));
        assert_eq!(recovered.provider_binding.conversation, checkpoint);
        assert!(run.active_started_at.is_none());
        assert!(run.blocker.unwrap().contains("명시적으로 계속"));
        assert_eq!(store.recover_interrupted_autonomous_runs().unwrap(), 0);
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn restart_recovery_leaves_terminal_autonomous_runs_unchanged() {
        let (base, store) = store("autonomous-terminal");
        let mut record = sample_record(&new_session_id(), "완료 작업");
        let mut run = crate::autonomous::AutonomousRunState::new(
            "완료 목표".to_string(),
            "turn-2".to_string(),
            "req-done".to_string(),
            record.meta.project.clone(),
            "revision-2".to_string(),
            Default::default(),
            now_unix_millis(),
        );
        run.status = crate::autonomous::AutonomousRunStatus::Completed;
        record.autonomous_run = Some(run.clone());
        store.save(&record).unwrap();

        assert_eq!(store.recover_interrupted_autonomous_runs().unwrap(), 0);
        assert_eq!(
            store.load(&record.meta.id).unwrap().autonomous_run,
            Some(run)
        );
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn new_session_id_is_a_well_formed_unique_v4_uuid() {
        let a = new_session_id();
        let b = new_session_id();
        assert_ne!(a, b);
        // 8-4-4-4-12 hex with version 4 and RFC-4122 variant.
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(a.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
        assert!(parts[2].starts_with('4'), "version nibble must be 4");
        assert!(
            matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
            "variant nibble must be RFC-4122"
        );
    }

    #[test]
    fn short_session_ids_differ_between_sessions_created_back_to_back() {
        let ids: Vec<String> = (0..64).map(|_| new_session_id()).collect();
        let prefixes: BTreeSet<&str> = ids.iter().map(|id| short_session_id(id)).collect();
        assert_eq!(prefixes.len(), ids.len(), "{ids:?}");
        assert!(prefixes.iter().all(|prefix| prefix.len() == 8));
    }

    #[test]
    fn short_session_id_keeps_a_shorter_id_whole() {
        assert_eq!(short_session_id("eps-1"), "eps-1");
        assert_eq!(short_session_id(""), "");
        assert_eq!(short_session_id("세션-아이디-한글"), "세션-아이디-한글");
    }

    fn project(id: &str, workspace: Option<&str>) -> SessionProject {
        SessionProject {
            name: "mymap".to_string(),
            id: crate::project_id::ProjectId::from_stored(id),
            workspace_id: workspace.map(str::to_string),
        }
    }

    fn index_entry(store: &SessionStore, id: &str) -> SessionMeta {
        store
            .list()
            .unwrap()
            .into_iter()
            .find(|meta| meta.id == id)
            .unwrap()
    }

    #[test]
    fn a_stale_save_never_undoes_a_backfill() {
        let (base, store) = store("stale-save-backfill");
        let record = sample_record("s1", "legacy");
        store.save(&record).unwrap();
        // Loaded before the backfill, saved after it.
        let stale = store.load("s1").unwrap();
        assert_eq!(stale.meta.project_id, None);
        store
            .update_project_id(
                "s1",
                &crate::project_id::ProjectId::from_stored("id-1"),
                Some("ws-1"),
            )
            .unwrap();

        store.save(&stale).unwrap();

        let reloaded = store.load("s1").unwrap();
        assert_eq!(reloaded.meta.project_id.as_deref(), Some("id-1"));
        assert_eq!(reloaded.meta.workspace_id.as_deref(), Some("ws-1"));
        let listed = index_entry(&store, "s1");
        assert_eq!(listed.project_id.as_deref(), Some("id-1"));
        assert_eq!(listed.workspace_id.as_deref(), Some("ws-1"));
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn a_second_rebind_of_the_same_move_succeeds_unchanged() {
        let (base, store) = store("rebind-twice");
        let mut record = sample_record("s1", "moving");
        record.meta.project_id = Some("old-id".to_string());
        record.meta.workspace_id = Some("ws".to_string());
        store.save(&record).unwrap();
        let old = crate::project_id::ProjectId::from_stored("old-id");
        let new = crate::project_id::ProjectId::from_stored("new-id");

        store.rebind_project("s1", &old, &new, "ws", None).unwrap();
        let bytes = fs::read(store.record_path("s1")).unwrap();
        let again = store.rebind_project("s1", &old, &new, "ws", None).unwrap();

        assert_eq!(again.meta.project_id.as_deref(), Some("new-id"));
        assert_eq!(fs::read(store.record_path("s1")).unwrap(), bytes);
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn a_bound_session_changes_project_only_through_a_rebind() {
        let (base, store) = store("bound-project-refusal");
        let record = sample_record("s1", "bound");
        store.save(&record).unwrap();
        store
            .update_project_id(
                "s1",
                &crate::project_id::ProjectId::from_stored("id-1"),
                None,
            )
            .unwrap();
        let mut moved = store.load("s1").unwrap();
        moved.meta.project_id = Some("id-2".to_string());

        assert!(store.save(&moved).is_err());
        assert!(store
            .update_project_id(
                "s1",
                &crate::project_id::ProjectId::from_stored("id-2"),
                None
            )
            .is_err());
        assert_eq!(
            store.load("s1").unwrap().meta.project_id.as_deref(),
            Some("id-1")
        );
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn new_sessions_take_their_project_or_their_parents() {
        let binding = sample_record("x", "x").provider_binding;
        let open = project("open-id", Some("open-ws"));

        let eps = SessionMeta::new_for(SessionKind::Eps, "대화", &binding, &open, None);
        assert_eq!(eps.project, "mymap");
        assert_eq!(eps.project_id.as_deref(), Some("open-id"));
        assert_eq!(eps.workspace_id.as_deref(), Some("open-ws"));

        let map = SessionMeta::new_for(SessionKind::Map, "맵", &binding, &open, None);
        assert_eq!(map.project, "open-id");
        assert_eq!(map.project_id.as_deref(), Some("open-id"));

        // A team Map session of an EPS session carries that session's project.
        let mut parent = eps.clone();
        parent.project_id = Some("parent-id".to_string());
        parent.workspace_id = Some("parent-ws".to_string());
        let team = SessionMeta::new_for(SessionKind::Map, "팀", &binding, &open, Some(&parent));
        assert_eq!(team.project_id.as_deref(), Some("parent-id"));
        assert_eq!(team.workspace_id.as_deref(), Some("parent-ws"));
        assert_eq!(team.project, "parent-id");

        // A worker is its parent's project, legacy or not.
        let worker = SessionMeta::eps_child_of("작업자", &binding, &parent);
        assert_eq!(worker.project, parent.project);
        assert_eq!(worker.project_id.as_deref(), Some("parent-id"));
        assert_eq!(worker.workspace_id.as_deref(), Some("parent-ws"));
        let legacy_parent = sample_record("legacy", "legacy").meta;
        let legacy_worker = SessionMeta::eps_child_of("작업자", &binding, &legacy_parent);
        assert_eq!(legacy_worker.project_id, None);
        assert_eq!(legacy_worker.project, "mymap");

        // A parent that predates ids passes nothing on; the project decides.
        let team_of_legacy = SessionMeta::new_for(
            SessionKind::Map,
            "팀",
            &binding,
            &open,
            Some(&legacy_parent),
        );
        assert_eq!(team_of_legacy.project_id.as_deref(), Some("open-id"));
        assert_eq!(team_of_legacy.workspace_id.as_deref(), Some("open-ws"));
    }

    #[test]
    fn a_rebind_that_cannot_write_restores_every_file() {
        let (base, store) = store("rebind-rollback");
        let mut record = sample_record("s1", "moving");
        record.meta.project_id = Some("old-id".to_string());
        record.meta.workspace_id = Some("ws".to_string());
        record.pending_request_ids = vec!["req-1".to_string()];
        store.save(&record).unwrap();
        let journal_dir = store.dirs.app_data().join("journal");
        fs::create_dir_all(&journal_dir).unwrap();
        let old_map = base.join("old").join("maps").join("a.scx");
        let journal = crate::journal::Journal {
            request_id: "req-1".to_string(),
            entries: vec![crate::journal::JournalEntry {
                id: "e".to_string(),
                seq: 1,
                tool: crate::journal::WriteTool::FileWrite,
                target: crate::journal::JournalTarget::Map {
                    path: old_map.to_string_lossy().into_owned(),
                    summary: "s".to_string(),
                },
                before: crate::journal::Snapshot::Created,
                after: crate::journal::Snapshot::Created,
                ts: 1,
            }],
        };
        let journal_path = journal_dir.join("req-1.json");
        fs::write(&journal_path, serde_json::to_vec_pretty(&journal).unwrap()).unwrap();
        let journal_before = fs::read(&journal_path).unwrap();
        let record_path = store.record_path("s1");
        let record_before = fs::read(&record_path).unwrap();
        // The session index cannot be replaced: a directory stands in its way.
        let index_path = store.sessions_dir.join(INDEX_FILE);
        let index_before = fs::read(&index_path).unwrap();
        fs::remove_file(&index_path).unwrap();
        fs::create_dir(&index_path).unwrap();
        fs::write(index_path.join("block"), b"x").unwrap();

        let rewrite = crate::project_rebind::PathRewrite::new(&base.join("old"), &base.join("new"));
        let result = store.rebind_project(
            "s1",
            &crate::project_id::ProjectId::from_stored("old-id"),
            &crate::project_id::ProjectId::from_stored("new-id"),
            "ws",
            Some(&rewrite),
        );

        assert!(result.is_err());
        assert_eq!(fs::read(&journal_path).unwrap(), journal_before);
        assert_eq!(fs::read(&record_path).unwrap(), record_before);
        fs::remove_dir_all(&index_path).unwrap();
        fs::write(&index_path, index_before).unwrap();
        fs::remove_dir_all(base).ok();
    }
}

#[cfg(test)]
mod team_task_tests {
    use super::*;
    use crate::team::{TeamTask, TeamTaskStatus};

    fn store(tag: &str) -> (PathBuf, SessionStore) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("eud-agent-team-test-{tag}-{nanos}"));
        fs::create_dir_all(&base).unwrap();
        let dirs = DataDirs::from_bases(&base.join("roaming"), &base.join("local"));
        (base, SessionStore::new(&dirs))
    }

    fn record(id: &str, kind: SessionKind, team_parent: Option<&str>) -> SessionRecord {
        let binding = crate::provider::ProviderBinding::new(
            crate::provider::ProviderId::Codex,
            "gpt-test".to_string(),
            None,
        )
        .unwrap();
        SessionRecord {
            meta: SessionMeta {
                id: id.to_string(),
                name: id.to_string(),
                project: "project".to_string(),
                kind,
                provider: binding.provider,
                model: binding.model.clone(),
                created_at: 1,
                last_conversation_at: 1_000,
                team_parent: team_parent.map(str::to_string),
                worker_parent: None,
                project_id: None,
                workspace_id: None,
            },
            provider_binding: binding,
            pending_request_ids: Vec::new(),
            context_usage: None,
            panel_log: serde_json::Value::Null,
            context_state: Default::default(),
            task_state: Default::default(),
            autonomous_run: None,

            team_tasks: Vec::new(),
            workers: Vec::new(),
        }
    }

    fn task(id: &str, map_session_id: &str, status: TeamTaskStatus) -> TeamTask {
        TeamTask {
            id: id.to_string(),
            parent_request_id: "req".to_string(),
            map_session_id: map_session_id.to_string(),
            map_request_id: Some(format!("map-{id}")),
            goal: "goal".to_string(),
            layers: vec![crate::map_model::MapLayer::Terrain],
            selection_ids: vec!["sel".to_string()],
            location_ids: vec![3],
            source_map_sha256_at_create: "a".repeat(64),
            status,
            candidate: None,
            applied_source_sha256: None,
            applied_by: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn team_tasks_persist_on_eps_sessions_and_resolve_by_map_session() {
        let (base, sessions) = store("persist");
        sessions
            .save(&record("eps", SessionKind::Eps, None))
            .unwrap();
        sessions
            .save(&record("map-team", SessionKind::Map, Some("eps")))
            .unwrap();
        sessions
            .upsert_team_task("eps", task("t1", "map-team", TeamTaskStatus::Queued))
            .unwrap();
        sessions
            .upsert_team_task("eps", task("t1", "map-team", TeamTaskStatus::Running))
            .unwrap();
        let loaded = sessions.load("eps").unwrap();
        assert_eq!(loaded.team_tasks.len(), 1);
        assert_eq!(loaded.team_tasks[0].status, TeamTaskStatus::Running);
        assert!(sessions
            .upsert_team_task("map-team", task("t2", "map-team", TeamTaskStatus::Queued))
            .is_err());

        let updated = sessions
            .update_team_task("eps", "t1", |task| {
                task.status = TeamTaskStatus::CandidateReady;
                true
            })
            .unwrap()
            .unwrap();
        assert_eq!(updated.status, TeamTaskStatus::CandidateReady);
        assert!(updated.updated_at >= 1);
        assert!(sessions
            .update_team_task("eps", "missing", |_| true)
            .unwrap()
            .is_none());

        let by_map = sessions.team_tasks_for_map_session("map-team").unwrap();
        assert_eq!(by_map.len(), 1);
        assert_eq!(by_map[0].0, "eps");
        assert_eq!(
            sessions.team_session_of("eps").unwrap().map(|meta| meta.id),
            Some("map-team".to_string())
        );
        assert!(sessions.team_session_of("map-team").unwrap().is_none());
        assert_eq!(
            sessions
                .load("map-team")
                .unwrap()
                .meta
                .team_parent
                .as_deref(),
            Some("eps")
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn startup_interrupts_running_tasks_and_keeps_only_valid_candidates() {
        let (base, sessions) = store("restart");
        sessions
            .save(&record("eps", SessionKind::Eps, None))
            .unwrap();
        sessions
            .save(&record("map-team", SessionKind::Map, Some("eps")))
            .unwrap();
        for (id, status) in [
            ("queued", TeamTaskStatus::Queued),
            ("running", TeamTaskStatus::Running),
            ("ready-valid", TeamTaskStatus::CandidateReady),
            ("ready-stale", TeamTaskStatus::CandidateReady),
            ("applied", TeamTaskStatus::Applied),
        ] {
            sessions
                .upsert_team_task("eps", task(id, "map-team", status))
                .unwrap();
        }
        // Its Map session was deleted: discarded without asking the callback.
        sessions
            .upsert_team_task(
                "eps",
                task("ready-orphan", "map-gone", TeamTaskStatus::CandidateReady),
            )
            .unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let recovered = sessions
            .recover_interrupted_team_tasks(|task, map_session| {
                // The store lock is held: the callback gets the Map session
                // record instead of loading it (which deadlocked startup).
                assert_eq!(map_session.meta.id, task.map_session_id);
                assert_eq!(map_session.meta.kind, SessionKind::Map);
                asked.lock().unwrap().push(task.id.clone());
                task.id == "ready-valid"
            })
            .unwrap();
        assert_eq!(asked.into_inner().unwrap(), ["ready-valid", "ready-stale"]);
        assert_eq!(recovered.changed, 4);
        assert_eq!(
            recovered
                .interrupted
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["queued", "running"]
        );
        let tasks = sessions.load("eps").unwrap().team_tasks;
        let status = |id: &str| {
            tasks
                .iter()
                .find(|task| task.id == id)
                .unwrap()
                .status
                .clone()
        };
        assert_eq!(status("queued"), TeamTaskStatus::Interrupted);
        assert_eq!(status("running"), TeamTaskStatus::Interrupted);
        assert_eq!(status("ready-valid"), TeamTaskStatus::CandidateReady);
        assert_eq!(status("ready-stale"), TeamTaskStatus::Discarded);
        assert_eq!(status("ready-orphan"), TeamTaskStatus::Discarded);
        assert_eq!(status("applied"), TeamTaskStatus::Applied);
        let repeat = sessions
            .recover_interrupted_team_tasks(|_, _| true)
            .unwrap();
        assert_eq!(repeat.changed, 0);
        assert!(repeat.interrupted.is_empty());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resetting_a_provider_conversation_keeps_everything_but_the_thread() {
        let (base, sessions) = store("conversation-reset");
        let mut map = record("map-team", SessionKind::Map, Some("eps"));
        map.provider_binding.conversation = crate::provider::ProviderConversationState::Codex {
            thread_id: Some("thread-1".to_string()),
        };
        map.panel_log = serde_json::json!({"log": [{"id": 1, "kind": "you", "text": "hi"}]});
        sessions.save(&map).unwrap();
        sessions.reset_provider_conversation("map-team").unwrap();
        let loaded = sessions.load("map-team").unwrap();
        assert_eq!(
            loaded.provider_binding.conversation,
            crate::provider::ProviderConversationState::empty(map.provider_binding.provider)
        );
        assert_eq!(loaded.panel_log, map.panel_log);
        assert_eq!(loaded.meta.team_parent.as_deref(), Some("eps"));
        let _ = fs::remove_dir_all(base);
    }
}

#[cfg(test)]
mod worker_tests {
    use super::*;
    use crate::worker::{WorkerRecord, WorkerStatus};

    fn store(tag: &str) -> (PathBuf, SessionStore) {
        let base = std::env::temp_dir().join(format!(
            "eud-agent-worker-store-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&base).unwrap();
        let dirs = DataDirs::from_bases(&base.join("roaming"), &base.join("local"));
        (base, SessionStore::new(&dirs))
    }

    fn parent(workers: Vec<WorkerRecord>) -> SessionRecord {
        let binding = crate::provider::ProviderBinding::new(
            crate::provider::ProviderId::Codex,
            "gpt-test".to_string(),
            None,
        )
        .unwrap();
        SessionRecord {
            meta: SessionMeta {
                id: "parent".to_string(),
                name: "parent".to_string(),
                project: "project".to_string(),
                kind: SessionKind::Eps,
                provider: binding.provider,
                model: binding.model.clone(),
                created_at: 1,
                last_conversation_at: 1_000,
                team_parent: None,
                worker_parent: None,
                project_id: None,
                workspace_id: None,
            },
            provider_binding: binding,
            pending_request_ids: Vec::new(),
            context_usage: None,
            panel_log: serde_json::Value::Null,
            context_state: Default::default(),
            task_state: Default::default(),
            autonomous_run: None,
            team_tasks: Vec::new(),
            workers,
        }
    }

    fn worker(id: &str, status: WorkerStatus) -> WorkerRecord {
        let mut worker = WorkerRecord::new(
            format!("child-{id}"),
            "req".to_string(),
            id.to_string(),
            "goal".to_string(),
        );
        worker.id = id.to_string();
        worker.status = status;
        worker
    }

    fn status(sessions: &SessionStore, id: &str) -> WorkerStatus {
        sessions
            .load("parent")
            .unwrap()
            .workers
            .into_iter()
            .find(|worker| worker.id == id)
            .unwrap()
            .status
    }

    #[test]
    fn workers_and_the_worker_parent_round_trip_on_session_records() {
        let (base, sessions) = store("round-trip");
        sessions.save(&parent(Vec::new())).unwrap();
        sessions
            .add_worker("parent", worker("w1", WorkerStatus::Queued), 3)
            .unwrap()
            .unwrap();
        let running = sessions
            .update_worker("parent", "w1", |worker| {
                worker.status = WorkerStatus::Running;
                true
            })
            .unwrap()
            .unwrap();
        assert_eq!(running.status, WorkerStatus::Running);
        assert!(sessions
            .update_worker("parent", "missing", |_| true)
            .unwrap()
            .is_none());
        let mut child = parent(Vec::new());
        child.meta.id = "child".to_string();
        child.meta.worker_parent = Some("parent".to_string());
        sessions.save(&child).unwrap();
        assert_eq!(
            sessions
                .load("child")
                .unwrap()
                .meta
                .worker_parent
                .as_deref(),
            Some("parent")
        );
        assert_eq!(sessions.load("parent").unwrap().workers.len(), 1);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn startup_skips_idle_sessions_and_rechecks_changed_records() {
        let (base, sessions) = store("startup-index");
        let idle = parent(vec![worker("done", WorkerStatus::Settled)]);
        sessions.save(&idle).unwrap();
        fs::File::options()
            .write(true)
            .open(sessions.record_path(&idle.meta.id))
            .unwrap()
            .set_modified(SystemTime::now() - std::time::Duration::from_secs(60))
            .unwrap();
        assert!(sessions.recovery_plan().workers.is_empty());
        let cache = sessions.dirs.app_local_data().join("session-recovery-v1.json");
        let cached: serde_json::Value = serde_json::from_slice(&fs::read(&cache).unwrap()).unwrap();
        assert!(cached.get("parent").is_some());
        assert!(sessions.recovery_plan().workers.is_empty());
        sessions
            .save(&parent(vec![worker("live", WorkerStatus::Running)]))
            .unwrap();
        assert_eq!(sessions.recovery_plan().workers, vec![idle.meta.id]);
        fs::write(cache, b"bad cache").unwrap();
        assert_eq!(sessions.recover_interrupted_workers().unwrap(), 1);
        assert!(sessions.recovery_plan().workers.is_empty());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn startup_interrupts_queued_and_running_workers_only() {
        let (base, sessions) = store("restart");
        sessions
            .save(&parent(vec![
                worker("queued", WorkerStatus::Queued),
                worker("running", WorkerStatus::Running),
                worker("settled", WorkerStatus::Settled),
                worker("cancelled", WorkerStatus::Cancelled),
            ]))
            .unwrap();
        assert_eq!(sessions.recover_interrupted_workers().unwrap(), 2);
        assert_eq!(status(&sessions, "queued"), WorkerStatus::Interrupted);
        assert_eq!(status(&sessions, "running"), WorkerStatus::Interrupted);
        assert_eq!(status(&sessions, "settled"), WorkerStatus::Settled);
        assert_eq!(status(&sessions, "cancelled"), WorkerStatus::Cancelled);
        assert_eq!(sessions.recover_interrupted_workers().unwrap(), 0);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_parent_cancel_cancels_its_active_workers_and_names_the_running_ones() {
        let (base, sessions) = store("cascade");
        sessions
            .save(&parent(vec![
                worker("queued", WorkerStatus::Queued),
                worker("running", WorkerStatus::Running),
                worker("settled", WorkerStatus::Settled),
            ]))
            .unwrap();
        let before = sessions.cancel_active_workers("parent").unwrap();
        assert_eq!(
            before
                .iter()
                .map(|worker| (worker.id.as_str(), worker.status.label()))
                .collect::<Vec<_>>(),
            vec![("queued", "queued"), ("running", "running")]
        );
        assert_eq!(status(&sessions, "queued"), WorkerStatus::Cancelled);
        assert_eq!(status(&sessions, "running"), WorkerStatus::Cancelled);
        assert_eq!(status(&sessions, "settled"), WorkerStatus::Settled);
        assert!(sessions.cancel_active_workers("parent").unwrap().is_empty());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn parallel_adds_never_exceed_the_active_worker_limit() {
        let (base, sessions) = store("limit");
        sessions.save(&parent(Vec::new())).unwrap();
        let accepted = std::thread::scope(|scope| {
            let handles = (0..8)
                .map(|index| {
                    let sessions = &sessions;
                    scope.spawn(move || {
                        sessions
                            .add_worker(
                                "parent",
                                worker(&format!("w{index}"), WorkerStatus::Queued),
                                3,
                            )
                            .unwrap()
                            .is_ok()
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .filter(|accepted| *accepted)
                .count()
        });
        assert_eq!(accepted, 3);
        assert_eq!(sessions.load("parent").unwrap().workers.len(), 3);
        // A finished worker no longer counts against the limit.
        let first = sessions.load("parent").unwrap().workers[0].id.clone();
        sessions
            .update_worker("parent", &first, |worker| {
                worker.status = WorkerStatus::Settled;
                true
            })
            .unwrap();
        assert_eq!(
            sessions
                .add_worker("parent", worker("late", WorkerStatus::Queued), 3)
                .unwrap(),
            Ok(())
        );
        assert_eq!(
            sessions
                .add_worker("parent", worker("over", WorkerStatus::Queued), 3)
                .unwrap(),
            Err(3)
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn reporting_marks_only_the_shown_finished_workers() {
        let (base, sessions) = store("reported");
        sessions
            .save(&parent(vec![
                worker("running", WorkerStatus::Running),
                worker("settled", WorkerStatus::Settled),
                worker(
                    "failed",
                    WorkerStatus::Failed {
                        reason: "x".to_string(),
                    },
                ),
            ]))
            .unwrap();
        sessions
            .mark_workers_reported("parent", &["running".to_string(), "settled".to_string()])
            .unwrap();
        let workers = sessions.load("parent").unwrap().workers;
        let reported = |id: &str| workers.iter().find(|w| w.id == id).unwrap().reported;
        assert!(!reported("running"), "an active worker is never reported");
        assert!(reported("settled"));
        assert!(
            !reported("failed"),
            "a settlement the turn did not show stays unreported"
        );
        let _ = fs::remove_dir_all(base);
    }
}
