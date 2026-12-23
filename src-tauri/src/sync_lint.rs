//! Build-time warning for synchronized actions under a local-player condition.
//!
//! An EUD map runs the same triggers on every machine; a shared action (unit creation)
//! that only one machine executes drops players from the game. `eprintf`/`eprintln`/
//! `eprintAll` and `raise_CCMU` open the error line by attempting a `CreateUnit`
//! (eudplib `string/cpprint.py`), so calling them under `getuserplayerid()` or
//! `IsUserCP()` desyncs the game even though only text seems to change. This scan is
//! lexical and best-effort: it sees `if` blocks, their `else` chains, the rest of a block
//! after a local early `return`/`break`/`continue`, and names bound to `getuserplayerid()`,
//! but never follows a call into another function. It only ever produces warnings.

use crate::native_build::NativeBuildError;
use crate::native_project::NativeProject;
use std::collections::{HashMap, HashSet};

/// Calls that run a synchronized action whatever they print.
const SHARED_CALLS: &[&str] = &[
    "eprintf",
    "eprintln",
    "eprintAll",
    "raise_CCMU",
    "f_eprintf",
    "f_eprintln",
    "f_eprintAll",
    "f_raise_CCMU",
    "CreateUnit",
    "CreateUnitWithProperties",
];

/// Calls that open the error line of the current player.
const CP_CALLS: &[&str] = &["eprintf", "eprintln", "f_eprintf", "f_eprintln"];

/// Identifiers whose presence in a condition makes the branch local to one machine.
const LOCAL_MARKERS: &[&str] = &["getuserplayerid", "IsUserCP"];

/// At most this many warnings per build, so a pattern repeated across a project
/// does not bury the build's own diagnostics.
const MAX_HITS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalSharedCall {
    pub line: u64,
    pub call: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Token<'a> {
    text: &'a str,
    line: u64,
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Identifiers and single punctuation characters, without comments and string literals.
fn tokenize(source: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut line = 1u64;
    let mut chars = source.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        match c {
            '\n' => line += 1,
            c if c.is_whitespace() => {}
            '/' if matches!(chars.peek(), Some((_, '/'))) => {
                while let Some(&(_, next)) = chars.peek() {
                    if next == '\n' {
                        break;
                    }
                    chars.next();
                }
            }
            '/' if matches!(chars.peek(), Some((_, '*'))) => {
                chars.next();
                let mut previous = ' ';
                for (_, next) in chars.by_ref() {
                    if next == '\n' {
                        line += 1;
                    }
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            '"' | '\'' => {
                let quote = c;
                let mut escaped = false;
                for (_, next) in chars.by_ref() {
                    if next == '\n' {
                        line += 1;
                    }
                    if escaped {
                        escaped = false;
                    } else if next == '\\' {
                        escaped = true;
                    } else if next == quote {
                        break;
                    }
                }
            }
            c if is_ident_char(c) => {
                let mut end = start + c.len_utf8();
                while let Some(&(index, next)) = chars.peek() {
                    if !is_ident_char(next) {
                        break;
                    }
                    end = index + next.len_utf8();
                    chars.next();
                }
                tokens.push(Token {
                    text: &source[start..end],
                    line,
                });
            }
            _ => tokens.push(Token {
                text: &source[start..start + c.len_utf8()],
                line,
            }),
        }
    }
    tokens
}

/// Index of the token closing each `(` and `{`; unbalanced openers are absent.
fn matching_pairs(tokens: &[Token<'_>]) -> HashMap<usize, usize> {
    let mut pairs = HashMap::new();
    let mut parens = Vec::new();
    let mut braces = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token.text {
            "(" => parens.push(index),
            ")" => {
                if let Some(open) = parens.pop() {
                    pairs.insert(open, index);
                }
            }
            "{" => braces.push(index),
            "}" => {
                if let Some(open) = braces.pop() {
                    pairs.insert(open, index);
                }
            }
            _ => {}
        }
    }
    pairs
}

struct Frame<'a> {
    local: bool,
    /// The current player was last set from the local player (`setcurpl(getuserplayerid())`).
    local_cp: bool,
    aliases: Vec<&'a str>,
}

struct Scan<'t, 'a> {
    tokens: &'t [Token<'a>],
    pairs: HashMap<usize, usize>,
    /// `{` tokens whose block runs only on one machine.
    local_blocks: HashSet<usize>,
    /// Token ranges of brace-less local statements.
    local_ranges: Vec<(usize, usize)>,
    /// Tokens after which the rest of the enclosing block is local (an early exit).
    exits: HashSet<usize>,
}

