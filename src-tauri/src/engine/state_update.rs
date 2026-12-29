use super::*;
use crate::task_state::{self, TaskStateEvent, TaskStateEventKind, TurnFacts};

pub(super) struct PendingTurn {
    request_id: String,
    client_turn_id: String,
    text: String,
    mentions: Option<String>,
    plan: Option<(String, String)>,
    anchor: String,
    epoch: u64,
    generation: u64,
}

#[derive(Default)]
pub(super) struct CompilerLane {
    pending: Option<PendingTurn>,
    job: Option<tokio::task::JoinHandle<()>>,
    active: Arc<SyncMutex<bool>>,
}

impl CompilerLane {
    pub(super) fn invalidate(&mut self) {
        *self.active.lock() = false;
        if let Some(job) = self.job.take() {
            job.abort();
        }
        self.pending = None;
    }

    #[cfg(test)]
    pub(super) async fn drain(&mut self) {
        if let Some(job) = self.job.take() {
            job.await.unwrap();
        }
    }
}

impl Drop for CompilerLane {
    fn drop(&mut self) {
        self.invalidate();
    }
}

pub(super) fn is_lookup(text: &str) -> bool {
    let text = text.trim().trim_end_matches('?').trim().to_lowercase();
    matches!(
        text.as_str(),
        "현재 진행 상황은"
            | "진행 상황은"
            | "진행 상황 알려줘"
            | "현재 진행 상황 알려줘"
            | "지금 어디까지 했어"
            | "현재 상태는"
            | "현재 상태 알려줘"
            | "현재 빌드 상태는"
            | "마지막 빌드 결과는"
            | "마지막 빌드 결과 알려줘"
            | "what is the current status"
            | "what's the current status"
            | "show current status"
            | "what was the last build result"
    )
}

impl<R: RuntimeExecutor, S: EventSink> AgentEngine<R, S> {
    pub(super) fn record_turn_facts(
        &mut self,
        result: &AgentTurnResult,
        text: &str,
        mentions: Option<&str>,
    ) -> anyhow::Result<()> {
        let (Some(request_id), Some(client_turn_id)) = (
            self.current_request_id.clone(),
            self.current_client_turn_id.clone(),
        ) else {
            return Ok(());
        };
        let record = self.session_store.load(&self.session_id)?;
        let leaf = record.task_state.leaf_id.as_deref();
        if matches!(result, AgentTurnResult::Cancelled) {
            self.session_store.append_task_event(
                &self.session_id,
                leaf,
                TaskStateEvent::new(
                    Some(client_turn_id),
                    Some(request_id),
                    TaskStateEventKind::TurnCancelled,
                ),
            )?;
            return Ok(());
        }
        if self.session_kind != crate::session::SessionKind::Eps
            || self.worker_origin.is_some()
            || !matches!(
                result,
                AgentTurnResult::Answer { .. } | AgentTurnResult::Plan { .. }
            )
        {
            return Ok(());
        }

        let plan = self
            .current_plan_markdown
            .clone()
            .zip(self.approved_plan_sha256.clone());
        let entries = self.collect_applied_entries(&request_id);
        let mut paths = std::collections::BTreeSet::new();
        for entry in &entries {
            use journal::JournalTarget::*;
            match &entry.target {
                Path { path }
                | WorkspacePath { path, .. }
                | ProjectManifest { path }
                | Map { path, .. } => {
                    paths.insert(path.clone());
                }
                Rename { from, to } => {
                    paths.extend([from.clone(), to.clone()]);
                }
                _ => {}
            }
        }
        let commits = self.last_turn_commits.lock().clone();
        if let Ok(root) = self.runtime.project_root() {
            for commit in &commits {
                if let Ok(files) = crate::git::commit_paths_of(&root, &commit.sha) {
                    paths.extend(files);
                }
            }
        }
        let total = paths.len();
        let changed_files: Vec<_> = paths
            .into_iter()
            .filter(|p| p.len() <= 256)
            .take(24)
            .collect();
        let current = self.runtime.current_project_revision().ok();
        let build = self.runtime.latest_build_progress();
        let build_current = build
            .as_ref()
            .is_some_and(|b| Some(&b.input_revision) == current.as_ref());
        let checks = if build.as_ref().is_some_and(|b| b.success) {
            self.runtime.map_checks().map(|m| m.evidence())
        } else {
            None
        };
        let inputs_changed = self
            .build_check
            .initial
            .as_ref()
            .zip(current.as_ref())
            .is_some_and(|(a, b)| a != b);
        let lookup = matches!(result, AgentTurnResult::Answer { .. })
            && is_lookup(text)
            && mentions.is_none()
            && self.current_plan_markdown.is_none()
            && self.turn_skills.is_empty()
            && entries.is_empty()
            && total == 0
            && commits.is_empty()
            && build.is_none()
            && !inputs_changed
            && self.runtime.request_action_counts().1 == 0
            && self.execution_mode == crate::autonomous::ExecutionMode::Interactive
            && self.shown_worker_reports.is_empty();
        let facts = TurnFacts {
            pending_verification: self.build_check.pending.clone(),
            request_id: request_id.clone(),
            client_turn_id: client_turn_id.clone(),
            approved_plan_sha256: self.approved_plan_sha256.clone(),
            omitted_files: total - changed_files.len(),
            changed_files,
            journal_entries: entries.len(),
            inputs_changed,
            build: build.map(Into::into),
            build_current,
            checks,
        };
        let event = TaskStateEvent::new(
            Some(client_turn_id.clone()),
            Some(request_id.clone()),
            TaskStateEventKind::TurnRecorded {
                facts: Box::new(facts),
            },
        );
        let anchor = event.id.clone();
        self.session_store
            .append_task_event(&self.session_id, leaf, event)?;
        if !lookup && text != crate::worker::WORKER_CONTINUE_TEXT {
            self.compiler.pending = Some(PendingTurn {
                request_id,
                client_turn_id,
                text: text.to_owned(),
                mentions: mentions.map(str::to_owned),
                plan,
                anchor,
                epoch: record.context_state.instruction_epoch,
                generation: self
                    .turn_generation
                    .unwrap_or_else(|| *self.cancellation.borrow()),
            });
        }
        Ok(())
    }

