use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::watch;

use super::{
    map_test_time_limit, tool_call_started, ProcessCancellationBridge, SessionToolRuntime,
};
use crate::game::client::{GameClient, ScriptResult};
use crate::game::group::{cancellable, ClientEnd, GameGroup, Limits};
use crate::game::launch::{self, GameOptions};
use crate::map_test::test_driver::file_stem;
use crate::map_test::{FRAME_TIMEOUT, RESPONSE_LIMIT, SHOTS_SHOWN};

/// The longest serialized value that a `game_eval` returns whole; of a longer one only the start is returned.
const VALUE_BYTES: usize = 16 * 1024;
/// The most console lines of a client that one `game_eval` shows: the newest.
const LOG_LINES: usize = 40;
/// The longest console message shown, in characters.
const LOG_MESSAGE_CHARS: usize = 300;
/// The most checks of a client that one `game_eval` shows: the first.
const CHECKS: usize = 60;
const MAX_PLAYERS: u64 = 8;
/// The most open games of a session: each client is a process that needs 1 GB of memory.
const MAX_GAMES: usize = 4;
/// The longest time for the clients to reach the same tick after an evaluation (they are a few ticks apart),
/// and for a client to answer `game_list`.
const LEVEL_LIMIT: Duration = Duration::from_secs(10);

const IDLE: Duration = Duration::from_secs(15 * 60);

struct OpenGame {
    group: Arc<GameGroup>,
    last_action: Instant,
    busy: bool,
    build: Option<(std::path::PathBuf, std::time::SystemTime)>,
}

impl OpenGame {
    fn expired(&self, now: Instant) -> bool {
        !self.current() || (!self.busy && self.remaining(now).is_zero())
    }

    fn terminate(&self) {
        for client in self.group.clients() {
            client.terminate();
        }
    }

    fn remaining(&self, now: Instant) -> Duration {
        IDLE.saturating_sub(now.saturating_duration_since(self.last_action))
    }

    fn current(&self) -> bool {
        self.build.as_ref().is_none_or(|(map, stamp)| {
            std::fs::metadata(map).and_then(|m| m.modified()).ok() == Some(*stamp)
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct OpenGames(Arc<Mutex<Vec<OpenGame>>>);

struct GameAction(OpenGames, String);

impl Drop for GameAction {
    fn drop(&mut self) {
        if let Some(game) = self.0 .0.lock().iter_mut().find(|g| g.group.id() == self.1) {
            game.busy = false;
            game.last_action = Instant::now();
        }
    }
}

impl OpenGames {
    /// The games with a client that runs. The others are forgotten.
    fn list(&self) -> Vec<Arc<GameGroup>> {
        let mut games = self.0.lock();
        let (open, ended) = std::mem::take(&mut *games)
            .into_iter()
            .partition::<Vec<_>, _>(|game| game.group.is_open() && !game.expired(Instant::now()));
        let groups = open.iter().map(|g| Arc::clone(&g.group)).collect();
        *games = open;
        drop(games);
        for entry in ended {
            entry.terminate();
        }
        groups
    }

    fn add(
        &self,
        group: Arc<GameGroup>,
        build: Option<(std::path::PathBuf, std::time::SystemTime)>,
    ) {
        let mut games = self.0.lock();
        let first = games.is_empty();
        games.push(OpenGame {
            group,
            last_action: Instant::now(),
            busy: false,
            build,
        });
        if first && games[0].build.is_some() {
            let weak = Arc::downgrade(&self.0);
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let Some(inner) = weak.upgrade() else { break };
                    let games = OpenGames(inner);
                    if !crate::map_test::available() {
                        games.clear();
                    }
                    if games.list().is_empty() {
                        break;
                    }
                }
            });
        }
    }

    fn begin(&self, id: &str) -> Result<GameAction, String> {
        let mut games = self.0.lock();
        let game = games
            .iter_mut()
            .find(|game| game.group.id() == id)
            .ok_or("게임이 종료되었습니다.")?;
        if game.busy {
            return Err("게임이 실행 중입니다.".into());
        }
        game.busy = true;
        Ok(GameAction(self.clone(), id.to_owned()))
    }

    /// Takes a game out. It ends with its last owner.
    fn remove(&self, id: &str) {
        let mut games = self.0.lock();
        let index = games.iter().position(|game| game.group.id() == id);
        let removed = index.map(|index| games.remove(index));
        drop(games);
        if let Some(entry) = removed {
            entry.terminate();
        }
    }

    /// Ends all games.
    pub(super) fn clear(&self) {
        let ended = std::mem::take(&mut *self.0.lock());
        for entry in ended {
            entry.terminate();
        }
    }
}

fn number_argument(args: &Value, name: &str, maximum: u64) -> Result<Option<usize>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|number| (1..=maximum).contains(number))
            .map(|number| Some(number as usize))
            .ok_or_else(|| format!("{name}는 1부터 {maximum} 사이의 정수여야 합니다.")),
    }
}

