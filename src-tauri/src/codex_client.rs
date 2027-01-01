//! Official Codex CLI app-server transport.
//!
//! The generic engine owns prompt policy and EUD authority. This module owns only
//! app-owned Codex executable/profile resolution, JSON-RPC transport, model catalog,
//! thread start/resume/cancel/compaction, sandbox profiles, MCP mediation, and event parsing.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use thiserror::Error;
use tokio::time;

use crate::{
    ipc,
    provider_runtime::{AgentTurnInput, WorkspaceAccess},
};

const APP_SERVER_STDERR_TAIL_LIMIT: usize = 4 * 1024;
const APP_SERVER_EXIT_DIAGNOSTIC_WAIT: Duration = Duration::from_millis(50);
pub(crate) const LARGE_CONTEXT_WINDOW_TOKENS: i64 = 1_000_000;
const LARGE_CONTEXT_AUTO_COMPACT_TOKENS: i64 = 900_000;

/// Windows `CREATE_NO_WINDOW` process-creation flag. The GUI app is windowless,
/// so spawning the `codex.cmd` batch shim would otherwise flash a console window
/// for every turn; applied at each codex spawn to keep the agent headless.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CodexError {
    #[error("codex command not found: {0}")]
    NotFound(String),
}

pub fn resolve_codex_cmd_for(
    dirs: &crate::config::DataDirs,
    config: &crate::config::Config,
) -> Result<PathBuf, CodexError> {
    if let Some(path) = config
        .providers
        .codex
        .executable_override
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path).ok_or_else(|| {
            CodexError::NotFound("configured Codex executable is unavailable".to_string())
        });
    }
    match app_managed_codex_bin(&dirs.codex_bin_dir()) {
        Ok(Some(path)) => return Ok(path),
        Ok(None) => {}
        Err(component) => {
            return Err(CodexError::NotFound(format!(
                "app-installed Codex distribution is incomplete: {}",
                component.display()
            )))
        }
    }
    which::which("codex").map_err(|_| {
        CodexError::NotFound(
            "Codex is not installed in the app profile and is unavailable on PATH".to_string(),
        )
    })
}

pub fn ensure_codex_profile(dirs: &crate::config::DataDirs) -> Result<(), String> {
    std::fs::create_dir_all(dirs.codex_home_dir())
        .map_err(|_| "provider profile cannot be created".to_string())?;
    crate::provider_secrets::harden_private_path_if_needed(&dirs.codex_home_dir())?;
    // `model_supports_reasoning_summaries` lives here, not in a `-c` override:
    // Codex 0.179 dropped the key and refuses to start when `-c` names it,
    // while an unknown key in config.toml is only a warning. Older releases
    // still read it from here.
    let config = b"cli_auth_credentials_store = \"file\"\n\
skills.include_instructions = false\n\
project_doc_max_bytes = 0\n\
model_supports_reasoning_summaries = true\n";
    let path = dirs.codex_home_dir().join("config.toml");
    // Keep the managed profile hermetic, but retain Codex's successful provisioning.
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err("provider profile cannot be read".to_string()),
    };
    let elevated = existing
        .parse::<toml::Table>()
        .map_err(|_| "provider profile contains invalid TOML".to_string())?
        .get("windows")
        .and_then(|w| w.get("sandbox"))
        .and_then(toml::Value::as_str)
        == Some("elevated");
    let mut managed = config.to_vec();
    if elevated {
        managed.extend_from_slice(b"\n[windows]\nsandbox = \"elevated\"\n");
    }
    if existing.as_bytes() != managed {
        crate::memory::write_atomic_bytes(&path, &managed)
            .map_err(|_| "provider profile cannot be written".to_string())?;
    }
    crate::provider_secrets::harden_private_path_if_needed(&path)
}

#[cfg(windows)]
pub async fn repair_windows_sandbox(dirs: &crate::config::DataDirs) -> Result<(), String> {
    let launch = resolve_codex_launch_config(dirs).map_err(|e| e.message)?;
    let shell = PathBuf::from(std::env::var_os("SystemRoot").ok_or("missing SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let output = tokio::process::Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("codex_sandbox_repair.ps1"),
        ])
        .env("EUD_CODEX_PATH", &launch.executable)
        .env("CODEX_HOME", &launch.profile_dir)
        .current_dir(&launch.profile_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stdout);
        return Err(if detail.trim().is_empty() {
            format!("sandbox repair failed ({})", output.status)
        } else {
            detail.trim().to_owned()
        });
    }
    time::timeout(Duration::from_secs(20), async {
        let (mut client, _events) = CodexAppServerClient::spawn_app_server(
            &launch.profile_dir,
            &launch,
            None,
            WorkspaceAccess::Read,
            true,
            None,
        )
        .await
        .map_err(|e| e.message)?;
        client.ensure_initialized().await.map_err(|e| e.message)?;
        if client
            .windows_sandbox_ready()
            .await
            .map_err(|e| e.message)?
        {
            Ok(())
        } else {
            Err("sandbox_not_ready".to_string())
        }
    })
    .await
    .map_err(|_| "readiness_timeout".to_string())?
}

#[derive(Debug, Clone)]
pub struct CodexLaunchConfig {
    pub executable: PathBuf,
    pub executable_args: Vec<std::ffi::OsString>,
    pub profile_dir: PathBuf,
    pub large_context_models: std::collections::BTreeSet<String>,
}

pub fn resolve_codex_launch_config(
    dirs: &crate::config::DataDirs,
) -> Result<CodexLaunchConfig, AppServerError> {
    ensure_codex_profile(dirs).map_err(AppServerError::new)?;
    let config = dirs
        .load_config()
        .map_err(|_| AppServerError::new("provider_protocol_changed"))?;
    let executable = resolve_codex_cmd_for(dirs, &config)
        .map_err(|error| AppServerError::new(error.to_string()))?;
    Ok(CodexLaunchConfig {
        executable,
        executable_args: Vec::new(),
        profile_dir: dirs.codex_home_dir(),
        large_context_models: config.providers.codex.large_context_models,
    })
}

fn app_managed_codex_bin(bin_dir: &Path) -> Result<Option<PathBuf>, PathBuf> {
    let codex = bin_dir.join(crate::bootstrap::CODEX_BIN_FILENAME);
    if !codex.is_file() {
        return Ok(None);
    }
    let host = bin_dir.join(crate::bootstrap::CODEX_CODE_MODE_HOST_FILENAME);
    if !host.is_file() {
        return Err(host);
    }
    let sandbox = bin_dir.join(crate::bootstrap::CODEX_SANDBOX_SETUP_FILENAME);
    if !sandbox.is_file() {
        return Err(sandbox);
    }
    Ok(Some(codex))
}

#[derive(Debug)]
pub enum AppServerEvent {
    ThreadStarted {
        thread_id: String,
    },
    TurnStarted {
        turn_id: String,
    },
    ReasoningDelta(String),
    AnswerDelta(String),
    ItemStarted {
        item_id: Option<String>,
    },
    ItemCompleted {
        item_id: Option<String>,
    },
    ContextCompactionStarted {
        turn_id: Option<String>,
    },
    ContextCompactionCompleted,
    /// A tool-like thread item opened (mcpToolCall / commandExecution /
    /// webSearch) — carries the tool name + argument text so the panel can
    /// render a live Tool card (EUD-068 classification, ported from v1).
    ToolCallStarted {
        item_id: Option<String>,
        mcp_server: Option<String>,
        name: String,
        args: Option<String>,
    },
    /// The matching tool-like thread item completed — result text + status
    /// ("completed" vs failed/declined) for the Tool card flip.
    ToolCallCompleted {
        item_id: Option<String>,
        mcp_server: Option<String>,
        name: String,
        result: Option<String>,
        status: Option<String>,
    },
    TokenUsageUpdated {
        turn_id: String,
        token_usage: ipc::ContextUsage,
    },
    TurnComplete,
    Error(String),
    /// The active turn accepted a message the user sent mid-turn
    /// (`turn/steer`). Sent on the event stream, after every event the
    /// app-server sent before accepting it, so the panel places it in order.
    SteerAccepted {
        turn_id: String,
        steer: crate::steer::SteerMessage,
    },
}

impl PartialEq for AppServerEvent {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::ThreadStarted { thread_id: left }, Self::ThreadStarted { thread_id: right }) => {
                left == right
            }
            (Self::TurnStarted { turn_id: left }, Self::TurnStarted { turn_id: right }) => {
                left == right
            }
            (
                Self::ContextCompactionStarted { turn_id: left },
                Self::ContextCompactionStarted { turn_id: right },
            ) => left == right,
            (Self::ContextCompactionCompleted, Self::ContextCompactionCompleted)
            | (Self::TurnComplete, Self::TurnComplete) => true,
            (Self::ReasoningDelta(left), Self::ReasoningDelta(right))
            | (Self::AnswerDelta(left), Self::AnswerDelta(right))
            | (Self::Error(left), Self::Error(right)) => left == right,
            (Self::ItemStarted { item_id: left }, Self::ItemStarted { item_id: right })
            | (Self::ItemCompleted { item_id: left }, Self::ItemCompleted { item_id: right }) => {
                left == right
            }
            (
                Self::ToolCallStarted {
                    item_id: left_id,
                    mcp_server: left_server,
                    name: left_name,
                    args: left_args,
                },
                Self::ToolCallStarted {
                    item_id: right_id,
                    mcp_server: right_server,
                    name: right_name,
                    args: right_args,
                },
            ) => {
                left_id == right_id
                    && left_server == right_server
                    && left_name == right_name
                    && left_args == right_args
            }
            (
                Self::ToolCallCompleted {
                    item_id: left_id,
                    mcp_server: left_server,
                    name: left_name,
                    result: left_result,
                    status: left_status,
                },
                Self::ToolCallCompleted {
                    item_id: right_id,
                    mcp_server: right_server,
                    name: right_name,
                    result: right_result,
                    status: right_status,
                },
            ) => {
                left_id == right_id
                    && left_server == right_server
                    && left_name == right_name
                    && left_result == right_result
                    && left_status == right_status
            }
            (
                Self::TokenUsageUpdated {
                    turn_id: left_id,
                    token_usage: left_usage,
                },
                Self::TokenUsageUpdated {
                    turn_id: right_id,
                    token_usage: right_usage,
                },
            ) => left_id == right_id && left_usage == right_usage,
            (
                Self::SteerAccepted {
                    turn_id: left_turn,
                    steer: left,
                },
                Self::SteerAccepted {
                    turn_id: right_turn,
                    steer: right,
                },
            ) => left_turn == right_turn && left == right,
            _ => false,
        }
    }
}

impl Eq for AppServerEvent {}

#[derive(Debug, Clone)]
pub struct AppServerError {
    pub message: String,
}

impl AppServerError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for AppServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for AppServerError {}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexReasoningEffortOption {
    pub reasoning_effort: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexModel {
    pub model: String,
    pub display_name: String,
    pub description: String,
    pub supported_reasoning_efforts: Vec<CodexReasoningEffortOption>,
    pub default_reasoning_effort: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodexModelSelection {
    pub model: String,
    pub reasoning_effort: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexModelListPage {
    data: Vec<CodexModel>,
    next_cursor: Option<String>,
}

type AppServerRequestResult = Result<serde_json::Value, AppServerError>;
type AppServerPending = std::sync::Arc<
    tokio::sync::Mutex<
        std::collections::HashMap<u64, tokio::sync::oneshot::Sender<AppServerRequestResult>>,
    >,
>;
type AppServerWriter<W> = std::sync::Arc<tokio::sync::Mutex<W>>;

struct AppServerReadContext<W> {
    writer: AppServerWriter<W>,
    pending: AppServerPending,
    events_tx: tokio::sync::mpsc::Sender<AppServerEvent>,
    thread_id: std::sync::Arc<tokio::sync::Mutex<Option<String>>>,
    thread_started: std::sync::Arc<tokio::sync::Notify>,
    turn_completed: tokio::sync::broadcast::Sender<()>,
    transport: std::sync::Arc<AppServerTransportState>,
    native_tools_enabled: bool,
    /// The app-server's cwd (the project root), against which native file
    /// changes are judged; unknown for in-memory test clients.
    root: Option<std::path::PathBuf>,
}
#[derive(Default)]
struct AppServerTransportState {
    #[cfg(windows)]
    sandbox_setup: tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<(), String>>>>,
    closed: std::sync::atomic::AtomicBool,
    exit_detail: std::sync::Mutex<Option<String>>,
    stderr_tail: std::sync::Mutex<Vec<u8>>,
    exit_observed: tokio::sync::Notify,
    closed_observed: tokio::sync::Notify,
}

impl AppServerTransportState {
    fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Acquire)
    }

    fn mark_closed(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        self.closed_observed.notify_waiters();
    }

    async fn wait_closed(&self) {
        loop {
            let closed = self.closed_observed.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if self.is_closed() {
                return;
            }
            closed.await;
        }
    }

    async fn wait_turn_completed(
        &self,
        completed: &mut tokio::sync::broadcast::Receiver<()>,
    ) -> Result<(), AppServerError> {
        tokio::select! {
            biased;
            result = completed.recv() => result.map_err(|error| AppServerError::new(format!("turn completion wait failed: {error}"))),
            _ = self.wait_closed() => Err(AppServerError::new(self.failure_message("app-server transport closed while awaiting turn completion"))),
        }
    }

    fn record_exit(&self, result: std::io::Result<std::process::ExitStatus>) {
        let detail = match result {
            Ok(status) => format!("app-server exited with {status}"),
            Err(error) => format!("failed waiting for app-server exit: {error}"),
        };
        *self
            .exit_detail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(detail);
        self.mark_closed();
        self.exit_observed.notify_waiters();
    }

    fn append_stderr(&self, bytes: &[u8]) {
        let mut tail = self
            .stderr_tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if bytes.len() >= APP_SERVER_STDERR_TAIL_LIMIT {
            tail.clear();
            tail.extend_from_slice(&bytes[bytes.len() - APP_SERVER_STDERR_TAIL_LIMIT..]);
            return;
        }
        let overflow = tail
            .len()
            .saturating_add(bytes.len())
            .saturating_sub(APP_SERVER_STDERR_TAIL_LIMIT);
        if overflow > 0 {
            tail.drain(..overflow);
        }
        tail.extend_from_slice(bytes);
    }

    async fn wait_for_exit_detail(&self) {
        if self
            .exit_detail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
        {
            return;
        }
        let _ = time::timeout(
            APP_SERVER_EXIT_DIAGNOSTIC_WAIT,
            self.exit_observed.notified(),
        )
        .await;
    }

    fn failure_message(&self, reason: &str) -> String {
        let exit_detail = self
            .exit_detail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let stderr_tail = self
            .stderr_tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let stderr_tail = String::from_utf8_lossy(&stderr_tail);
        let stderr_tail = stderr_tail.trim();

        let mut message = reason.to_string();
        if let Some(detail) = exit_detail {
            if detail != reason {
                message.push_str("; ");
                message.push_str(&detail);
            }
        }
        if !stderr_tail.is_empty() {
            message.push_str("; stderr: ");
            message.push_str(stderr_tail);
        }
        message.push_str("; app-server transport is closed");
        message
    }
}

struct AppServerProcess {
    waiter: tokio::task::JoinHandle<()>,
    stderr_reader: tokio::task::JoinHandle<()>,
    _job: crate::provider_process::WindowsJob,
}

impl Drop for AppServerProcess {
    fn drop(&mut self) {
        self.waiter.abort();
        self.stderr_reader.abort();
    }
}

pub struct CodexAppServerClient<R, W> {
    _reader: std::marker::PhantomData<R>,
    writer: AppServerWriter<W>,
    pending: AppServerPending,
    next_id: u64,
    initialized: bool,
    model_selection: Option<CodexModelSelection>,
    large_context_enabled: bool,
    mcp_server_url: Option<String>,
    thread_id: std::sync::Arc<tokio::sync::Mutex<Option<String>>>,
    thread_started: std::sync::Arc<tokio::sync::Notify>,
    turn_completed: tokio::sync::broadcast::Sender<()>,
    transport: std::sync::Arc<AppServerTransportState>,
    native_tools_enabled: bool,
    /// The event stream the reader feeds, held weakly so the stream still
    /// closes when the reader ends; steer acceptances are sent on it.
    events: tokio::sync::mpsc::WeakSender<AppServerEvent>,
    /// Steers a turn accepted, with that turn's id. The event announcing one
    /// can land after the turn's completion, which the adapter stops reading
    /// at; the adapter takes this list at turn end so none is left behind.
    accepted_steers: Vec<(String, crate::steer::SteerMessage)>,
    _process: Option<AppServerProcess>,
}

impl<R, W> CodexAppServerClient<R, W>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    pub fn new_with_stdio(
        reader: R,
        writer: W,
    ) -> (Self, tokio::sync::mpsc::Receiver<AppServerEvent>) {
        Self::new_with_stdio_policy(reader, writer, true, None)
    }

