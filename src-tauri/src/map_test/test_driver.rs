//! Plays the test files of a project in the clients of a game and collects their checks.
//!
//! `tests/NAME.test.js` is a test for one player. A folder `tests/NAME/` with `p1.js`, `p2.js` and so on is
//! a test for that many players: each file runs in the client of its player, after `setup.js` ran in every
//! client.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::{join_all, try_join_all};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::game::client::{GameClient, ScriptResult};
use crate::game::group::{ClientEnd, GameGroup, Limits};
use crate::game::launch::Human;
use crate::game::trace::Trace;

/// The longest source line shown beside a check.
const SOURCE_CHARS: usize = 160;
const SHOT_NAME_CHARS: usize = 40;

/// The files of a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFiles {
    /// Runs in every client first.
    setup: Option<Script>,
    /// The file of each player, the first player first.
    players: Vec<Script>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Script {
    name: String,
    code: String,
}

impl Script {
    fn read(path: &Path) -> Result<Self, String> {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let code = std::fs::read_to_string(path)
            .map_err(|error| format!("{name}을(를) 읽지 못했습니다: {error}"))?;
        if is_old_format(&name, &code) {
            return Err(format!(
                "{name}은(는) 옛 테스트 형식입니다. 안내문의 [old map tests] 표대로 새 형식으로 다시 쓰세요: `function* test(t)` 없이 파일에 바로 `await control.advance(N)`과 `expect(...)`를 씁니다."
            ));
        }
        Ok(Self { name, code })
    }

    fn line(&self, number: u64) -> String {
        let line = usize::try_from(number)
            .ok()
            .and_then(|number| self.code.lines().nth(number.checked_sub(1)?))
            .unwrap_or_default();
        line.trim().chars().take(SOURCE_CHARS).collect()
    }
}

/// Whether a file has the old test format: `function* test(t)`, a `yield t.` line, or an `.mtest` script.
fn is_old_format(name: &str, code: &str) -> bool {
    name.to_lowercase().ends_with(".mtest")
        || code.lines().map(str::trim_start).any(|line| {
            line.strip_prefix("function")
                .map(|rest| rest.trim_start())
                .and_then(|rest| rest.strip_prefix('*'))
                .and_then(|rest| rest.trim_start().strip_prefix("test"))
                .is_some_and(|rest| rest.trim_start().starts_with('('))
                || line.starts_with("yield t.")
        })
}

/// A hash of the files of a test, `None` if they cannot be read.
pub fn hash(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return crate::bootstrap::sha256_file(path).ok();
    }
    let setup = Some(path.join("setup.js")).filter(|setup| setup.is_file());
    let files: Vec<PathBuf> = setup.into_iter().chain(player_files(path)).collect();
    let hashes: Option<Vec<String>> = files
        .iter()
        .map(|file| {
            let name = file.file_name()?.to_string_lossy();
            Some(format!(
                "{name}:{}",
                crate::bootstrap::sha256_file(file).ok()?
            ))
        })
        .collect();
    hashes.map(|hashes| hashes.join(" "))
}

/// Whether a folder holds a test for several players.
pub fn is_test_folder(path: &Path) -> bool {
    path.join("p1.js").is_file()
}

impl TestFiles {
    pub fn force_lan(&self) -> bool {
        self.players.len() == 1 && directive(&self.players[0].code, "@network") == Some("lan")
    }

    /// Reads a test file, or the files of a test folder.
    pub fn read(path: &Path) -> Result<Self, String> {
        if !path.is_dir() {
            return Ok(Self {
                setup: None,
                players: vec![Script::read(path)?],
            });
        }
        let files = player_files(path);
        if files.is_empty() {
            return Err(
                "여러 명 테스트 폴더에는 p1.js부터 차례로 플레이어의 파일이 있어야 합니다."
                    .to_string(),
            );
        }
        let setup = path.join("setup.js");
        Ok(Self {
            setup: setup.is_file().then(|| Script::read(&setup)).transpose()?,
            players: files
                .iter()
                .map(|file| Script::read(file))
                .collect::<Result<_, _>>()?,
        })
    }

