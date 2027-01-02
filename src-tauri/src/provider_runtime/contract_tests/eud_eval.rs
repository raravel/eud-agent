mod codex;

use super::fixtures::RuntimeFixture;
use crate::{
    config::DataDirs,
    map_test::{self, RunRequest},
    native_build::{run_native_build, EuddraftLaunch},
    native_project::NativeProject,
};
use anyhow::{anyhow, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    prompt: String,
    initial: String,
    solution: String,
    /// The test, which runs in the client of every player.
    script: String,
    players: usize,
    dat: Option<Change>,
}

#[derive(Deserialize)]
struct Change {
    unit: u16,
    field: String,
    before: u32,
    after: u32,
}

fn blank_map(starcraft: &Path, output: &Path) -> Result<()> {
    let request =
        json!({"schema":"eud-map-catalog/1","kind":"brushes","tileset":0,"offset":0,"limit":64});
    let catalog: Value = serde_json::from_str(
        &isom::catalog_query(starcraft, request.to_string().as_bytes())
            .map_err(|e| anyhow!("{e:?}"))?,
    )?;
    let brush = catalog["entries"]
        .as_array()
        .context("brush catalog")?
        .iter()
        .find(|entry| entry["graphicsValid"] == true)
        .context("no valid brush")?;
    let spec = isom::MapNewSpec {
        version: "remastered".into(),
        tileset: 0,
        width: 64,
        height: 64,
        terrain_type: brush["terrainType"].as_u64().context("terrain")? as u16,
        title_bytes_hex: "455544".into(),
        description_bytes_hex: String::new(),
        players: (0..2)
            .map(|slot| isom::MapNewPlayer {
                slot,
                r#type: "human".into(),
                race: "terran".into(),
                force: Some(0),
                start: Some(isom::MapNewStart {
                    x: 256 + 1024 * u16::from(slot),
                    y: 256,
                }),
            })
            .collect(),
        forces: vec![isom::MapNewForce {
            name_bytes_hex: "455544".into(),
            allied: true,
            allied_victory: true,
            shared_vision: false,
            random_start: false,
        }],
    };
    isom::map_new(output, starcraft, &spec).map_err(|e| anyhow!("{e:?}"))?;
    Ok(())
}

fn copy_assets(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for item in fs::read_dir(src)? {
        let item = item?;
        let target = dst.join(item.file_name());
        if item.file_type()?.is_dir() {
            copy_assets(&item.path(), &target)?;
        } else if item.file_type()?.is_file() {
            fs::copy(item.path(), target)?;
        }
    }
    Ok(())
}

