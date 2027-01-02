//! The play window: the last built map of a project in a visible client, controlled from the app.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::client::GameClient;
use super::group::{GameGroup, Limits};
use super::launch::{self, GameOptions};
use crate::project_registry::{ProjectHandle, ProjectRegistry};

const EVENT: &str = "game-play";
const WATCH_INTERVAL: Duration = Duration::from_secs(1);
/// The time of a step of the control bar.
const STEP_LIMITS: Limits = Limits {
    time: Duration::from_secs(60),
    tick: crate::map_test::FRAME_TIMEOUT,
};

/// The play window of a project.
#[derive(Default)]
pub struct PlaySlot(Mutex<Slot>);

#[derive(Default)]
enum Slot {
    #[default]
    Closed,
    /// The value tells a later start from this one.
    Starting(Arc<()>),
    Open(Arc<PlayWindow>),
}

/// An open play window.
pub struct PlayWindow {
    group: Arc<GameGroup>,
    /// The identifier and the tick of the saved state.
    saved: Mutex<Option<(u64, u64)>>,
}

impl PlayWindow {
    fn client(&self) -> &GameClient {
        &self.group.clients()[0]
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client()
            .call(method, params)
            .await
            .map_err(|error| crate::tr!("game.play_refused", error = error))
    }

    async fn control(&self, action: PlayAction, ticks: Option<u32>) -> Result<(), String> {
        if action == PlayAction::Resume {
            return self.request("Game.resume", json!({})).await.map(|_| ());
        }
        self.request("Game.hold", json!({})).await?;
        match action {
            PlayAction::Advance => {
                self.client()
                    .advance(
                        ticks.unwrap_or(1).max(1),
                        STEP_LIMITS.time,
                        STEP_LIMITS.tick,
                    )
                    .await
                    .map_err(|error| crate::tr!("game.play_refused", error = error))?;
            }
            PlayAction::Save => {
                let state = self.request("Game.saveState", json!({})).await?;
                let saved = state["id"].as_u64().zip(state["tick"].as_u64());
                let freed = std::mem::replace(&mut *self.saved.lock(), saved);
                if let Some((id, _)) = freed {
                    let _ = self.request("Game.freeState", json!({"id": id})).await;
                }
            }
            PlayAction::Load => {
                let saved = *self.saved.lock();
                if let Some((id, _)) = saved {
                    self.request("Game.loadState", json!({"id": id})).await?;
                }
            }
            PlayAction::Hold | PlayAction::Resume | PlayAction::Close => {}
        }
        Ok(())
    }

    async fn view(&self) -> GamePlay {
        let saved = *self.saved.lock();
        let state = self.client().state().await.unwrap_or(Value::Null);
        let (name, end) = match state["state"].as_str() {
            Some("held") => ("held", None),
            Some("running") => ("running", None),
            // The game was left for the main menu, or it ended.
            _ => (
                "ended",
                Some(end_text(self.client().events().ended.as_ref())),
            ),
        };
        GamePlay {
            state: name,
            tick: state["tick"].as_u64().unwrap_or_default(),
            saved_tick: saved.map(|(_, tick)| tick),
            end,
        }
    }
}

fn end_text(end: Option<&Value>) -> String {
    let Some(end) = end else {
        return crate::tr!("game.end_left");
    };
    let message = end["message"].as_str().unwrap_or_default();
    match end["reason"].as_str().unwrap_or_default() {
        "outcome" => match end.pointer("/details/result").and_then(Value::as_str) {
            Some("victory") => crate::tr!("game.end_victory"),
            Some("defeat") => crate::tr!("game.end_defeat"),
            _ => crate::tr!("game.end_draw"),
        },
        "eudFailure" => crate::tr!("game.end_eud", message = message),
        "stalled" => crate::tr!("game.end_stalled"),
        "left" => crate::tr!("game.end_left"),
        _ => crate::tr!("game.end_error", message = message),
    }
}