impl<'t, 'a> Scan<'t, 'a> {
    fn text(&self, index: usize) -> &'a str {
        self.tokens.get(index).map(|token| token.text).unwrap_or("")
    }

    /// Last token of the statement starting at `start`: a whole block, an `if` chain,
    /// or everything up to the next `;`.
    fn statement_end(&self, start: usize) -> usize {
        if self.text(start) == "{" {
            return self.pairs.get(&start).copied().unwrap_or(start);
        }
        if self.text(start) == "if" && self.text(start + 1) == "(" {
            if let Some(&close) = self.pairs.get(&(start + 1)) {
                let body_end = self.statement_end(close + 1);
                if self.text(body_end + 1) == "else" {
                    return self.statement_end(body_end + 2);
                }
                return body_end;
            }
        }
        (start..self.tokens.len())
            .find(|&index| self.text(index) == ";")
            .unwrap_or(self.tokens.len().saturating_sub(1))
    }

    fn mark_local(&mut self, start: usize) {
        if self.text(start) == "{" {
            self.local_blocks.insert(start);
        } else {
            let end = self.statement_end(start);
            self.local_ranges.push((start, end));
        }
    }

    fn is_early_exit(&self, start: usize, end: usize) -> bool {
        let first = if self.text(start) == "{" {
            start + 1
        } else {
            start
        };
        matches!(self.text(first), "return" | "break" | "continue")
            && (first..=end)
                .filter(|&index| self.text(index) == ";")
                .count()
                == 1
    }
}

fn mentions_local(tokens: &[Token<'_>], frames: &[Frame<'_>]) -> bool {
    tokens.iter().any(|token| {
        LOCAL_MARKERS.contains(&token.text)
            || frames
                .iter()
                .any(|frame| frame.aliases.contains(&token.text))
    })
}

/// Shared actions an epScript source calls inside a local-player branch.
pub(crate) fn scan_source(source: &str) -> Vec<LocalSharedCall> {
    let tokens = tokenize(source);
    let mut scan = Scan {
        pairs: matching_pairs(&tokens),
        tokens: &tokens,
        local_blocks: HashSet::new(),
        local_ranges: Vec::new(),
        exits: HashSet::new(),
    };
    let mut frames = vec![Frame {
        local: false,
        local_cp: false,
        aliases: Vec::new(),
    }];
    let mut hits = Vec::new();
    for index in 0..tokens.len() {
        let text = tokens[index].text;
        match text {
            "{" => {
                let local = frames.last().is_some_and(|frame| frame.local)
                    || scan.local_blocks.contains(&index)
                    || scan
                        .local_ranges
                        .iter()
                        .any(|&(start, end)| start <= index && index <= end);
                let local_cp = frames.last().is_some_and(|frame| frame.local_cp);
                frames.push(Frame {
                    local,
                    local_cp,
                    aliases: Vec::new(),
                });
            }
            "}" => {
                if frames.len() > 1 {
                    frames.pop();
                }
            }
            "const" | "var" => {
                let name = scan.text(index + 1);
                if scan.text(index + 2) == "=" && name.chars().all(is_ident_char) {
                    let end = scan.statement_end(index);
                    if mentions_local(&tokens[index + 2..=end.min(tokens.len() - 1)], &frames) {
                        if let Some(frame) = frames.last_mut() {
                            frame.aliases.push(name);
                        }
                    }
                }
            }
            "setcurpl" if scan.text(index + 1) == "(" => {
                if let Some(&close) = scan.pairs.get(&(index + 1)) {
                    let local_cp = mentions_local(&tokens[index + 2..close], &frames);
                    if let Some(frame) = frames.last_mut() {
                        frame.local_cp = local_cp;
                    }
                }
            }
            "if" if scan.text(index + 1) == "(" => {
                if let Some(&close) = scan.pairs.get(&(index + 1)) {
                    let local = mentions_local(&tokens[index + 2..close], &frames);
                    let body = close + 1;
                    let body_end = scan.statement_end(body);
                    if local {
                        scan.mark_local(body);
                        if scan.is_early_exit(body, body_end) {
                            scan.exits.insert(body_end);
                        }
                        if scan.text(body_end + 1) == "else" {
                            scan.mark_local(body_end + 2);
                        }
                    }
                }
            }
            _ => {}
        }
        if let Some(&call) = SHARED_CALLS.iter().find(|call| **call == text) {
            let called = scan.text(index + 1) == "(";
            let qualified = index > 0 && matches!(tokens[index - 1].text, "." | "function");
            let local = frames.last().is_some_and(|frame| frame.local)
                || scan
                    .local_ranges
                    .iter()
                    .any(|&(start, end)| start <= index && index <= end);
            // A player argument or a current player taken from the local player makes
            // every machine target a different player.
            let arguments = scan
                .pairs
                .get(&(index + 1))
                .map(|&close| &tokens[index + 2..close])
                .unwrap_or(&[]);
            let local_target = mentions_local(arguments, &frames)
                || (frames.last().is_some_and(|frame| frame.local_cp)
                    && (CP_CALLS.contains(&call)
                        || arguments.iter().any(|token| token.text == "CurrentPlayer")));
            if called && !qualified && (local || local_target) {
                hits.push(LocalSharedCall {
                    line: tokens[index].line,
                    call,
                });
            }
        }
        if scan.exits.contains(&index) {
            if let Some(frame) = frames.last_mut() {
                frame.local = true;
            }
        }
    }
    hits
}

