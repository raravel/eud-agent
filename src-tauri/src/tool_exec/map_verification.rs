use super::SessionToolRuntime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MapChecks {
    automatic: Option<Issue>,
    #[serde(default)]
    automatic_passed: bool,
    #[serde(default)]
    passed: BTreeSet<String>,
    initial_revision: Option<String>,
    original: BTreeMap<String, Option<String>>,
    passed_before: BTreeSet<String>,
    tests: BTreeMap<String, Issue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Issue {
    Runtime(String, Option<u64>),
    Unavailable,
    Unsupported,
    TimeLimit,
    RunnerError,
    Inconclusive,
    Assertion { related: bool },
    Rerun,
}

impl Issue {
    fn blocks(&self) -> bool {
        matches!(
            self,
            Self::Runtime(..) | Self::Assertion { related: true } | Self::Rerun
        )
    }

    fn describe(&self) -> String {
        match self {
            Self::Runtime(status, frame) => {
                let detail = frame.map_or_else(|| status.clone(), |n| format!("{status} @ {n}"));
                crate::tr!("engine.map_check.runtime", detail = detail).to_string()
            }
            Self::Unavailable => crate::tr!("engine.map_check.unavailable").to_string(),
            Self::Unsupported => crate::tr!("engine.map_check.unsupported").to_string(),
            Self::TimeLimit => crate::tr!("engine.map_check.timeout").to_string(),
            Self::RunnerError => crate::tr!("engine.map_check.error").to_string(),
            Self::Inconclusive => crate::tr!("engine.map_check.inconclusive").to_string(),
            Self::Assertion { related: false } => {
                crate::tr!("engine.map_check.unknown").to_string()
            }
            Self::Assertion { related: true } => crate::tr!("engine.map_check.failed").to_string(),
            Self::Rerun => crate::tr!("engine.map_check.rerun").to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckEvidence {
    automatic_passed: bool,
    automatic_issue: Option<Issue>,
    passed: usize,
    issues: Vec<(String, Issue)>,
    omitted: usize,
}

impl MapChecks {
    pub(crate) fn failed_scenarios(&self) -> Vec<String> {
        self.tests
            .iter()
            .filter(|(_, issue)| issue.blocks())
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub(crate) fn verified(&self, pending: &crate::task_state::PendingVerification) -> bool {
        (!pending.runtime || self.automatic_passed)
            && pending.tests.iter().all(|path| self.passed.contains(path))
    }

    pub(crate) fn evidence(&self) -> CheckEvidence {
        let issues = self
            .tests
            .iter()
            .take(12)
            .map(|(name, issue)| (name.chars().take(96).collect(), issue.clone()))
            .collect::<Vec<_>>();
        CheckEvidence {
            automatic_passed: self.automatic_passed,
            automatic_issue: self.automatic.clone(),
            passed: self.passed.len(),
            omitted: self.tests.len() - issues.len(),
            issues,
        }
    }

    fn start(root: &Path, initial: &str) -> Self {
        let (scripts, _) = super::project_test_scripts(root, usize::MAX);
        let original = scripts
            .into_iter()
            .map(|(name, file)| (name, crate::map_test::test_driver::hash(&file)))
            .collect();
        Self {
            initial_revision: Some(initial.to_owned()),
            original,
            ..Self::default()
        }
    }

    fn built(&mut self, runtime: Option<&Value>) {
        self.passed.clear();
        self.automatic = runtime.map_or(Some(Issue::Unavailable), runtime_issue);
        self.automatic_passed = self.automatic.is_none();
        // A rebuild supersedes old observations, but does not itself verify a failed scenario.
        self.tests.retain(|_, issue| {
            if !issue.blocks() {
                return false;
            }
            *issue = Issue::Rerun;
            true
        });
    }

    fn observe(&mut self, revision: &str, result: &Value, hash: Option<String>) {
        let path = result["path"].as_str().unwrap_or_default();
        let initial = self.initial_revision.as_deref();
        let original = self.original.get(path);
        let changed = match (original, hash.as_ref()) {
            (Some(Some(old)), Some(now)) => old != now,
            (None, Some(_)) => {
                initial.is_some() && path.starts_with("tests/") && !path[6..].contains('/')
            }
            _ => false,
        };
        let runtime = &result["runtime"];
        let issue = if result["reason"] == "time_budget" {
            Some(Issue::TimeLimit)
        } else if let Some(issue) = runtime_issue(runtime) {
            Some(issue)
        } else if result["result"] == "passed" {
            if initial == Some(revision) && hash.is_some() && original == Some(&hash) {
                self.passed_before.insert(path.to_owned());
            }
            None
        } else if result["result"] == "inconclusive" {
            Some(Issue::Inconclusive)
        } else if result["result"] == "failed" {
            if initial == Some(revision) {
                self.passed_before.remove(path);
            }
            let regression = initial.is_some_and(|before| before != revision)
                && self.passed_before.contains(path)
                && original == Some(&hash);
            Some(Issue::Assertion {
                related: changed || regression,
            })
        } else {
            Some(Issue::RunnerError)
        };
        if let Some(issue) = issue {
            self.passed.remove(path);
            self.tests.insert(path.to_owned(), issue);
        } else {
            self.passed.insert(path.to_owned());
            self.tests.remove(path);
        }
    }

    pub(crate) fn report(&self) -> Option<(bool, String)> {
        let mut issues = self
            .automatic
            .iter()
            .map(|issue| ("", issue))
            .chain(
                self.tests
                    .iter()
                    .map(|(name, issue)| (name.as_str(), issue)),
            )
            .collect::<Vec<_>>();
        let blocks = |issue: &Issue| {
            issue.blocks()
                && !(matches!(issue, Issue::Rerun)
                    && self
                        .automatic
                        .as_ref()
                        .is_some_and(|automatic| !automatic.blocks()))
        };
        issues.sort_by_key(|(_, issue)| !blocks(issue));
        let blocking = blocks(issues.first()?.1);
        let lines = issues
            .into_iter()
            .map(|(name, issue)| {
                if name.is_empty() {
                    issue.describe()
                } else {
                    format!("{name} — {}", issue.describe())
                }
            })
            .collect::<Vec<_>>();
        Some((blocking, lines.join("\n")))
    }
}

fn runtime_issue(runtime: &Value) -> Option<Issue> {
    match runtime["status"].as_str() {
        Some(status @ ("hang" | "desync" | "failed")) => Some(Issue::Runtime(
            status.to_owned(),
            runtime["frame"]
                .as_u64()
                .or_else(|| runtime["framesRun"].as_u64()),
        )),
        Some("unsupported") => Some(Issue::Unsupported),
        _ if runtime["stoppedBy"] == "time_limit" || runtime["reason"] == "time_budget" => {
            Some(Issue::TimeLimit)
        }
        Some("ok") => None,
        _ => Some(Issue::RunnerError),
    }
}

impl SessionToolRuntime {
    pub(crate) fn automatic_map_check_passed(&self) -> bool {
        self.request_state
            .lock()
            .as_ref()
            .is_some_and(|s| s.map_checks.automatic_passed)
    }

    pub(crate) fn start_map_checks(&self, id: &str, initial: &str) {
        if !crate::map_test::available() {
            return;
        }
        let Ok(root) = self.project_root() else {
            return;
        };
        let checks = MapChecks::start(&root, initial);
        if let Some(state) = self
            .request_state
            .lock()
            .as_mut()
            .filter(|s| s.request_id == id)
        {
            state.map_checks = checks;
        }
    }

    pub(crate) fn map_checks(&self) -> Option<MapChecks> {
        self.request_state
            .lock()
            .as_ref()
            .map(|s| s.map_checks.clone())
    }

    pub(crate) fn record_map_test(
        &self,
        id: &str,
        revision: &str,
        result: &Value,
        hash: Option<String>,
    ) {
        if let Some(state) = self
            .request_state
            .lock()
            .as_mut()
            .filter(|s| s.request_id == id)
        {
            state.map_checks.observe(revision, result, hash);
        }
    }

    pub(crate) fn record_map_check(&self, id: &str, runtime: Option<&Value>) {
        let mut state = self.request_state.lock();
        if let Some(state) = state.as_mut().filter(|s| s.request_id == id) {
            state.map_checks.built(runtime);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> MapChecks {
        MapChecks {
            initial_revision: Some("before".into()),
            original: BTreeMap::from([("tests/old.test.js".into(), Some("old".into()))]),
            ..Default::default()
        }
    }

    fn result(path: &str, outcome: &str) -> Value {
        json!({"path":path, "runtime":{"status":"ok"}, "result":outcome})
    }

    #[test]
    fn pending_scenario_requires_a_pass_after_the_last_build() {
        let mut checks = fixture();
        let path = "tests/old.test.js";
        checks.observe("after", &result(path, "failed"), Some("edited".into()));
        let pending = crate::task_state::PendingVerification {
            reason: "mixed".into(),
            runtime: true,
            tests: checks.failed_scenarios(),
        };
        checks.built(Some(&json!({"status":"ok"})));
        assert!(!checks.verified(&pending));
        checks.observe("after", &result(path, "passed"), Some("edited".into()));
        assert!(checks.verified(&pending));
        checks.built(Some(&json!({"status":"ok"})));
        assert!(!checks.verified(&pending));
    }

    #[test]
    fn failure_requires_changed_script_or_confirmed_prior_pass() {
        let mut checks = fixture();
        let old = "tests/old.test.js";
        let failed = result(old, "failed");
        for revision in ["before", "after"] {
            checks.observe(revision, &failed, Some("old".into()));
            assert!(!checks.report().unwrap().0);
        }
        checks.observe("before", &result(old, "passed"), Some("old".into()));
        checks.observe("after", &failed, Some("old".into()));
        assert!(checks.report().unwrap().0);
        for (path, hash) in [(old, "edited"), ("tests/new.test.js", "new")] {
            let mut checks = fixture();
            checks.observe("after", &result(path, "failed"), Some(hash.into()));
            assert!(checks.report().unwrap().0);
            checks.built(Some(&json!({"status":"ok"})));
            assert_eq!(checks.tests[path], Issue::Rerun);
            checks.observe("after", &result(old, "passed"), Some("old".into()));
            if path != old {
                assert!(checks.report().unwrap().0);
            }
            checks.observe("after", &result(path, "passed"), Some(hash.into()));
            assert!(checks.report().is_none());
        }
    }

    #[test]
    fn baseline_uses_real_test_file_contents_without_running_scripts() {
        let dir =
            std::env::temp_dir().join(format!("eud-checks-{}", uuid::Uuid::new_v4().simple()));
        let tests = dir.join("tests");
        std::fs::create_dir_all(&tests).unwrap();
        let file = tests.join("old.test.js");
        std::fs::write(&file, "old").unwrap();
        let mut checks = MapChecks::start(&dir, "before");
        let failure = result("tests/old.test.js", "failed");
        checks.observe("after", &failure, crate::bootstrap::sha256_file(&file).ok());
        assert!(!checks.report().unwrap().0);
        std::fs::write(&file, "new").unwrap();
        checks.observe("after", &failure, crate::bootstrap::sha256_file(&file).ok());
        assert!(checks.report().unwrap().0);
        checks.built(None);
        assert!(!checks.report().unwrap().0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn runtime_failure_survives_checkpoint_and_is_replaced_on_rebuild() {
        for status in ["failed", "hang", "desync"] {
            let mut checks = fixture();
            checks.built(Some(&json!({"status":status,"frame":31})));
            let mut restored: MapChecks =
                serde_json::from_value(serde_json::to_value(&checks).unwrap()).unwrap();
            let (blocking, reason) = restored.report().unwrap();
            assert!(blocking && reason.contains(status) && reason.contains("31"));
            restored.built(Some(&json!({"status":"ok"})));
            assert!(restored.report().is_none());
            restored.observe(
                "after",
                &json!({"path":null,"runtime":{"status":status},"result":"failed"}),
                None,
            );
            assert!(restored.report().unwrap().0);
        }
    }

    #[test]
    fn unavailable_unsupported_timeout_and_runner_errors_are_distinct_warnings() {
        let mut checks = fixture();
        let mut messages = BTreeSet::new();
        for report in [
            None,
            Some(json!({"status":"unsupported"})),
            Some(json!({"status":"skipped","reason":"time_budget"})),
            Some(json!({"status":"skipped","reason":"runner_error"})),
        ] {
            checks.built(report.as_ref());
            let (blocking, reason) = checks.report().unwrap();
            assert!(!blocking);
            assert!(messages.insert(reason));
        }
        let incomplete = json!({"runtime":{"status":"ok","stoppedBy":"time_limit"},
            "script":{"status":"incomplete"}});
        let observation = crate::map_test::test_report_for_model("tests/new.test.js", &incomplete);
        assert_eq!(observation["result"], "failed");
        checks.observe("after", &observation, Some("new".into()));
        assert_eq!(checks.tests["tests/new.test.js"], Issue::TimeLimit);
        assert!(!checks.report().unwrap().0);
    }
}