    fn new_with_stdio_policy(
        reader: R,
        writer: W,
        native_tools_enabled: bool,
        root: Option<std::path::PathBuf>,
    ) -> (Self, tokio::sync::mpsc::Receiver<AppServerEvent>) {
        let writer = std::sync::Arc::new(tokio::sync::Mutex::new(writer));
        let pending =
            std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
        let thread_id = std::sync::Arc::new(tokio::sync::Mutex::new(None));
        let thread_started = std::sync::Arc::new(tokio::sync::Notify::new());
        let transport = std::sync::Arc::new(AppServerTransportState::default());
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(128);
        let events = events_tx.downgrade();
        let (turn_completed, _) = tokio::sync::broadcast::channel(16);

        tokio::spawn(read_app_server_stdout(
            reader,
            AppServerReadContext {
                writer: std::sync::Arc::clone(&writer),
                pending: std::sync::Arc::clone(&pending),
                events_tx,
                thread_id: std::sync::Arc::clone(&thread_id),
                thread_started: std::sync::Arc::clone(&thread_started),
                turn_completed: turn_completed.clone(),
                transport: std::sync::Arc::clone(&transport),
                native_tools_enabled,
                root,
            },
        ));

        (
            Self {
                _reader: std::marker::PhantomData,
                writer,
                pending,
                next_id: 1,
                initialized: false,
                model_selection: None,
                large_context_enabled: false,
                mcp_server_url: None,
                thread_id,
                thread_started,
                turn_completed,
                transport,
                native_tools_enabled,
                events,
                accepted_steers: Vec::new(),
                _process: None,
            },
            events_rx,
        )
    }

    pub(crate) fn is_transport_closed(&self) -> bool {
        self.transport.is_closed()
    }

    async fn write_message(&self, value: serde_json::Value) -> Result<(), AppServerError> {
        if let Err(error) = write_json_rpc_line(&self.writer, value).await {
            self.transport.mark_closed();
            return Err(AppServerError::new(
                self.transport.failure_message(&error.message),
            ));
        }
        Ok(())
    }

    async fn ensure_initialized(&mut self) -> Result<(), AppServerError> {
        if self.initialized {
            return Ok(());
        }

        self.send_request(
            "initialize",
            serde_json::json!({
                "clientInfo": {
                    "name": "eud-agent",
                    "title": null,
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": null,
            }),
        )
        .await?;
        // Complete the app-server handshake before issuing model/thread
        // requests. The notification intentionally has no `id` or `params`.

        self.write_message(serde_json::json!({ "method": "initialized" }))
            .await?;
        self.initialized = true;
        Ok(())
    }
    /// Ensure the exact-root Windows sandbox backend is installed before a
    /// project thread can run. MXC can be ready without account setup;
    /// unsupported/denied setup fails closed instead of falling back to
    /// full-filesystem-read legacy workspace-write.
    #[cfg(windows)]
    pub async fn ensure_workspace_sandbox(&mut self, cwd: &Path) -> Result<(), AppServerError> {
        self.ensure_initialized().await?;
        if self.windows_sandbox_ready().await? {
            return Ok(());
        }

        // Subscribe before setupStart: the notification may precede its RPC response.
        let (tx, mut completed) = tokio::sync::oneshot::channel();
        *self.transport.sandbox_setup.lock().await = Some(tx);
        let result = time::timeout(Duration::from_secs(120), async {
            self.send_request(
                "windowsSandbox/setupStart",
                serde_json::json!({
                    "mode": "elevated",
                    "cwd": path_text(cwd)?,
                }),
            )
            .await?;

            loop {
                tokio::select! {
                    biased;
                    result = &mut completed => {
                        result.map_err(|_| AppServerError::new("setup channel closed"))?
                            .map_err(AppServerError::new)?;
                        if !self.windows_sandbox_ready().await? {
                            return Err(AppServerError::new("setup completed but sandbox is not ready"));
                        }
                        return Ok(());
                    }
                    _ = time::sleep(Duration::from_millis(500)) => {
                        if self.windows_sandbox_ready().await? {
                            return Ok(());
                        }
                    }
                }
            }
        }).await;
        self.transport.sandbox_setup.lock().await.take();
        result
            .unwrap_or_else(|_| Err(AppServerError::new("timed out after 120s")))
            .map_err(|err| {
                AppServerError::new(format!("codex_windows_sandbox_setup_failed: {err}"))
            })
    }

    #[cfg(not(windows))]
    pub async fn ensure_workspace_sandbox(&mut self, _cwd: &Path) -> Result<(), AppServerError> {
        Ok(())
    }

    #[cfg(windows)]
    async fn windows_sandbox_ready(&mut self) -> Result<bool, AppServerError> {
        let value = self
            .send_request("windowsSandbox/readiness", serde_json::Value::Null)
            .await?;
        Ok(value.get("status").and_then(serde_json::Value::as_str) == Some("ready"))
    }

    pub async fn list_models(&mut self) -> Result<Vec<CodexModel>, AppServerError> {
        self.ensure_initialized().await?;

        let mut models = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let result = self
                .send_request(
                    "model/list",
                    serde_json::json!({
                        "cursor": cursor,
                        "limit": 100,
                        "includeHidden": false,
                    }),
                )
                .await?;
            let page: CodexModelListPage = serde_json::from_value(result).map_err(|err| {
                AppServerError::new(format!("invalid model/list response: {err}"))
            })?;
            models.extend(page.data);

            match page.next_cursor {
                Some(next) if cursor.as_deref() != Some(next.as_str()) => cursor = Some(next),
                Some(_) => {
                    return Err(AppServerError::new(
                        "model/list returned a repeated pagination cursor",
                    ));
                }
                None => break,
            }
        }
        Ok(models)
    }

    pub(crate) fn set_model_selection(&mut self, selection: Option<CodexModelSelection>) {
        self.model_selection = selection;
    }
    pub(crate) fn set_large_context_enabled(&mut self, enabled: bool) {
        self.large_context_enabled = enabled;
    }