/// Warnings for every `.eps` source of the project, at most [`MAX_HITS`].
pub(crate) fn project_warnings(project: &NativeProject) -> Vec<NativeBuildError> {
    let Ok(paths) = project.list_source_files() else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    for path in paths {
        if !path.to_ascii_lowercase().ends_with(".eps") {
            continue;
        }
        let Ok(source) = project.read_source(&path) else {
            continue;
        };
        for hit in scan_source(&source) {
            if warnings.len() == MAX_HITS {
                return warnings;
            }
            warnings.push(NativeBuildError {
                source: "eud-agent".to_string(),
                file: path.clone(),
                line: hit.line,
                message: crate::tr!("build.local_shared_action", call = hit.call),
                raw: String::new(),
                count: 1,
            });
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(source: &str) -> Vec<(u64, &'static str)> {
        scan_source(source)
            .into_iter()
            .map(|hit| (hit.line, hit.call))
            .collect()
    }

    #[test]
    fn eprintf_inside_a_local_branch_is_reported() {
        let source = "function f(p) {\n    if (getuserplayerid() == p) {\n        eprintf(\"hi\");\n    }\n}\n";
        assert_eq!(calls(source), vec![(3, "eprintf")]);
    }

    #[test]
    fn an_alias_of_the_local_player_is_followed() {
        let source = "function f(p) {\n    const me = getuserplayerid();\n    if (me == p) eprintln(\"x\");\n    if (p == 0) CreateUnit(1, 0, 64, p);\n}\n";
        assert_eq!(calls(source), vec![(3, "eprintln")]);
    }

    #[test]
    fn the_rest_of_a_block_after_a_local_early_return_is_local() {
        let source = "function f(p) {\n    raise_CCMU(p);\n    if (getuserplayerid() != p) { return; }\n    raise_CCMU(p);\n}\nfunction g(p) { raise_CCMU(p); }\n";
        assert_eq!(calls(source), vec![(4, "raise_CCMU")]);
    }

    #[test]
    fn else_branches_of_a_local_condition_are_local() {
        let source = "if (IsUserCP()) { x = 1; } else { eprintAll(\"y\"); }\nif (IsUserCP()) { } else if (a) { CreateUnit(1, 0, 64, 0); }\n";
        assert_eq!(calls(source), vec![(1, "eprintAll"), (2, "CreateUnit")]);
    }

    #[test]
    fn shared_paths_comments_strings_and_qualified_calls_are_not_reported() {
        let source = "// if (getuserplayerid() == p) eprintf(\"a\");\nfunction run(p) {\n    raise_CCMU(p);\n    if (getuserplayerid() == p) {\n        printAt(1, \"eprintf(\");\n        m.eprintf(\"b\");\n    }\n    eprintf(\"c\");\n}\n";
        assert!(calls(source).is_empty(), "{:?}", calls(source));
    }

    #[test]
    fn a_current_player_or_argument_from_the_local_player_is_reported() {
        // rpg world/whereview before 2026-09-25: the player who summoned dropped.
        let source = "function view() {
    const me = getuserplayerid();
    const cp0 = getcurpl();
    setcurpl(me);
    eprintf(\"x\");
    setcurpl(cp0);
    eprintf(\"y\");
}
function open(p) { raise_CCMU(getuserplayerid()); raise_CCMU(p); }
";
        assert_eq!(calls(source), vec![(5, "eprintf"), (9, "raise_CCMU")]);
    }

    #[test]
    fn a_local_block_ends_at_its_closing_brace() {
        let source = "function f(p) {\n    if (getuserplayerid() == p) {\n        if (a) { b(); }\n    }\n    CreateUnit(1, 0, 64, p);\n}\n";
        assert!(calls(source).is_empty());
    }
}
