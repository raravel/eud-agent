//! One game client: its process, its control connection and what it reported.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use super::control::{Control, ControlError};
use crate::bootstrap::process_tree::{spawn_process_tree, ProcessTree};

/// What the runtime prints before the address of the control port.
const ADDRESS_PREFIX: &str = "SC4J control: ";
/// What the log prints before the reason of a failed run.
const FAILURE_PREFIX: &str = "RUNTIME FAILURE: ";
/// What follows the prefix when the error is none that the runtime expects.
const UNEXPECTED_ERROR: &str = "unexpected error";
/// The errors of a computer without OpenGL 3.3, which the engine needs.
const NO_GRAPHICS: [&str; 2] = ["GLFW initialization failed.", "Window creation failed."];
/// The refusal of a StarCraft build that the mod does not know.
const UNSUPPORTED_BUILD: &str = "is not supported; the SC:R mod runs with build";
/// The longest time a client gets to end after `Game.quit`.
const QUIT_LIMIT: Duration = Duration::from_secs(10);
/// The `control` object of one run of script code. The client can cancel a single operation but not
/// the code that requested it, so a loop would go on with its next operation. After `stopScript()`
/// every operation of this object waits forever.
const SCRIPT_CONTROL: &str = "((run, own) => { \
    for (const name of Reflect.ownKeys(control)) { \
        const value = control[name]; \
        own[name] = typeof value !== 'function' ? value \
            : (...values) => { \
                if (run.stopped) return new Promise(() => {}); \
                const result = value.apply(control, values); \
                globalThis.recordInput?.(name, values, result); \
                return result; \
            }; \
    } \
    globalThis.stopScript = () => { run.stopped = true; }; \
    return Object.freeze(own); })({}, {})";
/// The output lines kept for an error message.
const OUTPUT_LINES: usize = 60;
/// The console lines and the screenshots kept between two reads.
const CONSOLE_LINES: usize = 300;
const SCREENSHOTS: usize = 16;
const LIVE_CONTROL: &str = include_str!("live_control.js");
/// The start of the console message of an input that `recordInput` of `map_test/debug.js` records.
const INPUT_PREFIX: &str = "map-debug-input ";

/// Why a client or a game could not start. It says nothing about the map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFailure {
    /// `no_graphics`, `starcraft_version`, `memory` or `runner_error`.
    pub reason: &'static str,
    pub message: String,
}

impl StartFailure {
    pub fn other(message: impl Into<String>) -> Self {
        Self {
            reason: "runner_error",
            message: message.into(),
        }
    }

    /// The failure of a client that ended with `code` after it logged `output`.
    fn of_exit(code: u32, output: &[String]) -> Self {
        let failure = output
            .iter()
            .enumerate()
            .find_map(|(index, line)| Some((index, line.split_once(FAILURE_PREFIX)?.1)));
        let message = match failure {
            // The exception is in the lines after it.
            Some((index, UNEXPECTED_ERROR)) => output[index + 1..]
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n"),
            Some((_, message)) => message.to_string(),
            None => {
                let tail = output.len().saturating_sub(8);
                format!("종료 코드 {code}: {}", output[tail..].join("\n"))
            }
        };
        let reason = if failure.is_some() && NO_GRAPHICS.iter().any(|text| message.contains(text)) {
            "no_graphics"
        } else if failure.is_some() && message.contains(UNSUPPORTED_BUILD) {
            "starcraft_version"
        } else {
            "runner_error"
        };
        Self { reason, message }
    }
}

/// The result of `Game.advance`.
#[derive(Debug, Clone, PartialEq)]
pub struct Advance {
    pub tick: u64,
    /// `ticks`, `ended`, `timeLimit`, `blocked` or another reason of the control protocol.
    pub stopped_by: String,
}

/// A line of the script console.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsoleLine {
    pub level: String,
    pub message: String,
}

/// A picture that script code took with `control.screenshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screenshot {
    pub name: String,
    pub tick: u64,
    pub width: u64,
    pub height: u64,
    pub png: Vec<u8>,
}

