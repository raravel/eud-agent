//! The clients of one game: their start, their common advance and the report of a run.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::future::{join_all, try_join_all};
use serde_json::{json, Map, Value};
use tokio::sync::watch;

use super::client::{Advance, GameClient, GameEvents, StartFailure};
use super::control::ControlError;
use super::launch::{self, GameOptions, Human};
use super::trace::{self, Trace};
use crate::bootstrap::process_tree::ProcessCancellation;
use crate::map_test::RuntimePaths;

/// The longest time from the start of the clients to the game.
const START_LIMIT: Duration = Duration::from_secs(90);
const FOLDER_PREFIX: &str = "eud-agent-maptest-";
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// How often a client that plays along looks whether the others advance.
const FOLLOW_INTERVAL: Duration = Duration::from_millis(5);
/// The highest count that `Game.advance` accepts. The end of the game, the time limit or
/// `Game.hold` ends the advance.
const ALL_TICKS: u32 = i32::MAX as u32;
/// The memory a client needs, and the memory left free for the computer.
const CLIENT_MEMORY: u64 = 1024 * 1024 * 1024;
const FREE_MEMORY: u64 = 512 * 1024 * 1024;

fn next_id() -> String {
    static STARTED: AtomicUsize = AtomicUsize::new(0);
    format!("g{}", STARTED.fetch_add(1, Ordering::Relaxed) + 1)
}

/// The running clients of one game. Dropping it ends them.
pub struct GameGroup {
    id: String,
    clients: Vec<GameClient>,
    humans: Vec<Human>,
    /// Deleted when the group is dropped.
    _folder: RunFolder,
}

/// Deletes the run folders of an app that ended before it could delete them.
pub fn remove_old_folders() {
    let old = Duration::from_secs(24 * 60 * 60);
    for entry in fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let is_old = || {
            let modified = entry.metadata().and_then(|metadata| metadata.modified());
            modified.is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age > old))
        };
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(FOLDER_PREFIX)
            && is_old()
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The folder of a run with the folders of its clients.
struct RunFolder(PathBuf);

impl Drop for RunFolder {
    fn drop(&mut self) {
        let folder = std::mem::take(&mut self.0);
        // Java can hold a file for a moment after its process was ended.
        std::thread::spawn(move || {
            for _ in 0..40 {
                match fs::remove_dir_all(&folder) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    _ => return,
                }
            }
        });
    }
}

/// Runs `work` until it is done or `cancellation` is set.
pub async fn cancellable<T>(
    work: impl std::future::Future<Output = T>,
    cancellation: Option<&ProcessCancellation>,
) -> Option<T> {
    let Some(cancellation) = cancellation else {
        return Some(work.await);
    };
    let cancelled = async {
        while !cancellation.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        result = work => Some(result),
        _ = cancelled => None,
    }
}