impl SessionToolRuntime {
    pub(crate) async fn hold_games(&self) {
        let games = self.games.list();
        join_all(games.iter().map(|group| async move {
            let hold = join_all(group.clients().iter().filter(|c| c.is_alive())
                .map(|c| c.call("Game.hold", json!({}))));
            if !matches!(tokio::time::timeout(LEVEL_LIMIT, hold).await, Ok(results) if results.iter().all(Result::is_ok)) {
                self.games.remove(group.id());
            }
        })).await;
    }

    pub(crate) fn game_view(&self, close: Option<&str>, after: Option<&str>) -> Value {
        if let Some(id) = close {
            if id == "*" {
                self.games.clear();
            } else {
                self.games.remove(id);
            }
        }
        let games: Vec<_> = self
            .games
            .0
            .lock()
            .iter()
            .map(|g| {
                json!({
                    "id": g.group.id(), "busy": g.busy,
                    "seconds": g.remaining(Instant::now()).as_secs()
                })
            })
            .collect();
        json!({"games":games, "shots":self.gallery.since(after)})
    }

    fn cancellation_bridge(&self) -> Option<ProcessCancellationBridge> {
        self.cancellation
            .lock()
            .clone()
            .map(ProcessCancellationBridge::new)
    }

    pub(super) fn game_open(&self, args: &Value) -> Result<Value, String> {
        if !crate::map_test::available() {
            return Err("맵 실행 테스트가 꺼져 있거나 설치되지 않았습니다. 사용자가 설정 → 컴파일에서 맵 실행 테스트를 켜야 합니다.".to_string());
        }
        let count = number_argument(args, "players", MAX_PLAYERS)?.unwrap_or(1);
        let open = self.games.list();
        if open.len() >= MAX_GAMES {
            return Err(format!(
                "게임은 {MAX_GAMES}개까지 열 수 있습니다. game_close로 하나를 닫으세요. 열린 게임: {}",
                names(&open)
            ));
        }
        let native = self.services.native();
        if native.is_building() {
            return Err("맵을 빌드하는 중입니다. 빌드가 끝난 뒤 다시 여세요.".to_string());
        }
        let project = native.open()?;
        let map = project.output_map_path()?;
        if !map.is_file() {
            return Err("빌드된 맵이 없습니다. 먼저 build_run을 실행하세요.".to_string());
        }
        let slots = launch::human_slots(&map, project.source_map_path().ok().as_deref());
        let modified = std::fs::metadata(&map)
            .and_then(|m| m.modified())
            .map_err(|e| e.to_string())?;
        if slots.len() < count {
            return Err(format!(
                "맵의 사람 슬롯은 {}개라서 {count}명으로 열 수 없습니다.",
                slots.len()
            ));
        }
        let runtime =
            crate::map_test::installed(&self.services.dirs).map_err(|error| error.to_string())?;
        let options = GameOptions {
            starcraft: crate::map_context::resolve_starcraft_path(&self.services.dirs)?,
            humans: launch::first_humans(&slots, count),
            force_lan: false,
            slots,
            window: false,
            map,
        };
        let bridge = self.cancellation_bridge();
        let started = crate::game::block_on(cancellable(
            GameGroup::start(&runtime, &options),
            bridge.as_ref().map(ProcessCancellationBridge::token),
        ));
        let group = match started {
            None => return Err("게임 열기가 취소되었습니다.".to_string()),
            Some(Ok(group)) => Arc::new(group),
            Some(Err(failure)) => {
                crate::map_test::note_failure(&failure);
                return Err(format!("게임을 열지 못했습니다: {}", failure.message));
            }
        };
        let players = players(&group);
        // A map that cannot be played ends before its first tick.
        let state =
            crate::game::block_on(group.clients()[0].state()).map_err(|error| error.to_string())?;
        let id = group.id().to_string();
        self.gallery.attach(&group);
        self.games.add(group, Some((options.map.clone(), modified)));
        runtime.write_declarations(project.root());
        let mut opened =
            json!({"game": id, "state": state["state"], "tick": state["tick"], "players": players});
        if let Some(end) = state.get("end") {
            opened["ended"] = json!({"reason": end["reason"], "message": end["message"], "details": end["details"]});
        }
        Ok(opened)
    }