    /// The players of the test on a map with these human slots. `// @players P1:alice, P3:bob` in `setup.js`
    /// names slots and players, `// @player NAME` the player of a test file; without them the test takes the
    /// first human slots.
    pub fn humans(&self, slots: &[u8]) -> Result<Vec<Human>, String> {
        let count = self.players.len();
        if slots.len() < count {
            return Err(format!(
                "테스트는 {count}명이 필요하지만 맵의 사람 슬롯은 {}개입니다.",
                slots.len()
            ));
        }
        let mut humans = crate::game::launch::first_humans(&slots[..count], count);
        if let Some(name) = directive(&self.players[0].code, "@player").filter(|_| count == 1) {
            humans[0].name = name.to_string();
        }
        let declared = self
            .setup
            .as_ref()
            .and_then(|setup| directive(&setup.code, "@players"));
        let Some(declared) = declared else {
            return Ok(humans);
        };
        let humans: Vec<Human> = declared
            .split(',')
            .map(|entry| parse_human(entry.trim()))
            .collect::<Option<_>>()
            .ok_or("// @players는 `P1:alice, P3:bob`처럼 슬롯과 이름을 적습니다.")?;
        if humans.len() != count {
            return Err(format!(
                "// @players는 {}명인데 플레이어 파일은 {count}개입니다.",
                humans.len()
            ));
        }
        if let Some(human) = humans.iter().find(|human| !slots.contains(&human.slot)) {
            return Err(format!(
                "P{}은(는) 이 맵의 사람 슬롯이 아닙니다.",
                human.slot + 1
            ));
        }
        Ok(humans)
    }
}

fn player_files(folder: &Path) -> Vec<PathBuf> {
    (1..=8)
        .map(|number| folder.join(format!("p{number}.js")))
        .take_while(|file| file.is_file())
        .collect()
}

/// The text after `// @name` on a line of its own.
fn directive<'a>(code: &'a str, name: &str) -> Option<&'a str> {
    code.lines().find_map(|line| {
        let rest = line
            .trim()
            .strip_prefix("//")?
            .trim_start()
            .strip_prefix(name)?;
        rest.starts_with(char::is_whitespace)
            .then(|| rest.trim())
            .filter(|rest| !rest.is_empty())
    })
}

fn parse_human(entry: &str) -> Option<Human> {
    let (slot, name) = entry.split_once(':')?;
    let slot: u8 = slot.trim().strip_prefix(['P', 'p'])?.parse().ok()?;
    let name = name.trim();
    ((1..=8).contains(&slot) && !name.is_empty()).then(|| Human {
        slot: slot - 1,
        name: name.to_string(),
    })
}

/// What the files of a test did in one client.
#[derive(Default)]
struct Played {
    checks: Vec<Value>,
    error: Option<String>,
    timed_out: bool,
    gone: bool,
}

impl Played {
    /// Runs a script, then takes its checks.
    async fn run(
        &mut self,
        client: &GameClient,
        script: &Script,
        player: Option<usize>,
        limit: Duration,
    ) -> bool {
        let result = client.run_script(&script.code, limit).await;
        let left = client
            .events()
            .ended
            .is_some_and(|end| end["reason"] == "left");
        match &result {
            ScriptResult::Value(_) => {}
            // The script ended its client with `control.quit()`.
            ScriptResult::Error(_) | ScriptResult::Gone if left => {}
            ScriptResult::Error(error) => self.error = Some(format!("{}: {error}", script.name)),
            ScriptResult::TimedOut => self.timed_out = true,
            ScriptResult::Gone => self.gone = true,
        }
        let taken = client.take_checks().await;
        for check in taken
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let line = check["line"].as_u64();
            let mut shown = json!({
                "line": line,
                "expect": line.map(|line| script.line(line)),
                "ok": check["passed"],
                "check": check["check"],
                "actual": check["actual"],
                "expected": check["expected"],
                "frame": check["tick"],
            });
            if let Some(player) = player {
                shown["file"] = json!(script.name);
                shown["player"] = json!(player + 1);
            }
            self.checks.push(shown);
        }
        left || matches!(result, ScriptResult::Value(_))
    }
}