/// The play window as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GamePlay {
    /// `starting`, `held`, `running` or `ended`.
    state: &'static str,
    tick: u64,
    saved_tick: Option<u64>,
    end: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GamePlayView {
    available: bool,
    game: Option<GamePlay>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlayAction {
    Hold,
    Resume,
    Advance,
    Save,
    Load,
    Close,
}

impl PlaySlot {
    /// The game in the window, while it runs.
    pub fn game(&self) -> Option<Arc<GameGroup>> {
        let window = self.open_window()?;
        window.group.is_open().then(|| Arc::clone(&window.group))
    }

    /// Opens a hidden game in place of one with a window.
    #[cfg(test)]
    pub async fn open_for_tests(
        &self,
        dirs: &crate::config::DataDirs,
        map: &Path,
        source: Option<&Path>,
    ) {
        let (runtime, mut options) = play_options(dirs, map, source).unwrap();
        options.window = false;
        let window = PlayWindow {
            group: Arc::new(GameGroup::start(&runtime, &options).await.unwrap()),
            saved: Mutex::new(None),
        };
        window.control(PlayAction::Resume, None).await.unwrap();
        *self.0.lock() = Slot::Open(Arc::new(window));
    }

    fn open_window(&self) -> Option<Arc<PlayWindow>> {
        match &*self.0.lock() {
            Slot::Open(window) => Some(Arc::clone(window)),
            _ => None,
        }
    }

    /// Ends the game of the play window. A game that is starting ends when it is ready.
    pub fn clear(&self) {
        *self.0.lock() = Slot::Closed;
    }

    fn begin(&self) -> Result<Arc<()>, String> {
        let mut slot = self.0.lock();
        if !matches!(&*slot, Slot::Closed) {
            return Err(crate::tr!("game.play_open_already"));
        }
        let start = Arc::new(());
        *slot = Slot::Starting(Arc::clone(&start));
        Ok(start)
    }

    /// Ends the start `start`: opens `window`, or closes the slot without one. `false` if the slot
    /// was closed meanwhile.
    fn finish(&self, start: &Arc<()>, window: Option<Arc<PlayWindow>>) -> bool {
        let mut slot = self.0.lock();
        if !matches!(&*slot, Slot::Starting(current) if Arc::ptr_eq(current, start)) {
            return false;
        }
        *slot = window.map_or(Slot::Closed, Slot::Open);
        true
    }

    /// Closes the slot if it still holds `window`.
    fn forget(&self, window: &Arc<PlayWindow>) {
        let mut slot = self.0.lock();
        if matches!(&*slot, Slot::Open(current) if Arc::ptr_eq(current, window)) {
            *slot = Slot::Closed;
        }
    }

    async fn view(&self) -> GamePlayView {
        let window = match &*self.0.lock() {
            Slot::Closed => None,
            Slot::Starting(_) => Some(None),
            Slot::Open(window) => Some(Some(Arc::clone(window))),
        };
        GamePlayView {
            available: crate::map_test::available(),
            game: match window {
                None => None,
                Some(None) => Some(GamePlay {
                    state: "starting",
                    tick: 0,
                    saved_tick: None,
                    end: None,
                }),
                Some(Some(window)) => Some(window.view().await),
            },
        }
    }
}

fn emit(app: &tauri::AppHandle, handle: &ProjectHandle, view: &GamePlayView) {
    let payload = crate::project_events::ProjectScoped::new(handle.id(), json!({"view": view}));
    let _ = crate::project_events::emit_project(app, handle.id(), EVENT, payload);
}

/// Tells the panels of every open project whether a map can be played now.
pub async fn announce_availability(app: &tauri::AppHandle) {
    let registry = tauri::Manager::state::<ProjectRegistry>(app)
        .inner()
        .clone();
    for handle in registry.handles() {
        emit(app, &handle, &handle.play().view().await);
    }
}

#[tauri::command]
pub async fn game_play_state(
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, ProjectRegistry>,
) -> Result<GamePlayView, String> {
    let handle = registry.for_window(window.label())?;
    Ok(handle.play().view().await)
}

/// Opens the last built map in a window of its own and lets the game run.
#[tauri::command]
pub async fn game_play_open(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, ProjectRegistry>,
) -> Result<GamePlayView, String> {
    let handle = registry.for_window(window.label())?;
    handle.ensure_open()?;
    let start = handle.play().begin()?;
    emit(&app, &handle, &handle.play().view().await);
    let opened = open(&handle).await;
    let result = match opened {
        Ok(window) => {
            let window = Arc::new(window);
            if handle.play().finish(&start, Some(Arc::clone(&window))) {
                watch(app.clone(), Arc::clone(&handle), window);
            }
            Ok(())
        }
        Err(error) => {
            handle.play().finish(&start, None);
            Err(error)
        }
    };
    let view = handle.play().view().await;
    emit(&app, &handle, &view);
    result.map(|()| view)
}

async fn open(handle: &Arc<ProjectHandle>) -> Result<PlayWindow, String> {
    let project = Arc::clone(handle);
    let (runtime, options) = tauri::async_runtime::spawn_blocking(move || {
        if project.is_building() {
            return Err(crate::tr!("setup.build_already_running"));
        }
        let dirs = project.dirs();
        let project = project.open_project()?;
        play_options(
            dirs,
            &project.output_map_path()?,
            project.source_map_path().ok().as_deref(),
        )
    })
    .await
    .map_err(|error| error.to_string())??;
    let group = GameGroup::start(&runtime, &options)
        .await
        .map_err(|failure| {
            crate::map_test::note_failure(&failure);
            crate::tr!("game.play_failed", error = failure.message)
        })?;
    let window = PlayWindow {
        group: Arc::new(group),
        saved: Mutex::new(None),
    };
    window.control(PlayAction::Resume, None).await?;
    Ok(window)
}

fn play_options(
    dirs: &crate::config::DataDirs,
    map: &Path,
    source: Option<&Path>,
) -> Result<(crate::map_test::RuntimePaths, GameOptions), String> {
    let runtime =
        crate::map_test::installed(dirs).map_err(|_| crate::tr!("game.play_not_installed"))?;
    if !map.is_file() {
        return Err(crate::tr!("game.play_no_map"));
    }
    let slots = launch::human_slots(map, source);
    if slots.is_empty() {
        return Err(crate::tr!("game.play_no_human"));
    }
    Ok((
        runtime,
        GameOptions {
            map: map.to_path_buf(),
            starcraft: crate::map_context::resolve_starcraft_path(dirs)?,
            humans: launch::first_humans(&slots, 1),
            force_lan: false,
            slots,
            window: true,
        },
    ))
}

/// Sends the state of the play window to the panel until its game is closed.
fn watch(app: tauri::AppHandle, handle: Arc<ProjectHandle>, window: Arc<PlayWindow>) {
    tauri::async_runtime::spawn(async move {
        let mut shown = None;
        loop {
            tokio::select! {
                _ = window.client().wait_for_exit() => break,
                _ = tokio::time::sleep(WATCH_INTERVAL) => {}
            }
            let current = handle.play().open_window();
            if !current.is_some_and(|current| Arc::ptr_eq(&current, &window)) {
                return;
            }
            let view = handle.play().view().await;
            if shown.as_ref() != Some(&view) {
                emit(&app, &handle, &view);
                shown = Some(view);
            }
        }
        handle.play().forget(&window);
        emit(&app, &handle, &handle.play().view().await);
    });
}

/// Runs an action of the control bar. Every action but `resume` and `close` holds the game first.
#[tauri::command]
pub async fn game_play_control(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    registry: tauri::State<'_, ProjectRegistry>,
    action: PlayAction,
    ticks: Option<u32>,
) -> Result<GamePlayView, String> {
    let handle = registry.for_window(window.label())?;
    let open = handle.play().open_window();
    if action == PlayAction::Close {
        handle.play().clear();
        if let Some(open) = open {
            tauri::async_runtime::spawn(async move { open.group.close().await });
        }
    } else if let Some(open) = open {
        open.control(action, ticks).await?;
    }
    let view = handle.play().view().await;
    emit(&app, &handle, &view);
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_that_was_closed_does_not_open() {
        let slot = PlaySlot::default();
        let first = slot.begin().unwrap();
        assert!(slot.begin().is_err());
        slot.clear();
        let second = slot.begin().unwrap();
        assert!(!slot.finish(&first, None));
        assert!(slot.finish(&second, None));
        assert!(slot.begin().is_ok());
    }

    /// Uses the control bar on a hidden game, with the variables of
    /// `map_test::tests::a_map_plays_in_the_installed_engine`.
    #[test]
    #[ignore = "needs the installed engine, StarCraft and a map"]
    fn the_control_bar_moves_the_game() {
        let path = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
        let roaming = tempfile::tempdir().unwrap();
        let dirs = crate::config::DataDirs::from_bases(
            roaming.path(),
            &path("EUD_MAPTEST_LOCAL_BASE").unwrap(),
        );
        let map = path("EUD_MAPTEST_MAP").unwrap();
        let (runtime, mut options) =
            play_options(&dirs, &map, path("EUD_MAPTEST_SOURCE").as_deref()).unwrap();
        options.window = false;
        crate::game::block_on(async {
            let window = PlayWindow {
                group: Arc::new(GameGroup::start(&runtime, &options).await.unwrap()),
                saved: Mutex::new(None),
            };
            let act = |action, ticks| {
                let window = &window;
                async move {
                    window.control(action, ticks).await.unwrap();
                    window.view().await
                }
            };
            assert_eq!(act(PlayAction::Resume, None).await.state, "running");
            tokio::time::sleep(Duration::from_secs(1)).await;
            let held = act(PlayAction::Hold, None).await;
            assert!(held.state == "held" && held.tick > 0);
            assert_eq!(act(PlayAction::Advance, Some(1)).await.tick, held.tick + 1);
            let saved = act(PlayAction::Save, None).await;
            assert_eq!(saved.saved_tick, Some(held.tick + 1));
            assert_eq!(
                act(PlayAction::Advance, Some(100)).await.tick,
                held.tick + 101
            );
            assert_eq!(act(PlayAction::Load, None).await.tick, held.tick + 1);
            assert_eq!(act(PlayAction::Resume, None).await.state, "running");
            let stepped = act(PlayAction::Advance, Some(1)).await;
            assert!(stepped.state == "held" && stepped.tick > held.tick);

            window.group.close().await;
            assert_eq!(window.view().await.state, "ended");
        });
    }
}