    pub async fn start_compaction(&mut self) -> Result<(), AppServerError> {
        self.ensure_initialized().await?;
        let thread_id = self
            .current_thread_id()
            .await
            .ok_or_else(|| AppServerError::new(crate::tr!("provider.codex_nothing_to_compact")))?;
        self.send_request(
            "thread/compact/start",
            serde_json::json!({ "threadId": thread_id }),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn resume_for_compaction(
        &mut self,
        workspace_root: &Path,
    ) -> Result<(), AppServerError> {
        self.ensure_initialized().await?;
        let thread_id = self
            .current_thread_id()
            .await
            .ok_or_else(|| AppServerError::new("no saved Codex thread to compact"))?;
        self.send_request(
            "thread/resume",
            thread_resume_params(
                &thread_id,
                Some(workspace_root),
                self.mcp_server_url.as_deref(),
                self.large_context_enabled,
                self.native_tools_enabled,
            )?,
        )
        .await?;
        Ok(())
    }

    pub async fn run_turn(&mut self, input: AgentTurnInput) -> Result<(), AppServerError> {
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(0_u64);
        let interrupted = self.run_turn_cancellable(input, cancel_rx, 0, None).await?;
        debug_assert!(!interrupted);
        Ok(())
    }

    /// Run one turn and interrupt it when `cancellation` advances past the
    /// generation captured by the caller. The app-server requires both ids for
    /// `turn/interrupt`; `turn/start` returns the authoritative turn id.
    ///
    /// Returns `true` only after the interrupted turn emits `turn/completed`, so
    /// callers can safely unlock their UI and start the next turn.
    ///
    /// A message queued in `steer` while the turn runs is sent with
    /// `turn/steer` against the active turn id; the app-server hands it to the
    /// model at its next step. A refused steer (a review or compaction turn, a
    /// turn that already finished) goes back to the inbox and steering stops
    /// for this turn, so the engine starts the next turn with it instead.
    pub async fn run_turn_cancellable(
        &mut self,
        input: AgentTurnInput,
        mut cancellation: tokio::sync::watch::Receiver<u64>,
        cancellation_generation: u64,
        steer: Option<crate::steer::SteerInbox>,
    ) -> Result<bool, AppServerError> {
        if *cancellation.borrow_and_update() != cancellation_generation {
            return Ok(true);
        }
        self.ensure_initialized().await?;

        let mut turn_completed = self.turn_completed.subscribe();

        let thread_id = match self.current_thread_id().await {
            Some(thread_id) => {
                self.send_request(
                    "thread/resume",
                    thread_resume_params(
                        &thread_id,
                        input.workspace_root.as_deref(),
                        self.mcp_server_url.as_deref(),
                        self.large_context_enabled,
                        self.native_tools_enabled,
                    )?,
                )
                .await?;
                thread_id
            }
            None => {
                self.send_request(
                    "thread/start",
                    thread_start_params(
                        input.workspace_root.as_deref(),
                        self.mcp_server_url.as_deref(),
                        self.large_context_enabled,
                        self.native_tools_enabled,
                    )?,
                )
                .await?;
                self.await_thread_started().await?
            }
        };

        let mut user_input = Vec::with_capacity(1 + input.image_paths.len());
        user_input.push(serde_json::json!({
            "type": "text",
            "text": input.text,
            "text_elements": [],
        }));
        user_input.extend(input.image_paths.into_iter().map(|path| {
            serde_json::json!({
                "type": "localImage",
                "path": path,
            })
        }));

        let mut params = serde_json::json!({
            "threadId": thread_id,
            "input": user_input,
        });
        if let Some(selection) = &self.model_selection {
            params["model"] = serde_json::json!(selection.model);
            params["effort"] = serde_json::json!(selection.reasoning_effort);
        }
        if let Some(output_schema) = input.output_schema {
            params["outputSchema"] = output_schema;
        }
        if let Some(workspace_root) = input.workspace_root.as_deref() {
            params["cwd"] = serde_json::json!(path_text(workspace_root)?);
        }
        let started = self.send_request("turn/start", params).await?;
        let turn_id = started
            .pointer("/turn/id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);

        if *cancellation.borrow() != cancellation_generation {
            if turn_completed.try_recv().is_ok() {
                return Ok(false);
            }
            let turn_id = turn_id.as_deref().ok_or_else(|| {
                AppServerError::new("turn/start response omitted turn.id; cannot interrupt")
            })?;
            self.send_request(
                "turn/interrupt",
                serde_json::json!({"threadId": thread_id, "turnId": turn_id}),
            )
            .await?;
            self.transport
                .wait_turn_completed(&mut turn_completed)
                .await?;
            return Ok(true);
        }

        let transport = std::sync::Arc::clone(&self.transport);
        let mut steering = steer.is_some() && turn_id.is_some();
        loop {
            tokio::select! {
                biased;
                completed = turn_completed.recv() => {
                    completed.map_err(|err| {
                        AppServerError::new(format!("turn completion wait failed: {err}"))
                    })?;
                    return Ok(false);
                }
                _ = transport.wait_closed() => return Err(AppServerError::new(transport.failure_message("app-server transport closed while awaiting turn completion"))),
                changed = cancellation.changed() => {
                    if changed.is_err() {
                        self.transport.wait_turn_completed(&mut turn_completed).await?;
                        return Ok(false);
                    }
                    if *cancellation.borrow_and_update() == cancellation_generation {
                        continue;
                    }
                    return self
                        .interrupt_turn(&thread_id, turn_id.as_deref(), &mut turn_completed)
                        .await;
                }
                () = crate::steer::wait_optional(steer.as_ref()), if steering => {
                    let (Some(inbox), Some(active_turn)) = (steer.as_ref(), turn_id.as_deref()) else {
                        continue;
                    };
                    match self
                        .deliver_steers(inbox, &thread_id, active_turn, &mut cancellation, cancellation_generation)
                        .await
                    {
                        SteerDelivery::Open => {}
                        SteerDelivery::Refused => steering = false,
                        SteerDelivery::Cancelled => {
                            return self
                                .interrupt_turn(&thread_id, turn_id.as_deref(), &mut turn_completed)
                                .await;
                        }
                    }
                }
            }
        }
    }

    /// Interrupt the running turn and wait for its `turn/completed`.
    async fn interrupt_turn(
        &mut self,
        thread_id: &str,
        turn_id: Option<&str>,
        turn_completed: &mut tokio::sync::broadcast::Receiver<()>,
    ) -> Result<bool, AppServerError> {
        let turn_id = turn_id.ok_or_else(|| {
            AppServerError::new("turn/start response omitted turn.id; cannot interrupt")
        })?;
        self.send_request(
            "turn/interrupt",
            serde_json::json!({"threadId": thread_id, "turnId": turn_id}),
        )
        .await?;
        self.transport.wait_turn_completed(turn_completed).await?;
        Ok(true)
    }

    /// Send every queued steer to the active turn, oldest first, one request
    /// at a time. A cancel while a steer is on its way wins at once: that
    /// steer and the rest go back to the inbox (and from there to the
    /// composer). After the first refusal the rest go back too and steering
    /// stops for this turn.
    async fn deliver_steers(
        &mut self,
        inbox: &crate::steer::SteerInbox,
        thread_id: &str,
        turn_id: &str,
        cancellation: &mut tokio::sync::watch::Receiver<u64>,
        cancellation_generation: u64,
    ) -> SteerDelivery {
        let mut steers = inbox.drain().into_iter();
        while let Some(steer) = steers.next() {
            let mut input = vec![serde_json::json!({
                "type": "text",
                "text": steer.model_text,
                "text_elements": [],
            })];
            input.extend(steer.image_paths.iter().map(|path| {
                serde_json::json!({
                    "type": "localImage",
                    "path": path,
                })
            }));
            let params = serde_json::json!({
                "threadId": thread_id,
                "expectedTurnId": turn_id,
                "input": input,
                "clientUserMessageId": steer.steer_id,
            });
            let sent = tokio::select! {
                biased;
                () = cancellation_requested(cancellation, cancellation_generation) => None,
                sent = self.send_request("turn/steer", params) => Some(sent.is_ok()),
            };
            match sent {
                None => {
                    inbox.requeue(std::iter::once(steer).chain(steers).collect());
                    return SteerDelivery::Cancelled;
                }
                Some(false) => {
                    inbox.requeue(std::iter::once(steer).chain(steers).collect());
                    return SteerDelivery::Refused;
                }
                Some(true) => {
                    // On the event stream, so it follows every event the
                    // app-server sent before it accepted the steer; also kept
                    // for the adapter's turn-end sweep.
                    self.accepted_steers
                        .push((turn_id.to_string(), steer.clone()));
                    let delivered = match self.events.upgrade() {
                        Some(events) => events
                            .send(AppServerEvent::SteerAccepted {
                                turn_id: turn_id.to_string(),
                                steer: steer.clone(),
                            })
                            .await
                            .is_ok(),
                        None => false,
                    };
                    if !delivered {
                        inbox.applied(std::slice::from_ref(&steer));
                    }
                }
            }
        }
        SteerDelivery::Open
    }

    /// The steers turn `turn_id` accepted; every other turn's are dropped,
    /// so a stale acceptance can never be attributed to a later turn.
    pub(crate) fn take_accepted_steers(
        &mut self,
        turn_id: &str,
    ) -> Vec<crate::steer::SteerMessage> {
        std::mem::take(&mut self.accepted_steers)
            .into_iter()
            .filter(|(accepted_by, _)| accepted_by == turn_id)
            .map(|(_, steer)| steer)
            .collect()
    }

    pub async fn current_thread_id(&self) -> Option<String> {
        self.thread_id.lock().await.clone()
    }

    /// Seed the client's thread id so the NEXT `run_turn` issues `thread/resume`
    /// against `id` (session restore: the driver injects the saved thread id).
    pub async fn set_thread_id(&self, id: String) {
        *self.thread_id.lock().await = Some(id);
    }

    async fn await_thread_started(&self) -> Result<String, AppServerError> {
        loop {
            if let Some(thread_id) = self.current_thread_id().await {
                return Ok(thread_id);
            }
            tokio::select! {
                _ = self.thread_started.notified() => {},
                _ = self.transport.wait_closed() => return Err(AppServerError::new(self.transport.failure_message("app-server transport closed before thread started"))),
            }
        }
    }

    async fn send_request(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, AppServerError> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| AppServerError::new("JSON-RPC request id overflow"))?;

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        if let Err(err) = self.write_message(request).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }

        let response = tokio::select! {
            biased;
            response = rx => response,
            _ = self.transport.wait_closed() => {
                self.pending.lock().await.remove(&id);
                return Err(AppServerError::new(self.transport.failure_message("app-server transport closed while awaiting response")));
            }
        };
        response.map_err(|err| {
            self.transport.mark_closed();
            AppServerError::new(
                self.transport
                    .failure_message(&format!("response channel closed: {err}")),
            )
        })?
    }
}

/// Config overrides shared by read and write app-server processes. The active
/// default profile is appended by [`app_server_config_overrides`].
///
/// `features.unified_exec=false` keeps every native command in the classic
/// shell tool, which runs it to completion inside the turn. Unified exec
/// keeps PTY sessions running in the background after a turn ends (the
/// app-server outlives the turn), and a write from one of those between two
/// turns could not be told from the user's own edit; with it off, a change
/// between turns is the user's, and the next turn's baseline takes it as is.
pub(crate) const APP_SERVER_CONFIG_OVERRIDES: [&str; 8] = [
    "skills.include_instructions=false",
    "project_doc_max_bytes=0",
    "model_reasoning_summary=\"detailed\"",
    "web_search=\"live\"",
    "windows.sandbox=\"elevated\"",
    // Let Codex probe native MXC support and policy. Otherwise keep elevated
    // setup, including on hosts where registered Core does not own accounts.
    "features.prefer_mxc=true",
    "features.unified_exec=false",
    "permissions.eud_workspace_read={description=\"eud-agent read-only project root\",filesystem={\":minimal\"=\"read\",\":workspace_roots\"={\".\"=\"read\"}},network={enabled=false}}",
];

const STRUCTURED_APP_SERVER_CONFIG_OVERRIDES: [&str; 12] = [
    "web_search=\"disabled\"",
    "features.apps=false",
    "features.goals=false",
    "features.hooks=false",
    "features.image_generation=false",
    "features.memories=false",
    "features.multi_agent=false",
    "features.plugins=false",
    "features.request_permissions_tool=false",
    "features.shell_tool=false",
    "features.standalone_web_search=false",
    "features.unified_exec=false",
];

/// The agent-instruction folders and files (`fs_tools::is_agent_instruction_path`)
/// that exist under `root` right now, in their on-disk spelling, each with
/// whether it is a folder: every root entry that is one, and the guarded
/// files and folders inside a root editor folder (`.vscode`, `.idea`). A
/// name a TOML string would have to escape is never one of them. Sorted, so
/// two listings of the same tree compare equal.
pub(crate) fn existing_instruction_entries(root: Option<&Path>) -> Vec<(String, bool)> {
    fn plain(name: &str) -> bool {
        name.bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\')
    }
    fn guarded(relative: &str) -> bool {
        crate::fs_tools::is_agent_instruction_path(relative)
            || crate::fs_tools::is_agent_instruction_path(&format!("{relative}/_"))
    }
    let Some(root) = root else {
        return Vec::new();
    };
    let mut existing = Vec::new();
    let mut pending = vec![(root.to_path_buf(), String::new(), 0usize)];
    while let Some((dir, prefix, depth)) = pending.pop() {
        let Ok(children) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in children.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !plain(&name) {
                continue;
            }
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let is_dir = file_type.is_dir() && !file_type.is_symlink();
            if guarded(&relative) {
                existing.push((relative, is_dir));
                continue;
            }
            // Only the root editor folders are looked into: everything else
            // an instruction can be is a root entry or a file name, which the
            // sweep covers wherever it lands.
            if is_dir
                && depth == 0
                && crate::fs_tools::EDITOR_FOLDERS
                    .iter()
                    .any(|folder| name.eq_ignore_ascii_case(folder))
            {
                pending.push((entry.path(), relative, depth + 1));
            }
        }
    }
    existing.sort();
    existing
}

/// The live-project writer profile for an app-server whose cwd is `root`.
///
/// The project root is writable; the paths the app owns (`maps`,
/// `references`, `.git`) are narrowed back to read, and so is every
/// agent-instruction folder or file that exists right now
/// ([`existing_instruction_entries`]), in its on-disk spelling, so a native
/// patch to one asks for an approval the app declines. One that does not
/// exist gets no entry: Codex's Windows sandbox materializes a missing
/// read-only path as an empty folder of that name, which would leave folders
/// named `AGENTS.md` or `.claude` (a folder that stops every Claude Code
/// turn) in the project. The profile is fixed for the app-server's life, so
/// the adapter restarts the app-server before a turn whenever the set
/// changed (`codex_adapter`), and an instruction file created during a turn
/// is deleted by the turn-end instruction sweep (`instruction_guard`), as it
/// puts back any other unapproved change.
fn workspace_write_profile(root: Option<&Path>) -> String {
    let mut entries = vec![
        "\".\"=\"write\"".to_string(),
        "\"maps\"=\"read\"".to_string(),
        "\"maps/**\"=\"read\"".to_string(),
        "\"references\"=\"read\"".to_string(),
        "\"references/**\"=\"read\"".to_string(),
        "\".git\"=\"read\"".to_string(),
        "\".git/**\"=\"read\"".to_string(),
    ];
    for (name, is_dir) in existing_instruction_entries(root) {
        entries.push(format!("\"{name}\"=\"read\""));
        if is_dir {
            entries.push(format!("\"{name}/**\"=\"read\""));
        }
    }
    format!(
        "permissions.eud_workspace_write={{description=\"eud-agent live-project writer\",filesystem={{\":minimal\"=\"read\",\":workspace_roots\"={{{}}}}},network={{enabled=false}}}}",
        entries.join(",")
    )
}

pub(crate) fn app_server_config_overrides(
    access: WorkspaceAccess,
    root: Option<&Path>,
) -> Vec<String> {
    let mut overrides = APP_SERVER_CONFIG_OVERRIDES
        .iter()
        .map(|value| (*value).to_string())
        .collect::<Vec<_>>();
    overrides.push(workspace_write_profile(root));
    let profile = match access {
        WorkspaceAccess::Read => "eud_workspace_read",
        WorkspaceAccess::Write => "eud_workspace_write",
    };
    overrides.push(format!("default_permissions=\"{profile}\""));
    overrides
}

/// Params for a fresh thread. Project turns use the custom split-filesystem
/// profile selected at app-server launch; tests/non-project callers retain the
/// previous read-only policy. Session config is repeated here because a resumed
/// Codex thread can retain the config stored when that thread was created.
fn thread_start_params(
    workspace_root: Option<&Path>,
    mcp_server_url: Option<&str>,
    large_context_enabled: bool,
    native_tools_enabled: bool,
) -> Result<serde_json::Value, AppServerError> {
    let mut params = serde_json::json!({
        "approvalPolicy": if native_tools_enabled || mcp_server_url.is_some() { "on-request" } else { "never" }
    });
    if let Some(workspace_root) = workspace_root {
        params["cwd"] = serde_json::json!(path_text(workspace_root)?);
    } else {
        params["sandboxPolicy"] = serde_json::json!({ "type": "readOnly", "networkAccess": false });
    }
    params["config"] = thread_config(mcp_server_url, large_context_enabled, native_tools_enabled);
    Ok(params)
}

fn thread_resume_params(
    thread_id: &str,
    workspace_root: Option<&Path>,
    mcp_server_url: Option<&str>,
    large_context_enabled: bool,
    native_tools_enabled: bool,
) -> Result<serde_json::Value, AppServerError> {
    let mut params = serde_json::json!({
        "threadId": thread_id,
        "approvalPolicy": if native_tools_enabled || mcp_server_url.is_some() { "on-request" } else { "never" }
    });
    if let Some(workspace_root) = workspace_root {
        params["cwd"] = serde_json::json!(path_text(workspace_root)?);
    }
    params["config"] = thread_config(mcp_server_url, large_context_enabled, native_tools_enabled);
    Ok(params)
}

fn thread_config(
    mcp_server_url: Option<&str>,
    large_context_enabled: bool,
    native_tools_enabled: bool,
) -> serde_json::Value {
    let mut config = serde_json::Map::new();
    if native_tools_enabled {
        config.insert("web_search".to_string(), serde_json::json!("live"));
    } else {
        config.insert("web_search".to_string(), serde_json::json!("disabled"));
    }
    if let Some(url) = mcp_server_url {
        config.insert(
            "mcp_servers".to_string(),
            serde_json::json!({
                "eud-tools": {
                    "url": url,
                    "tool_timeout_sec": crate::tools::NATIVE_MCP_TOOL_TIMEOUT.as_secs(),
                },
            }),
        );
    }
    if large_context_enabled {
        config.insert(
            "model_context_window".to_string(),
            serde_json::json!(LARGE_CONTEXT_WINDOW_TOKENS),
        );
        config.insert(
            "model_auto_compact_token_limit".to_string(),
            serde_json::json!(LARGE_CONTEXT_AUTO_COMPACT_TOKENS),
        );
    }
    serde_json::Value::Object(config)
}

fn path_text(path: &Path) -> Result<String, AppServerError> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| AppServerError::new("Codex workspace path is not UTF-8"))
}

/// The dotted-key `-c` override that registers the in-process eud-tools MCP
/// server with codex over loopback streamable HTTP (decision A2). The value is a
/// TOML string, so it is quoted; the `eud-tools` key segment is a valid TOML
/// bare key (hyphens allowed). codex's `RawMcpServerConfig` selects the HTTP
/// transport from the presence of `url`.
pub(crate) fn mcp_server_override(url: &str) -> String {
    format!("mcp_servers.eud-tools.url=\"{url}\"")
}