/// The value of script code, or its error.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptResult {
    Value(Value),
    Error(String),
    /// The code did not return within its time and was stopped.
    TimedOut,
    /// The client ended or a tick did not end.
    Gone,
}

/// What the game of a client reported since its start.
#[derive(Debug, Clone, Default)]
pub struct GameEvents {
    /// The parameters of `Game.ended`.
    pub ended: Option<Value>,
    pub desynced: Vec<Value>,
    pub departed: Vec<Value>,
}

#[derive(Default)]
struct Reported {
    game: GameEvents,
    console: VecDeque<ConsoleLine>,
    omitted_lines: usize,
    screenshots: Vec<Screenshot>,
    gallery: Option<(super::gallery::Gallery, usize)>,
    automatic_shots: usize,
    inputs: Vec<Value>,
}

struct Shared {
    reported: Mutex<Reported>,
    output: Mutex<VecDeque<String>>,
    /// The parameters of `Game.stopIgnored`: a tick runs on and the client answers nothing.
    stuck: watch::Sender<Option<Value>>,
}

/// A running game client. Dropping it ends its process.
pub struct GameClient {
    /// The folder of this run: logs, storage and temporary files.
    pub folder: PathBuf,
    process: ProcessTree,
    control: Control,
    shared: Arc<Shared>,
}

impl GameClient {
    /// Starts a client and connects to it. The game may still be loading.
    pub(super) async fn start(command: Command, folder: PathBuf) -> Result<Self, StartFailure> {
        let shared = Arc::new(Shared {
            reported: Mutex::default(),
            output: Mutex::default(),
            stuck: watch::channel(None).0,
        });
        let (address_sender, mut address) = watch::channel(None::<String>);
        let sink = Arc::clone(&shared);
        let process = spawn_process_tree(command, move |line| {
            if let Some(address) = line.strip_prefix(ADDRESS_PREFIX) {
                address_sender.send_replace(Some(address.to_string()));
            }
            let mut output = sink.output.lock();
            if output.len() == OUTPUT_LINES {
                output.pop_front();
            }
            output.push_back(line.to_string());
        })
        .map_err(StartFailure::other)?;
        let address = tokio::select! {
            address = address.wait_for(Option::is_some) => match address {
                Ok(address) => address.clone(),
                Err(_) => None,
            },
            _ = process.wait() => None,
        };
        let Some(address) = address else {
            return Err(Self::start_failure(&process, &shared).await);
        };
        let control = match connect(&address, &shared).await {
            Ok(control) => control,
            Err(error) => return Err(StartFailure::other(error)),
        };
        Ok(Self {
            folder,
            process,
            control,
            shared,
        })
    }

    async fn start_failure(process: &ProcessTree, shared: &Shared) -> StartFailure {
        let code = process.wait().await;
        // The last lines can still be in the pipe.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let output: Vec<String> = shared.output.lock().iter().cloned().collect();
        StartFailure::of_exit(code, &output)
    }

    /// Why the client ended by itself, or `None` while it runs or after a normal end.
    pub async fn exit_failure(&self) -> Option<StartFailure> {
        match self.process.exit_code() {
            None | Some(0) => None,
            Some(_) => Some(Self::start_failure(&self.process, &self.shared).await),
        }
    }

    /// Whether the client still runs and answers.
    pub fn is_alive(&self) -> bool {
        self.process.exit_code().is_none()
            && self.shared.stuck.borrow().is_none()
            && !self.control.is_closed()
    }

    /// The parameters of `Game.stopIgnored` if a tick never ended.
    pub fn stuck(&self) -> Option<Value> {
        self.shared.stuck.borrow().clone()
    }

    pub fn events(&self) -> GameEvents {
        self.shared.reported.lock().game.clone()
    }