    /// The game that the user opened in the project of this session.
    fn user_game(&self) -> Option<Arc<GameGroup>> {
        let root = self.project_root().ok()?;
        let handles = self.services.registry().handles();
        let handle = handles.iter().find(|handle| handle.root() == root)?;
        handle.play().game()
    }

    /// The open game that the argument `game` names.
    fn named_game(&self, args: &Value) -> Result<Arc<GameGroup>, String> {
        let mut games = self.games.list();
        games.extend(self.user_game());
        find_game(games, args.get("game").and_then(Value::as_str))
    }

    pub(super) fn game_list(&self) -> Result<Value, String> {
        let agent = self.games.list().into_iter().map(|game| (game, "agent"));
        let user = self.user_game().map(|game| (game, "user"));
        let games: Vec<_> = agent.chain(user).collect();
        let listed = join_all(games.iter().map(|(game, by)| describe(game, by)));
        Ok(json!({"games": crate::game::block_on(listed)}))
    }

    pub(super) fn game_eval(&self, args: &Value) -> Result<Value, String> {
        let code = args
            .get("code")
            .and_then(Value::as_str)
            .filter(|code| !code.trim().is_empty())
            .ok_or("code가 필요합니다.")?;
        let group = self.named_game(args)?;
        let _action = if self
            .user_game()
            .is_some_and(|user| Arc::ptr_eq(&user, &group))
        {
            None
        } else {
            Some(self.games.begin(group.id())?)
        };
        let clients = group.clients();
        let only = number_argument(args, "client", clients.len() as u64)?.map(|client| client - 1);
        if let Some(only) = only.filter(|only| !clients[*only].is_alive()) {
            return Err(format!("클라이언트 {}의 게임은 이미 닫혔습니다.", only + 1));
        }
        let limit = map_test_time_limit(tool_call_started())
            .ok_or("코드를 실행할 시간이 남지 않았습니다.")?;
        let bridge = self.cancellation_bridge();
        let evaluated = crate::game::block_on(async {
            let evaluation =
                tokio::time::timeout(limit + RESPONSE_LIMIT, evaluate(&group, only, code, limit));
            let result = cancellable(
                evaluation,
                bridge.as_ref().map(ProcessCancellationBridge::token),
            )
            .await;
            if result.is_none() {
                let stop = join_all(
                    clients
                        .iter()
                        .filter(|client| client.is_alive())
                        .map(GameClient::stop_script),
                );
                let _ = tokio::time::timeout(RESPONSE_LIMIT, stop).await;
            }
            result
        });
        let evaluated = match evaluated {
            None => return Err("코드 실행이 취소되었습니다.".to_string()),
            Some(Ok(evaluated)) => evaluated,
            Some(Err(_)) => {
                self.games.remove(group.id());
                return Err("게임이 응답하지 않습니다. game_open으로 다시 여세요.".to_string());
            }
        };
        let folder = self
            .project_root()?
            .join("build")
            .join("test")
            .join("shots")
            .join(format!("_{}", group.id()));
        let mut value = observation(evaluated, clients.len() > 1, &folder)?;
        value["game"] = json!(group.id());
        if !clients.iter().any(GameClient::is_alive) {
            self.games.remove(group.id());
            value["closed"] = json!(true);
        }
        Ok(value)
    }

    pub(super) fn game_close(&self, args: &Value) -> Result<Value, String> {
        let group = self.named_game(args)?;
        let clients = group.clients();
        let client = number_argument(args, "client", clients.len() as u64)?;
        crate::game::block_on(async {
            match client {
                Some(client) => clients[client - 1].quit().await,
                None => group.close().await,
            }
        });
        let open = clients.iter().filter(|client| client.is_alive()).count();
        if open == 0 {
            self.games.remove(group.id());
        }
        Ok(json!({"ok": true, "openClients": open}))
    }
}