/// The `-c` override that raises codex's 300 s `tools/call` timeout for
/// eud-tools, so an `ask` the user keeps typing into is not cut off
/// (`verify.md`: the override is honored exactly).
pub(crate) fn mcp_tool_timeout_override() -> String {
    format!(
        "mcp_servers.eud-tools.tool_timeout_sec={}",
        crate::tools::NATIVE_MCP_TOOL_TIMEOUT.as_secs()
    )
}

impl CodexAppServerClient<tokio::process::ChildStdout, tokio::process::ChildStdin> {
    pub async fn spawn_app_server(
        cwd: impl AsRef<std::path::Path>,
        launch: &CodexLaunchConfig,
        mcp_server_url: Option<&str>,
        access: WorkspaceAccess,
        native_tools_enabled: bool,
        temp_dir: Option<&std::path::Path>,
    ) -> Result<(Self, tokio::sync::mpsc::Receiver<AppServerEvent>), AppServerError> {
        let mcp_server_url = mcp_server_url.map(str::to_string);
        let mut command = tokio::process::Command::new(&launch.executable);
        command.env("CODEX_HOME", &launch.profile_dir);
        command.args(&launch.executable_args);
        command.arg("app-server");
        for override_arg in app_server_config_overrides(access, Some(cwd.as_ref())) {
            command.arg("-c").arg(override_arg);
        }
        if !native_tools_enabled {
            for override_arg in STRUCTURED_APP_SERVER_CONFIG_OVERRIDES {
                command.arg("-c").arg(override_arg);
            }
        }
        // Launch-level registration covers fresh threads; thread/start and
        // thread/resume repeat it so restored threads cannot retain stale tools.
        if let Some(url) = mcp_server_url.as_deref() {
            command.arg("-c").arg(mcp_server_override(url));
            command.arg("-c").arg(mcp_tool_timeout_override());
        }
        if let Some(temp_dir) = temp_dir.filter(|path| path.is_dir()) {
            command.env("TEMP", temp_dir).env("TMP", temp_dir);
        }
        command
            .current_dir(cwd.as_ref())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);

        let mut child = command.spawn().map_err(|err| {
            AppServerError::new(format!("failed to spawn codex app-server: {err}"))
        })?;
        let job = crate::provider_process::WindowsJob::assign(&child)
            .map_err(|_| AppServerError::new("Codex process tree isolation is unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppServerError::new("codex app-server stdout was not piped"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppServerError::new("codex app-server stdin was not piped"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AppServerError::new("codex app-server stderr was not piped"))?;

        let (mut client, events) = Self::new_with_stdio_policy(
            stdout,
            stdin,
            native_tools_enabled,
            Some(cwd.as_ref().to_path_buf()),
        );
        client.mcp_server_url = mcp_server_url;
        let waiter_transport = std::sync::Arc::clone(&client.transport);
        let waiter = tokio::spawn(async move {
            waiter_transport.record_exit(child.wait().await);
        });
        let stderr_transport = std::sync::Arc::clone(&client.transport);
        let stderr_reader = tokio::spawn(read_app_server_stderr(stderr, stderr_transport));
        client._process = Some(AppServerProcess {
            waiter,
            stderr_reader,
            _job: job,
        });
        Ok((client, events))
    }
}

/// What one steer delivery left the turn in.
enum SteerDelivery {
    /// The turn still takes steers.
    Open,
    /// The turn refused a steer; the rest wait for the next turn.
    Refused,
    /// The user cancelled while a steer was on its way.
    Cancelled,
}

/// Resolves once `cancellation` moved past `generation`; never when its
/// sender is gone (the turn's completion ends it then).
async fn cancellation_requested(
    cancellation: &mut tokio::sync::watch::Receiver<u64>,
    generation: u64,
) {
    loop {
        if *cancellation.borrow_and_update() != generation {
            return;
        }
        if cancellation.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

async fn read_app_server_stdout<R, W>(reader: R, context: AppServerReadContext<W>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let AppServerReadContext {
        writer,
        pending,
        events_tx,
        thread_id,
        thread_started,
        turn_completed,
        transport,
        native_tools_enabled,
        root,
    } = context;
    use tokio::io::AsyncBufReadExt as _;

    let mut close_reason = "app-server stdout closed".to_string();
    let mut file_changes = approvals::FileChangePaths::new();
    let mut lines = tokio::io::BufReader::new(reader).lines();
    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => {
                close_reason = format!("failed reading app-server stdout: {err}");
                break;
            }
        };

        let message = match serde_json::from_str::<serde_json::Value>(&line) {
            Ok(message) => message,
            Err(err) => {
                if events_tx
                    .send(AppServerEvent::Error(format!(
                        "failed parsing app-server JSON-RPC line: {err}"
                    )))
                    .await
                    .is_err()
                {
                    close_reason = "app-server event receiver closed".to_string();
                    break;
                }
                continue;
            }
        };

        let method = message.get("method").and_then(serde_json::Value::as_str);
        let id = message.get("id").cloned();

        match (method, id) {
            (Some(method), Some(id)) => {
                if let Err(error) = handle_server_request(
                    &writer,
                    method,
                    id,
                    message.get("params"),
                    native_tools_enabled,
                    &file_changes,
                    root.as_deref(),
                )
                .await
                {
                    close_reason = error.message;
                    break;
                }
            }
            (Some(method), None) => {
                #[cfg(windows)]
                if method == "windowsSandbox/setupCompleted" {
                    if let Some(tx) = transport.sandbox_setup.lock().await.take() {
                        let params = &message["params"];
                        let result = if params["success"] == true {
                            Ok(())
                        } else {
                            Err(params["error"]
                                .as_str()
                                .unwrap_or("setup failed")
                                .to_owned())
                        };
                        let _ = tx.send(result);
                    }
                    continue;
                }
                approvals::record_file_change(&mut file_changes, method, message.get("params"));
                let should_continue = handle_notification(
                    method,
                    message.get("params"),
                    &events_tx,
                    &thread_id,
                    &thread_started,
                    &turn_completed,
                )
                .await;
                if !should_continue {
                    close_reason = "app-server event receiver closed".to_string();
                    break;
                }
            }
            (None, Some(id)) => {
                complete_pending_request(&pending, id, &message).await;
            }
            (None, None) => {}
        }
    }

    transport.wait_for_exit_detail().await;
    let failure = transport.failure_message(&close_reason);
    let _ = events_tx.try_send(AppServerEvent::Error(failure.clone()));
    let mut pending = pending.lock().await;
    for (_, tx) in pending.drain() {
        let _ = tx.send(Err(AppServerError::new(failure.clone())));
    }
    drop(pending);
    transport.mark_closed();
}

async fn read_app_server_stderr(
    mut stderr: tokio::process::ChildStderr,
    transport: std::sync::Arc<AppServerTransportState>,
) {
    use tokio::io::AsyncReadExt as _;

    let mut buffer = [0_u8; 1024];
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) => return,
            Ok(read) => transport.append_stderr(&buffer[..read]),
            Err(error) => {
                transport.append_stderr(format!("stderr read failed: {error}").as_bytes());
                return;
            }
        }
    }
}

async fn complete_pending_request(
    pending: &AppServerPending,
    id: serde_json::Value,
    message: &serde_json::Value,
) {
    let Some(id) = id.as_u64() else {
        return;
    };
    let result = if let Some(error) = message.get("error") {
        Err(AppServerError::new(format!(
            "app-server request failed: {error}"
        )))
    } else {
        Ok(message
            .get("result")
            .cloned()
            .unwrap_or(serde_json::Value::Null))
    };

    if let Some(tx) = pending.lock().await.remove(&id) {
        let _ = tx.send(result);
    }
}

use approvals::handle_server_request;

fn is_eud_tools_request(params: &serde_json::Value) -> bool {
    ["server", "serverName", "server_name", "name"]
        .iter()
        .any(|key| params.get(*key).and_then(serde_json::Value::as_str) == Some("eud-tools"))
}

fn should_accept_mcp_elicitation(method: &str, params: Option<&serde_json::Value>) -> bool {
    if method != "mcpServer/elicitation/request" {
        return false;
    }

    let Some(params) = params else {
        return false;
    };

    let approval_kind = params
        .get("_meta")
        .and_then(|meta| meta.get("codex_approval_kind"))
        .and_then(serde_json::Value::as_str);
    if approval_kind != Some("mcp_tool_call") {
        return false;
    }

    is_eud_tools_request(params)
}

