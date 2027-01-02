//! The running epScript statements and the action counts of a map built with `[main] debug`.
//!
//! euddraft writes the trace file `<map>.epmap` beside such a map: the 16-byte header that the map
//! puts in front of its trace stack at the start, and a line `<ID> : <file>|<function>|<line>` for
//! every traced statement. The stack has one DWORD per call depth, the ID of the statement that
//! runs there or 0.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};

use super::client::GameClient;

const STACK_DEPTH: usize = 2048;
const TOP_LINES: usize = 20;
const TOP_FUNCTIONS: usize = 10;

/// The trace file of a debug map.
#[derive(Debug)]
pub struct Trace {
    /// 32 hexadecimal digits.
    header: String,
    locations: HashMap<u32, String>,
}

impl Trace {
    /// Reads a trace file; `None` if it is missing or has no header.
    pub fn read(path: &Path) -> Option<Self> {
        Self::parse(&fs::read_to_string(path).ok()?)
    }

    fn parse(text: &str) -> Option<Self> {
        let mut header = None;
        let mut locations = HashMap::new();
        for line in text.lines().map(str::trim) {
            if let Some(digits) = line.strip_prefix("H1:") {
                header = Some(digits.trim().to_string());
            } else if let Some((id, location)) = line.trim_start_matches("- ").split_once(" : ") {
                if let Ok(id) = u32::from_str_radix(id.trim(), 16) {
                    locations.insert(id, location.to_string());
                }
            }
        }
        let header = header.filter(|digits| {
            digits.len() == 32 && digits.bytes().all(|digit| digit.is_ascii_hexdigit())
        })?;
        Some(Self { header, locations })
    }

    fn locate(&self, id: u64) -> String {
        u32::try_from(id)
            .ok()
            .and_then(|id| self.locations.get(&id).cloned())
            .unwrap_or_else(|| format!("unknown trace id {id:08X}"))
    }

    /// A script expression for the address of the first DWORD of the stack, or -1.
    fn stack_address(&self) -> String {
        format!(
            "(address => address < 0 ? -1 : address + 16)(memory.find(Uint8Array.fromHex(\"{}\"), 0, 0x100000000))",
            self.header
        )
    }