    /// The console lines since the last call, and how many older ones were dropped.
    pub fn take_console(&self) -> (Vec<ConsoleLine>, usize) {
        let mut reported = self.shared.reported.lock();
        (
            std::mem::take(&mut reported.console).into(),
            std::mem::take(&mut reported.omitted_lines),
        )
    }

    /// The screenshots that script code took since the last call.
    pub fn take_screenshots(&self) -> Vec<Screenshot> {
        std::mem::take(&mut self.shared.reported.lock().screenshots)
    }

    pub fn set_gallery(&self, gallery: super::gallery::Gallery, player: usize) {
        self.shared.reported.lock().gallery = Some((gallery, player));
    }

    /// The inputs that the script code of a debug run recorded.
    pub fn take_inputs(&self) -> Vec<Value> {
        std::mem::take(&mut self.shared.reported.lock().inputs)
    }

    /// Sends a request and waits for its response, or until the client is gone.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, ControlError> {
        let response = self.control.call(method, params);
        let mut stuck = self.shared.stuck.subscribe();
        tokio::select! {
            response = response => response,
            _ = stuck.wait_for(Option::is_some) => Err(ControlError::Closed),
        }
    }

    /// `Game.getState`.
    pub async fn state(&self) -> Result<Value, ControlError> {
        let state = self.call("Game.getState", json!({})).await?;
        self.note_end(&state);
        Ok(state)
    }

    /// Keeps the end that a response names: a game can end before its events are enabled.
    fn note_end(&self, response: &Value) {
        if let Some(end) = response.get("end").filter(|end| end.is_object()) {
            self.shared
                .reported
                .lock()
                .game
                .ended
                .get_or_insert_with(|| end.clone());
        }
    }

    /// Advances the held game. `tick_limit` ends a tick that runs longer.
    pub async fn advance(
        &self,
        ticks: u32,
        time_limit: Duration,
        tick_limit: Duration,
    ) -> Result<Advance, ControlError> {
        let result = self
            .call(
                "Game.advance",
                json!({
                    "ticks": ticks,
                    "timeLimit": time_limit.as_millis().max(1) as u64,
                    "tickTimeLimit": tick_limit.as_millis().max(1) as u64,
                }),
            )
            .await?;
        self.note_end(&result);
        Ok(Advance {
            tick: result["tick"].as_u64().unwrap_or_default(),
            stopped_by: result["stoppedBy"].as_str().unwrap_or_default().to_string(),
        })
    }

    /// Runs the body of an async function in the script machine and returns its value as JSON. Code
    /// that runs longer than `limit` is stopped and the game is held.
    pub async fn run_script(&self, code: &str, limit: Duration) -> ScriptResult {
        self.shared.reported.lock().automatic_shots = 0;
        let live = self.shared.reported.lock().gallery.is_some();
        let expression = if live {
            let wrapper = LIVE_CONTROL.trim().replace('\n', " ");
            format!("({wrapper})({SCRIPT_CONTROL}, async (control) => {{{code}\n}})")
        } else {
            format!("(async (control) => {{{code}\n}})({SCRIPT_CONTROL})")
        };
        let evaluation = self.call(
            "Runtime.evaluate",
            json!({
                // The code starts on line 1, so errors and `expect` results have its line numbers.
                "expression": expression,
                "awaitPromise": true,
                "returnByValue": true,
            }),
        );
        let Ok(response) = tokio::time::timeout(limit, evaluation).await else {
            self.stop_script().await;
            return ScriptResult::TimedOut;
        };
        match response {
            Ok(result) => match result.get("exceptionDetails") {
                Some(details) => ScriptResult::Error(own_frames(&exception_text(details))),
                None => ScriptResult::Value(
                    result
                        .pointer("/result/value")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
            },
            Err(ControlError::Refused { message, .. }) => ScriptResult::Error(message),
            Err(ControlError::Closed) => ScriptResult::Gone,
        }
    }

    /// The value of a script expression that does not advance the game, or `None`.
    pub async fn read(&self, expression: &str) -> Option<Value> {
        let read = self.call(
            "Runtime.evaluate",
            json!({"expression": expression, "returnByValue": true}),
        );
        let result = tokio::time::timeout(Duration::from_secs(10), read)
            .await
            .ok()?
            .ok()?;
        if result.get("exceptionDetails").is_some() {
            return None;
        }
        result.pointer("/result/value").cloned()
    }

    /// Stops the script code that still runs and holds the game.
    pub async fn stop_script(&self) {
        self.read("globalThis.stopScript?.()").await;
        let _ = self.call("Game.hold", json!({})).await;
    }

    pub async fn take_checks(&self) -> Option<Value> {
        let checks = self.read("expect.takeResults()").await;
        let failed = checks
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.iter().any(|row| row["passed"] == false));
        if failed && self.shared.reported.lock().gallery.is_some() && self.is_alive() {
            let capture = self.call(
                "Runtime.evaluate",
                json!({
                    "expression":"control.screenshot('__live_failed')",
                    "awaitPromise":true, "returnByValue":true
                }),
            );
            let _ = tokio::time::timeout(Duration::from_secs(2), capture).await;
        }
        checks
    }

    /// Ends the client, by force if it does not end by itself.
    pub async fn quit(&self) {
        if self.is_alive() {
            let quit = self.control.call("Game.quit", json!({}));
            let _ = tokio::time::timeout(QUIT_LIMIT, async {
                let _ = quit.await;
                self.process.wait().await;
            })
            .await;
        }
        if self.process.exit_code().is_none() {
            self.process.kill();
            self.process.wait().await;
        }
    }

    pub fn terminate(&self) {
        self.process.kill();
    }

    /// Waits until the process of the client ended.
    pub async fn wait_for_exit(&self) {
        self.process.wait().await;
    }
}