fn names(games: &[Arc<GameGroup>]) -> String {
    let ids: Vec<&str> = games.iter().map(|game| game.id()).collect();
    ids.join(", ")
}

/// The game `id`, or an error that names the open games.
fn find_game(games: Vec<Arc<GameGroup>>, id: Option<&str>) -> Result<Arc<GameGroup>, String> {
    let open = if games.is_empty() {
        "열린 게임이 없습니다. game_open으로 먼저 여세요.".to_string()
    } else {
        format!("열린 게임: {}", names(&games))
    };
    let Some(id) = id else {
        return Err(format!("game이 필요합니다. {open}"));
    };
    games
        .into_iter()
        .find(|game| game.id() == id)
        .ok_or_else(|| format!("게임 {id}은(는) 열려 있지 않습니다. {open}"))
}

/// An entry of `game_list`. `opened_by` is `agent` or `user`.
async fn describe(game: &GameGroup, opened_by: &str) -> Value {
    let client = game.clients().iter().find(|client| client.is_alive());
    let state = match client {
        Some(client) => tokio::time::timeout(LEVEL_LIMIT, client.state()).await.ok(),
        None => None,
    };
    let state = state.and_then(Result::ok).unwrap_or_default();
    json!({
        "game": game.id(),
        "openedBy": opened_by,
        "state": state["state"],
        "tick": state["tick"],
        "players": players(game),
    })
}

/// The players of a game. One whose client ended has `left`.
fn players(group: &GameGroup) -> Vec<Value> {
    let humans = group.humans().iter().zip(group.clients()).enumerate();
    humans
        .map(|(index, (human, client))| {
            let mut player =
                json!({"client": index + 1, "slot": human.slot + 1, "name": human.name});
            if !client.is_alive() {
                player["left"] = json!(true);
            }
            player
        })
        .collect()
}

/// What the code did in one client.
struct Evaluated {
    client: usize,
    result: ScriptResult,
    checks: Vec<Value>,
    state: Value,
    screen: Vec<String>,
    log: (Vec<Value>, usize),
    shots: Vec<crate::game::client::Screenshot>,
    desync: Option<Value>,
    stuck: bool,
}

/// Runs code in every open client of a game, or in the client `only` while the others play along. The
/// clients that go on are at the same tick afterwards.
async fn evaluate(
    group: &GameGroup,
    only: Option<usize>,
    code: &str,
    limit: Duration,
) -> Vec<Evaluated> {
    let started = Instant::now();
    let limits = || Limits {
        time: limit
            .saturating_sub(started.elapsed())
            .max(Duration::from_millis(1)),
        tick: FRAME_TIMEOUT,
    };
    let running: Vec<(usize, &GameClient)> = group
        .clients()
        .iter()
        .enumerate()
        .filter(|(_, client)| client.is_alive())
        .collect();
    let several = running.len() > 1;
    let open = AtomicUsize::new(only.map_or(running.len(), |_| 1));
    let (done, _) = watch::channel(false);
    let results = join_all(running.iter().map(|(index, client)| {
        let (open, done) = (&open, &done);
        async move {
            let mut result = None;
            if only.unwrap_or(*index) == *index {
                let value = client.run_script(code, limit).await;
                result = Some((value, client.take_checks().await));
                if open.fetch_sub(1, Ordering::AcqRel) == 1 {
                    done.send_replace(true);
                }
            }
            if several && client.is_alive() {
                group.play_along(*index, done.subscribe(), limits()).await;
            }
            result
        }
    }))
    .await;
    if several {
        let limits = Limits {
            time: LEVEL_LIMIT,
            tick: FRAME_TIMEOUT,
        };
        group.level(limits).await;
    }
    let mut evaluated = Vec::new();
    for ((index, client), result) in running.into_iter().zip(results) {
        if let Some((result, checks)) = result {
            evaluated.push(read(client, index, result, checks).await);
        }
        // The others wait for a client whose game ended.
        if several && client.events().ended.is_some() {
            client.quit().await;
        }
    }
    evaluated
}