impl GameGroup {
    /// Starts the clients of a game and waits until the game is held before its first tick, or
    /// ended because it could not start. If one client fails, the others are ended.
    pub async fn start(
        runtime: &RuntimePaths,
        options: &GameOptions,
    ) -> Result<Self, StartFailure> {
        require_memory(options.humans.len())?;
        let root =
            std::env::temp_dir().join(format!("{FOLDER_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).map_err(|error| StartFailure::other(error.to_string()))?;
        let folder = RunFolder(root);
        let commands =
            launch::commands(runtime, options, &folder.0).map_err(StartFailure::other)?;
        let start = async {
            let clients = try_join_all(commands.into_iter().enumerate().map(|(index, command)| {
                GameClient::start(command, folder.0.join(format!("client{}", index + 1)))
            }))
            .await?;
            try_join_all(clients.iter().map(wait_for_game)).await?;
            Ok(clients)
        };
        let clients = tokio::time::timeout(START_LIMIT, start)
            .await
            .unwrap_or_else(|_| {
                let limit = START_LIMIT.as_secs();
                Err(StartFailure::other(format!(
                    "맵이 {limit}초 안에 열리지 않았습니다."
                )))
            })?;
        Ok(Self {
            id: next_id(),
            clients,
            humans: options.humans.clone(),
            _folder: folder,
        })
    }

    #[cfg(test)]
    pub fn without_clients() -> Self {
        Self {
            id: next_id(),
            clients: Vec::new(),
            humans: Vec::new(),
            _folder: RunFolder(PathBuf::new()),
        }
    }

    /// The identifier of the game, which no other game of this app run has.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether a client still runs.
    pub fn is_open(&self) -> bool {
        self.clients.iter().any(GameClient::is_alive)
    }

    pub fn clients(&self) -> &[GameClient] {
        &self.clients
    }

    pub fn humans(&self) -> &[Human] {
        &self.humans
    }

    /// Advances every client by the same number of ticks. A client whose game ended is read and
    /// then ended, so that the others do not wait for it.
    pub async fn advance(
        &self,
        ticks: u32,
        limits: Limits,
        trace: Option<&Trace>,
    ) -> Vec<ClientEnd> {
        join_all(self.clients.iter().map(|client| async move {
            let advance = client.advance(ticks, limits.time, limits.tick).await;
            self.finish(client, Some(advance), trace).await
        }))
        .await
    }

    /// Reads the end of a run from a client. If its game ended, a client of several is ended too.
    pub async fn finish(
        &self,
        client: &GameClient,
        advance: Option<Result<Advance, ControlError>>,
        trace: Option<&Trace>,
    ) -> ClientEnd {
        let end = ClientEnd::read(client, advance, trace).await;
        if self.clients.len() > 1 && end.events.ended.is_some() {
            client.quit().await;
        }
        end
    }

    /// Lets a client without a running script follow the others until `done`. In a network game the
    /// others wait for the turns of every client, so it advances as soon as one of them does.
    pub async fn play_along(&self, index: usize, mut done: watch::Receiver<bool>, limits: Limits) {
        let client = &self.clients[index];
        let others = || {
            self.clients
                .iter()
                .enumerate()
                .filter(|(other, client)| *other != index && client.is_alive())
                .map(|(_, client)| client)
        };
        loop {
            if *done.borrow() || others().next().is_none() {
                return;
            }
            let states = join_all(others().map(GameClient::state)).await;
            if states
                .iter()
                .flatten()
                .any(|state| state["state"] == "running")
            {
                break;
            }
            tokio::time::sleep(FOLLOW_INTERVAL).await;
        }
        let advance = client.advance(ALL_TICKS, limits.time, limits.tick);
        tokio::pin!(advance);
        tokio::select! {
            result = &mut advance => {
                if result.is_ok_and(|advance| advance.stopped_by == "ended") {
                    client.quit().await;
                }
            }
            _ = done.wait_for(|done| *done) => {
                let _ = client.call("Game.hold", json!({})).await;
                let _ = advance.await;
            }
        }
    }

    /// Holds the clients and advances those that are behind to the highest tick among them.
    pub async fn level(&self, limits: Limits) {
        let states = join_all(self.clients.iter().map(|client| async move {
            client.call("Game.hold", json!({})).await.ok()?;
            let state = client.state().await.ok()?;
            (state["state"] == "held").then(|| state["tick"].as_u64())?
        }))
        .await;
        let Some(newest) = states.iter().flatten().max().copied() else {
            return;
        };
        join_all(
            self.clients
                .iter()
                .zip(&states)
                .filter_map(|(client, tick)| {
                    let behind = newest.checked_sub((*tick)?).filter(|ticks| *ticks > 0)?;
                    Some(client.advance(u32::try_from(behind).ok()?, limits.time, limits.tick))
                }),
        )
        .await;
    }

    /// Copies the state dumps of a desync to `target` and returns the paths of the copies.
    pub fn take_desync_dumps(&self, target: &Path) -> Vec<PathBuf> {
        let mut copies = Vec::new();
        for (index, client) in self.clients.iter().enumerate() {
            let Ok(entries) = fs::read_dir(client.folder.join("storage/desyncs")) else {
                continue;
            };
            for entry in entries.flatten().filter(|entry| entry.path().is_file()) {
                let name = entry.file_name();
                let path = target.join(format!("p{}-{}", index + 1, name.to_string_lossy()));
                if fs::copy(entry.path(), &path).is_ok() {
                    copies.push(path);
                }
            }
        }
        copies
    }

    /// Ends all clients.
    pub async fn close(&self) {
        join_all(self.clients.iter().map(GameClient::quit)).await;
    }
}

/// The time an advance may take, and one of its ticks.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub time: Duration,
    pub tick: Duration,
}

async fn wait_for_game(client: &GameClient) -> Result<(), StartFailure> {
    loop {
        if let Some(failure) = client.exit_failure().await {
            return Err(failure);
        }
        match client.state().await {
            Ok(state) if state["state"] == "loading" => {}
            Ok(_) => return Ok(()),
            Err(ControlError::Closed) => {
                client.wait_for_exit().await;
                return Err(client
                    .exit_failure()
                    .await
                    .unwrap_or_else(|| StartFailure::other("게임이 시작하는 중에 닫혔습니다.")));
            }
            Err(error) => return Err(StartFailure::other(error.to_string())),
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn require_memory(clients: usize) -> Result<(), StartFailure> {
    let needed = CLIENT_MEMORY * clients as u64 + FREE_MEMORY;
    match free_memory() {
        Some(free) if free < needed => Err(StartFailure {
            reason: "memory",
            message: format!(
                "게임 {clients}개에 메모리 {}MB가 필요하지만 {}MB만 남아 있습니다.",
                needed >> 20,
                free >> 20
            ),
        }),
        _ => Ok(()),
    }
}

/// The free physical memory in bytes.
fn free_memory() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.ullAvailPhys)
    }
    #[cfg(not(windows))]
    None
}

/// What a client shows at the end of a run.
#[derive(Debug, Clone, Default)]
pub struct ClientEnd {
    /// The result of the last advance, if the run was one.
    pub advance: Option<Result<Advance, ControlError>>,
    pub tick: u64,
    pub events: GameEvents,
    /// The parameters of `Game.stopIgnored`.
    pub stuck: Option<Value>,
    pub failure: Option<StartFailure>,
    /// The running epScript statements, the outermost first.
    pub stack: Vec<String>,
    /// The message lines on the screen without color codes, `None` if they cannot be read.
    pub screen: Option<Vec<String>>,
    pub units: Option<u64>,
}

impl ClientEnd {
    pub async fn read(
        client: &GameClient,
        advance: Option<Result<Advance, ControlError>>,
        trace: Option<&Trace>,
    ) -> Self {
        let mut end = Self {
            advance,
            events: client.events(),
            stuck: client.stuck(),
            failure: client.exit_failure().await,
            ..Self::default()
        };
        end.tick = match (&end.advance, &end.stuck) {
            (Some(Ok(advance)), _) => advance.tick,
            (_, Some(stuck)) => stuck["tick"].as_u64().unwrap_or_default(),
            _ => 0,
        };
        if !client.is_alive() {
            return end;
        }
        if end.advance.is_none() {
            end.tick = client
                .state()
                .await
                .ok()
                .and_then(|state| state["tick"].as_u64())
                .unwrap_or_default();
        }
        if let Some(trace) = trace.filter(|_| end.has_failed()) {
            end.stack = trace.running(client).await;
        }
        let read = client
            .read("({lines: game.messages.getLines(), units: game.units.count()})")
            .await;
        if let Some(read) = read {
            end.units = read["units"].as_u64();
            end.screen = read["lines"].as_array().map(|lines| {
                lines
                    .iter()
                    .filter_map(Value::as_str)
                    .map(plain_text)
                    .filter(|line| !line.is_empty())
                    .collect()
            });
        }
        end
    }

