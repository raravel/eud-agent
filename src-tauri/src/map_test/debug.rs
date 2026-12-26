use super::*;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{LazyLock, Mutex};

static SESSIONS: LazyLock<Mutex<HashMap<String, PathBuf>>> = LazyLock::new(Default::default);

#[derive(Debug, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Options {
    checkpoint: Option<u32>,
    keys: Vec<u8>,
    memory: Vec<u32>,
    breakpoints: Vec<u32>,
    watch: Vec<String>,
    step: bool,
    replay: bool,
    record: bool,
}

impl Options {
    fn validate(&self, frames: Option<u32>) -> Result<(), String> {
        if self.keys.len() > 8
            || self.memory.len() > 16
            || self.memory.iter().any(|a| a % 4 != 0)
            || self.breakpoints.len() > 64
            || self.watch.len() > 16
            || self.watch.iter().any(|s| s.len() > 64)
        {
            return Err(
                "분기 키 8개, 4바이트 정렬 주소 16개, 중단점 64개, 감시 변수 16개까지 지원합니다."
                    .into(),
            );
        }
        if self.replay && frames.is_none()
            || self.record && frames.is_some()
            || self.replay && self.record
        {
            return Err("입력 기록은 JS 테스트에서, 재생은 프레임 실행에서 사용하세요.".into());
        }
        if self
            .checkpoint
            .is_some_and(|at| frames.is_none_or(|end| at > end))
            || !self.keys.is_empty()
                && !matches!((self.checkpoint, frames), (Some(at),Some(end)) if at < end)
        {
            return Err("분기 시작 프레임은 종료 프레임보다 작아야 합니다.".into());
        }
        Ok(())
    }
}

pub(super) struct Session {
    pub plan: Value,
    window: Option<String>,
}

impl Session {
    pub fn prepare(&self, folder: &Path) -> Result<PathBuf, String> {
        let path = folder.join("debug.json");
        fs::write(&path, self.plan.to_string()).map_err(|e| e.to_string())?;
        if let Some(label) = &self.window {
            let mut sessions = SESSIONS.lock().unwrap();
            if sessions.contains_key(label) {
                return Err("이미 실행 중인 디버거가 있습니다.".into());
            }
            sessions.insert(label.clone(), folder.into());
        }
        Ok(path)
    }
}

fn history(dirs: &DataDirs, root: &Path) -> PathBuf {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut hash);
    dirs.app_local_data()
        .join("test-history")
        .join(format!("{:016x}", hash.finish()))
}