fn protected(root: &Path, dat: bool) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    fn visit(
        root: &Path,
        path: &Path,
        dat: bool,
        files: &mut BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<()> {
        for item in fs::read_dir(path)? {
            let item = item?;
            let p = item.path();
            let rel = p.strip_prefix(root)?;
            if ["build", ".eud-agent", ".git"]
                .iter()
                .any(|s| rel.starts_with(s))
            {
                continue;
            }
            let ft = item.file_type()?;
            ensure!(!ft.is_symlink(), "linked file");
            if ft.is_dir() {
                if !matches!(item.file_name().to_str(), Some("__epspy__" | "__pycache__")) {
                    visit(root, &p, dat, files)?;
                }
            } else if rel != Path::new("dat/standard.json")
                && (dat || !rel.starts_with("src") && !rel.starts_with("tests"))
            {
                files.insert(rel.into(), Sha256::digest(fs::read(p)?).to_vec());
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    visit(root, root, dat, &mut files)?;
    Ok(files)
}

fn compare_dat(
    mut baseline: Value,
    actual: &Value,
    change: Option<&Change>,
) -> (bool, bool, Value) {
    let mut observed = Value::Null;
    let mut matches = true;
    if let Some(c) = change {
        let id = c.unit.to_string();
        let target = &actual["tables"]["units"][&id][&c.field];
        observed = target["after"].clone();
        matches = target == &json!({"before":c.before,"after":c.after});
        let slot = &mut baseline["tables"]["units"][&id][&c.field];
        *slot = target.clone();
        if target.is_null() {
            let table = baseline["tables"]["units"].as_object_mut().unwrap();
            table.remove(&id);
        }
    }
    (matches, baseline == *actual, observed)
}

fn verdict(report: &Value) -> &'static str {
    match report["runtime"]["status"].as_str() {
        Some("unsupported") => "unsupported",
        Some("timeout") => "timeout",
        Some("failed" | "desync" | "hang") => "failed",
        Some("ok") if report["runtime"]["stoppedBy"] == "time_limit" => "timeout",
        Some("ok") => match report["script"]["status"].as_str() {
            Some("passed")
                if report["script"]["expects"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty() && a.iter().all(|e| e["ok"] == true)) =>
            {
                "passed"
            }
            Some("failed" | "incomplete") => "failed",
            Some("inconclusive") => "unsupported",
            _ => "error",
        },
        _ => "error",
    }
}

async fn evaluate(case: &Case, live: bool, source: &Path, runner: &DataDirs) -> Result<Value> {
    let fx = RuntimeFixture::new("eval");
    let root = fx.root.join("project");
    fs::copy(source, root.join("maps/source.scx"))?;
    let compat = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/eud-editor-compat");
    let mut config = fx.dirs.load_config()?;
    config.euddraft_path = env::var("EUD_AGENT_EUDDRAFT")?;
    let launch =
        EuddraftLaunch::resolve(Path::new(&config.euddraft_path)).map_err(|e| anyhow!("{e}"))?;
    fx.dirs.save_config(&config)?;
    fs::write(root.join("src/main.eps"), &case.initial)?;
    let standard = root.join("dat/standard.json");
    let seed = json!({"schemaVersion":1,"tables":{"units":{"20":{"Sight Range":{"before":7,"after":11}}}}});
    fs::write(&standard, serde_json::to_vec_pretty(&seed)?)?;
    let before = protected(&root, case.dat.is_some())?;
    let mut result = json!({"id":case.id,"status":"failed","build":false});
    if live {
        copy_assets(&compat, &fx.dirs.native_assets_dir())?;
        let agent = codex::run(&fx, &case.prompt).await?;
        result["agent"] = agent;
    } else if let Some(c) = &case.dat {
        let mut reference = seed.clone();
        reference["tables"]["units"][c.unit.to_string()][&c.field] =
            json!({"before":c.before,"after":c.after});
        fs::write(&standard, serde_json::to_vec_pretty(&reference)?)?;
    } else {
        fs::write(root.join("src/main.eps"), &case.solution)?;
    }
    let actual = serde_json::from_slice(&fs::read(standard)?)?;
    let (target, other, value) = compare_dat(seed, &actual, case.dat.as_ref());
    result["preserved"] = json!(other && before == protected(&root, case.dat.is_some())?);
    if let Some(c) = &case.dat {
        result["observed"] = value;
        result["expected"] = json!(c.after);
        result["target"] = json!(target);
    }
    if result["preserved"] != true {
        return Ok(result);
    }
    let project = NativeProject::open(&root).map_err(|e| anyhow!("{e}"))?;
    let output = root.join("build/output.scx");
    if output.is_file() {
        fs::remove_file(&output)?;
    }
    let built = run_native_build(&project, &compat, &launch).map_err(|e| anyhow!("{e}"))?;
    let bytes = fs::metadata(&output).map_or(0, |m| m.len());
    result["build"] = json!(built.ok && bytes > 0);
    result["outputBytes"] = json!(bytes);
    if result["build"] == true {
        result["outputSha256"] = json!(format!("{:x}", Sha256::digest(fs::read(&output)?)));
    }
    if result["build"] != true {
        if !live {
            eprintln!("{}: {:?}", case.id, built.errors.first());
        }
        return Ok(result);
    }
    let status = if case.dat.is_some() {
        if target {
            "passed"
        } else {
            "failed"
        }
    } else {
        let script = if case.players > 1 {
            let folder = fx.root.join("oracle");
            fs::create_dir_all(&folder)?;
            for player in 1..=case.players {
                fs::write(folder.join(format!("p{player}.js")), &case.script)?;
            }
            folder
        } else {
            let file = fx.root.join("oracle.test.js");
            fs::write(&file, &case.script)?;
            file
        };
        // `map_test::run` calls `block_on`, which panics inside an async runtime.
        let report = tokio::task::block_in_place(|| {
            map_test::run(
                runner,
                &RunRequest {
                    map: &output,
                    source_map: Some(source),
                    script: Some(&script),
                    frames: None,
                    epmap: None,
                    profile: false,
                    time_limit: Duration::from_secs(20),
                    shots_dir: None,
                    gallery: None,
                    players: None,
                    desync_dir: None,
                },
                None,
            )
        })
        .map_err(|e| anyhow!("{e}"))?;
        result["runtime"] = report["runtime"]["status"].clone();
        result["checks"] = json!(report["script"]["expects"].as_array().map(Vec::len));
        let status = verdict(&report);
        if !live && status != "passed" {
            eprintln!(
                "{}: {}",
                case.id,
                report.to_string().chars().take(550).collect::<String>()
            );
        }
        status
    };
    result["status"] = json!(if live && result["agent"]["completed"] != true {
        "error"
    } else {
        status
    });
    Ok(result)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires explicit isolated developer evaluation request"]
async fn evaluate_suite() -> Result<()> {
    let dir = PathBuf::from(env::var_os("EUD_EVAL_DIR").context("EUD_EVAL_DIR")?);
    let cases: Vec<Case> = serde_json::from_slice(&fs::read(dir.join("cases.json"))?)?;
    let live = env::var("EUD_EVAL_MODE")? == "codex";
    ensure!(!cases.is_empty() && (!live || cases.len() == 1));
    let runner = DataDirs::from_bases(
        &dir,
        &PathBuf::from(env::var_os("EUD_MAPTEST_LOCAL_BASE").context("runner")?),
    );
    runner.ensure_dirs()?;
    let mut config = runner.load_config()?;
    config.starcraft_path = env::var("EUD_EVAL_GAME")?;
    runner.save_config(&config)?;
    let map = dir.join("source.scx");
    blank_map(Path::new(&env::var("EUD_EVAL_GAME")?), &map)?;
    for case in cases {
        let start = Instant::now();
        let mut record = match evaluate(&case, live, &map, &runner).await {
            Ok(v) => v,
            Err(error) => {
                if !live {
                    eprintln!("{}: {error:#}", case.id);
                }
                json!({"id":case.id,"status":"error","stage":if live {"provider_or_environment"}else{"environment"}})
            }
        };
        record["elapsedMs"] = json!(start.elapsed().as_millis());
        println!("{record}");
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("results.jsonl"))?;
        writeln!(file, "{record}")?;
    }
    Ok(())
}

#[test]
fn rejects_collateral_edits_and_incomplete_runs() {
    let seed = json!({"schemaVersion":1,"tables":{"units":{"20":{"Sight Range":{"before":7,"after":11}}}}});
    let c = Change {
        unit: 0,
        field: "Hit Points".into(),
        before: 10240,
        after: 20480,
    };
    let mut actual = seed.clone();
    actual["tables"]["units"]["0"] = json!({"Hit Points":{"before":10240,"after":20480}});
    assert_eq!(
        compare_dat(seed.clone(), &actual, Some(&c)),
        (true, true, json!(20480))
    );
    actual["tables"]["units"]["20"]["Sight Range"]["after"] = json!(9);
    assert!(!compare_dat(seed.clone(), &actual, Some(&c)).1);
    assert!(!compare_dat(seed.clone(), &seed, Some(&c)).0);
    for status in ["desync", "hang", "timeout", "unsupported", "failed", "ok"] {
        assert_ne!(
            verdict(&json!({"runtime":{"status":status},"script":{"status":"passed"}})),
            "passed"
        );
    }
}
