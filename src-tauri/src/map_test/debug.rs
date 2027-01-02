use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::time::Instant;

use crate::game::client::{Advance, ScriptResult};
use crate::game::group::ClientEnd;
use crate::game::launch::Human;

/// The part of a debug run in a client.
const SCRIPT: &str = include_str!("debug.js");
/// The ticks between two comparisons of the players' states. The first different tick is then searched from
/// a state that was saved at the comparison before.
const COMPARED_TICKS: u32 = 100;
/// The most units and deaths of a player that the first difference shows.
const SHOWN_DIFFERENCES: usize = 24;

#[derive(Debug, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Options {
    checkpoint: Option<u32>,
    keys: Vec<u8>,
    memory: Vec<u32>,
    replay: bool,
    record: bool,
}

impl Options {
    fn validate(&self, frames: Option<u32>) -> Result<(), String> {
        if self.keys.len() > 8 || self.memory.len() > 16 || self.memory.iter().any(|a| a % 4 != 0) {
            return Err("분기 키 8개, 4바이트 정렬 주소 16개까지 지원합니다.".into());
        }
        if let Some(code) = self
            .keys
            .iter()
            .find(|code| **code != 0 && key_name(**code).is_none())
        {
            return Err(format!("키 코드 {code}은(는) 지원하지 않습니다."));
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

/// The debug part of one run.
pub(super) struct Session {
    options: Options,
    /// The inputs to replay, with the `player` of each from 1.
    inputs: Vec<Value>,
    /// The players of the recorded run.
    pub humans: Option<Vec<Human>>,
}

impl Session {
    /// Prepares the clients of a game that is held before its first tick.
    pub async fn start(&self, group: &GameGroup) {
        join_all(group.clients().iter().enumerate().map(|(index, client)| {
            let inputs: Vec<&Value> = self
                .inputs
                .iter()
                .filter(|input| input["player"] == json!(index + 1))
                .collect();
            let start = format!(
                "{SCRIPT}({}, {}, {})",
                json!(self.options.memory),
                json!(inputs),
                self.options.record
            );
            async move { client.read(&start).await }
        }))
        .await;
    }

    /// Plays `frames` ticks with the inputs to replay. One player also runs the branches; the states of
    /// several players are compared. Returns the ends of the clients and the section `debug` of the report.
    pub async fn play(
        &self,
        group: &GameGroup,
        frames: u32,
        limits: Limits,
        trace: Option<&Trace>,
    ) -> (Vec<ClientEnd>, Value) {
        let run = Run {
            group,
            limits,
            trace,
            started: Instant::now(),
            ends: group.clients().iter().map(|_| Mutex::new(None)).collect(),
            observed: Mutex::new(Value::Null),
            stop: Mutex::new(None),
            error: Mutex::new(None),
        };
        let mut difference = None;
        if group.clients().len() == 1 {
            let keys: Vec<Value> = self
                .options
                .keys
                .iter()
                .map(|code| json!({"code": code, "key": key_name(*code)}))
                .collect();
            let checkpoint = self.options.checkpoint.unwrap_or(frames);
            let code = format!(
                "return debugRun.explore({checkpoint}, {frames}, {});",
                json!(keys)
            );
            let stop = run.call(&code).await.remove(0);
            run.note_stop(stop.as_ref());
        } else {
            difference = run.compare(frames).await;
        }
        let (ends, mut observed) = run.finish(difference).await;
        if self.options.checkpoint.is_some() && ends.len() > 1 {
            observed["snapshotUnavailable"] =
                json!("Only the game of a single player can go back to a checkpoint.");
        }
        (ends, observed)
    }

    /// The section `debug` of a test that recorded its inputs.
    pub async fn recorded(&self, group: &GameGroup) -> Value {
        observe(group).await
    }
}

/// What the first client saw, with the recorded inputs of every client.
async fn observe(group: &GameGroup) -> Value {
    let mut result = group.clients()[0].read("debugRun.getResult()").await;
    let mut inputs: Vec<Value> = Vec::new();
    for (index, client) in group.clients().iter().enumerate() {
        let mut recorded: Vec<Value> = Vec::new();
        for mut input in client.take_inputs() {
            if let Some(keep) = input["keep"].as_u64() {
                recorded.truncate(keep as usize);
            } else if input["result"].is_object() {
                if index == 0 && result.is_none() {
                    result = Some(input["result"].take());
                }
            } else {
                input["player"] = json!(index + 1);
                recorded.push(input);
            }
        }
        inputs.append(&mut recorded);
    }
    inputs.sort_by_key(|input| input["frame"].as_u64());
    let mut observed = result.unwrap_or_else(|| json!({"timeline": [], "branches": []}));
    observed["inputs"] = Value::Array(inputs);
    observed["players"] = json!(group.clients().len());
    observed
}

/// A run without a test in the clients of a game.
struct Run<'a> {
    group: &'a GameGroup,
    limits: Limits,
    trace: Option<&'a Trace>,
    started: Instant,
    /// The ends of the clients that do not go on.
    ends: Vec<Mutex<Option<ClientEnd>>>,
    observed: Mutex<Value>,
    /// Why the game stopped before its last tick.
    stop: Mutex<Option<String>>,
    error: Mutex<Option<String>>,
}

impl Run<'_> {
    /// Runs code in every client that goes on and returns their values, `None` for the others.
    async fn call(&self, code: &str) -> Vec<Option<Value>> {
        let clients = self.group.clients().iter().enumerate();
        join_all(clients.map(|(index, client)| async move {
            if !self.goes_on(index) {
                return None;
            }
            let limit = self
                .limits
                .time
                .saturating_sub(self.started.elapsed())
                .max(Duration::from_millis(1));
            let result = client.run_script(code, limit).await;
            let end = client.events().ended;
            let left = end.as_ref().is_some_and(|end| end["reason"] == "left");
            match &result {
                ScriptResult::Error(error) if !left => {
                    self.error.lock().get_or_insert_with(|| error.clone());
                }
                ScriptResult::TimedOut => self.note_stop(Some(&json!("timeLimit"))),
                _ => {}
            }
            let value = match result {
                ScriptResult::Value(value) => Some(value),
                _ => None,
            };
            if value.is_none() || end.is_some() {
                self.end(index).await;
            }
            value
        }))
        .await
    }

    /// Runs code in every client that goes on and returns whether it is true in all of them.
    async fn all(&self, code: &str) -> bool {
        let going: Vec<bool> = (0..self.ends.len())
            .map(|index| self.goes_on(index))
            .collect();
        let values = self.call(code).await;
        going
            .iter()
            .zip(&values)
            .all(|(going, value)| !going || *value == Some(json!(true)))
    }

    fn goes_on(&self, index: usize) -> bool {
        self.ends[index].lock().is_none()
    }

    /// Keeps the first reason other than the end of a game.
    fn note_stop(&self, stop: Option<&Value>) {
        if let Some(stop @ ("blocked" | "timeLimit")) = stop.and_then(Value::as_str) {
            self.stop.lock().get_or_insert_with(|| stop.to_string());
        }
    }

    /// Reads the end of a client. The others do not wait for it afterwards.
    async fn end(&self, index: usize) {
        if index == 0 {
            let observed = observe(self.group).await;
            *self.observed.lock() = observed;
        }
        let client = &self.group.clients()[index];
        let stop = self.stop.lock().clone();
        let advance = match stop {
            Some(stopped_by) => client.state().await.ok().map(|state| {
                let tick = state["tick"].as_u64().unwrap_or_default();
                Ok(Advance { tick, stopped_by })
            }),
            None => None,
        };
        let end = self.group.finish(client, advance, self.trace).await;
        *self.ends[index].lock() = Some(end);
    }

    /// Plays all ticks and returns the first tick after which the states of the players differ.
    async fn compare(&self, frames: u32) -> Option<Value> {
        let mut difference = None;
        let mut tick = 0;
        while tick < frames
            && self.stop.lock().is_none()
            && (0..self.ends.len()).any(|index| self.goes_on(index))
        {
            if difference.is_some() {
                let stops = self.call(&format!("return debugRun.play({frames});")).await;
                stops.iter().for_each(|stop| self.note_stop(stop.as_ref()));
                break;
            }
            let saved = self.all("return debugRun.save();").await;
            tick = frames.min(tick + COMPARED_TICKS);
            let played = self
                .call(&format!("return debugRun.compare({tick});"))
                .await;
            for player in played.iter().flatten() {
                self.note_stop(Some(&player["stop"]));
            }
            let Some((different, states)) = first_difference(&played) else {
                continue;
            };
            difference = Some(json!({"frame": different, "states": states}));
            if saved && self.all("return debugRun.load();").await {
                self.call(&format!("return debugRun.play({different});"))
                    .await;
                tick = different;
                let details = self.call("return debugRun.details();").await;
                if let Some(details) = details.into_iter().collect::<Option<Vec<_>>>() {
                    difference = Some(differences(different, details));
                }
            }
        }
        difference
    }

    async fn finish(self, difference: Option<Value>) -> (Vec<ClientEnd>, Value) {
        for (index, end) in self.ends.iter().enumerate() {
            let ended = end.lock().is_some();
            if !ended {
                self.end(index).await;
            }
        }
        let mut observed = self.observed.into_inner();
        if let Some(difference) = difference {
            observed["firstDifference"] = difference;
        }
        if let Some(error) = self.error.into_inner() {
            observed["error"] = json!(error);
        }
        let ends = self.ends.into_iter().filter_map(Mutex::into_inner);
        (ends.collect(), observed)
    }
}

/// The first tick after which the hashes of the players differ, with the hash of each, from the values of
/// `debugRun.compare()`.
fn first_difference(played: &[Option<Value>]) -> Option<(u32, Vec<Value>)> {
    let mut ticks: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
    for (index, player) in played.iter().enumerate() {
        let hashes = player
            .as_ref()
            .and_then(|player| player["hashes"].as_array());
        for row in hashes.into_iter().flatten() {
            let tick = u32::try_from(row[0].as_u64()?).ok()?;
            let state = json!({"player": index + 1, "frame": tick, "hash": row[1]});
            ticks.entry(tick).or_default().push(state);
        }
    }
    ticks.into_iter().find(|(_, states)| {
        states
            .windows(2)
            .any(|pair| pair[0]["hash"] != pair[1]["hash"])
    })
}

/// The differences between the first player and the others from `debugRun.details()` of each.
fn differences(frame: u32, details: Vec<Value>) -> Value {
    let Some((first, others)) = details.split_first() else {
        return Value::Null;
    };
    let field =
        |name: &str| -> Vec<&Value> { details.iter().map(|player| &player[name]).collect() };
    let peers: Vec<Value> = others
        .iter()
        .enumerate()
        .map(|(index, other)| {
            json!({
                "player": index + 2,
                "units": unit_differences(&first["units"], &other["units"]),
                "deaths": death_differences(&first["deaths"], &other["deaths"]),
            })
        })
        .collect();
    json!({"frame": frame, "states": field("state"), "minerals": field("minerals"), "peers": peers})
}

fn unit_differences(first: &Value, other: &Value) -> Vec<Value> {
    const OFFSETS: [u32; 6] = [8, 12, 40, 76, 100, 160];
    let units = |units: &Value| -> BTreeMap<u64, Value> {
        let rows = units.as_array().into_iter().flatten();
        rows.filter_map(|unit| Some((unit[0].as_u64()?, unit.clone())))
            .collect()
    };
    let (first, other) = (units(first), units(other));
    let slots: BTreeSet<&u64> = first.keys().chain(other.keys()).collect();
    slots
        .into_iter()
        .flat_map(|slot| {
            let value = |units: &BTreeMap<u64, Value>, index: usize| {
                units
                    .get(slot)
                    .map_or(Value::Null, |unit| unit[index + 1].clone())
            };
            OFFSETS
                .iter()
                .enumerate()
                .map(|(index, offset)| (offset, value(&first, index), value(&other, index)))
                .filter(|(_, first, other)| first != other)
                .map(|(offset, first, other)| {
                    json!({"slot": slot, "offset": offset, "p1": first, "other": other})
                })
                .collect::<Vec<_>>()
        })
        .take(SHOWN_DIFFERENCES)
        .collect()
}

fn death_differences(first: &Value, other: &Value) -> Vec<Value> {
    let deaths = |deaths: &Value| deaths.as_array().cloned().unwrap_or_default();
    deaths(first)
        .iter()
        .zip(&deaths(other))
        .enumerate()
        .filter(|(_, (first, other))| first != other)
        .map(|(index, (first, other))| {
            json!({"player": index % 12 + 1, "unit": index / 12, "p1": first, "other": other})
        })
        .take(SHOWN_DIFFERENCES)
        .collect()
}

/// The name of a Windows virtual key for `control.press`.
fn key_name(code: u8) -> Option<String> {
    let name = match code {
        b'A'..=b'Z' => return Some(format!("Key{}", char::from(code))),
        b'0'..=b'9' => return Some(format!("Digit{}", char::from(code))),
        0x60..=0x69 => return Some(format!("Numpad{}", code - 0x60)),
        0x70..=0x7B => return Some(format!("F{}", code - 0x6F)),
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x10 | 0xA0 => "ShiftLeft",
        0x11 | 0xA2 => "ControlLeft",
        0x12 | 0xA4 => "AltLeft",
        0xA1 => "ShiftRight",
        0xA3 => "ControlRight",
        0xA5 => "AltRight",
        0x14 => "CapsLock",
        0x1B => "Escape",
        0x20 => "Space",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "ArrowLeft",
        0x26 => "ArrowUp",
        0x27 => "ArrowRight",
        0x28 => "ArrowDown",
        0x2D => "Insert",
        0x2E => "Delete",
        0x6A => "NumpadMultiply",
        0x6B => "NumpadAdd",
        0x6D => "NumpadSubtract",
        0x6E => "NumpadDecimal",
        0x6F => "NumpadDivide",
        0xBA => "Semicolon",
        0xBB => "Equal",
        0xBC => "Comma",
        0xBD => "Minus",
        0xBE => "Period",
        0xBF => "Slash",
        0xC0 => "Backquote",
        0xDB => "BracketLeft",
        0xDC => "Backslash",
        0xDD => "BracketRight",
        0xDE => "Quote",
        _ => return None,
    };
    Some(name.to_string())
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
) -> Result<Value, String> {
    let opts: Options = serde_json::from_value(options).map_err(|e| e.to_string())?;
    opts.validate(request.frames)?;
    if request
        .script
        .is_some_and(|p| !p.is_dir() && !p.to_string_lossy().ends_with(".test.js"))
    {
        return Err("디버깅은 .test.js 파일과 여러 명 테스트 폴더에서만 지원합니다.".into());
    }
    let dir = history(dirs, root);
    let recording = dir.join("inputs.json");
    let mut run_request = request.clone();
    if opts.checkpoint.is_some() && !opts.replay {
        run_request.players = None;
    }
    let mut previous = Value::Null;
    let mut inputs = Vec::new();
    let mut humans = None;
    if opts.replay {
        let bytes = fs::read(&recording)
            .map_err(|_| "이 프로젝트에 저장된 입력 기록이 없습니다.".to_string())?;
        if bytes.len() > 4_194_304 {
            return Err("입력 기록이 너무 큽니다.".into());
        }
        previous = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let old = |_| "이전 버전에서 저장한 입력 기록은 재생할 수 없습니다.".to_string();
        inputs = serde_json::from_value(previous["inputs"].take()).map_err(old)?;
        humans = serde_json::from_value(previous["setup"].take()).map_err(old)?;
        run_request.frames = Some(
            previous["frame"]
                .as_u64()
                .filter(|n| (1..=24000).contains(n))
                .ok_or("재생 범위 오류")? as u32,
        );
        opts.validate(run_request.frames)?;
    }
    let (record, replay) = (opts.record, opts.replay);
    let session = Session {
        options: opts,
        inputs,
        humans,
    };
    let mut report = super::run_inner(dirs, &run_request, cancellation, Some(&session))?;
    if !report["debug"].is_object() {
        let error = report
            .pointer("/script/error")
            .unwrap_or(&report["runtime"]);
        return Err(format!("맵을 실행하지 못했습니다: {error}"));
    }
    if let Some(error) = report["debug"]["error"].as_str() {
        return Err(error.to_string());
    }
    let stopped = report["runtime"]["stoppedBy"] == "time_limit";
    let incomplete = stopped || report["runtime"]["reason"] == "blocked";
    let debug = &mut report["debug"];
    let inputs = debug["inputs"].take();
    debug["inputCount"] = json!(inputs.as_array().map_or(0, Vec::len));
    if record && debug["final"].is_object() {
        let data = json!({"inputs": inputs, "setup": debug["setup"], "players": debug["players"], "frame": debug["final"]["frame"],
            "state": debug["final"], "timeline": debug["timeline"]});
        let bytes = data.to_string();
        if bytes.len() > 4_194_304 {
            return Err("입력 기록이 4MB를 초과했습니다.".into());
        }
        crate::memory::write_atomic_bytes(&recording, bytes.as_bytes())
            .map_err(|e| e.to_string())?;
        debug["recorded"] = json!(true);
    } else if record {
        debug["saveError"] = json!("게임 상태를 읽지 못해 입력 기록을 저장하지 않았습니다.");
    }
    if replay && !incomplete {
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
    let source_map = project.source_map_path().ok();
    let dirs = state.dirs().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let script = if script.trim().is_empty() {
            None
        } else {
            let (relative, absolute) = crate::fs_tools::resolve(&root, script.trim())?;
            let is_test = relative.ends_with(".test.js") && absolute.is_file()
                || test_driver::is_test_folder(&absolute);
            if !relative.starts_with("tests/") || !is_test {
                return Err(
                    "tests/ 아래의 .test.js 파일이나 여러 명 테스트 폴더를 선택하세요.".into(),
                );
            }
            Some(absolute)
        };
        let epmap = PathBuf::from(format!("{}.epmap", map.display()));
        let request = RunRequest {
            map: &map,
            source_map: source_map.as_deref(),
            script: script.as_deref(),
            frames: script.is_none().then_some(frames),
            players: (players > 1).then_some(players),
            profile: false,
            epmap: epmap.is_file().then_some(epmap.as_path()),
            time_limit: Duration::from_secs(600),
            shots_dir: None,
            gallery: None,
            desync_dir: None,
        };
        execute(&dirs, &root, &request, None, options)
    })
    .await
    .map_err(|e| e.to_string())?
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
fn the_first_difference_is_found_in_a_segment_that_a_player_did_not_finish() {
    let played = |hashes: Value| Some(json!({"stop": null, "hashes": hashes}));
    let first = played(json!([[1, "a"], [2, "b"], [3, "c"]]));
    let same = played(json!([[1, "a"], [2, "b"]]));
    assert_eq!(first_difference(&[first.clone(), same, None]), None);
    let (tick, states) =
        first_difference(&[first, None, played(json!([[1, "a"], [2, "x"]]))]).unwrap();
    assert_eq!(tick, 2);
    assert_eq!(states[1], json!({"player": 3, "frame": 2, "hash": "x"}));
}

#[test]
fn a_difference_names_the_units_and_deaths() {
    let player = |hp: u32, deaths: [u32; 13]| json!({"units": [[3, hp, 1, 2, 3, 4, 5]], "deaths": deaths, "state": {"units": 1}, "minerals": [50]});
    let mut more = [0; 13];
    more[12] = 2;
    let found = differences(7, vec![player(40, [0; 13]), player(35, more)]);
    assert_eq!(found["frame"], 7);
    assert_eq!(
        found["peers"][0],
        json!({
            "player": 2,
            "units": [{"slot": 3, "offset": 8, "p1": 40, "other": 35}],
            "deaths": [{"player": 1, "unit": 1, "p1": 0, "other": 2}],
        })
    );
}

/// Runs the debugger in the installed engine, with the variables of
/// `map_test::tests::a_map_plays_in_the_installed_engine`. `root` is the project.
#[cfg(test)]
fn debug_run(root: &Path, script: Option<&str>, run: (u32, u8), options: Value) -> Value {
    let env = |key| std::env::var_os(key).map(PathBuf::from);
    let dirs = DataDirs::from_bases(root, &env("EUD_MAPTEST_LOCAL_BASE").unwrap());
    let map = env("EUD_MAPTEST_MAP").unwrap();
    let source_map = env("EUD_MAPTEST_SOURCE");
    let script = script.map(|script| root.join(script));
    let request = RunRequest {
        map: &map,
        source_map: source_map.as_deref(),
        script: script.as_deref(),
        frames: script.is_none().then_some(run.0),
        epmap: None,
        profile: false,
        time_limit: RUN_TIME_LIMIT,
        shots_dir: None,
        gallery: None,
        players: Some(run.1),
        desync_dir: None,
    };
    let report = execute(&dirs, root, &request, None, options).unwrap();
    println!("{report:#}");
    report
}

#[cfg(test)]
fn write_test(root: &Path, name: &str, code: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, code).unwrap();
}