pub fn execute(
    dirs: &DataDirs,
    root: &Path,
    request: &RunRequest<'_>,
    cancellation: Option<&ProcessCancellation>,
    options: Value,
    window: Option<String>,
) -> Result<Value, String> {
    let opts: Options = serde_json::from_value(options).map_err(|e| e.to_string())?;
    opts.validate(request.frames)?;
    if request
        .script
        .is_some_and(|p| !p.to_string_lossy().ends_with(".test.js"))
    {
        return Err("디버깅은 .test.js 파일에서만 지원합니다.".into());
    }
    let mut plan = serde_json::to_value(&opts).map_err(|e| e.to_string())?;
    plan["interactive"] = json!(window.is_some());
    let dir = history(dirs, root);
    let recording = dir.join("inputs.json");
    let mut run_request = request.clone();
    if opts.checkpoint.is_some() && !opts.replay {
        run_request.players = None;
    }
    let mut previous = Value::Null;
    if opts.replay {
        let bytes = fs::read(&recording)
            .map_err(|_| "이 프로젝트에 저장된 입력 기록이 없습니다.".to_string())?;
        if bytes.len() > 4_194_304 {
            return Err("입력 기록이 너무 큽니다.".into());
        }
        previous = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        plan["inputs"] = previous["inputs"].take();
        plan["setup"] = previous["setup"].take();
        run_request.players = previous["players"]
            .as_u64()
            .filter(|p| (2..=8).contains(p))
            .map(|p| p as u8);
        run_request.frames = Some(
            previous["frame"]
                .as_u64()
                .filter(|n| (1..=24000).contains(n))
                .ok_or("재생 범위 오류")? as u32,
        );
        opts.validate(run_request.frames)?;
    }
    let session = Session {
        plan,
        window: window.clone(),
    };
    let mut report = super::run_inner(dirs, &run_request, cancellation, Some(&session))?;
    if !report["debug"].is_object() {
        return Err(format!(
            "디버거 지원 러너가 필요합니다. 실행 결과 {}",
            report["runtime"]
        ));
    }
    let debug = &mut report["debug"];
    let inputs = debug["inputs"].take();
    debug["inputCount"] = json!(inputs.as_array().map_or(0, Vec::len));
    if opts.record && debug["final"].is_object() {
        let data = json!({"inputs": inputs, "setup": debug["setup"], "players": debug["players"], "frame": debug["final"]["frame"],
            "state": debug["final"], "timeline": debug["timeline"]});
        let bytes = data.to_string();
        if bytes.len() > 4_194_304 {
            return Err("입력 기록이 4MB를 초과했습니다.".into());
        }
        crate::memory::write_atomic_bytes(&recording, bytes.as_bytes())
            .map_err(|e| e.to_string())?;
        debug["recorded"] = json!(true);
    }
    if opts.replay {
        let mismatch = previous["timeline"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| {
                debug["timeline"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|b| a["frame"] == b["frame"] && a["hash"] != b["hash"])
            });
        let actual = debug.get("baseline").unwrap_or(&debug["final"]);
        debug["replay"] = json!({"matches": actual["hash"].is_string() && actual["hash"] == previous["state"]["hash"],
            "expected": previous["state"], "firstDifferentSample": mismatch.map(|v| &v["frame"])});
    }
    if let Err(error) = crate::memory::write_atomic_bytes(
        &dir.join("last-analysis.json"),
        report.to_string().as_bytes(),
    ) {
        report["debug"]["saveError"] = json!(error.to_string());
    }
    Ok(report)
}