    /// The statements that run in the client, the outermost first. Empty if the stack is empty or
    /// not found.
    pub async fn running(&self, client: &GameClient) -> Vec<String> {
        let read = format!(
            "(address => {{\n\
                const stack = [];\n\
                if (address >= 0) {{\n\
                    const bytes = memory.readBytes(address, {STACK_DEPTH} * 4);\n\
                    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);\n\
                    for (let depth = 0; depth < {STACK_DEPTH}; depth++) {{\n\
                        const id = view.getUint32(depth * 4, true);\n\
                        if (id !== 0) stack.push(id);\n\
                    }}\n\
                }}\n\
                return stack;\n\
            }})({})",
            self.stack_address()
        );
        let stack = client.read(&read).await;
        stack
            .as_ref()
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_u64)
                    .map(|id| self.locate(id))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Starts to count the triggers and actions of the client's game, per statement with a trace file.
pub async fn start_profile(client: &GameClient, trace: Option<&Trace>) {
    let start = match trace {
        Some(trace) => format!(
            "(address => {{ address < 0 ? profile.start() : profile.start(address); return 0; }})({})",
            trace.stack_address()
        ),
        None => "(profile.start(), 0)".to_string(),
    };
    client.read(&start).await;
}

/// The counts since [`start_profile`].
pub async fn read_profile(client: &GameClient, trace: Option<&Trace>) -> Option<Value> {
    let profile = client.read("profile.read()").await?;
    Some(profile_report(&profile, trace))
}

fn profile_report(profile: &Value, trace: Option<&Trace>) -> Value {
    let number = |key: &str| profile[key].as_u64().unwrap_or_default();
    let (ticks, actions) = (number("ticks"), number("actions"));
    let mut report = json!({
        "frames": ticks,
        "totalActions": actions,
        "totalTriggers": number("triggers"),
        "perFrame": {
            "avgActions": actions / ticks.max(1),
            "maxActions": number("maximumActions"),
            "peakFrame": profile["peakTick"],
            "avgTriggers": number("triggers") / ticks.max(1),
            "maxTriggers": number("maximumTriggers"),
        },
    });
    let Some(trace) = trace else {
        report["note"] = json!(
            "Without the trace of a debug build the actions are not attributed to statements."
        );
        return report;
    };
    let mut by_line: HashMap<String, u64> = HashMap::new();
    let mut by_function: HashMap<String, u64> = HashMap::new();
    let mut attributed = 0;
    for statement in profile["statements"].as_array().into_iter().flatten() {
        let count = statement["actions"].as_u64().unwrap_or_default();
        let location = trace.locate(statement["id"].as_u64().unwrap_or_default());
        let function = location
            .rsplit_once('|')
            .map_or(location.as_str(), |(function, _)| function)
            .to_string();
        *by_function.entry(function).or_default() += count;
        *by_line.entry(location).or_default() += count;
        attributed += count;
    }
    report["attributedShare"] = share(attributed, actions);
    report["top"] = top(by_line, TOP_LINES, actions);
    report["topFunctions"] = top(by_function, TOP_FUNCTIONS, actions);
    report["note"] = json!("Counts of a debug build: its trace triggers add actions, so compare statements, not absolute numbers.");
    report
}

/// `part / total`, rounded to three decimals.
fn share(part: u64, total: u64) -> Value {
    json!((part as f64 / total.max(1) as f64 * 1000.0).round() / 1000.0)
}

fn top(counts: HashMap<String, u64>, limit: usize, total: u64) -> Value {
    let mut entries: Vec<(String, u64)> = counts.into_iter().collect();
    entries.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    entries
        .into_iter()
        .take(limit)
        .map(|(location, actions)| json!({"where": location, "actions": actions, "share": share(actions, total)}))
        .collect()
}

/// Adds the running statements of a failed run to its `runtime`.
pub fn add_stack(runtime: &mut Map<String, Value>, stack: &[String]) {
    if let Some(innermost) = stack.last() {
        runtime.insert("where".to_string(), json!(innermost));
        runtime.insert("trace".to_string(), json!(stack));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "H1:a15a0c1b10d2f377b6c3049e8fe8215d\n - 0000001A : main.eps|tick|12\n 2B : main.eps|tick|15\n";

    #[test]
    fn a_trace_file_names_the_statements() {
        let trace = Trace::parse(FILE).unwrap();
        assert_eq!(trace.locate(0x1A), "main.eps|tick|12");
        assert_eq!(trace.locate(0x2B), "main.eps|tick|15");
        assert_eq!(trace.locate(3), "unknown trace id 00000003");
        assert!(Trace::parse("1A : main.eps|tick|12").is_none());
    }

    #[test]
    fn a_profile_adds_the_lines_of_a_function() {
        let trace = Trace::parse(FILE).unwrap();
        let counts = json!({
            "ticks": 10, "triggers": 50, "actions": 200, "maximumTriggers": 9, "maximumActions": 40, "peakTick": 3,
            "statements": [{"id": 0x1A, "actions": 100}, {"id": 0x2B, "actions": 50}]
        });
        let report = profile_report(&counts, Some(&trace));
        assert_eq!(report["perFrame"]["avgActions"], 20);
        assert_eq!(report["attributedShare"], 0.75);
        assert_eq!(
            report["top"][0],
            json!({"where": "main.eps|tick|12", "actions": 100, "share": 0.5})
        );
        assert_eq!(
            report["topFunctions"],
            json!([{"where": "main.eps|tick", "actions": 150, "share": 0.75}])
        );
        assert!(profile_report(&counts, None).get("top").is_none());
    }
}