    fn end_reason(&self) -> Option<&str> {
        self.events.ended.as_ref()?["reason"].as_str()
    }

    /// Whether the client left its game, as `control.quit()` does.
    fn has_left(&self) -> bool {
        self.end_reason() == Some("left")
    }

    fn has_failed(&self) -> bool {
        !self.events.desynced.is_empty()
            || self
                .end_reason()
                .is_some_and(|reason| matches!(reason, "eudFailure" | "error" | "stalled"))
    }

    fn stopped_by(&self, reason: &str) -> bool {
        matches!(&self.advance, Some(Ok(advance)) if advance.stopped_by == reason)
    }
}

/// A text without color codes.
fn plain_text(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// The report of a run: `runtime` with its status, how far it ran and what the players saw.
pub fn report(humans: &[Human], ends: &[ClientEnd], planned: Option<u32>) -> Value {
    let mut runtime = runtime_status(ends);
    for (index, end) in ends.iter().enumerate() {
        if index == 0 {
            trace::add_stack(&mut runtime, &end.stack);
        } else if !end.stack.is_empty() {
            runtime
                .entry("playerTraces")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .expect("an array")
                .push(json!({"player": index + 1, "trace": end.stack}));
        }
    }
    let mut report = json!({
        "runtime": runtime,
        "framesRun": ends.iter().map(|end| end.tick).max().unwrap_or_default(),
        "players": players(humans, ends),
    });
    if let Some(planned) = planned {
        report["framesPlanned"] = json!(planned);
    }
    if let Some(first) = ends.first() {
        if let Some(screen) = &first.screen {
            report["screenText"] = json!(screen);
        }
        if let Some(units) = first.units {
            report["units"] = json!(units);
        }
    }
    let others: Vec<Value> = ends
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(index, end)| {
            Some(json!({"player": index + 1, "screenText": end.screen.as_ref()?}))
        })
        .collect();
    if !others.is_empty() {
        report["playerScreens"] = Value::Array(others);
    }
    report
}

fn players(humans: &[Human], ends: &[ClientEnd]) -> Value {
    humans
        .iter()
        .enumerate()
        .map(|(index, human)| {
            let mut player =
                json!({"index": index + 1, "slot": human.slot + 1, "name": human.name});
            let departure = ends
                .iter()
                .flat_map(|end| &end.events.departed)
                .find(|departure| departure["player"].as_u64() == Some(u64::from(human.slot)));
            if let Some(departure) = departure {
                player["left"] = json!({"frame": departure["tick"], "reason": departure["kind"]});
            }
            player
        })
        .collect()
}

/// The status of a run from the ends of its clients: the first rule that applies to one of them.
fn runtime_status(ends: &[ClientEnd]) -> Map<String, Value> {
    let status = |value: Value| match value {
        Value::Object(status) => status,
        _ => Map::new(),
    };
    let ended = |reasons: &[&str]| {
        ends.iter()
            .find(|end| {
                end.end_reason()
                    .is_some_and(|reason| reasons.contains(&reason))
            })
            .and_then(|end| end.events.ended.as_ref())
    };
    if let Some(end) = ended(&["eudFailure", "error"]) {
        let mut runtime = status(json!({
            "status": "failed", "frame": end["tick"], "error": end["message"],
        }));
        if let Some(address) = end.pointer("/details/address").and_then(Value::as_u64) {
            runtime.insert("address".to_string(), json!(format!("0x{address:08X}")));
        }
        return runtime;
    }
    if let Some(stuck) = ends.iter().find_map(|end| end.stuck.as_ref()) {
        return status(json!({
            "status": "hang", "frame": stuck["tick"], "error": "A tick did not end and could not be stopped.",
        }));
    }
    if let Some(end) = ended(&["stalled"]) {
        let mut runtime = status(json!({
            "status": "hang", "frame": end["tick"], "error": end["message"],
        }));
        if let Some(player) = end.pointer("/details/player").and_then(Value::as_u64) {
            runtime.insert("player".to_string(), json!(player + 1));
        }
        return runtime;
    }
    if let Some(failure) = ends.iter().find_map(|end| end.failure.as_ref()) {
        return status(
            json!({"status": "skipped", "reason": failure.reason, "detail": failure.message}),
        );
    }
    let desyncs: Vec<&Value> = ends.iter().flat_map(|end| &end.events.desynced).collect();
    if let Some(first) = desyncs.iter().min_by_key(|desync| desync["tick"].as_u64()) {
        let mut players: Vec<u64> = desyncs
            .iter()
            .filter_map(|desync| desync["player"].as_u64().map(|player| player + 1))
            .collect();
        players.sort_unstable();
        players.dedup();
        return status(json!({
            "status": "desync", "frame": first["tick"], "players": players, "detail": first["message"],
        }));
    }
    if let Some(end) = ended(&["unsupported"]) {
        return status(json!({
            "status": "unsupported", "frame": end["tick"], "feature": end["message"],
        }));
    }
    if let Some(end) = ended(&["dropped"]) {
        return status(json!({
            "status": "skipped", "reason": "player_left", "frame": end["tick"], "detail": end["message"],
        }));
    }
    if ends.iter().any(|end| matches!(&end.advance, Some(Err(_)))) {
        return status(json!({
            "status": "skipped", "reason": "runner_error", "detail": "게임이 실행 중에 닫혔습니다.",
        }));
    }
    if let Some(end) = ends.iter().find(|end| end.stopped_by("blocked")) {
        return status(json!({"status": "skipped", "reason": "blocked", "frame": end.tick}));
    }
    let farthest = ends.iter().map(|end| end.tick).max().unwrap_or_default();
    if ends.iter().any(|end| end.stopped_by("timeLimit")) {
        if farthest == 0 {
            return status(json!({"status": "skipped", "reason": "not_started"}));
        }
        // The clients of a LAN game are at most a few ticks apart.
        if let Some(behind) = ends
            .iter()
            .find(|end| end.stopped_by("timeLimit") && end.tick + 20 < farthest)
        {
            return status(json!({
                "status": "hang", "frame": behind.tick, "error": "One player's game stopped while the others went on.",
            }));
        }
        return status(json!({"status": "ok", "stoppedBy": "time_limit", "frame": farthest}));
    }
    // A player who left on purpose does not end the game of the others.
    let all_left = ends.iter().all(ClientEnd::has_left);
    let end = ends
        .iter()
        .filter(|end| all_left || !end.has_left())
        .find_map(|end| end.events.ended.as_ref());
    if let Some(end) = end {
        return status(json!({
            "status": "ok", "stoppedBy": "game_ended", "frame": end["tick"],
            "outcome": end.pointer("/details/result").unwrap_or(&end["reason"]),
        }));
    }
    status(json!({"status": "ok"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(stopped_by: &str, tick: u64) -> ClientEnd {
        ClientEnd {
            advance: Some(Ok(Advance {
                tick,
                stopped_by: stopped_by.to_string(),
            })),
            tick,
            ..ClientEnd::default()
        }
    }

    fn ended(reason: &str, tick: u64, details: Value) -> ClientEnd {
        let mut end = end("ended", tick);
        end.events.ended =
            Some(json!({"reason": reason, "message": "m", "tick": tick, "details": details}));
        end
    }

    fn status(ends: &[ClientEnd]) -> Value {
        Value::Object(runtime_status(ends))
    }

    #[test]
    fn a_failure_of_the_map_names_its_tick_and_address() {
        let runtime = status(&[
            end("ticks", 9),
            ended("eudFailure", 9, json!({"address": 0x58A364})),
        ]);
        assert_eq!(
            runtime,
            json!({"status": "failed", "frame": 9, "error": "m", "address": "0x0058A364"})
        );
        let runtime = status(&[ended("stalled", 5, json!({"player": 7}))]);
        assert_eq!(runtime["status"], "hang");
        assert_eq!(runtime["player"], 8);
    }

    #[test]
    fn a_tick_without_an_end_is_a_hang() {
        let stuck = ClientEnd {
            advance: Some(Err(ControlError::Closed)),
            stuck: Some(json!({"tick": 12, "millis": 20000})),
            ..ClientEnd::default()
        };
        assert_eq!(status(&[stuck])["frame"], 12);
    }

    #[test]
    fn a_desync_names_its_players_and_the_first_tick() {
        let mut first = end("ticks", 200);
        first.events.desynced = vec![json!({"tick": 107, "player": 1, "message": "hashes"})];
        let mut second = end("ticks", 200);
        second.events.desynced = vec![json!({"tick": 105, "player": 0, "message": "hashes"})];
        assert_eq!(
            status(&[first, second]),
            json!({"status": "desync", "frame": 105, "players": [1, 2], "detail": "hashes"})
        );
    }

    #[test]
    fn a_run_without_a_result_is_skipped() {
        let mut closed = end("ticks", 0);
        closed.advance = Some(Err(ControlError::Closed));
        assert_eq!(status(&[closed])["reason"], "runner_error");
        assert_eq!(status(&[end("blocked", 5)])["reason"], "blocked");
        assert_eq!(status(&[end("timeLimit", 0)])["reason"], "not_started");
        assert_eq!(
            status(&[ended("dropped", 4, json!({}))])["reason"],
            "player_left"
        );
        assert_eq!(
            status(&[ended("unsupported", 4, json!({}))])["status"],
            "unsupported"
        );
    }

    #[test]
    fn a_complete_or_short_run_is_ok() {
        assert_eq!(status(&[end("ticks", 2400)]), json!({"status": "ok"}));
        assert_eq!(
            status(&[end("timeLimit", 735), end("timeLimit", 737)])["stoppedBy"],
            "time_limit"
        );
        assert_eq!(
            status(&[end("timeLimit", 100), end("timeLimit", 737)])["status"],
            "hang"
        );
        let won = status(&[ended("outcome", 32, json!({"result": "victory"}))]);
        assert_eq!(won["stoppedBy"], "game_ended");
        assert_eq!(won["outcome"], "victory");
    }

    #[test]
    fn a_player_who_left_does_not_end_the_game_of_the_others() {
        let left = ended("left", 60, json!({}));
        assert_eq!(
            status(&[end("ticks", 200), left.clone()]),
            json!({"status": "ok"})
        );
        assert_eq!(status(&[left])["outcome"], "left");
    }

    #[test]
    fn a_report_lists_the_players_and_their_screens() {
        let humans = launch::first_humans(&[0, 2], 2);
        let mut first = end("ticks", 10);
        first.screen = Some(vec!["one".to_string()]);
        first.events.departed = vec![json!({"tick": 8, "player": 2, "kind": "left"})];
        let mut second = end("ticks", 8);
        second.screen = Some(vec!["two".to_string()]);
        let report = report(&humans, &[first, second], Some(10));
        assert_eq!(report["framesRun"], 10);
        assert_eq!(report["screenText"], json!(["one"]));
        assert_eq!(
            report["playerScreens"],
            json!([{"player": 2, "screenText": ["two"]}])
        );
        assert_eq!(
            report["players"][1],
            json!({"index": 2, "slot": 3, "name": "tester2", "left": {"frame": 8, "reason": "left"}})
        );
    }

    #[test]
    fn screen_text_has_no_color_codes() {
        assert_eq!(plain_text("\u{4}Wave \u{6}1 "), "Wave 1");
    }
}