#[tauri::command]
pub async fn map_debug_run(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, crate::project_registry::ProjectRegistry>,
    state: tauri::State<'_, crate::ipc::AppManaged>,
    script: String,
    frames: u32,
    players: u8,
    options: Value,
) -> Result<Value, String> {
    if !available() || !(1..=24000).contains(&frames) || !(1..=8).contains(&players) {
        return Err("맵 실행 테스트 설치와 프레임·인원 범위를 확인하세요.".into());
    }
    let project = registry.for_window(window.label())?.open_project()?;
    let root = project.root().to_owned();
    let map = project.output_map_path()?;
    let dirs = state.dirs().clone();
    let label = window.label().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let script = if script.trim().is_empty() {
            None
        } else {
            let (relative, absolute) = crate::fs_tools::resolve(&root, script.trim())?;
            if !relative.starts_with("tests/")
                || !relative.ends_with(".test.js")
                || !absolute.is_file()
            {
                return Err("tests/ 아래의 .test.js 파일을 선택하세요.".into());
            }
            Some(absolute)
        };
        let epmap = PathBuf::from(format!("{}.epmap", map.display()));
        let request = RunRequest {
            map: &map,
            script: script.as_deref(),
            frames: script.is_none().then_some(frames),
            players: (players > 1).then_some(players),
            profile: false,
            epmap: epmap.is_file().then_some(epmap.as_path()),
            time_limit: Duration::from_secs(600),
            shots_dir: None,
            desync_dir: None,
        };
        execute(&dirs, &root, &request, None, options, Some(label))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn map_debug_control(
    window: tauri::WebviewWindow,
    action: String,
    id: u32,
) -> Result<Value, String> {
    let sessions = SESSIONS.lock().unwrap();
    let Some(folder) = sessions.get(window.label()) else {
        return Ok(Value::Null);
    };
    let Ok(bytes) = fs::read(folder.join("paused.json")) else {
        return Ok(Value::Null);
    };
    let pause: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if action == "poll" {
        return Ok(pause);
    }
    if !matches!(action.as_str(), "step" | "continue" | "finish") || pause["id"] != id {
        return Err("중단점이 변경됐습니다.".into());
    }
    crate::memory::write_atomic_bytes(&folder.join(format!("resume-{id}")), action.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(Value::Null)
}

pub(super) fn unregister(folder: &Path) {
    SESSIONS.lock().unwrap().retain(|_, path| path != folder);
}

#[test]
fn debug_rejects_ambiguous_or_unbounded_runs() {
    let mut options = Options {
        checkpoint: Some(10),
        keys: vec![65],
        ..Default::default()
    };
    assert!(options.validate(Some(10)).is_err());
    assert!(options.validate(Some(20)).is_ok());
    options.memory = vec![1];
    assert!(options.validate(Some(20)).is_err());
    options.memory.clear();
    options.replay = true;
    assert!(options.validate(None).is_err());
}

#[test]
#[ignore = "requires local SC4J archive, fork build, StarCraft and test map"]
fn debug_local_runtime_replays_and_rewinds() -> anyhow::Result<()> {
    let env = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .expect("missing debug test path")
    };
    let fork = env("SC4J_FORK");
    let archive = env("SC4J_ARCHIVE");
    let map = env("EUD_DEBUG_MAP");
    let script = fork.join("scr-eud-runner/src/test/resources/debug-input.test.js");
    let base = std::env::temp_dir().join(format!("eud-debug-test-{}", uuid::Uuid::new_v4()));
    let dirs = DataDirs::from_bases(&base, &base);
    let mut release = Release::legacy();
    release.engine = "0.3.0".into();
    release.tag = "v0.3.0-eud.1".into();
    let target = root_dir(&dirs).join(release.bundle());
    fs::create_dir_all(&target)?;
    let mut files = extract_engine(&archive, &target.join("engine"), &release.engine)?;
    let paths = [
        "build/libs",
        "scr-eud-runner/build/libs",
        "scr-enhanced-script/build/runtime-libs",
        "scr-enhanced-script/build/runtime-libs",
    ];
    for (index, jar) in MOD_JARS.iter().enumerate() {
        let path = target.join(jar.file);
        let bytes = fs::copy(fork.join(paths[index]).join(jar.file), &path)?;
        release.files[index + 1].sha256 = sha256_file(&path)?;
        release.files[index + 1].bytes = bytes;
        files.push(InstalledFile {
            path: jar.file.into(),
            bytes,
        });
    }
    release.files[0].sha256 = sha256_file(&archive)?;
    release.files[0].bytes = fs::metadata(&archive)?.len();
    let marker = InstallMarker {
        bundle: release.bundle(),
        engine_sha256: release.files[0].sha256.clone(),
        jar_sha256: release.files[1..]
            .iter()
            .map(|f| f.sha256.clone())
            .collect(),
        files,
    };
    fs::write(target.join(MARKER), serde_json::to_vec(&marker)?)?;
    fs::write(
        root_dir(&dirs).join("active.json"),
        serde_json::to_vec(&release)?,
    )?;
    let mut request = RunRequest {
        map: &map,
        script: Some(&script),
        frames: None,
        epmap: None,
        profile: false,
        time_limit: RUN_TIME_LIMIT,
        shots_dir: None,
        players: None,
        desync_dir: None,
    };
    let run = |req: &RunRequest<'_>, options| {
        execute(&dirs, &base, req, None, options, None).map_err(anyhow::Error::msg)
    };
    let recorded = run(
        &request,
        json!({"record":true,"breakpoints":[3],"watch":["result"]}),
    )?;
    assert_eq!(recorded["debug"]["inputCount"], 1, "{recorded}");
    assert!(recorded["debug"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["breakpoint"] == true && l["locals"]["result"] == 5.0));
    request.script = None;
    request.frames = Some(120);
    let replayed = run(&request, json!({"replay":true}))?;
    assert_eq!(replayed["debug"]["replay"]["matches"], true, "{replayed}");
    let branches = run(&request, json!({"checkpoint":60,"keys":[0,65,66]}))?;
    let debug = &branches["debug"];
    assert_eq!(debug["branches"].as_array().unwrap().len(), 3);
    assert_eq!(debug["checkpoint"], debug["rewound"]);
    assert_eq!(debug["baseline"]["hash"], debug["branches"][0]["hash"]);
    fs::remove_dir_all(&base)?;
    Ok(())
}
