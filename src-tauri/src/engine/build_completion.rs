use super::*;

#[derive(Default)]
pub(super) struct BuildCheck {
    pub(super) initial: Option<String>,
    pub(super) retried: bool,
    pub(super) warning: Option<String>,
}

impl BuildCheck {
    pub(super) fn new(initial: Option<String>) -> Self {
        Self {
            initial,
            ..Default::default()
        }
    }
}

impl<R: RuntimeExecutor, S: EventSink> AgentEngine<R, S> {
    /// Compare actual inputs, including edits from provider-native tools outside the journal.
    /// A worker's automatic continuation starts a new request *after* its edits.
    pub(super) fn build_gap(&self, request_id: &str) -> Option<String> {
        let Ok(current) = self.runtime.current_project_revision() else {
            return Some(crate::tr!("engine.build.unreadable").to_string());
        };
        let latest = self.runtime.latest_build_progress();
        if latest
            .as_ref()
            .is_some_and(|b| b.success && b.input_revision == current)
        {
            return None;
        }
        let changed = match &self.build_check.initial {
            Some(initial) => initial != &current,
            // Older autonomous checkpoints do not have a starting revision.
            None => self
                .journal_store
                .selected_entries(request_id, &journal::DecisionIds::All)
                .map(|entries| {
                    entries.iter().any(|entry| {
                        !matches!(entry.target, journal::JournalTarget::WorkspacePath { .. })
                    })
                })
                .unwrap_or(true),
        };
        if !changed && !self.runtime.sound_build_required() && !self.worker_build_pending() {
            return None;
        }
        Some(match latest {
            None => crate::tr!("engine.build.missing").to_string(),
            Some(build) if build.input_revision != current => {
                crate::tr!("engine.build.stale").to_string()
            }
            Some(_) => crate::tr!("engine.build.failed").to_string(),
        })
    }

    fn worker_build_pending(&self) -> bool {
        if self.shown_worker_reports.is_empty() {
            return false;
        }
        let Ok(record) = self.session_store.load(&self.session_id) else {
            return true;
        };
        record.workers.iter().any(|worker| {
            self.shown_worker_reports.contains(&worker.id)
                && record.workers.iter().any(|peer| {
                    peer.parent_request_id == worker.parent_request_id && peer.build_inputs_changed
                })
        })
    }

    pub(super) fn build_retry_turn(previous: &AgentTurnInput, reason: &str) -> AgentTurnInput {
        AgentTurnInput {
            text: format!(
                "[build verification]\n{reason}\nRun build_run for the current integrated project. If the latest build failed, use its diagnostics to fix only errors within this request and rebuild. Preserve other sessions' work. Do not repeat completed edits or start another worker. If blocked, report the remaining problem. Give the final answer for the original request, including the verification result."
            ),
            image_paths: Vec::new(),
            workspace_root: previous.workspace_root.clone(),
            workspace_temp: previous.workspace_temp.clone(),
            workspace_access: previous.workspace_access,
            native_tools_enabled: previous.native_tools_enabled,
            output_schema: None,
            forbid_tools: false,
        }
    }
}
