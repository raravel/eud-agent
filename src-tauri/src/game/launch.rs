//! The command line of a game client and the players of a game.

use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::map_test::RuntimePaths;

/// The random seed of every game: the same build and the same input give the same game.
const RANDOM_SEED: u32 = 12_345;
/// The size of the hidden window of a client: the screen size of StarCraft 1.16.
const SCREEN: &str = "640x480";
/// The raw `OWNR` value of a human slot.
const OWNER_HUMAN: u8 = 6;

/// A human player of a game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Human {
    /// The slot in the map, 0 for P1.
    pub slot: u8,
    pub name: String,
}

/// What to play.
#[derive(Debug, Clone)]
pub struct GameOptions {
    pub map: PathBuf,
    pub starcraft: PathBuf,
    /// The human slots of the map, see [`human_slots`].
    pub slots: Vec<u8>,
    /// The players, in the order of the clients. More than one makes a LAN game on this computer.
    pub humans: Vec<Human>,
    /// One-player network games are needed for chat input in migrated tests.
    pub force_lan: bool,
    /// Opens the window of the game for the user.
    pub window: bool,
}

/// The human slots of a built map, 0 for P1, in order. A map that euddraft protected (`freeze`) can
/// only be read by the game: its slots are those of `source`, the map it was built from. P1 if
/// neither map can be read.
pub fn human_slots(map: &Path, source: Option<&Path>) -> Vec<u8> {
    let Some(chk) = [Some(map), source]
        .into_iter()
        .flatten()
        .find_map(|map| isom::chk_extract(map).ok())
    else {
        return vec![0];
    };
    let owners = crate::chk::digest_chk(&chk).players;
    owners
        .iter()
        .take(8)
        .enumerate()
        .filter(|(_, player)| player.controller_id == OWNER_HUMAN)
        .map(|(slot, _)| slot as u8)
        .collect()
}

/// The first `count` human slots with the names `tester1`, `tester2` and so on, or `tester` for one
/// player.
pub fn first_humans(slots: &[u8], count: usize) -> Vec<Human> {
    slots
        .iter()
        .take(count.max(1))
        .enumerate()
        .map(|(index, slot)| Human {
            slot: *slot,
            name: if count <= 1 || slots.len() == 1 {
                "tester".to_string()
            } else {
                format!("tester{}", index + 1)
            },
        })
        .collect()
}

/// A free UDP port for the host of a LAN game.
fn free_lan_port() -> Result<u16, String> {
    UdpSocket::bind(("127.0.0.1", 0))
        .and_then(|socket| socket.local_addr())
        .map(|address| address.port())
        .map_err(|error| error.to_string())
}

/// The slots of the LAN room, `name:slot` for every player. The room counts the human slots of the
/// map from 0.
fn lan_slots(humans: &[Human], slots: &[u8]) -> Result<String, String> {
    let entries: Result<Vec<String>, String> = humans
        .iter()
        .map(|human| {
            slots
                .iter()
                .position(|slot| *slot == human.slot)
                .map(|number| format!("{}:{number}", human.name))
                .ok_or_else(|| format!("P{}은(는) 이 맵의 사람 슬롯이 아닙니다.", human.slot + 1))
        })
        .collect();
    Ok(entries?.join(","))
}

/// The commands of all clients of a game, the host first. Each client uses its own folder below
/// `run_dir`.
pub(super) fn commands(
    bundle: &RuntimePaths,
    options: &GameOptions,
    run_dir: &Path,
) -> Result<Vec<Command>, String> {
    let lan_port = match options.humans.len() {
        0 => return Err("게임에 사람 플레이어가 없습니다.".to_string()),
        1 if !options.force_lan => None,
        _ => Some(free_lan_port()?),
    };
    options
        .humans
        .iter()
        .enumerate()
        .map(|(index, human)| {
            let folder = run_dir.join(format!("client{}", index + 1));
            let mut command = java_command(bundle, &folder)?;
            runtime_arguments(&mut command, bundle, options, &folder);
            if lan_port.is_some() {
                command.args([
                    "--allow",
                    "network",
                    "--setting",
                    "lanBindAddress=127.0.0.1",
                ]);
            }
            match lan_port {
                Some(port) if index > 0 => {
                    command
                        .arg("--join")
                        .arg(format!("127.0.0.1:{port}"))
                        .arg("--");
                }
                _ => {
                    command
                        .arg("--")
                        .arg("--ums")
                        .arg(dunce::simplified(&options.map));
                    command.args(["--random-seed", &RANDOM_SEED.to_string()]);
                }
            }
            command.args(["--skip-briefing", "--name", &human.name]);
            if !options.window {
                command.args(["--window", SCREEN, "--renderer", "sd"]);
            }
            match lan_port {
                Some(port) if index == 0 => {
                    command.args(["--lan", "--lan-port", &port.to_string()]);
                    command
                        .arg("--lan-slots")
                        .arg(lan_slots(&options.humans, &options.slots)?);
                }
                None => {
                    let number = options
                        .slots
                        .iter()
                        .position(|slot| *slot == human.slot)
                        .unwrap_or(0);
                    command.args(["--slot", &number.to_string()]);
                }
                _ => {}
            }
            Ok(command)
        })
        .collect()
}