async fn handle_notification(
    method: &str,
    params: Option<&serde_json::Value>,
    events_tx: &tokio::sync::mpsc::Sender<AppServerEvent>,
    thread_id: &std::sync::Arc<tokio::sync::Mutex<Option<String>>>,
    thread_started: &std::sync::Arc<tokio::sync::Notify>,
    turn_completed: &tokio::sync::broadcast::Sender<()>,
) -> bool {
    match method {
        "thread/started" => {
            let Some(id) = params
                .and_then(|params| params.get("thread"))
                .and_then(|thread| thread.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .or_else(|| string_param(params, &["threadId", "thread_id", "id"]))
            else {
                return true;
            };
            *thread_id.lock().await = Some(id.clone());
            thread_started.notify_waiters();
            send_event(events_tx, AppServerEvent::ThreadStarted { thread_id: id }).await
        }
        "thread/tokenUsage/updated" => {
            if let Some(event) = token_usage_event(params) {
                send_event(events_tx, event).await
            } else {
                true
            }
        }
        "turn/started" => {
            let event = params
                .and_then(|params| params.pointer("/turn/id"))
                .and_then(serde_json::Value::as_str)
                .filter(|turn_id| !turn_id.is_empty())
                .map(|turn_id| AppServerEvent::TurnStarted {
                    turn_id: turn_id.to_string(),
                })
                .unwrap_or_else(|| {
                    AppServerEvent::Error(
                        "turn/started notification has missing or empty required turn.id"
                            .to_string(),
                    )
                });
            send_event(events_tx, event).await
        }
        "item/agentMessage/delta" => {
            if let Some(delta) = string_param(params, &["delta"]) {
                send_event(events_tx, AppServerEvent::AnswerDelta(delta)).await
            } else {
                true
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = string_param(params, &["delta"]) {
                send_event(events_tx, AppServerEvent::ReasoningDelta(delta)).await
            } else {
                true
            }
        }
        "item/started" => {
            // Tool-like items (mcpToolCall / commandExecution / webSearch) map to a
            // ToolCallStarted carrying the tool name + args so the panel renders a
            // Tool card (EUD-068); everything else keeps the bare item signal.
            let event = context_compaction_event(params, false)
                .or_else(|| tool_event_from_item(params, false))
                .unwrap_or_else(|| AppServerEvent::ItemStarted {
                    item_id: string_param(params, &["itemId", "item_id", "id"]),
                });
            send_event(events_tx, event).await
        }
        "item/completed" => {
            let event = context_compaction_event(params, true)
                .or_else(|| tool_event_from_item(params, true))
                .unwrap_or_else(|| AppServerEvent::ItemCompleted {
                    item_id: string_param(params, &["itemId", "item_id", "id"]),
                });
            send_event(events_tx, event).await
        }
        "turn/completed" => {
            let should_continue = send_event(events_tx, AppServerEvent::TurnComplete).await;
            let _ = turn_completed.send(());
            should_continue
        }
        "error" => {
            let message = string_param(params, &["message"])
                .or_else(|| {
                    params
                        .and_then(|params| params.get("error"))
                        .and_then(|error| error.get("message"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "app-server error".to_string());
            send_event(events_tx, AppServerEvent::Error(message)).await
        }
        _ => true,
    }
}
fn context_compaction_event(
    params: Option<&serde_json::Value>,
    completed: bool,
) -> Option<AppServerEvent> {
    if params?.pointer("/item/type")?.as_str()? != "contextCompaction" {
        return None;
    }
    Some(if completed {
        AppServerEvent::ContextCompactionCompleted
    } else {
        AppServerEvent::ContextCompactionStarted {
            turn_id: params?
                .get("turnId")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
        }
    })
}

async fn send_event(
    events_tx: &tokio::sync::mpsc::Sender<AppServerEvent>,
    event: AppServerEvent,
) -> bool {
    events_tx.send(event).await.is_ok()
}

fn string_param(params: Option<&serde_json::Value>, keys: &[&str]) -> Option<String> {
    let params = params?;
    keys.iter()
        .find_map(|key| params.get(*key).and_then(serde_json::Value::as_str))
        .map(str::to_string)
}

fn token_usage_event(params: Option<&serde_json::Value>) -> Option<AppServerEvent> {
    let params = params?;
    let turn_id = params.get("turnId")?.as_str()?.to_string();
    let token_usage: ipc::ContextUsage =
        serde::Deserialize::deserialize(params.get("tokenUsage")?).ok()?;
    Some(AppServerEvent::TokenUsageUpdated {
        turn_id,
        token_usage,
    })
}

/// Cap on tool args/result text relayed to the panel (panel render safety,
/// EUD-068 — same budget + marker as the verified v1 server).
const TOOL_DATA_MAX_CHARS: usize = 4000;

fn truncate_tool_text(text: String) -> String {
    if text.chars().count() <= TOOL_DATA_MAX_CHARS {
        return text;
    }
    let mut out: String = text.chars().take(TOOL_DATA_MAX_CHARS).collect();
    out.push_str(" …(잘림)");
    out
}

/// Read a field accepting both the official camelCase key and a snake_case
/// fallback (the SDK observed camelCase, EUD-053; defensive on both).
fn item_field<'a>(item: &'a serde_json::Value, keys: &[&str]) -> Option<&'a serde_json::Value> {
    keys.iter().find_map(|key| item.get(*key))
}

/// Tool-call argument text: a string value passes through; anything else is
/// dumped as compact JSON (EUD-068 `_tool_args_text`).
fn tool_args_text(value: &serde_json::Value) -> String {
    let text = match value.as_str() {
        Some(s) => s.to_string(),
        None => value.to_string(),
    };
    truncate_tool_text(text)
}

/// Tool result text: the error message on failure, else the joined MCP content
/// text blocks, else the compact JSON of the result (EUD-068
/// `_tool_result_data`).
fn tool_result_text(item: &serde_json::Value) -> Option<String> {
    if let Some(error) = item_field(item, &["error"]) {
        if !error.is_null() {
            let message = error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| match error.as_str() {
                    Some(s) => s.to_string(),
                    None => error.to_string(),
                });
            return Some(truncate_tool_text(message));
        }
    }
    let result = item_field(item, &["result"])?;
    if result.is_null() {
        return None;
    }
    let joined = result
        .get("content")
        .and_then(serde_json::Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|joined| !joined.is_empty());
    let text = joined.unwrap_or_else(|| match result.as_str() {
        Some(s) => s.to_string(),
        None => result.to_string(),
    });
    Some(truncate_tool_text(text))
}

/// Classify a thread item from `item/started|completed` params as a
/// user-visible tool call (EUD-068 v1 `_classify_event`, ported to v2): an
/// `mcpToolCall` renders by its MCP tool name with the call arguments; a
/// `commandExecution` by its command line; a `webSearch` by its query. Any
/// other item type returns None and keeps the bare item_started/item_completed
/// signal (which the panel intentionally ignores).
fn tool_event_from_item(
    params: Option<&serde_json::Value>,
    completed: bool,
) -> Option<AppServerEvent> {
    let item = params?.get("item")?;
    let item_id = item_field(item, &["id", "itemId", "item_id"])
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let item_type = item.get("type").and_then(serde_json::Value::as_str)?;
    let mcp_server = matches!(item_type, "mcpToolCall" | "mcp_tool_call")
        .then(|| {
            item.get("server")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .flatten();
    let (name, args, result) = match item_type {
        "mcpToolCall" | "mcp_tool_call" => {
            let name = item_field(item, &["tool"])
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let args = item_field(item, &["arguments"])
                .filter(|value| !value.is_null())
                .map(tool_args_text);
            (name, args, tool_result_text(item))
        }
        "commandExecution" | "command_execution" => {
            let args = item_field(item, &["command"])
                .and_then(serde_json::Value::as_str)
                .map(|command| truncate_tool_text(command.to_string()));
            let result = item_field(item, &["aggregatedOutput", "aggregated_output"])
                .and_then(serde_json::Value::as_str)
                .filter(|output| !output.is_empty())
                .map(|output| truncate_tool_text(output.to_string()))
                .or_else(|| tool_result_text(item));
            ("command".to_string(), args, result)
        }
        "webSearch" | "web_search" => {
            let args = item_field(item, &["query"])
                .and_then(serde_json::Value::as_str)
                .map(|query| truncate_tool_text(query.to_string()));
            ("web_search".to_string(), args, tool_result_text(item))
        }
        // An applied patch names the files it changes, which is how a turn
        // claims them for its own commit. Only the paths travel: the diffs
        // can be megabytes, and truncating them would lose the paths too.
        "fileChange" | "file_change" => {
            let changes = item_field(item, &["changes"])?.as_array()?;
            let paths = changes
                .iter()
                .map(|change| {
                    let mut entry = serde_json::Map::new();
                    for key in ["path", "movePath", "move_path"] {
                        if let Some(path) = change.get(key).filter(|value| value.is_string()) {
                            entry.insert(key.to_string(), path.clone());
                        }
                    }
                    serde_json::Value::Object(entry)
                })
                .collect::<Vec<_>>();
            let args = serde_json::json!({ "changes": paths }).to_string();
            ("fileChange".to_string(), Some(args), None)
        }
        _ => return None,
    };
    if completed {
        Some(AppServerEvent::ToolCallCompleted {
            item_id,
            mcp_server,
            name,
            result,
            status: item_field(item, &["status"])
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        })
    } else {
        Some(AppServerEvent::ToolCallStarted {
            item_id,
            mcp_server,
            name,
            args,
        })
    }
}

async fn write_json_rpc_line<W>(
    writer: &AppServerWriter<W>,
    value: serde_json::Value,
) -> Result<(), AppServerError>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt as _;

    let mut writer = writer.lock().await;
    writer
        .write_all(value.to_string().as_bytes())
        .await
        .map_err(|err| AppServerError::new(format!("failed writing JSON-RPC line: {err}")))?;
    writer
        .write_all(b"\n")
        .await
        .map_err(|err| AppServerError::new(format!("failed writing JSON-RPC newline: {err}")))?;
    writer
        .flush()
        .await
        .map_err(|err| AppServerError::new(format!("failed flushing JSON-RPC line: {err}")))?;
    Ok(())
}

#[cfg(test)]
mod app_server_override_tests {
    //! Pins the hermetic-turn config overrides: user-local skills and any
    //! AGENTS.md found at/above the cwd must never steer the agent's codex
    //! turns (only our system prompt does).
    use super::{
        app_server_config_overrides, WorkspaceAccess, APP_SERVER_CONFIG_OVERRIDES,
        STRUCTURED_APP_SERVER_CONFIG_OVERRIDES,
    };

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires UAC approval and provisions the current user's Windows sandbox"]
    async fn live_windows_sandbox_repair() {
        let dirs = crate::config::DataDirs::from_bases(
            std::path::Path::new(&std::env::var_os("APPDATA").unwrap()),
            std::path::Path::new(&std::env::var_os("LOCALAPPDATA").unwrap()),
        );
        super::repair_windows_sandbox(&dirs).await.unwrap();
    }

    #[test]
    fn sandbox_profile_survives_repeated_initialization() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = crate::config::DataDirs::from_bases(tmp.path(), tmp.path());
        super::ensure_codex_profile(&dirs).unwrap();
        let path = dirs.codex_home_dir().join("config.toml");
        std::fs::write(&path, "[windows]\nsandbox = \"elevated\"\n").unwrap();
        super::ensure_codex_profile(&dirs).unwrap();
        super::ensure_codex_profile(&dirs).unwrap();
        let config: toml::Value = std::fs::read_to_string(path).unwrap().parse().unwrap();
        assert_eq!(config["windows"]["sandbox"].as_str(), Some("elevated"));
        assert_eq!(
            config["skills"]["include_instructions"].as_bool(),
            Some(false)
        );
    }

    #[test]
    fn app_managed_codex_distribution_uses_the_provider_profile() {
        let dirs = crate::config::DataDirs::from_bases(
            std::path::Path::new("C:\\Users\\x\\AppData\\Roaming"),
            std::path::Path::new("C:\\Users\\x\\AppData\\Local"),
        );
        let bin = dirs.codex_bin_dir();
        assert!(
            bin.ends_with("eud-agent\\providers\\codex\\bin")
                || bin.ends_with("eud-agent/providers/codex/bin")
        );
        assert_eq!(
            bin.join(crate::bootstrap::CODEX_BIN_FILENAME)
                .file_name()
                .and_then(std::ffi::OsStr::to_str),
            Some("codex.exe")
        );
    }

    #[test]
    fn app_managed_codex_requires_its_runtime_siblings() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let local = std::env::temp_dir().join(format!("eud-agent-codex-path-test-{nanos}"));
        let bin = local.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("codex.exe"), b"codex").unwrap();

        assert_eq!(
            super::app_managed_codex_bin(&bin),
            Err(bin.join("codex-code-mode-host.exe"))
        );

        std::fs::write(bin.join("codex-code-mode-host.exe"), b"host").unwrap();
        assert_eq!(
            super::app_managed_codex_bin(&bin),
            Err(bin.join("codex-windows-sandbox-setup.exe"))
        );

        std::fs::write(
            bin.join("codex-windows-sandbox-setup.exe"),
            b"sandbox setup",
        )
        .unwrap();
        assert_eq!(
            super::app_managed_codex_bin(&bin),
            Ok(Some(bin.join("codex.exe")))
        );
        std::fs::remove_dir_all(local).ok();
    }

    #[test]
    fn overrides_define_distinct_strict_workspace_profiles() {
        assert!(APP_SERVER_CONFIG_OVERRIDES.contains(&"skills.include_instructions=false"));
        assert!(APP_SERVER_CONFIG_OVERRIDES.contains(&"project_doc_max_bytes=0"));
        assert!(APP_SERVER_CONFIG_OVERRIDES.contains(&"windows.sandbox=\"elevated\""));
        assert!(APP_SERVER_CONFIG_OVERRIDES.contains(&"web_search=\"live\""));
        assert!(APP_SERVER_CONFIG_OVERRIDES.contains(&"features.prefer_mxc=true"));
        // No native command keeps running after its turn, in any session.
        assert!(APP_SERVER_CONFIG_OVERRIDES.contains(&"features.unified_exec=false"));
        assert!(APP_SERVER_CONFIG_OVERRIDES
            .iter()
            .any(|value| value.starts_with("permissions.eud_workspace_read=")));
        let read = app_server_config_overrides(WorkspaceAccess::Read, None);
        let write = app_server_config_overrides(WorkspaceAccess::Write, None);
        for overrides in [&read, &write] {
            assert!(overrides
                .iter()
                .any(|value| value.starts_with("permissions.eud_workspace_write=")));
        }
        assert!(read
            .iter()
            .any(|value| value == "default_permissions=\"eud_workspace_read\""));
        assert!(write
            .iter()
            .any(|value| value == "default_permissions=\"eud_workspace_write\""));
    }

    fn write_profile(root: Option<&std::path::Path>) -> String {
        app_server_config_overrides(WorkspaceAccess::Write, root)
            .into_iter()
            .find(|value| value.starts_with("permissions.eud_workspace_write="))
            .unwrap()
    }

    #[test]
    fn the_write_profile_narrows_the_app_owned_paths_back_to_read() {
        let implementation_profile = write_profile(None);
        // The project root is writable, and the paths the app owns are
        // narrowed back to read: a more specific entry overrides `.`, which is
        // how the scratch area used to be carved out of a read-only root.
        assert!(implementation_profile.contains("\".\"=\"write\""));
        for protected in ["maps", "references", ".git"] {
            assert!(
                implementation_profile.contains(&format!("\"{protected}\"=\"read\"")),
                "{protected} must stay read-only"
            );
            assert!(
                implementation_profile.contains(&format!("\"{protected}/**\"=\"read\"")),
                "{protected} contents must stay read-only"
            );
        }
        assert!(implementation_profile.ends_with("},network={enabled=false}}"));
    }

    #[test]
    fn the_write_profile_makes_only_existing_root_instruction_paths_read_only() {
        let root =
            std::env::temp_dir().join(format!("eud-agent-codex-profile-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Agents.md"), "x").unwrap();
        std::fs::write(root.join(".mcp.json"), "{}").unwrap();
        std::fs::write(root.join("notes.md"), "x").unwrap();

        let profile = write_profile(Some(&root));

        // Existing ones, as they are spelled on disk, so a native patch to
        // one asks for an approval the app declines.
        for entry in [
            "\"Agents.md\"=\"read\"",
            "\".mcp.json\"=\"read\"",
            "\".github\"=\"read\"",
            "\".github/**\"=\"read\"",
        ] {
            assert!(profile.contains(entry), "{entry} in {profile}");
        }
        // A missing one gets no entry: Codex's Windows sandbox would create
        // an empty folder of that name, and a `.claude` folder stops every
        // Claude Code turn. The turn-end instruction sweep covers creation.
        for missing in [
            "CLAUDE.md",
            "AGENTS.override.md",
            "SKILL.md",
            ".claude",
            ".codex",
            ".vscode",
        ] {
            assert!(
                !profile.contains(&format!("\"{missing}")),
                "{missing} must not be listed: {profile}"
            );
        }
        // Ordinary files and folders stay writable.
        assert!(!profile.contains("notes.md") && !profile.contains("\"src"));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn the_write_profile_names_only_the_guarded_editor_files() {
        let root =
            std::env::temp_dir().join(format!("eud-agent-codex-editor-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::create_dir_all(root.join(".idea/runConfigurations")).unwrap();
        std::fs::create_dir_all(root.join(".idea/shelf")).unwrap();
        std::fs::write(root.join(".vscode/settings.json"), "{}").unwrap();
        std::fs::write(root.join(".vscode/notes.md"), "x").unwrap();
        std::fs::write(root.join(".idea/workspace.xml"), "<x/>").unwrap();
        std::fs::write(root.join(".idea/startup.xml"), "<x/>").unwrap();
        std::fs::write(root.join(".idea/shelf/a.patch"), "x").unwrap();

        let profile = write_profile(Some(&root));

        for entry in [
            "\".vscode/settings.json\"=\"read\"",
            "\".idea/workspace.xml\"=\"read\"",
            "\".idea/startup.xml\"=\"read\"",
            "\".idea/runConfigurations\"=\"read\"",
            "\".idea/runConfigurations/**\"=\"read\"",
        ] {
            assert!(profile.contains(entry), "{entry} in {profile}");
        }
        // The editor folders themselves and their other contents stay
        // writable: the IDE keeps its own state there.
        for writable in [
            "\".vscode\"=",
            "\".idea\"=",
            "\".vscode/**",
            "notes.md",
            "shelf",
        ] {
            assert!(!profile.contains(writable), "{writable} in {profile}");
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn mcp_server_override_is_a_loopback_dotted_key_with_a_quoted_url() {
        // codex selects the streamable-HTTP transport from `url`; the value is a
        // TOML string (quoted), the key segment `eud-tools` is a valid bare key.
        let arg = super::mcp_server_override("http://127.0.0.1:54321/mcp/run-token");
        assert_eq!(
            arg,
            "mcp_servers.eud-tools.url=\"http://127.0.0.1:54321/mcp/run-token\""
        );
    }

    #[test]
    fn thread_start_uses_readonly_without_a_project_workspace() {
        let params = super::thread_start_params(None, None, false, true).unwrap();
        assert_eq!(
            params["sandboxPolicy"]["type"],
            serde_json::json!("readOnly")
        );
        assert_eq!(
            params["sandboxPolicy"]["networkAccess"],
            serde_json::json!(false)
        );
        assert_eq!(params["approvalPolicy"], serde_json::json!("on-request"));
    }

    #[test]
    fn thread_start_uses_custom_profile_for_project_workspace() {
        let params = super::thread_start_params(
            Some(std::path::Path::new("C:\\workspace")),
            None,
            false,
            true,
        )
        .unwrap();
        assert_eq!(params["cwd"], serde_json::json!("C:\\workspace"));
        assert!(params.get("sandboxPolicy").is_none());
    }

    #[test]
    fn fresh_and_resumed_threads_enable_live_web_search() {
        let start = super::thread_start_params(None, None, false, true).unwrap();
        let resumed = super::thread_resume_params("thread-1", None, None, false, true).unwrap();
        assert_eq!(
            start.pointer("/config/web_search"),
            Some(&serde_json::json!("live"))
        );
        assert_eq!(
            resumed.pointer("/config/web_search"),
            Some(&serde_json::json!("live"))
        );
    }

    #[test]
    fn structured_thread_disables_native_tools_and_live_web_search() {
        let params = super::thread_start_params(None, None, false, false).unwrap();
        assert_eq!(params["approvalPolicy"], serde_json::json!("never"));
        assert_eq!(
            params.pointer("/config/web_search"),
            Some(&serde_json::json!("disabled"))
        );
        assert!(params.pointer("/config/mcp_servers").is_none());
        assert!(STRUCTURED_APP_SERVER_CONFIG_OVERRIDES.contains(&"web_search=\"disabled\""));
        assert!(STRUCTURED_APP_SERVER_CONFIG_OVERRIDES.contains(&"features.shell_tool=false"));
        assert!(STRUCTURED_APP_SERVER_CONFIG_OVERRIDES.contains(&"features.unified_exec=false"));
    }

    #[test]
    fn large_context_opt_in_sets_native_window_and_auto_compaction_limit() {
        let params =
            super::thread_start_params(None, Some("http://127.0.0.1:54321/mcp"), true, true)
                .unwrap();
        assert_eq!(
            params.pointer("/config/model_context_window"),
            Some(&serde_json::json!(1_000_000))
        );
        assert_eq!(
            params.pointer("/config/model_auto_compact_token_limit"),
            Some(&serde_json::json!(900_000))
        );
        assert_eq!(
            params.pointer("/config/mcp_servers/eud-tools/url"),
            Some(&serde_json::json!("http://127.0.0.1:54321/mcp"))
        );
        assert_eq!(
            params.pointer("/config/mcp_servers/eud-tools/tool_timeout_sec"),
            Some(&serde_json::json!(
                crate::tools::NATIVE_MCP_TOOL_TIMEOUT.as_secs()
            ))
        );
        assert_eq!(
            super::mcp_tool_timeout_override(),
            "mcp_servers.eud-tools.tool_timeout_sec=2100"
        );
    }
}

#[cfg(test)]
mod compaction_item_tests {
    use super::{context_compaction_event, AppServerEvent};
    use serde_json::json;

    #[test]
    fn native_context_compaction_items_have_distinct_lifecycle_events() {
        let params = json!({
            "threadId": "thread-1",
            "item": {"id": "compact-1", "type": "contextCompaction"}
        });
        assert_eq!(
            context_compaction_event(Some(&params), false),
            Some(AppServerEvent::ContextCompactionStarted { turn_id: None })
        );
        assert_eq!(
            context_compaction_event(Some(&params), true),
            Some(AppServerEvent::ContextCompactionCompleted)
        );
        assert_eq!(
            context_compaction_event(
                Some(&json!({"item": {"id": "message-1", "type": "agentMessage"}})),
                false,
            ),
            None
        );
    }
}

#[cfg(test)]
mod tool_item_tests {
    //! EUD-068 classification port (v2 regression: item/started|completed
    //! dropped the item payload, so MCP tool calls never rendered as Tool
    //! cards). Pins the item → ToolCallStarted/Completed mapping.
    use super::{tool_event_from_item, AppServerEvent, TOOL_DATA_MAX_CHARS};
    use serde_json::json;

    #[test]
    fn mcp_tool_call_started_maps_to_tool_call_with_args() {
        let params = json!({
            "item": {
                "id": "item_1",
                "type": "mcpToolCall",
                "server": "eud-tools",
                "tool": "search_docs",
                "arguments": {"query": "countdown"},
                "status": "inProgress"
            }
        });
        let event = tool_event_from_item(Some(&params), false);
        assert_eq!(
            event,
            Some(AppServerEvent::ToolCallStarted {
                item_id: Some("item_1".to_string()),
                mcp_server: Some("eud-tools".to_string()),
                name: "search_docs".to_string(),
                args: Some("{\"query\":\"countdown\"}".to_string()),
            })
        );
    }

    #[test]
    fn mcp_tool_call_completed_joins_content_text_and_keeps_status() {
        let params = json!({
            "item": {
                "id": "item_1",
                "type": "mcpToolCall",
                "tool": "search_docs",
                "status": "completed",
                "result": {"content": [
                    {"type": "text", "text": "hit 1"},
                    {"type": "text", "text": "hit 2"}
                ]}
            }
        });
        let event = tool_event_from_item(Some(&params), true);
        assert_eq!(
            event,
            Some(AppServerEvent::ToolCallCompleted {
                item_id: Some("item_1".to_string()),
                mcp_server: None,
                name: "search_docs".to_string(),
                result: Some("hit 1\nhit 2".to_string()),
                status: Some("completed".to_string()),
            })
        );
    }

    #[test]
    fn mcp_tool_call_failure_prefers_the_error_message() {
        let params = json!({
            "item": {
                "type": "mcpToolCall",
                "tool": "dat_set",
                "status": "failed",
                "error": {"message": "EvidenceRequired"},
                "result": {"content": []}
            }
        });
        let event = tool_event_from_item(Some(&params), true);
        assert_eq!(
            event,
            Some(AppServerEvent::ToolCallCompleted {
                item_id: None,
                mcp_server: None,
                name: "dat_set".to_string(),
                result: Some("EvidenceRequired".to_string()),
                status: Some("failed".to_string()),
            })
        );
    }

    #[test]
    fn command_execution_maps_command_and_aggregated_output() {
        let started = json!({
            "item": {"type": "commandExecution", "command": "cargo test", "status": "inProgress"}
        });
        assert_eq!(
            tool_event_from_item(Some(&started), false),
            Some(AppServerEvent::ToolCallStarted {
                item_id: None,
                mcp_server: None,
                name: "command".to_string(),
                args: Some("cargo test".to_string()),
            })
        );

        let completed = json!({
            "item": {
                "type": "commandExecution",
                "command": "cargo test",
                "aggregatedOutput": "ok. 12 passed",
                "exitCode": 0,
                "status": "completed"
            }
        });
        assert_eq!(
            tool_event_from_item(Some(&completed), true),
            Some(AppServerEvent::ToolCallCompleted {
                item_id: None,
                mcp_server: None,
                name: "command".to_string(),
                result: Some("ok. 12 passed".to_string()),
                status: Some("completed".to_string()),
            })
        );
    }

    #[test]
    fn a_file_change_item_reports_only_the_paths_it_changes() {
        let params = json!({
            "item": {
                "type": "fileChange",
                "id": "item_4",
                "status": "inProgress",
                "changes": [
                    {"path": "E:/proj/src/main.eps", "kind": {"type": "update"}, "diff": "x".repeat(TOOL_DATA_MAX_CHARS * 2)},
                    {"path": "E:/proj/src/old.eps", "movePath": "E:/proj/src/new.eps", "kind": {"type": "update"}, "diff": ""}
                ]
            }
        });
        let Some(AppServerEvent::ToolCallStarted {
            item_id,
            name,
            args: Some(args),
            ..
        }) = tool_event_from_item(Some(&params), false)
        else {
            panic!("expected a ToolCallStarted for the file change");
        };
        assert_eq!(item_id.as_deref(), Some("item_4"));
        assert_eq!(name, "fileChange");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&args).unwrap(),
            json!({"changes": [
                {"path": "E:/proj/src/main.eps"},
                {"path": "E:/proj/src/old.eps", "movePath": "E:/proj/src/new.eps"}
            ]})
        );
    }

    #[test]
    fn non_tool_items_return_none_so_the_bare_item_signal_is_kept() {
        for item_type in ["agentMessage", "reasoning", "todoList"] {
            let params = json!({ "item": {"type": item_type, "id": "item_9"} });
            assert_eq!(tool_event_from_item(Some(&params), false), None);
            assert_eq!(tool_event_from_item(Some(&params), true), None);
        }
        // A file change that names no changes has no file to report either.
        let params = json!({ "item": {"type": "fileChange", "id": "item_9"} });
        assert_eq!(tool_event_from_item(Some(&params), false), None);
        assert_eq!(tool_event_from_item(Some(&params), true), None);
        assert_eq!(tool_event_from_item(None, false), None);
        assert_eq!(tool_event_from_item(Some(&json!({})), false), None);
    }

    #[test]
    fn oversized_args_truncate_with_the_marker() {
        let big = "x".repeat(TOOL_DATA_MAX_CHARS + 10);
        let params = json!({
            "item": {"type": "mcpToolCall", "tool": "t", "arguments": big}
        });
        let Some(AppServerEvent::ToolCallStarted {
            args: Some(args), ..
        }) = tool_event_from_item(Some(&params), false)
        else {
            panic!("expected a ToolCallStarted with args");
        };
        assert_eq!(
            args.chars().count(),
            TOOL_DATA_MAX_CHARS + " …(잘림)".chars().count()
        );
        assert!(args.ends_with("…(잘림)"));
    }
}

#[cfg(test)]
mod token_usage_tests {
    use super::{token_usage_event, AppServerEvent};
    use crate::ipc::{ContextUsage, TokenUsageBreakdown};
    use serde_json::json;

    #[test]
    fn notification_maps_active_and_cumulative_context_usage() {
        let params = json!({
            "threadId": "thread-1",
            "turnId": "turn-2",
            "tokenUsage": {
                "last": {
                    "inputTokens": 31_000,
                    "cachedInputTokens": 24_000,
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
        });

        assert_eq!(
            token_usage_event(Some(&params)),
            Some(AppServerEvent::TokenUsageUpdated {
                turn_id: "turn-2".to_string(),
                token_usage: ContextUsage {
                    last: TokenUsageBreakdown {
                        input_tokens: 31_000,
                        cached_input_tokens: 24_000,
                        cache_write_input_tokens: 0,
                        output_tokens: 1_200,
                        reasoning_output_tokens: 800,
                        total_tokens: 32_200,
                    },
                    total: TokenUsageBreakdown {
                        input_tokens: 52_000,
                        cached_input_tokens: 40_000,
                        cache_write_input_tokens: 600,
                        output_tokens: 2_100,
                        reasoning_output_tokens: 1_300,
                        total_tokens: 54_100,
                    },
                    model_context_window: Some(128_000),
                },
            })
        );
    }

    #[test]
    fn malformed_notification_is_ignored() {
        assert_eq!(
            token_usage_event(Some(&json!({
                "turnId": "turn-2",
                "tokenUsage": {"last": {}, "total": {}}
            }))),
            None
        );
    }
}

#[cfg(test)]
mod appserver_tests {
    use super::{
        AgentTurnInput, AppServerEvent, CodexAppServerClient, CodexModelSelection, WorkspaceAccess,
    };
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

    async fn read_json_line(lines: &mut Lines<BufReader<DuplexStream>>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("timed out waiting for JSON-RPC line")
            .expect("failed reading JSON-RPC line")
            .expect("peer closed before sending JSON-RPC line");

        serde_json::from_str(&line).expect("line must be valid JSON")
    }

    async fn write_json_line(writer: &mut DuplexStream, value: Value) {
        writer
            .write_all(value.to_string().as_bytes())
            .await
            .expect("failed writing JSON-RPC line");
        writer
            .write_all(b"\n")
            .await
            .expect("failed writing JSON-RPC newline");
        writer.flush().await.expect("failed flushing JSON-RPC line");
    }

    fn assert_client_request(value: &Value, method: &str) -> Value {
        assert_eq!(value.get("jsonrpc").and_then(Value::as_str), Some("2.0"));
        assert_eq!(value.get("method").and_then(Value::as_str), Some(method));
        assert!(
            value.get("id").is_some(),
            "{method} must be sent as a JSON-RPC request"
        );
        assert!(
            value.get("params").is_some(),
            "{method} must include params"
        );
        value["id"].clone()
    }

    /// thread/start MUST clamp the codex subprocess to a read-only, offline
    /// sandbox so its own shell/apply_patch tools cannot write the disk (the
    /// project is the editor's map via eud-tools, never the cwd).
    fn assert_thread_start_sandbox(value: &Value) {
        let sandbox = &value["params"]["sandboxPolicy"];
        assert_eq!(
            sandbox.get("type").and_then(Value::as_str),
            Some("readOnly"),
            "thread/start must request the readOnly sandbox, got {sandbox:?}"
        );
        assert_eq!(
            sandbox.get("networkAccess").and_then(Value::as_bool),
            Some(false),
            "thread/start sandbox must keep the shell offline, got {sandbox:?}"
        );
        // The eud-tools MCP elicitation accept flow rides the approval handler.
        assert_eq!(
            value["params"]
                .get("approvalPolicy")
                .and_then(Value::as_str),
            Some("on-request"),
            "thread/start must keep approvalPolicy on-request for MCP elicitations"
        );
    }

    fn assert_eud_tools_config(value: &Value, expected_url: &str) {
        assert_eq!(
            value
                .pointer("/params/config/mcp_servers/eud-tools/url")
                .and_then(Value::as_str),
            Some(expected_url),
            "thread start/resume must inject the live session MCP endpoint"
        );
    }

    fn assert_initialize_params(value: &Value) {
        assert_eq!(
            value
                .pointer("/params/clientInfo/name")
                .and_then(Value::as_str),
            Some("eud-agent")
        );
    }
    fn assert_initialized_notification(value: &Value) {
        assert_eq!(value, &json!({ "method": "initialized" }));
    }

    fn assert_prompt(value: &Value, expected: &str) {
        let params = value
            .get("params")
            .and_then(Value::as_object)
            .expect("request params must be an object");
        let serialized = serde_json::to_string(params).expect("params serialize");
        assert!(
            serialized.contains(expected),
            "request params should carry prompt {expected:?}, got {serialized}"
        );
        assert_eq!(
            value
                .pointer("/params/input/0/type")
                .and_then(Value::as_str),
            Some("text")
        );
    }

    fn assert_local_image(value: &Value, expected_path: &str) {
        assert_eq!(
            value
                .pointer("/params/input/1/type")
                .and_then(Value::as_str),
            Some("localImage")
        );
        assert_eq!(
            value
                .pointer("/params/input/1/path")
                .and_then(Value::as_str),
            Some(expected_path)
        );
    }

    fn assert_thread_id(value: &Value, expected: &str) {
        let params = value
            .get("params")
            .and_then(Value::as_object)
            .expect("request params must be an object");
        let serialized = serde_json::to_string(params).expect("params serialize");
        assert!(
            serialized.contains(expected),
            "thread/resume params should reuse thread id {expected:?}, got {serialized}"
        );
    }

    fn assert_turn_thread_id(value: &Value, expected: &str) {
        assert_eq!(
            value.pointer("/params/threadId").and_then(Value::as_str),
            Some(expected)
        );
    }
    fn assert_turn_settings(value: &Value, model: &str, effort: &str) {
        assert_eq!(
            value.pointer("/params/model").and_then(Value::as_str),
            Some(model)
        );
        assert_eq!(
            value.pointer("/params/effort").and_then(Value::as_str),
            Some(effort)
        );
    }

    fn assert_accepts_eud_tools_mcp_approval(reply: &Value, expected_id: &Value) {
        assert_eq!(reply.get("jsonrpc").and_then(Value::as_str), Some("2.0"));
        assert_eq!(reply.get("id"), Some(expected_id));
        assert_eq!(
            reply.pointer("/result/action").and_then(Value::as_str),
            Some("accept")
        );
        assert_eq!(reply.pointer("/result/content"), Some(&Value::Null));
    }

    fn assert_accepts_command_approval(reply: &Value, expected_id: &Value) {
        assert_eq!(reply.get("jsonrpc").and_then(Value::as_str), Some("2.0"));
        assert_eq!(reply.get("id"), Some(expected_id));
        assert_eq!(
            reply.pointer("/result/decision").and_then(Value::as_str),
            Some("accept")
        );
    }

    fn assert_declines_approval(reply: &Value, expected_id: &Value) {
        assert_eq!(reply.get("jsonrpc").and_then(Value::as_str), Some("2.0"));
        assert_eq!(reply.get("id"), Some(expected_id));
        assert_eq!(
            reply.pointer("/result/decision").and_then(Value::as_str),
            Some("decline")
        );
    }

    async fn next_event(
        events: &mut tokio::sync::mpsc::Receiver<AppServerEvent>,
    ) -> AppServerEvent {
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("timed out waiting for app-server event")
            .expect("app-server event channel closed")
    }

    #[tokio::test]
    #[cfg(windows)]
    async fn sandbox_failure_before_start_response_is_reported_immediately() {
        let (client_write, server_read) = tokio::io::duplex(16384);
        let (mut server, client_read) = tokio::io::duplex(16384);
        let (mut client, _events) = CodexAppServerClient::new_with_stdio(client_read, client_write);
        client.initialized = true;
        let stub = tokio::spawn(async move {
            let mut requests = BufReader::new(server_read).lines();
            let id = assert_client_request(
                &read_json_line(&mut requests).await,
                "windowsSandbox/readiness",
            );
            write_json_line(
                &mut server,
                json!({"id":id,"result":{"status":"notConfigured"}}),
            )
            .await;
            let id = assert_client_request(
                &read_json_line(&mut requests).await,
                "windowsSandbox/setupStart",
            );
            write_json_line(&mut server, json!({"method":"windowsSandbox/setupCompleted","params":{"mode":"elevated","success":false,"error":"helper failed"}})).await;
            write_json_line(&mut server, json!({"id":id,"result":{}})).await;
            std::future::pending::<()>().await;
        });
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            client.ensure_workspace_sandbox(std::path::Path::new("C:\\project")),
        )
        .await
        .unwrap();
        stub.abort();
        assert!(result.unwrap_err().message.contains("helper failed"));
    }

    #[tokio::test]
    async fn manual_compaction_uses_native_thread_request_and_events() {
        let (client_write, server_read) = tokio::io::duplex(16 * 1024);
        let (server_write, client_read) = tokio::io::duplex(16 * 1024);

        let stub = tokio::spawn(async move {
            let mut client_requests = BufReader::new(server_read).lines();
            let mut server_responses = server_write;

            let initialize = read_json_line(&mut client_requests).await;
            let initialize_id = assert_client_request(&initialize, "initialize");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":initialize_id,"result":{"protocolVersion":1}}),
            )
            .await;
            let initialized = read_json_line(&mut client_requests).await;
            assert_initialized_notification(&initialized);

            let compact = read_json_line(&mut client_requests).await;
            let compact_id = assert_client_request(&compact, "thread/compact/start");
            assert_eq!(
                compact.pointer("/params/threadId").and_then(Value::as_str),
                Some("thread-compact")
            );
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":compact_id,"result":{}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"item/started",
                    "params":{"threadId":"thread-compact","item":{"id":"compact-1","type":"contextCompaction"}}
                }),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"item/completed",
                    "params":{"threadId":"thread-compact","item":{"id":"compact-1","type":"contextCompaction"}}
                }),
            )
            .await;
        });

        let (mut client, mut events) =
            CodexAppServerClient::new_with_stdio(client_read, client_write);
        client.set_thread_id("thread-compact".to_string()).await;
        client
            .start_compaction()
            .await
            .expect("native compaction request should start");
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::ContextCompactionStarted { turn_id: None }
        );
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::ContextCompactionCompleted
        );
        stub.await.expect("app-server stub should complete");
    }

    #[tokio::test]
    async fn model_list_collects_all_visible_pages_in_server_order() {
        let (client_write, server_read) = tokio::io::duplex(16 * 1024);
        let (server_write, client_read) = tokio::io::duplex(16 * 1024);

        let stub = tokio::spawn(async move {
            let mut client_requests = BufReader::new(server_read).lines();
            let mut server_responses = server_write;

            let initialize = read_json_line(&mut client_requests).await;
            let initialize_id = assert_client_request(&initialize, "initialize");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":initialize_id,"result":{"protocolVersion":1}}),
            )
            .await;
            let initialized = read_json_line(&mut client_requests).await;
            assert_initialized_notification(&initialized);

            let first = read_json_line(&mut client_requests).await;
            let first_id = assert_client_request(&first, "model/list");
            assert_eq!(first.pointer("/params/includeHidden"), Some(&json!(false)));
            assert_eq!(first.pointer("/params/cursor"), Some(&Value::Null));
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "id":first_id,
                    "result":{
                        "data":[{
                            "model":"gpt-5.5-codex",
                            "displayName":"GPT-5.5 Codex",
                            "description":"Most capable",
                            "supportedReasoningEfforts":[{
                                "reasoningEffort":"medium",
                                "description":"Balanced"
                            }],
                            "defaultReasoningEffort":"medium",
                            "isDefault":true
                        }],
                        "nextCursor":"page-2"
                    }
                }),
            )
            .await;

            let second = read_json_line(&mut client_requests).await;
            let second_id = assert_client_request(&second, "model/list");
            assert_eq!(second.pointer("/params/cursor"), Some(&json!("page-2")));
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "id":second_id,
                    "result":{
                        "data":[{
                            "model":"gpt-5.4-mini",
                            "displayName":"GPT-5.4 Mini",
                            "description":"Fast",
                            "supportedReasoningEfforts":[{
                                "reasoningEffort":"low",
                                "description":"Fast"
                            }],
                            "defaultReasoningEffort":"low",
                            "isDefault":false
                        }],
                        "nextCursor":null
                    }
                }),
            )
            .await;
        });

        let (mut client, _events) = CodexAppServerClient::new_with_stdio(client_read, client_write);
        let models = client
            .list_models()
            .await
            .expect("model/list should collect every page");
        assert_eq!(
            models
                .iter()
                .map(|model| model.model.as_str())
                .collect::<Vec<_>>(),
            vec!["gpt-5.5-codex", "gpt-5.4-mini"]
        );
        assert_eq!(
            models[0].supported_reasoning_efforts[0].reasoning_effort,
            "medium"
        );
        stub.await.expect("stub server task should not panic");
    }

    #[tokio::test]
    async fn stdout_eof_marks_transport_closed_for_next_request_recovery() {
        let (client_write, server_read) = tokio::io::duplex(16 * 1024);
        let (server_write, client_read) = tokio::io::duplex(16 * 1024);

        let stub = tokio::spawn(async move {
            let mut client_requests = BufReader::new(server_read).lines();
            let mut server_responses = server_write;

            let initialize = read_json_line(&mut client_requests).await;
            let initialize_id = assert_client_request(&initialize, "initialize");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":initialize_id,"result":{"protocolVersion":1}}),
            )
            .await;
            assert_initialized_notification(&read_json_line(&mut client_requests).await);

            let model_list = read_json_line(&mut client_requests).await;
            assert_client_request(&model_list, "model/list");
        });

        let (mut client, mut events) =
            CodexAppServerClient::new_with_stdio(client_read, client_write);
        let error = client
            .list_models()
            .await
            .expect_err("stdout EOF must fail the pending request");
        assert!(error.message.contains("app-server stdout closed"));
        assert!(error.message.contains("app-server transport is closed"));
        assert!(client.is_transport_closed());
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::Error(error.message)
        );
        stub.await.expect("stub server task should not panic");
    }

    #[tokio::test]
    async fn app_server_json_rpc_stdio_streaming_thread_reuse_and_approvals() {
        let (client_write, server_read) = tokio::io::duplex(32 * 1024);
        let (server_write, client_read) = tokio::io::duplex(32 * 1024);

        let stub = tokio::spawn(async move {
            let mut client_requests = BufReader::new(server_read).lines();
            let mut server_responses = server_write;

            let initialize = read_json_line(&mut client_requests).await;
            let initialize_id = assert_client_request(&initialize, "initialize");
            assert_initialize_params(&initialize);
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":initialize_id,"result":{"protocolVersion":1}}),
            )
            .await;
            let initialized = read_json_line(&mut client_requests).await;
            assert_initialized_notification(&initialized);

            let thread_start = read_json_line(&mut client_requests).await;
            let thread_start_id = assert_client_request(&thread_start, "thread/start");
            assert_thread_start_sandbox(&thread_start);
            assert_eud_tools_config(&thread_start, "http://127.0.0.1:54321/mcp");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":thread_start_id,"result":{}}),
            )
            .await;

            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"thread/started",
                    "params":{"thread":{"id":"thread-123"}}
                }),
            )
            .await;

            let turn_start = read_json_line(&mut client_requests).await;
            let turn_start_id = assert_client_request(&turn_start, "turn/start");
            assert_prompt(&turn_start, "first prompt");
            assert_local_image(&turn_start, "C:/tmp/screenshot.png");
            assert_turn_thread_id(&turn_start, "thread-123");
            assert_turn_settings(&turn_start, "gpt-5.5-codex", "high");
            assert_eq!(
                turn_start.pointer("/params/outputSchema/type"),
                Some(&json!("object"))
            );
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":turn_start_id,"result":{}}),
            )
            .await;

            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "id":"approval-mcp",
                    "method":"mcpServer/elicitation/request",
                    "params":{
                        "server":"eud-tools",
                        "serverName":"eud-tools",
                        "_meta":{"codex_approval_kind":"mcp_tool_call"},
                        "message":"Allow eud-tools MCP call?"
                    }
                }),
            )
            .await;
            let mcp_reply = read_json_line(&mut client_requests).await;
            assert_accepts_eud_tools_mcp_approval(&mcp_reply, &json!("approval-mcp"));

            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "id":"approval-command",
                    "method":"item/commandExecution/requestApproval",
                    "params":{"command":"cargo test"}
                }),
            )
            .await;
            let command_reply = read_json_line(&mut client_requests).await;
            assert_accepts_command_approval(&command_reply, &json!("approval-command"));

            // A file change names only its item: the paths come from that
            // item's `item/started`.
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"item/started",
                    "params":{"threadId":"thread-123","turnId":"turn-0","item":{
                        "type":"fileChange","id":"item-fc","status":"inProgress",
                        "changes":[{"path":"C:/workspace/src/main.eps","kind":{"type":"update"},"diff":""}]
                    }}
                }),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "id":"approval-file-change",
                    "method":"item/fileChange/requestApproval",
                    "params":{"threadId":"thread-123","turnId":"turn-0","itemId":"item-fc","startedAtMs":0}
                }),
            )
            .await;
            let file_change_reply = read_json_line(&mut client_requests).await;
            assert_accepts_command_approval(&file_change_reply, &json!("approval-file-change"));

            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "id":"approval-permissions",
                    "method":"item/permissions/requestApproval",
                    "params":{"reason":"read outside the session workspace"}
                }),
            )
            .await;
            let permissions_reply = read_json_line(&mut client_requests).await;
            assert_declines_approval(&permissions_reply, &json!("approval-permissions"));

            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","method":"turn/started","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"inProgress"}}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"item/agentMessage/delta",
                    "params":{"delta":"hello "}
                }),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"item/reasoning/summaryTextDelta",
                    "params":{"delta":"summary "}
                }),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"item/reasoning/textDelta",
                    "params":{"delta":"detail"}
                }),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"item/started",
                    "params":{"item":{
                        "id":"item_1",
                        "type":"mcpToolCall",
                        "server":"eud-tools",
                        "tool":"search_docs",
                        "arguments":{"query":"countdown"},
                        "status":"inProgress"
                    }}
                }),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"item/completed",
                    "params":{"item":{
                        "id":"item_1",
                        "type":"mcpToolCall",
                        "server":"eud-tools",
                        "tool":"search_docs",
                        "status":"completed",
                        "result":{"content":[{"type":"text","text":"2 hits"}]}
                    }}
                }),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","method":"turn/completed","params":{"turnId":"turn-1"}}),
            )
            .await;

            let thread_resume = read_json_line(&mut client_requests).await;
            let thread_resume_id = assert_client_request(&thread_resume, "thread/resume");
            assert_thread_id(&thread_resume, "thread-123");
            assert_eud_tools_config(&thread_resume, "http://127.0.0.1:54321/mcp");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":thread_resume_id,"result":{}}),
            )
            .await;

            let second_turn_start = read_json_line(&mut client_requests).await;
            let second_turn_start_id = assert_client_request(&second_turn_start, "turn/start");
            assert_prompt(&second_turn_start, "second prompt");
            assert_turn_thread_id(&second_turn_start, "thread-123");
            assert_turn_settings(&second_turn_start, "gpt-5.5-codex", "high");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":second_turn_start_id,"result":{}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","method":"turn/started","params":{"threadId":"thread-123","turn":{"id":"turn-2","items":[],"status":"inProgress"}}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","method":"turn/completed","params":{"turnId":"turn-2"}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","method":"turn/started","params":{"threadId":"thread-123","turn":{"id":"","items":[],"status":"inProgress"}}}),
            )
            .await;
        });

        let (mut client, mut events) =
            CodexAppServerClient::new_with_stdio(client_read, client_write);
        client.mcp_server_url = Some("http://127.0.0.1:54321/mcp".to_string());
        client.set_model_selection(Some(CodexModelSelection {
            model: "gpt-5.5-codex".to_string(),
            reasoning_effort: "high".to_string(),
        }));

        client
            .run_turn(AgentTurnInput {
                text: "first prompt".to_string(),
                image_paths: vec![PathBuf::from("C:/tmp/screenshot.png")],
                workspace_root: None,
                workspace_temp: None,
                workspace_access: WorkspaceAccess::Read,
                output_schema: Some(json!({"type": "object"})),
                forbid_tools: false,
                native_tools_enabled: true,
            })
            .await
            .expect("first app-server turn should complete");
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::ThreadStarted {
                thread_id: "thread-123".to_string()
            }
        );
        // The file change whose approval was accepted.
        assert!(matches!(
            next_event(&mut events).await,
            AppServerEvent::ToolCallStarted { name, .. } if name == "fileChange"
        ));
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::TurnStarted {
                turn_id: "turn-1".to_string()
            }
        );
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::AnswerDelta("hello ".to_string())
        );
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::ReasoningDelta("summary ".to_string())
        );
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::ReasoningDelta("detail".to_string())
        );
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::ToolCallStarted {
                item_id: Some("item_1".to_string()),
                mcp_server: Some("eud-tools".to_string()),
                name: "search_docs".to_string(),
                args: Some("{\"query\":\"countdown\"}".to_string()),
            }
        );
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::ToolCallCompleted {
                item_id: Some("item_1".to_string()),
                mcp_server: Some("eud-tools".to_string()),
                name: "search_docs".to_string(),
                result: Some("2 hits".to_string()),
                status: Some("completed".to_string()),
            }
        );
        assert_eq!(next_event(&mut events).await, AppServerEvent::TurnComplete);

        client
            .run_turn(AgentTurnInput::text("second prompt"))
            .await
            .expect("second app-server turn should complete");
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::TurnStarted {
                turn_id: "turn-2".to_string()
            }
        );
        assert_eq!(next_event(&mut events).await, AppServerEvent::TurnComplete);
        assert_eq!(
            next_event(&mut events).await,
            AppServerEvent::Error(
                "turn/started notification has missing or empty required turn.id".to_string()
            )
        );

        stub.await.expect("stub server task should not panic");
    }

    #[tokio::test]
    async fn cancellable_turn_sends_interrupt_and_waits_for_completion() {
        let (client_write, server_read) = tokio::io::duplex(16 * 1024);
        let (server_write, client_read) = tokio::io::duplex(16 * 1024);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();

        let stub = tokio::spawn(async move {
            let mut client_requests = BufReader::new(server_read).lines();
            let mut server_responses = server_write;

            let initialize = read_json_line(&mut client_requests).await;
            let initialize_id = assert_client_request(&initialize, "initialize");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":initialize_id,"result":{"protocolVersion":1}}),
            )
            .await;
            assert_initialized_notification(&read_json_line(&mut client_requests).await);

            let thread_start = read_json_line(&mut client_requests).await;
            let thread_start_id = assert_client_request(&thread_start, "thread/start");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":thread_start_id,"result":{}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"thread/started",
                    "params":{"thread":{"id":"thread-cancel"}}
                }),
            )
            .await;

            let turn_start = read_json_line(&mut client_requests).await;
            let turn_start_id = assert_client_request(&turn_start, "turn/start");
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "id":turn_start_id,
                    "result":{"turn":{"id":"turn-cancel"}}
                }),
            )
            .await;
            started_tx.send(()).expect("test receiver should remain");

            let interrupt = read_json_line(&mut client_requests).await;
            let interrupt_id = assert_client_request(&interrupt, "turn/interrupt");
            assert_eq!(
                interrupt
                    .pointer("/params/threadId")
                    .and_then(Value::as_str),
                Some("thread-cancel")
            );
            assert_eq!(
                interrupt.pointer("/params/turnId").and_then(Value::as_str),
                Some("turn-cancel")
            );
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":interrupt_id,"result":{}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({
                    "jsonrpc":"2.0",
                    "method":"turn/completed",
                    "params":{"turn":{"id":"turn-cancel","status":"interrupted"}}
                }),
            )
            .await;
        });

        let (mut client, _events) = CodexAppServerClient::new_with_stdio(client_read, client_write);
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(0_u64);
        let run = tokio::spawn(async move {
            client
                .run_turn_cancellable(AgentTurnInput::text("cancel this turn"), cancel_rx, 0, None)
                .await
        });

        started_rx.await.expect("turn/start should resolve");
        cancel_tx.send(1).expect("turn should still be running");
        assert!(run
            .await
            .expect("client task should not panic")
            .expect("interrupt should complete"));
        stub.await.expect("stub server task should not panic");
    }

    fn steer_message(id: &str, text: &str) -> crate::steer::SteerMessage {
        crate::steer::SteerMessage {
            steer_id: id.to_string(),
            text: text.to_string(),
            attachments: Vec::new(),
            mentions: Value::Null,
            model_text: crate::steer::frame_for_model(text),
            image_paths: Vec::new(),
        }
    }

    /// Serve `initialize`, `thread/start` and a `turn/start` that names
    /// `turn-steer`, then answer one `turn/steer` with `steer_answer` and end
    /// the turn. Returns the `turn/steer` request the client sent.
    async fn serve_one_steer(
        server_read: tokio::io::DuplexStream,
        mut server_responses: tokio::io::DuplexStream,
        started_tx: tokio::sync::oneshot::Sender<()>,
        steer_answer: impl FnOnce(Value) -> Value,
    ) -> Value {
        let mut client_requests = BufReader::new(server_read).lines();
        let initialize = read_json_line(&mut client_requests).await;
        let initialize_id = assert_client_request(&initialize, "initialize");
        write_json_line(
            &mut server_responses,
            json!({"jsonrpc":"2.0","id":initialize_id,"result":{"protocolVersion":1}}),
        )
        .await;
        assert_initialized_notification(&read_json_line(&mut client_requests).await);
        let thread_start = read_json_line(&mut client_requests).await;
        let thread_start_id = assert_client_request(&thread_start, "thread/start");
        write_json_line(
            &mut server_responses,
            json!({"jsonrpc":"2.0","id":thread_start_id,"result":{}}),
        )
        .await;
        write_json_line(
            &mut server_responses,
            json!({"jsonrpc":"2.0","method":"thread/started","params":{"thread":{"id":"thread-steer"}}}),
        )
        .await;
        let turn_start = read_json_line(&mut client_requests).await;
        let turn_start_id = assert_client_request(&turn_start, "turn/start");
        write_json_line(
            &mut server_responses,
            json!({"jsonrpc":"2.0","id":turn_start_id,"result":{"turn":{"id":"turn-steer"}}}),
        )
        .await;
        started_tx.send(()).expect("test receiver should remain");
        let steer = read_json_line(&mut client_requests).await;
        let steer_id = assert_client_request(&steer, "turn/steer");
        write_json_line(&mut server_responses, steer_answer(steer_id)).await;
        write_json_line(
            &mut server_responses,
            json!({"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"turn-steer","status":"completed"}}}),
        )
        .await;
        steer
    }

    #[tokio::test]
    async fn a_queued_steer_is_sent_to_the_active_turn() {
        let (client_write, server_read) = tokio::io::duplex(16 * 1024);
        let (server_write, client_read) = tokio::io::duplex(16 * 1024);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let stub = tokio::spawn(serve_one_steer(
            server_read,
            server_write,
            started_tx,
            |id| json!({"jsonrpc":"2.0","id":id,"result":{"turnId":"turn-steer"}}),
        ));
        let inbox = crate::steer::SteerInbox::default();
        let announced = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&announced);
        inbox.set_emitter(move |event| sink.lock().push(event));
        inbox.open();
        let (mut client, mut events) =
            CodexAppServerClient::new_with_stdio(client_read, client_write);
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(0_u64);
        let run_inbox = inbox.clone();
        let run = tokio::spawn(async move {
            client
                .run_turn_cancellable(
                    AgentTurnInput::text("build it"),
                    cancel_rx,
                    0,
                    Some(run_inbox),
                )
                .await
        });
        started_rx.await.expect("turn/start should resolve");
        assert_eq!(
            inbox.push(steer_message("steer-1", "use red")),
            crate::steer::SteerPush::Accepted
        );
        assert!(!run.await.unwrap().expect("the turn completes"));
        let steer = stub.await.unwrap();
        assert_eq!(
            steer.pointer("/params/threadId").and_then(Value::as_str),
            Some("thread-steer")
        );
        assert_eq!(
            steer
                .pointer("/params/expectedTurnId")
                .and_then(Value::as_str),
            Some("turn-steer")
        );
        assert_eq!(
            steer
                .pointer("/params/clientUserMessageId")
                .and_then(Value::as_str),
            Some("steer-1")
        );
        assert!(steer
            .pointer("/params/input/0/text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("use red")));
        assert!(inbox.drain().is_empty());
        // The acceptance travels on the event stream, after the events the
        // app-server sent before it, never straight to the panel.
        let mut accepted = None;
        while let Ok(event) = events.try_recv() {
            if let AppServerEvent::SteerAccepted { steer, .. } = event {
                accepted = Some(steer.steer_id);
            }
        }
        assert_eq!(accepted.as_deref(), Some("steer-1"));
        assert!(announced.lock().is_empty());
    }

    /// A cancel while a steer is on its way does not wait for the steer's
    /// answer: the turn is interrupted at once and the steer goes back to the
    /// inbox (from there to the composer).
    #[tokio::test]
    async fn a_cancel_during_steer_delivery_interrupts_without_waiting_for_it() {
        let (client_write, server_read) = tokio::io::duplex(16 * 1024);
        let (server_write, client_read) = tokio::io::duplex(16 * 1024);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (steer_seen_tx, steer_seen_rx) = tokio::sync::oneshot::channel();
        let stub = tokio::spawn(async move {
            let mut client_requests = BufReader::new(server_read).lines();
            let mut server_responses = server_write;
            let initialize = read_json_line(&mut client_requests).await;
            let initialize_id = assert_client_request(&initialize, "initialize");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":initialize_id,"result":{"protocolVersion":1}}),
            )
            .await;
            assert_initialized_notification(&read_json_line(&mut client_requests).await);
            let thread_start = read_json_line(&mut client_requests).await;
            let thread_start_id = assert_client_request(&thread_start, "thread/start");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":thread_start_id,"result":{}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","method":"thread/started","params":{"thread":{"id":"thread-steer"}}}),
            )
            .await;
            let turn_start = read_json_line(&mut client_requests).await;
            let turn_start_id = assert_client_request(&turn_start, "turn/start");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":turn_start_id,"result":{"turn":{"id":"turn-steer"}}}),
            )
            .await;
            started_tx.send(()).expect("test receiver should remain");
            // The steer is never answered.
            let steer = read_json_line(&mut client_requests).await;
            assert_client_request(&steer, "turn/steer");
            steer_seen_tx.send(()).expect("test receiver should remain");
            let interrupt = read_json_line(&mut client_requests).await;
            let interrupt_id = assert_client_request(&interrupt, "turn/interrupt");
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","id":interrupt_id,"result":{}}),
            )
            .await;
            write_json_line(
                &mut server_responses,
                json!({"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"turn-steer","status":"interrupted"}}}),
            )
            .await;
        });
        let inbox = crate::steer::SteerInbox::default();
        inbox.open();
        let (mut client, _events) = CodexAppServerClient::new_with_stdio(client_read, client_write);
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(0_u64);
        let run_inbox = inbox.clone();
        let run = tokio::spawn(async move {
            client
                .run_turn_cancellable(
                    AgentTurnInput::text("build it"),
                    cancel_rx,
                    0,
                    Some(run_inbox),
                )
                .await
        });
        started_rx.await.expect("turn/start should resolve");
        inbox.push(steer_message("steer-1", "use red"));
        steer_seen_rx
            .await
            .expect("the steer reached the app-server");
        cancel_tx.send(1).expect("the turn still runs");
        let interrupted = tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .expect("the cancel does not wait for the steer's answer")
            .unwrap()
            .expect("the interrupt completes");
        assert!(interrupted);
        stub.await.unwrap();
        inbox.close();
        let left = inbox.take_unconsumed();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].steer_id, "steer-1");
    }

    /// A turn that refuses steering (review, compaction, or one that already
    /// ended) leaves the steer in the inbox, unannounced, for the next turn.
    #[tokio::test]
    async fn a_refused_steer_stays_queued_for_the_next_turn() {
        let (client_write, server_read) = tokio::io::duplex(16 * 1024);
        let (server_write, client_read) = tokio::io::duplex(16 * 1024);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let stub = tokio::spawn(serve_one_steer(
            server_read,
            server_write,
            started_tx,
            |id| json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"activeTurnNotSteerable"}}),
        ));
        let inbox = crate::steer::SteerInbox::default();
        let announced = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&announced);
        inbox.set_emitter(move |event| sink.lock().push(event));
        inbox.open();
        let (mut client, _events) = CodexAppServerClient::new_with_stdio(client_read, client_write);
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(0_u64);
        let run_inbox = inbox.clone();
        let run = tokio::spawn(async move {
            client
                .run_turn_cancellable(
                    AgentTurnInput::text("review"),
                    cancel_rx,
                    0,
                    Some(run_inbox),
                )
                .await
        });
        started_rx.await.expect("turn/start should resolve");
        inbox.push(steer_message("steer-1", "use red"));
        assert!(!run.await.unwrap().expect("the turn completes"));
        stub.await.unwrap();
        inbox.close();
        let left = inbox.take_unconsumed();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].steer_id, "steer-1");
        assert!(announced.lock().is_empty());
    }
}

#[cfg(test)]
#[path = "codex_client/approval_tests.rs"]
mod approval_tests;

#[path = "codex_client/approvals.rs"]
mod approvals;