async fn connect(address: &str, shared: &Arc<Shared>) -> Result<Control, String> {
    let sink = Arc::clone(shared);
    let control =
        Control::connect(address, move |method, params| sink.observe(method, params)).await?;
    for domain in ["Game.enable", "Page.enable", "Runtime.enable"] {
        control
            .call(domain, json!({}))
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(control)
}

impl Shared {
    fn observe(&self, method: &str, params: &Value) {
        let mut reported = self.reported.lock();
        match method {
            "Game.ended" => reported.game.ended = Some(params.clone()),
            "Game.desynced" => reported.game.desynced.push(params.clone()),
            "Game.departed" => reported.game.departed.push(params.clone()),
            "Game.stopIgnored" => {
                self.stuck.send_replace(Some(params.clone()));
            }
            "Runtime.consoleAPICalled" => {
                let message = params["args"]
                    .as_array()
                    .map(|arguments| {
                        arguments
                            .iter()
                            .map(argument_text)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                match message.strip_prefix(INPUT_PREFIX) {
                    Some(input) => reported.inputs.extend(serde_json::from_str::<Value>(input)),
                    None => reported.log(params["type"].as_str().unwrap_or("log"), message),
                }
            }
            "Runtime.exceptionThrown" => {
                reported.log("error", exception_text(&params["exceptionDetails"]));
            }
            "Page.screenshotTaken" if reported.screenshots.len() < SCREENSHOTS => {
                let png = base64::engine::general_purpose::STANDARD
                    .decode(params["data"].as_str().unwrap_or_default())
                    .unwrap_or_default();
                let shot = Screenshot {
                    name: params["name"].as_str().unwrap_or_default().to_string(),
                    tick: params["tick"].as_u64().unwrap_or_default(),
                    width: params["width"].as_u64().unwrap_or_default(),
                    height: params["height"].as_u64().unwrap_or_default(),
                    png,
                };
                let sink = reported.gallery.clone();
                let automatic = sink.is_some() && shot.name.starts_with("__live_");
                if automatic {
                    if reported.automatic_shots >= 9 {
                        return;
                    }
                    reported.automatic_shots += 1;
                } else {
                    reported.screenshots.push(shot.clone());
                }
                drop(reported);
                if let Some((gallery, player)) = sink {
                    gallery.push(player, &shot);
                }
            }
            _ => {}
        }
    }
}

impl Reported {
    fn log(&mut self, level: &str, message: String) {
        if self.console.len() == CONSOLE_LINES {
            self.console.pop_front();
            self.omitted_lines += 1;
        }
        self.console.push_back(ConsoleLine {
            level: level.to_string(),
            message,
        });
    }
}

/// A console argument as text.
fn argument_text(argument: &Value) -> String {
    match &argument["value"] {
        Value::String(text) => text.clone(),
        Value::Null => argument["description"]
            .as_str()
            .or_else(|| argument["unserializableValue"].as_str())
            .or_else(|| argument["subtype"].as_str())
            .or_else(|| argument["type"].as_str())
            .unwrap_or_default()
            .to_string(),
        value => value.to_string(),
    }
}

/// An error of script code without the frames of the call around the code.
fn own_frames(error: &str) -> String {
    error
        .split("\n    at <eval>")
        .next()
        .unwrap_or_default()
        .to_string()
}

fn exception_text(details: &Value) -> String {
    details
        .pointer("/exception/description")
        .or_else(|| details.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("unknown script error")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| line.to_string()).collect()
    }

    #[test]
    fn a_failed_start_names_the_reason_of_the_log() {
        let graphics = lines(&[
            "12:00 ERROR RUNTIME FAILURE: unexpected error",
            "java.lang.IllegalStateException: Window creation failed.",
            "  at a.b.C",
        ]);
        assert_eq!(
            StartFailure::of_exit(1, &graphics),
            StartFailure {
                reason: "no_graphics",
                message: "java.lang.IllegalStateException: Window creation failed.\n  at a.b.C"
                    .to_string()
            }
        );
        let build = "RUNTIME FAILURE: StarCraft: Remastered 1.24 in C:\\SC is not supported; the SC:R mod runs with build 1.23.10.13515 only.";
        assert_eq!(
            StartFailure::of_exit(1, &lines(&[build])).reason,
            "starcraft_version"
        );
        let map =
            "RUNTIME FAILURE: The map C:\\StarCraft\\Maps\\build\\opengl.scx is not readable.";
        assert_eq!(
            StartFailure::of_exit(1, &lines(&[map])).reason,
            "runner_error"
        );
        let unknown = StartFailure::of_exit(1, &lines(&["first", "last"]));
        assert_eq!(unknown.reason, "runner_error");
        assert!(unknown.message.ends_with("first\nlast"));
    }

    #[test]
    fn an_error_ends_with_the_frames_of_the_code() {
        let error = "Error: a\n    at <anonymous> (<input>:1:77)\n    at <eval> (<input>:4:314)\n    at next (native)";
        assert_eq!(
            own_frames(error),
            "Error: a\n    at <anonymous> (<input>:1:77)"
        );
    }

    #[test]
    fn events_become_console_lines_and_screenshots() {
        let shared = Shared {
            reported: Mutex::default(),
            output: Mutex::default(),
            stuck: watch::channel(None).0,
        };
        shared.observe(
            "Runtime.consoleAPICalled",
            &json!({"type": "log", "args": [
                {"type": "string", "value": "hp"},
                {"type": "number", "value": 40},
                {"type": "object", "description": "Unit 12"},
                {"type": "undefined"}
            ]}),
        );
        shared.observe(
            "Runtime.exceptionThrown",
            &json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "Error: boom"}}}),
        );
        shared.observe(
            "Page.screenshotTaken",
            &json!({"name": "a", "data": "AQI=", "width": 640, "height": 480, "tick": 9}),
        );
        let reported = shared.reported.lock();
        assert_eq!(reported.console[0].message, "hp 40 Unit 12 undefined");
        assert_eq!(reported.console[1].level, "error");
        assert_eq!(reported.console[1].message, "Error: boom");
        assert_eq!(reported.screenshots[0].png, [1, 2]);
        assert_eq!(reported.screenshots[0].tick, 9);
    }
}