/// Java with the arguments of the engine's launch file, in the client's own folder.
fn java_command(bundle: &RuntimePaths, folder: &Path) -> Result<Command, String> {
    let runtime = bundle.engine.join("runtime");
    let launch = fs::read_to_string(runtime.join("bin/sc4j-runtime.launch"))
        .map_err(|error| error.to_string())?;
    let temporary = folder.join("tmp");
    fs::create_dir_all(&temporary).map_err(|error| error.to_string())?;
    let mut command = Command::new(&bundle.java);
    command.args(launch_arguments(&launch, &runtime, &temporary));
    command.current_dir(folder);
    Ok(command)
}

fn launch_arguments(launch: &str, runtime: &Path, temporary: &Path) -> Vec<String> {
    let runtime = runtime.to_string_lossy();
    launch
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| match line.split_once('=') {
            Some(("-Djava.io.tmpdir", _)) => format!("-Djava.io.tmpdir={}", temporary.display()),
            _ => line.replace("${APP_HOME}", &runtime),
        })
        .collect()
}

/// The arguments for the SC4J runtime, without those of a LAN game. The arguments for the SC:R mod
/// follow after `--`.
fn runtime_arguments(
    command: &mut Command,
    bundle: &RuntimePaths,
    options: &GameOptions,
    folder: &Path,
) {
    command.arg("--install").arg(&bundle.engine);
    command.arg("--mod").arg(&bundle.game);
    command.arg("--log").arg(folder.join("log"));
    command.arg("--storage").arg(folder.join("storage"));
    let mut folder_setting = std::ffi::OsString::from("gameFolder=");
    folder_setting.push(dunce::simplified(&options.starcraft));
    command.arg("--setting").arg(folder_setting);
    command.args(["--control", "0"]);
    if options.window {
        command.arg("--settings").arg(&bundle.play_settings);
        command.args(["--language", crate::i18n::current().code()]);
    } else {
        command.arg("--settings").arg(folder.join("settings.json"));
        command.args(["--language", "en", "--setting", "locale=enUS", "--hidden"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn human(slot: u8, name: &str) -> Human {
        Human {
            slot,
            name: name.to_string(),
        }
    }

    #[test]
    fn the_launch_file_gets_the_runtime_and_the_temporary_folder() {
        let launch = "-XX:-UsePerfData\n-Djava.io.tmpdir=${APP_HOME}/.cache/tmp\n-cp\n${APP_HOME}/lib/*\nmain.Class\n";
        assert_eq!(
            launch_arguments(launch, Path::new("R"), Path::new("T")),
            [
                "-XX:-UsePerfData",
                "-Djava.io.tmpdir=T",
                "-cp",
                "R/lib/*",
                "main.Class"
            ]
        );
    }

    #[test]
    fn a_lan_room_counts_only_the_human_slots() {
        let slots = [0, 2, 5];
        assert_eq!(
            lan_slots(&[human(5, "alice"), human(0, "bob")], &slots).unwrap(),
            "alice:2,bob:0"
        );
        assert!(lan_slots(&[human(1, "alice")], &slots).is_err());
    }

    #[test]
    fn the_first_humans_take_the_first_human_slots() {
        assert_eq!(
            first_humans(&[1, 3, 4], 2),
            [human(1, "tester1"), human(3, "tester2")]
        );
        assert_eq!(first_humans(&[3], 2), [human(3, "tester")]);
    }
}
