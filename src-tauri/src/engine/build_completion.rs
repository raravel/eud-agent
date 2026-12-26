use super::*;

#[derive(Default)]
pub(super) struct BuildCheck {
    pub(super) initial: Option<String>,
    pub(super) retried: bool,
    pub(super) map_retried: bool,
    pub(super) warning: Option<String>,
    pub(super) summary: Option<String>,
}

impl BuildCheck {
    pub(super) fn new(initial: Option<String>) -> Self {
        Self {
            initial,
            ..Default::default()
        }
    }
}

pub(super) enum CompletionIssue {
    Build(String),
    BuildWarning(String),
    Map(String),
    Warning(String),
}

impl CompletionIssue {
    pub(super) fn blocker(&self) -> Option<String> {
        match self {
            Self::Build(reason) => Some(format!("{} {reason}", crate::tr!("engine.autonomous.build_required"))),
            Self::Map(reason) => Some(format!(
                "[map verification]\n{reason}\nInspect the existing diagnostics. Fix only problems within this request. Rebuild after changing inputs and rerun the affected checks. Do not change tests to hide failures or start another worker. Report remaining issues and distinguish emulation from in-game verification."
            )),
            Self::Warning(_) | Self::BuildWarning(_) => None,
        }
    }

    pub(super) fn warning(&self) -> String {
        match self {
            Self::Build(reason) | Self::BuildWarning(reason) => {
                format!(
                    "{} {}",
                    crate::tr!("engine.build.unverified", reason = reason),
                    crate::tr!("engine.build.unchecked")
                )
            }
            Self::Map(reason) | Self::Warning(reason) => {
                crate::tr!("engine.map_check.unverified", reason = reason).to_string()
            }
        }
    }
}

impl<R: RuntimeExecutor, S: EventSink> AgentEngine<R, S> {
    /// Compare actual inputs, including edits from provider-native tools outside the journal.
    /// A worker's automatic continuation starts a new request *after* its edits.
    pub(super) fn completion_issue(&self, request_id: &str) -> Option<CompletionIssue> {
        let Ok(current) = self.runtime.current_project_revision() else {
            return Some(CompletionIssue::Build(
                crate::tr!("engine.build.unreadable").to_string(),
            ));
        };
        let latest = self.runtime.latest_build_progress();
        if latest
            .as_ref()
            .is_some_and(|b| b.success && b.input_revision == current)
        {
            let (blocking, reason) = self.runtime.map_checks()?.report()?;
            return Some(if blocking {
                CompletionIssue::Map(reason)
            } else {
                CompletionIssue::Warning(reason)
            });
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
            return latest.map(|build| {
                CompletionIssue::BuildWarning(if build.input_revision == current {
                    crate::tr!("engine.build.failed").to_string()
                } else {
                    crate::tr!("engine.build.stale").to_string()
                })
            });
        }
        Some(CompletionIssue::Build(match latest {
            None => crate::tr!("engine.build.missing").to_string(),
            Some(build) if build.input_revision != current => {
                crate::tr!("engine.build.stale").to_string()
            }
            Some(_) => crate::tr!("engine.build.failed").to_string(),
        }))
    }

    pub(super) fn set_build_notice(&mut self, issue: Option<&CompletionIssue>) {
        use crate::native_build::MapDeployment;
        self.build_check.summary = None;
        self.build_check.warning = issue.map(CompletionIssue::warning);
        if matches!(
            issue,
            Some(CompletionIssue::Build(_) | CompletionIssue::BuildWarning(_))
        ) {
            return;
        }
        let Some(deployment) = self
            .runtime
            .latest_build_progress()
            .and_then(|b| b.deployment)
        else {
            return;
        };
        let emulator = if issue.is_some() {
            crate::tr!("engine.map_check.review")
        } else if self.runtime.automatic_map_check_passed() {
            crate::tr!("engine.map_check.passed")
        } else {
            crate::tr!("engine.map_check.no_result")
        };
        let copy = match deployment {
            MapDeployment::Copied => crate::tr!("engine.copy.copied"),
            MapDeployment::Failed => crate::tr!("engine.copy.failed"),
            MapDeployment::PathUnavailable => crate::tr!("engine.copy.path_unavailable"),
            MapDeployment::NotAttempted => crate::tr!("engine.copy.not_attempted"),
        };
        let summary = format!(
            "{} · {emulator} · {copy}",
            crate::tr!("engine.build.passed")
        );
        if let Some(warning) = &mut self.build_check.warning {
            *warning = format!("{summary}\n{warning}");
        } else if deployment == MapDeployment::Failed {
            self.build_check.warning = Some(summary);
        } else {
            self.build_check.summary = Some(summary);
        }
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

    pub(super) fn verification_retry(
        &mut self,
        previous: &AgentTurnInput,
        issue: &CompletionIssue,
    ) -> Option<AgentTurnInput> {
        let text = match issue {
            CompletionIssue::Build(reason) if !self.build_check.retried => {
                self.build_check.retried = true;
                format!(
                "[build verification]\n{reason}\nRun build_run for the current integrated project. If the latest build failed, use its diagnostics to fix only errors within this request and rebuild. Preserve other sessions' work. Do not repeat completed edits or start another worker. If blocked, report the remaining problem. Give the final answer for the original request, including the verification result."
                )
            }
            CompletionIssue::Map(_) if !self.build_check.map_retried => {
                self.build_check.map_retried = true;
                issue.blocker()?
            }
            _ => return None,
        };
        Some(AgentTurnInput {
            text,
            image_paths: Vec::new(),
            workspace_root: previous.workspace_root.clone(),
            workspace_temp: previous.workspace_temp.clone(),
            workspace_access: previous.workspace_access,
            native_tools_enabled: previous.native_tools_enabled,
            output_schema: None,
            forbid_tools: false,
        })
    }
}