/// Moves the zergling of the player with the mouse, for a map that has one for every player.
#[cfg(test)]
const MOVE: &str = r#"const me = game.players.getLocal();
const at = game.units.findOne({owner: me, type: UnitType.get(37)}).getPosition();
view.centerOn(at.getX() + 90, at.getY() + 40);
const window = (x, y) => view.toWindow(at.getX() + x, at.getY() + y);
await control.click(window(0, 0).x, window(0, 0).y);
await control.advance(24, () => me.getSelection().length > 0);
expect.required(me.getSelection().length).toBe(1);
await control.click(window(120, 60).x, window(120, 60).y, {button: "right", ticks: 3});
await control.press("KeyA");
await control.advance(60);
"#;

#[test]
#[ignore = "needs the installed engine, StarCraft and a map with zerglings"]
fn debug_local_runtime_replays_and_rewinds() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write_test(root, "one.test.js", MOVE);
    write_test(root, "two/p1.js", MOVE);
    write_test(root, "two/p2.js", MOVE);
    for (script, players, inputs) in [("one.test.js", 1, 6), ("two", 2, 12)] {
        let recorded =
            &debug_run(root, Some(script), (0, players), json!({"record": true}))["debug"];
        assert_eq!(recorded["inputCount"], inputs);
        let replayed = &debug_run(root, None, (120, players), json!({"replay": true}))["debug"];
        assert_eq!(replayed["players"], players);
        assert_eq!(replayed["replay"]["matches"], true);
        assert!(replayed["firstDifference"].is_null());
        let frames = recorded["final"]["frame"].as_u64().unwrap() as u32;
        let idle = &debug_run(root, None, (frames, players), json!({}))["debug"];
        assert_ne!(idle["final"]["hash"], recorded["final"]["hash"]);
    }
    let options = json!({"checkpoint": 60, "keys": [0, 65, 66], "memory": [0x58A364]});
    let debug = &debug_run(root, None, (120, 1), options)["debug"];
    assert_eq!(debug["branches"].as_array().unwrap().len(), 3);
    assert_eq!(debug["checkpoint"], debug["rewound"]);
    assert_eq!(debug["baseline"]["hash"], debug["branches"][0]["hash"]);
    assert_eq!(debug["baseline"]["frame"], 120);
}