    pub(super) fn launch_compiler(&mut self) {
        let Some(turn) = self.compiler.pending.take() else {
            return;
        };
        if *self.cancellation.borrow() != turn.generation {
            return;
        }
        let Some(workspace) = self.executor.current_workspace() else {
            return;
        };
        let Ok(record) = self.session_store.load(&self.session_id) else {
            return;
        };
        let state = record.task_state;
        let Some(last) = state
            .events
            .iter()
            .find(|e| Some(&e.id) == state.leaf_id.as_ref())
        else {
            return;
        };
        // Settlement can append one acceptance after the captured facts, before dispatch.
        if record.context_state.instruction_epoch != turn.epoch
            || !(last.id == turn.anchor
                || (last.parent_id.as_ref() == Some(&turn.anchor)
                    && last.request_id.as_ref() == Some(&turn.request_id)
                    && matches!(last.kind, TaskStateEventKind::RequestAccepted { .. })))
        {
            return;
        }
        let base = JobBase {
            revision: state.projection.revision,
            instruction_epoch: turn.epoch,
            branch: state.leaf_id,
        };
        let generation = turn.generation;
        let identity = RunIdentity {
            cancellation_generation: generation,
            ..self.run_identity(&format!("{}-task-state", turn.request_id))
        };
        let cancellation = self.cancellation.clone();
        let active = Arc::new(SyncMutex::new(true));
        self.compiler.active = active.clone();
        let store = self.session_store.clone();
        let session = self.session_id.clone();
        let sink = self.sink.clone();
        let provider = self.provider_binding.provider;
        let model = self.provider_binding.model.clone();
        let client = turn.client_turn_id.clone();
        let request_id = turn.request_id.clone();
        let expected = base.clone();
        let publish = move |kind: TaskStateEventKind, cleanup_failed: bool| {
            let valid = active.lock();
            if !*valid || *cancellation.borrow() != generation {
                return;
            }
            let failed = matches!(kind, TaskStateEventKind::StateCompilationFailed { .. });
            let event = TaskStateEvent::new(Some(client), Some(request_id), kind);
            match store.append_compiler_event(&session, &expected, event) {
                Ok(true) if failed || cleanup_failed => {
                    let detail = if failed {
                        crate::tr!("engine.task_state_update_failed")
                    } else {
                        crate::tr!("engine.task_state_cleanup_failed")
                    };
                    let _ = sink.emit(EngineEvent::Progress(ipc::ProgressEvent {
                        stage: ipc::ProgressStage::TaskStateWarning,
                        detail: Some(detail),
                        provider: Some(provider),
                        model: Some(model),
                    }));
                }
                Err(error) => eprintln!("eud-agent: compiler append failed: {error}"),
                _ => {}
            }
        };
        let root = workspace.workspace_root;
        let candidates = task_state::collect_artifact_candidates(&root).unwrap_or_default();
        let input = turn.input(&state.projection, &candidates);
        let prompt = match input.prompt() {
            Ok(prompt) => prompt,
            Err(error) => return publish(failure("input_too_large", error), false),
        };
        let binding = match self.binding_snapshot(true) {
            Ok(binding) => binding,
            Err(error) => return publish(failure("binding_error", error.message), false),
        };
        let cwd = match crate::provider_runtime::CompilerInputWorkspace::prepare(
            &self.runtime.data_dirs(),
        ) {
            Ok(cwd) => cwd,
            Err(error) => return publish(failure("workspace_error", error.to_string()), false),
        };
        let job = self.executor.run_structured(StructuredJobRequest {
            identity,
            binding,
            kind: StructuredJobKind::TaskStateCompiler,
            prompt,
            workspace_root: cwd.root().to_path_buf(),
            output_schema: task_state::compiler_output_schema(),
            base: base.clone(),
            policy: RunPolicy {
                active_deadline: Some(TASK_STATE_COMPILER_DEADLINE),
                shutdown_grace: std::time::Duration::from_secs(2),
                max_output_bytes: task_state::MAX_SEMANTIC_EVENT_BYTES,
                max_output_tokens: Some(TASK_STATE_COMPILER_OUTPUT_TOKENS),
                max_tool_rounds: 0,
                allow_resume: false,
            },
        });
        self.compiler.job = Some(tokio::spawn(async move {
            let outcome = job.await;
            let cleanup_failed = cwd.close().is_err();
            let kind = match outcome {
                RunOutcome::Structured {
                    value,
                    base: returned,
                } if returned == base => {
                    turn.validate(value, &state.projection, &candidates, &root)
                }
                RunOutcome::Structured { .. } => return,
                RunOutcome::Failed(error) => {
                    let code = if matches!(
                        error,
                        crate::provider_runtime::ProviderRuntimeError::TimedOut
                    ) {
                        "timeout"
                    } else {
                        "runtime_error"
                    };
                    failure(code, error.to_string())
                }
                RunOutcome::Cancelled => return,
                _ => failure("invalid_outcome", "unexpected compiler outcome".into()),
            };
            publish(kind, cleanup_failed);
        }));
    }
}