/// Plays a test in a game that is held, and returns the ends of its clients and the section `script` of
/// the report.
pub async fn play(
    group: &GameGroup,
    files: &TestFiles,
    limits: Limits,
    trace: Option<&Trace>,
    shots: Option<&Path>,
) -> (Vec<ClientEnd>, Value) {
    let started = Instant::now();
    let remaining = || {
        limits
            .time
            .saturating_sub(started.elapsed())
            .max(Duration::from_millis(1))
    };
    let clients = group.clients();
    let several = clients.len() > 1;

    let mut played: Vec<Played> = clients.iter().map(|_| Played::default()).collect();
    let mut ready = true;
    if let Some(setup) = &files.setup {
        let runs = clients
            .iter()
            .zip(&mut played)
            .enumerate()
            .map(|(index, (client, played))| {
                let limit = remaining();
                async move {
                    played
                        .run(client, setup, Some(index), limit)
                        .await
                        .then_some(())
                        .ok_or(())
                }
            });
        ready = try_join_all(runs).await.is_ok();
        if !ready {
            // The others would wait for the client whose file failed.
            join_all(
                clients
                    .iter()
                    .filter(|client| client.is_alive())
                    .map(GameClient::stop_script),
            )
            .await;
        }
    }

    let open = AtomicUsize::new(clients.len());
    let (done, _) = watch::channel(false);
    let mut ends = join_all(
        clients
            .iter()
            .zip(&mut played)
            .zip(&files.players)
            .enumerate()
            .map(|(index, ((client, played), script))| {
                let (open, done) = (&open, &done);
                async move {
                    if ready {
                        played
                            .run(client, script, several.then_some(index), remaining())
                            .await;
                    }
                    let end = group.finish(client, None, trace).await;
                    if open.fetch_sub(1, Ordering::AcqRel) == 1 {
                        done.send_replace(true);
                    } else if client.is_alive() {
                        let limits = Limits {
                            time: remaining(),
                            ..limits
                        };
                        group.play_along(index, done.subscribe(), limits).await;
                    }
                    end
                }
            }),
    )
    .await;

    // A client reports what happened while it waited for the scripts of the others.
    for (end, client) in ends.iter_mut().zip(clients) {
        end.events = client.events();
    }
    let pictures = save_screenshots(clients, several, shots);
    (ends, script_section(&played, pictures))
}

/// Writes the screenshots of the clients to `folder` and describes them.
fn save_screenshots(clients: &[GameClient], several: bool, folder: Option<&Path>) -> Vec<Value> {
    let mut pictures = Vec::new();
    for (index, client) in clients.iter().enumerate() {
        for shot in client.take_screenshots() {
            let mut picture = json!({
                "name": shot.name, "frame": shot.tick, "width": shot.width, "height": shot.height,
            });
            if several {
                picture["player"] = json!(index + 1);
            }
            if let Some(folder) = folder {
                let prefix = if several {
                    format!("p{}_", index + 1)
                } else {
                    String::new()
                };
                let file = folder.join(format!("{prefix}{}.png", file_stem(&shot.name)));
                match std::fs::write(&file, &shot.png) {
                    Ok(()) => picture["file"] = json!(file.to_string_lossy()),
                    Err(error) => picture["error"] = json!(error.to_string()),
                }
            }
            pictures.push(picture);
        }
    }
    pictures
}

/// A screenshot name as a file name.
pub fn file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .take(SHOT_NAME_CHARS)
        .collect();
    if stem.is_empty() {
        "shot".to_string()
    } else {
        stem
    }
}