#[test]
#[ignore = "needs the installed engine, StarCraft and a map with zerglings"]
fn debug_replays_the_last_course_and_a_player_who_leaves() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let courses = format!(
        "const state = await control.saveState();\n\
         await control.press(\"KeyB\", {{ticks: 30}});\n\
         await control.advance(200);\n\
         await control.loadState(state);\n{MOVE}\
         await control.press(\"KeyC\", {{ticks: 40}});\n"
    );
    write_test(root, "one.test.js", &courses);
    let leave = format!("{MOVE}await control.quit();\n");
    write_test(root, "first/p1.js", &leave);
    write_test(
        root,
        "first/p2.js",
        &format!("{MOVE}await control.advance(200);\n"),
    );
    write_test(
        root,
        "second/p1.js",
        &format!("{MOVE}await control.advance(200);\n"),
    );
    write_test(root, "second/p2.js", &leave);

    let recorded = &debug_run(root, Some("one.test.js"), (0, 1), json!({"record": true}))["debug"];
    assert_eq!(recorded["inputCount"], 8);
    let end = recorded["final"]["frame"].as_u64().unwrap() as u32;
    assert!(end < 200);
    let rows = recorded["timeline"].as_array().unwrap();
    assert!(rows
        .iter()
        .all(|row| row["frame"].as_u64() <= Some(end.into())));
    let replayed = &debug_run(root, None, (600, 1), json!({"replay": true}))["debug"];
    assert_eq!(replayed["replay"]["matches"], true);
    // The key that is down at the checkpoint does not stay down.
    let options = json!({"replay": true, "checkpoint": end - 10, "keys": [0]});
    let branched = &debug_run(root, None, (600, 1), options)["debug"];
    assert_eq!(branched["checkpoint"], branched["rewound"]);
    assert_eq!(
        branched["baseline"]["hash"],
        branched["branches"][0]["hash"]
    );

    for folder in ["first", "second"] {
        let recorded = &debug_run(root, Some(folder), (0, 2), json!({"record": true}))["debug"];
        assert_eq!(recorded["recorded"], true, "{folder}");
        let options = json!({"replay": true, "checkpoint": 20, "keys": [65]});
        let replayed = &debug_run(root, None, (600, 2), options)["debug"];
        assert_eq!(
            replayed["final"]["frame"], recorded["final"]["frame"],
            "{folder}"
        );
        assert_eq!(replayed["replay"]["matches"], true, "{folder}");
        assert!(replayed["snapshotUnavailable"].is_string());
    }
}

#[test]
#[ignore = "needs the installed engine, StarCraft and a map that desyncs"]
fn debug_finds_the_first_difference_of_two_players() {
    let root = tempfile::tempdir().unwrap();
    let report = debug_run(root.path(), None, (2400, 2), json!({}));
    assert_eq!(report["runtime"]["status"], "desync");
    let difference = &report["debug"]["firstDifference"];
    assert!(difference["frame"].as_u64() <= report["runtime"]["frame"].as_u64());
    assert_ne!(
        difference["states"][0]["hash"],
        difference["states"][1]["hash"]
    );
    assert_ne!(difference["minerals"][0], difference["minerals"][1]);
}

/// Names the tick of a wrong EUD access and the reason why there are no branches.
#[test]
#[ignore = "needs the installed engine, StarCraft and a map that fails"]
fn debug_of_a_failing_map_reports_the_failure() {
    let root = tempfile::tempdir().unwrap();
    let options = json!({"checkpoint": 1800, "keys": [65]});
    let report = debug_run(root.path(), None, (2400, 1), options);
    assert_eq!(report["runtime"]["status"], "failed");
    assert_eq!(report["debug"]["checkpoint"]["frame"], 1800);
    assert!(report["debug"]["snapshotUnavailable"].is_string());
}