fn failure(code: &str, detail: String) -> TaskStateEventKind {
    TaskStateEventKind::StateCompilationFailed {
        reason_code: code.into(),
        detail: task_state::bounded_compilation_detail(detail),
    }
}

impl PendingTurn {
    fn input<'a>(
        &'a self,
        previous_projection: &'a task_state::ActiveTaskProjection,
        artifact_candidates: &'a [task_state::ArtifactCandidate],
    ) -> task_state::TaskStateCompilerInput<'a> {
        task_state::TaskStateCompilerInput {
            previous_projection,
            current_user_text: &self.text,
            resolved_mentions: self.mentions.as_deref(),
            approved_plan: self.plan.as_ref().map(|(text, _)| text.as_str()),
            artifact_candidates,
        }
    }

    fn validate(
        &self,
        value: serde_json::Value,
        previous: &task_state::ActiveTaskProjection,
        candidates: &[task_state::ArtifactCandidate],
        root: &std::path::Path,
    ) -> TaskStateEventKind {
        let delta = match self.input(previous, candidates).bind_delta(
            value,
            &self.client_turn_id,
            &self.request_id,
        ) {
            Ok(delta) => delta,
            Err(error) => return failure("invalid_output", error),
        };
        let validation = task_state::ProvenanceValidationContext {
            client_turn_id: &self.client_turn_id,
            user_text: &self.text,
            request_id: &self.request_id,
            approved_plan: self.plan.as_ref().map(|(markdown, sha256)| {
                task_state::ApprovedPlanEvidence {
                    request_id: &self.request_id,
                    markdown,
                    sha256,
                }
            }),
            workspace_root: Some(root),
            accepted_journal_entry_ids: &HashSet::new(),
        };
        match task_state::validate_compiler_delta(previous, &delta, &validation) {
            Ok(_) => TaskStateEventKind::SemanticDelta { delta },
            Err(error) => failure("provenance_invalid", error),
        }
    }
}
