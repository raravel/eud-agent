use super::{EngineEvent, EventSink};
use crate::{
    ipc,
    provider_runtime::{
        AdapterEventKind, NormalizedBlock, NormalizedUsage, ProviderRuntimeError, RuntimeEventSink,
    },
    session::SessionStore,
};

pub(crate) struct SessionRuntimeEventSink<S> {
    sink: S,
    sessions: SessionStore,
    session_id: String,
    response_id: parking_lot::Mutex<Option<String>>,
    /// Where a provider's own file edits are claimed for the running request.
    path_claims: Option<crate::tool_exec::SessionToolRuntime>,
}

impl<S: EventSink> SessionRuntimeEventSink<S> {
    pub(crate) fn new(sink: S, sessions: SessionStore, session_id: String) -> Self {
        Self {
            sink,
            sessions,
            session_id,
            response_id: parking_lot::Mutex::new(None),
            path_claims: None,
        }
    }

    /// Claim the files a provider's native edit tools report for the running
    /// request, so another session's turn commit leaves them to this one.
    pub(crate) fn with_path_claims(
        mut self,
        runtime: crate::tool_exec::SessionToolRuntime,
    ) -> Self {
        self.path_claims = Some(runtime);
        self
    }

    fn emit_usage(&self, usage: &NormalizedUsage) -> Result<(), ProviderRuntimeError> {
        let Some(token_usage) = &usage.context_usage else {
            return Ok(());
        };
        let turn_id = self.response_id.lock().clone().ok_or_else(|| {
            ProviderRuntimeError::Protocol("context usage has no active response".to_string())
        })?;
        let token_usage = self
            .sessions
            .update_context_usage(&self.session_id, token_usage.clone())
            .unwrap_or_else(|error| {
                eprintln!(
                    "eud-agent: context usage persistence failed: session={} error={error}",
                    self.session_id
                );
                token_usage.clone()
            });
        self.sink
            .emit(EngineEvent::ContextUsage(ipc::ContextUsageEvent {
                turn_id,
                token_usage,
            }))
            .map_err(|error| ProviderRuntimeError::Transport(error.to_string()))
    }
}

impl<S: EventSink + Send + Sync> RuntimeEventSink for SessionRuntimeEventSink<S> {
    fn emit(&self, event: &AdapterEventKind) -> Result<(), ProviderRuntimeError> {
        let agent = match event {
            // The native session identity is run bookkeeping, not transcript.
            AdapterEventKind::NativeSessionStarted { .. } => return Ok(()),
            AdapterEventKind::ResponseStarted { response_id } => {
                *self.response_id.lock() = Some(response_id.clone());
                ipc::AgentEvent {
                    kind: "response_started".to_string(),
                    detail: response_id.clone(),
                    data: None,
                }
            }
            AdapterEventKind::Block(NormalizedBlock::Text { text, .. }) => ipc::AgentEvent {
                kind: "delta".to_string(),
                detail: text.clone(),
                data: None,
            },
            AdapterEventKind::Block(NormalizedBlock::Reasoning { text, .. }) => ipc::AgentEvent {
                kind: "reasoning".to_string(),
                detail: text.clone(),
                data: None,
            },
            AdapterEventKind::Block(NormalizedBlock::ToolCall { call, .. }) => ipc::AgentEvent {
                kind: "tool_call".to_string(),
                detail: call.name.clone(),
                data: Some(ipc::AgentEventData {
                    call_id: Some(call.id.clone()),
                    args: Some(call.arguments.to_string()),
                    result: None,
                    status: None,
                }),
            },
            AdapterEventKind::Block(NormalizedBlock::ToolResult { result, .. }) => {
                ipc::AgentEvent {
                    kind: "tool_result".to_string(),
                    detail: result.name.clone(),
                    data: Some(ipc::AgentEventData {
                        call_id: Some(result.id.clone()),
                        args: None,
                        result: Some(result.result.to_string()),
                        status: Some(
                            if result.is_error {
                                "failed"
                            } else {
                                "completed"
                            }
                            .to_string(),
                        ),
                    }),
                }
            }
            AdapterEventKind::NativeToolObservation {
                call_id,
                name,
                arguments,
                result,
                status,
                ..
            } => {
                if let (Some(runtime), Some(arguments)) = (&self.path_claims, arguments) {
                    if status.as_deref() != Some("declined") {
                        runtime.claim_native_tool_paths(name, arguments);
                    }
                }
                let kind = match status.as_deref() {
                    Some("started") => "tool_call",
                    Some("completed" | "failed" | "declined") => "tool_result",
                    Some(_) | None => {
                        return Err(ProviderRuntimeError::Protocol(
                            "native tool observation has an invalid lifecycle status".to_string(),
                        ))
                    }
                };
                ipc::AgentEvent {
                    kind: kind.to_string(),
                    detail: name.clone(),
                    data: Some(ipc::AgentEventData {
                        call_id: call_id.clone(),
                        args: arguments.as_ref().map(serde_json::Value::to_string),
                        result: result.as_ref().map(serde_json::Value::to_string),
                        status: if kind == "tool_result" {
                            status.clone()
                        } else {
                            None
                        },
                    }),
                }
            }
            AdapterEventKind::Usage(usage) => return self.emit_usage(usage),
            AdapterEventKind::SteerApplied(steers) => {
                if let Some(runtime) = &self.path_claims {
                    runtime.steer_inbox().applied(steers);
                }
                return Ok(());
            }
            AdapterEventKind::ResponseFinished { response_id, .. } => {
                self.response_id.lock().take();
                ipc::AgentEvent {
                    kind: "response_finished".to_string(),
                    detail: response_id.clone(),
                    data: None,
                }
            }
            AdapterEventKind::TransportClosed => {
                self.response_id.lock().take();
                ipc::AgentEvent {
                    kind: "transport_closed".to_string(),
                    detail: String::new(),
                    data: None,
                }
            }
        };
        self.sink
            .emit(EngineEvent::Agent(agent))
            .map_err(|error| ProviderRuntimeError::Transport(error.to_string()))
    }
}
