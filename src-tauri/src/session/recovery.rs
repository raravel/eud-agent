use super::*;
use crate::autonomous::AutonomousRunStatus;
use crate::team::TeamTaskStatus;
use crate::worker::WorkerStatus;
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct RecoveryPlan {
    pub teams: Vec<String>,
    pub autonomous: Vec<String>,
    pub workers: Vec<String>,
}

// Ignore conversation logs and context snapshots when upgrading old stores.
#[derive(Deserialize)]
struct Status<T> {
    status: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Activity {
    autonomous_run: Option<Status<AutonomousRunStatus>>,
    #[serde(default)]
    team_tasks: Vec<Status<TeamTaskStatus>>,
    #[serde(default)]
    workers: Vec<Status<WorkerStatus>>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Stamp {
    modified: SystemTime,
    bytes: u64,
}

impl SessionStore {
    // Only cache records known to need no recovery. New, changed and pending
    // records are always checked, including after a crash during recovery.
    pub(crate) fn recovery_plan(&self) -> RecoveryPlan {
        let cache = self.dirs.app_local_data().join("session-recovery-v1.json");
        let previous: HashMap<String, Stamp> = fs::read(&cache)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut idle = HashMap::new();
        let mut plan = RecoveryPlan::default();
        let mut stamps = HashMap::new();
        if let Ok(entries) = fs::read_dir(&self.sessions_dir) {
            for entry in entries.flatten() {
                let Ok(info) = entry.metadata() else { continue };
                let Ok(modified) = info.modified() else {
                    continue;
                };
                if info.is_file() {
                    stamps.insert(
                        entry.file_name(),
                        Stamp {
                            modified,
                            bytes: info.len(),
                        },
                    );
                }
            }
        }
        for meta in self.read_index().sessions {
            let path = self.record_path(&meta.id);
            let stamp = path.file_name().and_then(|name| stamps.remove(name));
            if let Some(current) = stamp.as_ref() {
                if previous.get(&meta.id) == Some(current) {
                    idle.insert(
                        meta.id,
                        Stamp {
                            modified: current.modified,
                            bytes: current.bytes,
                        },
                    );
                    continue;
                }
            }
            let activity = fs::read(&path).ok().and_then(|bytes| {
                let json = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
                serde_json::from_slice::<Activity>(json).ok()
            });
            let Some(activity) = activity else {
                eprintln!("eud-agent: cannot inspect session {} for recovery", meta.id);
                continue;
            };
            let eps = meta.kind == SessionKind::Eps;
            let team = eps
                && activity.team_tasks.iter().any(|task| {
                    matches!(
                        task.status,
                        TeamTaskStatus::Queued
                            | TeamTaskStatus::Running
                            | TeamTaskStatus::CandidateReady
                    )
                });
            let workers = eps
                && activity
                    .workers
                    .iter()
                    .any(|worker| worker.status.is_active());
            let autonomous = activity.autonomous_run.is_some_and(|run| {
                matches!(
                    run.status,
                    AutonomousRunStatus::Running
                        | AutonomousRunStatus::Pausing
                        | AutonomousRunStatus::WaitingInput
                )
            });
            if team {
                plan.teams.push(meta.id.clone());
            }
            if workers {
                plan.workers.push(meta.id.clone());
            }
            if autonomous {
                plan.autonomous.push(meta.id.clone());
            }
            if !team && !workers && !autonomous {
                // Avoid reusing a timestamp within a coarse filesystem tick.
                if let Some(stamp) =
                    stamp.filter(|s| s.modified.elapsed().is_ok_and(|age| age.as_secs() >= 2))
                {
                    idle.insert(meta.id, stamp);
                }
            }
        }
        if idle != previous {
            if let Ok(bytes) = serde_json::to_vec(&idle) {
                if let Err(error) = write_atomic_bytes(&cache, &bytes) {
                    eprintln!("eud-agent: cannot update session recovery index: {error}");
                }
            }
        }
        plan
    }
}