async fn read(
    client: &GameClient,
    index: usize,
    result: ScriptResult,
    checks: Option<Value>,
) -> Evaluated {
    let end = ClientEnd::read(client, None, None).await;
    let (log, omitted) = client.take_console();
    Evaluated {
        client: index + 1,
        result,
        checks: checks
            .as_ref()
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        state: match &end.events.ended {
            Some(ended) => json!({"tick": ended["tick"], "ended": {
                "reason": ended["reason"], "message": ended["message"], "details": ended["details"],
            }}),
            None => json!({"tick": end.tick}),
        },
        screen: end.screen.unwrap_or_default(),
        log: (
            log.into_iter()
                .map(|mut line| {
                    line.message =
                        crate::native_build::bound_text(&line.message, LOG_MESSAGE_CHARS);
                    json!(line)
                })
                .collect(),
            omitted,
        ),
        shots: client.take_screenshots(),
        desync: end.events.desynced.first().cloned(),
        stuck: client.stuck().is_some(),
    }
}

/// The result for the model. The screenshots are written to `folder`.
fn observation(evaluated: Vec<Evaluated>, several: bool, folder: &Path) -> Result<Value, String> {
    let _ = std::fs::remove_dir_all(folder);
    let mut files = Vec::new();
    let mut names = Vec::new();
    let clients: Vec<Value> = evaluated
        .into_iter()
        .map(|client| {
            let mut value = client.state;
            if several {
                value["client"] = json!(client.client);
            }
            match client.result {
                ScriptResult::Value(result) => value["value"] = bounded(result),
                ScriptResult::Error(error) => value["error"] = json!(error),
                ScriptResult::TimedOut => {
                    value["error"] = json!("시간 제한을 넘겨 코드를 멈췄습니다.")
                }
                ScriptResult::Gone => value["error"] = json!("게임이 닫혔습니다."),
            }
            if client.stuck {
                value["error"] = json!(
                    "한 틱이 끝나지 않아 게임이 멈췄습니다(트리거 무한 루프 의심). 이 게임은 더 쓸 수 없으니 game_open으로 다시 여세요."
                );
            }
            if let Some(desync) = client.desync {
                value["desync"] = desync;
            }
            if !client.screen.is_empty() {
                value["screenText"] = json!(client.screen);
            }
            if !client.checks.is_empty() {
                let omitted = client.checks.len().saturating_sub(CHECKS);
                value["checks"] = client.checks.into_iter().take(CHECKS).collect();
                if omitted > 0 {
                    value["omittedChecks"] = json!(omitted);
                }
            }
            let (mut log, mut omitted) = client.log;
            omitted += log.len().saturating_sub(LOG_LINES);
            log.drain(..log.len().saturating_sub(LOG_LINES));
            if !log.is_empty() {
                value["log"] = json!(log);
            }
            if omitted > 0 {
                value["omittedLogLines"] = json!(omitted);
            }
            for shot in client.shots {
                let file = folder.join(format!("p{}_{}.png", client.client, file_stem(&shot.name)));
                let written =
                    std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&file, &shot.png));
                if let Err(error) = written {
                    value["imageError"] = json!(error.to_string());
                } else if !files.contains(&file) {
                    names.push(if several {
                        format!("{}#{}", client.client, shot.name)
                    } else {
                        shot.name
                    });
                    files.push(file);
                }
            }
            value
        })
        .collect();
    let mut value = if several {
        json!({"clients": clients})
    } else {
        clients.into_iter().next().unwrap_or_else(|| json!({}))
    };
    if !files.is_empty() {
        value["imageShots"] = json!(names.iter().take(SHOTS_SHOWN).collect::<Vec<_>>());
        match crate::map_test::shot_sheet(&files) {
            Ok(image) => value["image"] = image,
            Err(error) => value["imageError"] = json!(error),
        }
    }
    Ok(value)
}