fn script_section(played: &[Played], shots: Vec<Value>) -> Value {
    let checks: Vec<&Value> = played.iter().flat_map(|played| &played.checks).collect();
    let failed = checks.iter().any(|check| check["ok"] != Value::Bool(true));
    let error = played.iter().find_map(|played| played.error.clone());
    let status = if failed {
        "failed"
    } else if error.is_some() {
        "error"
    } else if played.iter().any(|played| played.timed_out || played.gone) {
        "incomplete"
    } else {
        "passed"
    };
    let mut section = json!({"status": status, "expects": checks});
    if let Some(error) = error {
        section["error"] = json!(error);
    }
    if checks.is_empty() {
        section["noChecks"] = json!(true);
    }
    if !shots.is_empty() {
        section["shots"] = Value::Array(shots);
    }
    section
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(folder: &Path, files: &[(&str, &str)]) {
        for (name, code) in files {
            std::fs::write(folder.join(name), code).unwrap();
        }
    }

    #[test]
    fn a_folder_is_a_test_with_one_file_per_player() {
        let folder = tempfile::tempdir().unwrap();
        assert!(!is_test_folder(folder.path()));
        write(
            folder.path(),
            &[
                ("p1.js", "1"),
                ("p2.js", "2"),
                ("p4.js", "4"),
                ("setup.js", "// @players P1:alice, p3:bob\n"),
            ],
        );
        assert!(is_test_folder(folder.path()));
        let files = TestFiles::read(folder.path()).unwrap();
        assert_eq!(files.players.len(), 2);
        let humans = files.humans(&[0, 1, 2]).unwrap();
        assert_eq!((humans[1].slot, humans[1].name.as_str()), (2, "bob"));
        assert!(files.humans(&[0]).is_err());
        assert!(files.humans(&[0, 1, 3]).unwrap_err().starts_with("P3"));
    }

    #[test]
    fn a_test_file_can_name_its_player() {
        let folder = tempfile::tempdir().unwrap();
        write(
            folder.path(),
            &[
                ("a.test.js", "// @network lan\n// @player Raravel\nawait control.advance(1);"),
                ("b.test.js", ""),
            ],
        );
        let name = |file: &str| {
            let files = TestFiles::read(&folder.path().join(file)).unwrap();
            files.humans(&[0, 1]).unwrap().remove(0).name
        };
        assert_eq!(name("a.test.js"), "Raravel");
        assert_eq!(name("b.test.js"), "tester");
        assert!(TestFiles::read(&folder.path().join("a.test.js")).unwrap().force_lan());
        assert!(!TestFiles::read(&folder.path().join("b.test.js")).unwrap().force_lan());
    }

    #[test]
    fn the_old_test_format_is_recognized() {
        assert!(is_old_format(
            "a.test.js",
            "const x = 1;\nfunction* test(t) {\n"
        ));
        assert!(is_old_format("a.test.js", "function * test (t) {\n"));
        assert!(is_old_format("a.mtest", "wait 3"));
        assert!(!is_old_format(
            "a.test.js",
            "function test() {}\nawait control.advance(1);"
        ));
        assert!(!is_old_format("a.test.js", "function* testUnits() {\n"));
    }

    #[test]
    fn a_failed_check_decides_before_an_error() {
        let check = |ok: bool| json!({"ok": ok});
        let played = |checks: Vec<Value>, error: Option<&str>| Played {
            checks,
            error: error.map(str::to_string),
            ..Played::default()
        };
        let status = |played: &[Played]| script_section(played, Vec::new())["status"].clone();
        assert_eq!(
            status(&[
                played(vec![check(true)], None),
                played(vec![check(false)], Some("x"))
            ]),
            "failed"
        );
        assert_eq!(status(&[played(vec![check(true)], Some("x"))]), "error");
        assert_eq!(status(&[played(vec![check(true)], None)]), "passed");
        assert_eq!(
            script_section(&[Played::default()], Vec::new())["noChecks"],
            true
        );
        let late = Played {
            timed_out: true,
            ..Played::default()
        };
        assert_eq!(status(&[late]), "incomplete");
    }

    #[test]
    fn screenshot_names_become_file_names() {
        assert_eq!(file_stem("after Q: 1/2"), "after_Q__1_2");
        assert_eq!(file_stem(""), "shot");
    }

    #[test]
    fn a_changed_file_changes_the_hash_of_its_folder() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("p1.js"), "a").unwrap();
        std::fs::write(folder.path().join("p2.js"), "b").unwrap();
        let first = hash(folder.path()).unwrap();
        assert_eq!(hash(folder.path()).as_ref(), Some(&first));
        std::fs::write(folder.path().join("p2.js"), "c").unwrap();
        assert_ne!(hash(folder.path()).unwrap(), first);
        assert!(hash(&folder.path().join("p3.js")).is_none());
    }
}