/// The value, or the start of its JSON text if that is longer than [`VALUE_BYTES`].
fn bounded(value: Value) -> Value {
    let text = value.to_string();
    if text.len() <= VALUE_BYTES {
        return value;
    }
    let cut: String = text.chars().take(VALUE_BYTES / 2).collect();
    json!({"truncated": true, "characters": text.chars().count(), "start": cut})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evaluated(client: usize, result: ScriptResult) -> Evaluated {
        Evaluated {
            client,
            result,
            checks: Vec::new(),
            state: json!({"tick": 24}),
            screen: Vec::new(),
            log: (
                (0..LOG_LINES + 2)
                    .map(|line| json!({"level": "log", "message": line.to_string()}))
                    .collect(),
                1,
            ),
            shots: Vec::new(),
            desync: None,
            stuck: false,
        }
    }

    #[test]
    fn idle_limit_excludes_active_calls_and_build_replacement_is_final() {
        let games = OpenGames::default();
        let group = Arc::new(GameGroup::without_clients());
        games.add(group.clone(), None);
        let start = games.0.lock()[0].last_action;
        assert!(!games.0.lock()[0].expired(start + IDLE - Duration::from_secs(1)));
        assert!(games.0.lock()[0].expired(start + IDLE));
        let action = games.begin(group.id()).unwrap();
        assert!(!games.0.lock()[0].expired(start + IDLE));
        assert!(games.begin(group.id()).is_err());
        assert!(OpenGames::default().begin(group.id()).is_err());
        drop(action);
        let file = tempfile::NamedTempFile::new().unwrap();
        let stamp = file.as_file().metadata().unwrap().modified().unwrap();
        games.0.lock()[0].build = Some((file.path().into(), stamp));
        assert!(!games.0.lock()[0].expired(Instant::now()));
        drop(file);
        assert!(games.0.lock()[0].expired(Instant::now()));
    }

    #[test]
    fn a_game_is_found_by_its_identifier() {
        let games = OpenGames::default();
        let add = || {
            let game = Arc::new(GameGroup::without_clients());
            games.add(Arc::clone(&game), None);
            game.id().to_string()
        };
        let (first, second) = (add(), add());
        assert_ne!(first, second);
        let open = || {
            games
                .0
                .lock()
                .iter()
                .map(|g| g.group.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(find_game(open(), Some(&second)).unwrap().id(), second);
        let error = find_game(open(), Some("g0")).err().unwrap();
        assert!(error.contains("g0") && error.ends_with(&format!("{first}, {second}")));

        games.remove(&second);
        games.remove("g0");
        assert_eq!(names(&open()), first);
        assert!(![&first, &second].contains(&&add()));
        // None of them has a client that runs.
        assert!(games.list().is_empty() && open().is_empty());
        add();
        games.clear();
        assert!(open().is_empty());
    }

    #[test]
    fn a_single_game_returns_its_value_directly() {
        let folder = tempfile::tempdir().unwrap();
        let value = observation(
            vec![evaluated(1, ScriptResult::Value(json!({"minerals": 50})))],
            false,
            &folder.path().join("shots"),
        )
        .unwrap();
        assert_eq!(value["value"]["minerals"], 50);
        assert_eq!(value["tick"], 24);
        assert_eq!(value["omittedLogLines"], 3);
        assert_eq!(
            value["log"].as_array().unwrap().last().unwrap()["message"],
            (LOG_LINES + 1).to_string()
        );
    }

    #[test]
    fn a_game_of_several_lists_its_clients() {
        let folder = tempfile::tempdir().unwrap();
        let value = observation(
            vec![
                evaluated(1, ScriptResult::Error("boom".to_string())),
                evaluated(2, ScriptResult::Value(json!("x".repeat(VALUE_BYTES)))),
            ],
            true,
            &folder.path().join("shots"),
        )
        .unwrap();
        assert_eq!(value["clients"][0]["error"], "boom");
        assert_eq!(value["clients"][1]["client"], 2);
        assert_eq!(value["clients"][1]["value"]["truncated"], true);
    }

    #[test]
    fn arguments_outside_their_range_are_refused() {
        assert_eq!(number_argument(&json!({}), "players", 8), Ok(None));
        assert_eq!(
            number_argument(&json!({"players": 2}), "players", 8),
            Ok(Some(2))
        );
        assert!(number_argument(&json!({"players": 9}), "players", 8).is_err());
        assert!(number_argument(&json!({"players": "2"}), "players", 8).is_err());
    }

    /// Opens two games of one player and ends one of them, with the variables of
    /// `map_test::tests::a_map_plays_in_the_installed_engine`.
    #[test]
    #[ignore = "needs the installed engine, StarCraft and a map"]
    fn two_open_games_do_not_affect_each_other() {
        let path = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
        let roaming = tempfile::tempdir().unwrap();
        let dirs = crate::config::DataDirs::from_bases(
            roaming.path(),
            &path("EUD_MAPTEST_LOCAL_BASE").unwrap(),
        );
        let map = path("EUD_MAPTEST_MAP").unwrap();
        let slots = launch::human_slots(&map, path("EUD_MAPTEST_SOURCE").as_deref());
        let options = GameOptions {
            starcraft: crate::map_context::resolve_starcraft_path(&dirs).unwrap(),
            humans: launch::first_humans(&slots, 1),
            force_lan: false,
            slots,
            window: false,
            map,
        };
        let limit = Duration::from_secs(20);
        crate::game::block_on(async {
            let runtime = crate::map_test::installed(&dirs).unwrap();
            let games = OpenGames::default();
            let (first, second) = tokio::join!(
                GameGroup::start(&runtime, &options),
                GameGroup::start(&runtime, &options)
            );
            let (first, second) = (Arc::new(first.unwrap()), Arc::new(second.unwrap()));
            games.add(Arc::clone(&first), None);
            games.add(Arc::clone(&second), None);
            let tick = |evaluated: Vec<Evaluated>| match &evaluated[0].result {
                ScriptResult::Value(tick) => tick.as_u64().unwrap(),
                other => panic!("{other:?}"),
            };
            let advance =
                |ticks: u32| format!("await control.advance({ticks}); return control.getTick();");
            let (short, long) = (advance(20), advance(50));
            let (left, right) = tokio::join!(
                evaluate(&first, None, &short, limit),
                evaluate(&second, None, &long, limit)
            );
            assert_eq!((tick(left), tick(right)), (20, 50));

            let listed = describe(&second, "agent").await;
            assert_eq!(listed["game"], second.id());
            assert_eq!(listed["openedBy"], "agent");
            assert_eq!(listed["state"], "held");
            assert_eq!(listed["tick"], 50);

            first.close().await;
            assert_eq!(names(&games.list()), second.id());
            assert_eq!(tick(evaluate(&second, None, &short, limit).await), 70);
            second.close().await;
            assert!(games.list().is_empty());
        });
    }

    /// Lists, holds, resumes and closes the running game of a play window, with the variables of
    /// `map_test::tests::a_map_plays_in_the_installed_engine`.
    #[test]
    #[ignore = "needs the installed engine, StarCraft and a map"]
    fn a_running_game_is_listed_held_resumed_and_closed() {
        let path = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
        let roaming = tempfile::tempdir().unwrap();
        let dirs = crate::config::DataDirs::from_bases(
            roaming.path(),
            &path("EUD_MAPTEST_LOCAL_BASE").unwrap(),
        );
        let map = path("EUD_MAPTEST_MAP").unwrap();
        crate::game::block_on(async {
            let slot = crate::game::play::PlaySlot::default();
            slot.open_for_tests(&dirs, &map, path("EUD_MAPTEST_SOURCE").as_deref())
                .await;
            let opened = slot.game().unwrap();
            let game = find_game(vec![Arc::clone(&opened)], Some(opened.id())).unwrap();
            let listed = describe(&game, "user").await;
            assert_eq!(listed["state"], "running");
            assert_eq!(listed["openedBy"], "user");

            let code = "await control.hold(); const tick = control.getTick(); \
                        await control.advance(10); const moved = control.getTick() - tick; \
                        await control.resume(); return moved;";
            let evaluated = evaluate(&game, None, code, Duration::from_secs(20)).await;
            let result = &evaluated[0].result;
            assert!(matches!(result, ScriptResult::Value(moved) if *moved == json!(10)));
            assert_eq!(describe(&game, "user").await["state"], "running");

            game.close().await;
            assert!(slot.game().is_none());
        });
    }

    /// Keeps a game of two players open between evaluations, with the variables of
    /// `map_test::tests::a_map_plays_in_the_installed_engine`. The map needs two human slots.
    #[test]
    #[ignore = "needs the installed engine, StarCraft and a map"]
    fn a_game_stays_open_between_evaluations() {
        let path = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
        let roaming = tempfile::tempdir().unwrap();
        let dirs = crate::config::DataDirs::from_bases(
            roaming.path(),
            &path("EUD_MAPTEST_LOCAL_BASE").unwrap(),
        );
        let map = path("EUD_MAPTEST_MAP").unwrap();
        let slots = launch::human_slots(&map, path("EUD_MAPTEST_SOURCE").as_deref());
        let options = GameOptions {
            starcraft: crate::map_context::resolve_starcraft_path(&dirs).unwrap(),
            humans: launch::first_humans(&slots, 2),
            force_lan: false,
            slots,
            window: false,
            map,
        };
        let limit = Duration::from_secs(20);
        crate::game::block_on(async {
            let runtime = crate::map_test::installed(&dirs).unwrap();
            let group = GameGroup::start(&runtime, &options).await.unwrap();
            let values = |evaluated: &[Evaluated]| -> Vec<Value> {
                evaluated
                    .iter()
                    .map(|client| match &client.result {
                        ScriptResult::Value(value) => value.clone(),
                        other => panic!("{other:?}"),
                    })
                    .collect()
            };
            let ticks = "return [control.getTick(), control.getSharedStateHash()];";

            evaluate(&group, None, "await control.advance(20);", limit).await;
            let both = values(&evaluate(&group, None, ticks, limit).await);
            assert_eq!(both[0][0], 20);
            assert_eq!(both[0], both[1]);
            let gallery = crate::game::gallery::Gallery::new(roaming.path(), "lan");
            gallery.attach(&group);
            let session = SessionToolRuntime::for_tests();
            let group = Arc::new(group);
            session.begin_request("first", "test-project").unwrap();
            session.games.add(group.clone(), None);
            session.hold_games().await;
            session.begin_request("second", "test-project").unwrap();
            assert_eq!(session.games.list()[0].id(), group.id());
            assert_eq!(values(&evaluate(&group, None, ticks, limit).await), both);
            let checkpoint =
                "globalThis.branch = await control.saveState(); await control.advance(5);";
            values(&evaluate(&group, None, checkpoint, limit).await);
            let restore = "await control.loadState(globalThis.branch);";
            values(&evaluate(&group, None, restore, limit).await);
            assert_eq!(values(&evaluate(&group, None, ticks, limit).await), both);
            let shots = gallery.since(None);
            assert!(shots
                .iter()
                .any(|s| s["player"] == 1 && s["tick"] == 20 && s["png"].is_string()));
            assert!(shots
                .iter()
                .any(|s| s["player"] == 2 && s["tick"] == 20 && s["png"].is_string()));
            let failed = evaluate(&group, None, "expect(1).toBe(2);", limit).await;
            assert_eq!(failed[0].checks[0]["passed"], false);
            let last = gallery.since(None);
            let next = gallery.since(last.last().unwrap()["id"].as_str());
            assert!(gallery
                .since(next.last().unwrap()["id"].as_str())
                .iter()
                .any(|s| s["name"] == "__live_failed"));

            // A look into one client does not move the game.
            let name = "return game.players.getLocal().getName();";
            assert_eq!(
                values(&evaluate(&group, Some(1), name, limit).await),
                [json!("tester2")]
            );
            assert_eq!(
                values(&evaluate(&group, None, ticks, limit).await)[0][0],
                20
            );

            // The other client plays along and ends at the same tick.
            evaluate(
                &group,
                Some(1),
                "await control.press('KeyQ'); await control.advance(50);",
                limit,
            )
            .await;
            let both = values(&evaluate(&group, None, ticks, limit).await);
            assert!(both[0][0].as_u64().unwrap() >= 72);
            assert_eq!(both[0], both[1]);

            // Code that is stopped leaves the game usable.
            let short = Duration::from_secs(2);
            let stopped = evaluate(
                &group,
                Some(0),
                "while (true) { await control.advance(1); }",
                short,
            )
            .await;
            assert!(matches!(stopped[0].result, ScriptResult::TimedOut));
            let both = values(&evaluate(&group, None, ticks, limit).await);
            assert_eq!(both[0], both[1]);

            group.clients()[1].quit().await;
            let left = evaluate(
                &group,
                None,
                "await control.advance(100); return control.getTick();",
                limit,
            )
            .await;
            assert_eq!(left.len(), 1);
            assert!(values(&left)[0].as_u64() > both[0][0].as_u64());
            group.close().await;
        });
    }
}
