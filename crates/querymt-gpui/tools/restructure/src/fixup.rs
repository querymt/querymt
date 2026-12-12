//! `move --plan`, the compiler half (design D3, D6): after the text move,
//! loop `cargo check` (host and wasm) and fix every private-access error with
//! rust-analyzer's `fix_visibility` assist over LSP, narrowing the result to
//! `pub(super)` where all users sit below the same parent module. Finish with
//! `cargo clippy --fix` (unused imports only) and `cargo fmt`.

use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use lsp_server::{Message, Notification, Request, RequestId, Response};
use serde_json::{Value, json};

/// Where and how to run cargo.
#[derive(Clone, Debug)]
pub struct Env {
    /// Working directory for cargo (the workspace root, or a fixture dir).
    pub cwd: PathBuf,
    /// The crate directory (holds `src/`).
    pub crate_dir: PathBuf,
    /// Selects the package, e.g. `-p querymt-gpui` or `--manifest-path ..`.
    pub cargo_args: Vec<String>,
}

/// Compiler error codes about visibility.
const PRIVATE_CODES: [&str; 4] = ["E0603", "E0616", "E0624", "E0451"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateError {
    /// Path relative to the crate directory, e.g. `src/store.rs`.
    pub file: String,
    /// One-based line and column (chars) of the primary span start and end.
    pub start: (u32, u32),
    pub end: (u32, u32),
    pub code: String,
    /// Where rustc says the private item is defined (file relative to the
    /// crate directory, one-based line and column): the fallback when
    /// rust-analyzer offers no assist, for example inside a macro call.
    pub definition: Option<(String, (u32, u32))>,
    /// E0451 about a struct-update base (`..Default::default()`) names the
    /// private fields in its message and gives no definition span.
    pub private_fields: Option<PrivateFields>,
}

/// The private fields of a struct, as named by an E0451 message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateFields {
    /// Module path of the struct below the crate root, e.g. `["store", "runtime"]`.
    pub module: Vec<String>,
    pub name: String,
    pub fields: Vec<String>,
}

/// Read "fields `a` and `b` of struct `store::runtime::T` are private".
pub fn parse_private_fields(message: &str) -> Option<PrivateFields> {
    if !message.starts_with("field") || !message.contains(" of struct ") {
        return None;
    }
    let mut quoted: Vec<&str> = message.split('`').skip(1).step_by(2).collect();
    let path = quoted.pop()?;
    let mut segments: Vec<String> = path.split("::").map(str::to_string).collect();
    let name = segments.pop()?;
    if quoted.is_empty() {
        return None;
    }
    Some(PrivateFields { module: segments, name, fields: quoted.into_iter().map(str::to_string).collect() })
}

/// One-based line and character column of the names of `fields` in the
/// record struct `name` of `text`, for those without a visibility.
pub fn field_name_positions(text: &str, name: &str, fields: &[String]) -> Vec<(u32, u32)> {
    use ra_ap_syntax::ast::{self, HasName, HasVisibility};
    use ra_ap_syntax::{AstNode, Edition, SourceFile};
    let file = SourceFile::parse(text, Edition::CURRENT).tree();
    let mut found = Vec::new();
    for s in file.syntax().descendants().filter_map(ast::Struct::cast) {
        if s.name().is_none_or(|n| n.text() != name) {
            continue;
        }
        let Some(ast::FieldList::RecordFieldList(list)) = s.field_list() else { continue };
        for field in list.fields() {
            let Some(fname) = field.name() else { continue };
            if field.visibility().is_some() || !fields.iter().any(|f| fname.text() == f.as_str()) {
                continue;
            }
            let off = usize::from(fname.syntax().text_range().start());
            let line = text[..off].matches('\n').count() as u32 + 1;
            let col = text[text[..off].rfind('\n').map_or(0, |i| i + 1)..off].chars().count() as u32 + 1;
            found.push((line, col));
        }
    }
    found
}

/// The file of module `module` below `src/`: `src/a/b.rs` or `src/a/b/mod.rs`.
fn module_file(crate_dir: &Path, module: &[String]) -> Option<String> {
    let joined = module.join("/");
    [format!("src/{joined}.rs"), format!("src/{joined}/mod.rs")]
        .into_iter()
        .find(|rel| !module.is_empty() && crate_dir.join(rel).is_file())
}

#[derive(Debug, Default)]
pub struct CheckOutcome {
    pub private: Vec<PrivateError>,
    /// Rendered text of every other error.
    pub other: Vec<String>,
}

/// Run `cargo check` for the host (all targets) or for `target`.
pub fn cargo_check(env: &Env, target: Option<&str>) -> Result<CheckOutcome> {
    let mut cmd = Command::new("cargo");
    cmd.arg("check").args(&env.cargo_args).arg("--message-format=json");
    match target {
        Some(t) => cmd.args(["--target", t]),
        None => cmd.arg("--all-targets"),
    };
    cmd.current_dir(&env.cwd).stderr(Stdio::null());
    let out = cmd.output().context("running cargo check")?;
    parse_messages(&String::from_utf8_lossy(&out.stdout), &env.cwd, &env.crate_dir)
}

pub fn parse_messages(stdout: &str, cwd: &Path, crate_dir: &Path) -> Result<CheckOutcome> {
    let mut outcome = CheckOutcome::default();
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["reason"] != "compiler-message" || v["message"]["level"] != "error" {
            continue;
        }
        let msg = &v["message"];
        let code = msg["code"]["code"].as_str().unwrap_or("");
        let primary = msg["spans"].as_array().and_then(|s| s.iter().find(|s| s["is_primary"] == true));
        match primary {
            Some(span) if PRIVATE_CODES.contains(&code) => {
                let abs = cwd.join(span["file_name"].as_str().unwrap_or(""));
                let Ok(rel) = abs.strip_prefix(crate_dir) else {
                    outcome.other.push(msg["rendered"].as_str().unwrap_or("").to_string());
                    continue;
                };
                let n = |k: &str| span[k].as_u64().unwrap_or(1) as u32;
                let err = PrivateError {
                    file: rel.to_string_lossy().replace('\\', "/"),
                    start: (n("line_start"), n("column_start")),
                    end: (n("line_end"), n("column_end")),
                    code: code.to_string(),
                    definition: definition_of(msg, cwd, crate_dir),
                    private_fields: (code == "E0451")
                        .then(|| parse_private_fields(msg["message"].as_str().unwrap_or("")))
                        .flatten(),
                };
                if !outcome.private.contains(&err) {
                    outcome.private.push(err);
                }
            }
            _ => {
                let text = msg["rendered"].as_str().unwrap_or("").to_string();
                if !outcome.other.contains(&text) {
                    outcome.other.push(text);
                }
            }
        }
    }
    Ok(outcome)
}

/// The `private .. defined here` span of a compiler message. of a compiler message.
fn definition_of(msg: &Value, cwd: &Path, crate_dir: &Path) -> Option<(String, (u32, u32))> {
    // rustc marks it as a secondary span: "private method defined here".
    let secondary = msg["spans"]
        .as_array()?
        .iter()
        .find(|s| s["is_primary"] == false && s["label"].as_str().is_some_and(|l| l.contains("defined here")))?;
    let abs = cwd.join(secondary["file_name"].as_str()?);
    let rel = abs.strip_prefix(crate_dir).ok()?;
    let pos = (secondary["line_start"].as_u64()? as u32, secondary["column_start"].as_u64()? as u32);
    Some((rel.to_string_lossy().replace('\\', "/"), pos))
}

/// The module path of a source file, as segments: `src/store/x.rs` ->
/// `["store", "x"]`.
pub fn module_segments(rel: &str) -> Vec<String> {
    let stem = rel.strip_prefix("src/").unwrap_or(rel).trim_end_matches(".rs");
    let stem = stem.strip_suffix("/mod").unwrap_or(stem);
    if stem == "main" || stem == "lib" {
        return Vec::new();
    }
    stem.split('/').map(str::to_string).collect()
}

/// Narrow `pub(crate)` to `pub(super)` when the user of the item lives in the
/// parent module of the item's module (or below it): design D6.
pub fn narrow(new_text: &str, error_file: &str, definition_file: &str) -> String {
    let user = module_segments(error_file);
    let mut parent = module_segments(definition_file);
    if parent.is_empty() {
        return new_text.to_string();
    }
    parent.pop();
    if user.starts_with(&parent) && user != module_segments(definition_file) {
        new_text.replace("pub(crate)", "pub(super)")
    } else {
        new_text.to_string()
    }
}

// ---------------------------------------------------------------- LSP client

pub struct Lsp {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: i32,
    root: PathBuf,
}

fn file_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn uri_path(uri: &str) -> PathBuf {
    PathBuf::from(uri.strip_prefix("file://").unwrap_or(uri))
}

impl Lsp {
    /// Start rust-analyzer on `root` and wait until it is quiescent.
    pub fn start(root: &Path, timeout: Duration) -> Result<Lsp> {
        let mut child = Command::new("rust-analyzer")
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("starting rust-analyzer")?;
        let stdin = child.stdin.take().context("no stdin")?;
        let reader = BufReader::new(child.stdout.take().context("no stdout")?);
        let mut lsp = Lsp { child, stdin, reader, next_id: 1, root: root.to_path_buf() };
        let uri = file_uri(root);
        lsp.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": uri,
                "workspaceFolders": [{"uri": uri, "name": "root"}],
                "capabilities": {
                    "textDocument": {"codeAction": {"codeActionLiteralSupport": {"codeActionKind": {"valueSet": ["quickfix", "refactor", ""]}}}},
                    "workspace": {"workspaceEdit": {"documentChanges": true}, "configuration": true},
                    "window": {"workDoneProgress": true},
                    "experimental": {"serverStatusNotification": true}
                },
                "initializationOptions": {"files": {"watcher": "server"}, "cargo": {"buildScripts": {"enable": true}}}
            }),
            Duration::from_secs(120),
        )?;
        lsp.notify("initialized", json!({}))?;
        lsp.wait_quiescent(timeout)?;
        Ok(lsp)
    }

    fn send(&mut self, msg: Message) -> Result<()> {
        msg.write(&mut self.stdin).context("writing to rust-analyzer")
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(Message::Notification(Notification::new(method.to_string(), params)))
    }

    /// Answer a request the server sent us.
    fn answer(&mut self, req: Request) -> Result<()> {
        let result = match req.method.as_str() {
            "workspace/configuration" => {
                let n = req.params["items"].as_array().map_or(0, Vec::len);
                json!(vec![Value::Null; n])
            }
            _ => Value::Null,
        };
        self.send(Message::Response(Response::new_ok(req.id, result)))
    }

    fn read(&mut self) -> Result<Message> {
        Message::read(&mut self.reader)
            .context("reading from rust-analyzer")?
            .context("rust-analyzer closed the connection")
    }

    fn wait_quiescent(&mut self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.read()? {
                Message::Notification(n) if n.method == "experimental/serverStatus" => {
                    if n.params["quiescent"] == true {
                        return Ok(());
                    }
                }
                Message::Request(r) => self.answer(r)?,
                _ => {}
            }
        }
        bail!("rust-analyzer did not finish loading in {timeout:?}")
    }

    pub fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = RequestId::from(self.next_id);
        self.next_id += 1;
        self.send(Message::Request(Request::new(id.clone(), method.to_string(), params)))?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.read()? {
                Message::Response(r) if r.id == id => {
                    return match r.response_result {
                        Ok(value) => Ok(value),
                        Err(err) => bail!("{method}: {} ({})", err.message, err.code),
                    };
                }
                Message::Request(r) => self.answer(r)?,
                _ => {}
            }
        }
        bail!("{method}: no answer in {timeout:?}")
    }

    /// Code actions at an error span whose title mentions visibility.
    pub fn visibility_fix(&mut self, abs: &Path, text: &str, err: &PrivateError) -> Result<Option<Vec<FileEdit>>> {
        let uri = file_uri(abs);
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "rust", "version": 1, "text": text}}),
        )?;
        let range = json!({
            "start": {"line": err.start.0 - 1, "character": utf16_col(text, err.start)},
            "end": {"line": err.end.0 - 1, "character": utf16_col(text, err.end)},
        });
        let actions = self.request(
            "textDocument/codeAction",
            json!({"textDocument": {"uri": uri}, "range": range, "context": {"diagnostics": []}}),
            Duration::from_secs(120),
        )?;
        let chosen = actions
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["title"].as_str().is_some_and(|t| t.to_lowercase().contains("visibility")));
        if chosen.is_none() {
            let titles: Vec<&str> = actions.as_array().into_iter().flatten().filter_map(|a| a["title"].as_str()).collect();
            eprintln!("no visibility action at {}:{}:{}; offered: {titles:?}", err.file, err.start.0, err.start.1);
        }
        Ok(chosen.map(|a| file_edits(&a["edit"])))
    }

    pub fn shutdown(mut self) {
        let _ = self.request("shutdown", Value::Null, Duration::from_secs(10));
        let _ = self.notify("exit", Value::Null);
        let _ = self.child.wait();
        let _ = &self.root;
    }
}

/// A one-based (line, column in chars) position to an LSP UTF-16 column.
/// Length (in columns) of a visibility already written at `pos` (`pub(super) `,
/// `pub(crate) `, `pub `), so a fix replaces it instead of stacking a second one.
fn written_visibility(text: &str, pos: (u32, u32)) -> u32 {
    let line = text.lines().nth(pos.0 as usize).unwrap_or("");
    let rest: String = line.chars().skip(pos.1 as usize).collect();
    if !rest.starts_with("pub") {
        return 0;
    }
    let after = &rest[3..];
    let len = if after.starts_with('(') {
        match after.find(')') {
            Some(close) => 3 + close + 1,
            None => return 0,
        }
    } else if after.starts_with(' ') {
        3
    } else {
        return 0;
    };
    let trailing = rest[len..].chars().take_while(|c| *c == ' ').count();
    (len + trailing) as u32
}

fn utf16_col(text: &str, pos: (u32, u32)) -> u32 {
    let line = text.lines().nth(pos.0 as usize - 1).unwrap_or("");
    line.chars().take(pos.1 as usize - 1).map(|c| c.len_utf16() as u32).sum()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdit {
    pub path: PathBuf,
    pub start: (u32, u32),
    pub end: (u32, u32),
    pub new_text: String,
}

/// Flatten a `WorkspaceEdit` (`changes` or `documentChanges`).
fn file_edits(edit: &Value) -> Vec<FileEdit> {
    let mut out = Vec::new();
    let mut add = |uri: &str, e: &Value| {
        let pos = |p: &Value| (p["line"].as_u64().unwrap_or(0) as u32, p["character"].as_u64().unwrap_or(0) as u32);
        out.push(FileEdit {
            path: uri_path(uri),
            start: pos(&e["range"]["start"]),
            end: pos(&e["range"]["end"]),
            new_text: e["newText"].as_str().unwrap_or("").to_string(),
        });
    };
    if let Some(changes) = edit["changes"].as_object() {
        for (uri, edits) in changes {
            for e in edits.as_array().into_iter().flatten() {
                add(uri, e);
            }
        }
    }
    for doc in edit["documentChanges"].as_array().into_iter().flatten() {
        let uri = doc["textDocument"]["uri"].as_str().unwrap_or("");
        for e in doc["edits"].as_array().into_iter().flatten() {
            add(uri, e);
        }
    }
    out
}

/// Byte offset of an LSP position (UTF-16 columns).
fn byte_offset(text: &str, pos: (u32, u32)) -> usize {
    let mut offset = 0;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        if i as u32 == pos.0 {
            let mut units = 0;
            for (b, c) in line.char_indices() {
                if units >= pos.1 {
                    return offset + b;
                }
                units += c.len_utf16() as u32;
            }
            return offset + line.trim_end_matches('\n').len();
        }
        offset += line.len();
    }
    text.len()
}

/// Apply edits to `text`, last first; identical edits are applied once.
pub fn apply_edits(text: &str, edits: &[FileEdit]) -> String {
    let mut edits: Vec<&FileEdit> = edits.iter().collect();
    edits.sort_by_key(|e| std::cmp::Reverse((e.start, e.end)));
    edits.dedup_by(|a, b| a.start == b.start && a.end == b.end && a.new_text == b.new_text);
    let mut out = text.to_string();
    for e in edits {
        out.replace_range(byte_offset(text, e.start)..byte_offset(text, e.end), &e.new_text);
    }
    out
}

// ------------------------------------------------------------------- driver

/// Fix all visibility errors of the host and `targets` checks. Returns the
/// number of rounds used. Fails when other errors remain or no progress is made.
pub fn fix_visibility(env: &Env, targets: &[Option<&str>], max_rounds: usize) -> Result<usize> {
    for round in 1..=max_rounds {
        let mut private: Vec<PrivateError> = Vec::new();
        let mut other: Vec<String> = Vec::new();
        for target in targets {
            let outcome = cargo_check(env, *target)?;
            for e in outcome.private {
                if !private.contains(&e) {
                    private.push(e);
                }
            }
            other.extend(outcome.other);
        }
        if private.is_empty() {
            if other.is_empty() {
                return Ok(round - 1);
            }
            bail!("errors that are not about visibility:\n{}", other.join("\n"));
        }
        eprintln!("round {round}: {} private-access errors", private.len());
        let mut lsp = Lsp::start(&env.crate_dir, Duration::from_secs(900))?;
        let mut edits_by_file: Vec<(PathBuf, Vec<FileEdit>)> = Vec::new();
        let mut unfixed: Vec<String> = Vec::new();
        for err in &private {
            let abs = env.crate_dir.join(&err.file);
            let text = std::fs::read_to_string(&abs)?;
            match lsp.visibility_fix(&abs, &text, err)? {
                Some(mut edits) if !edits.is_empty() => {
                    for e in &mut edits {
                        let def_file = e.path.strip_prefix(&env.crate_dir).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                        e.new_text = narrow(&e.new_text, &err.file, &def_file);
                    }
                    for e in edits {
                        match edits_by_file.iter_mut().find(|(p, _)| *p == e.path) {
                            Some((_, v)) => v.push(e),
                            None => edits_by_file.push((e.path.clone(), vec![e])),
                        }
                    }
                }
                _ => match &err.definition {
                    // rust-analyzer has no assist here (a macro argument, say): put
                    // the visibility where rustc says the item is defined.
                    Some((def_file, (line, col))) => {
                        let path = env.crate_dir.join(def_file);
                        let text = std::fs::read_to_string(&path)?;
                        let at = (line - 1, utf16_col(&text, (*line, *col)));
                        let new_text = narrow("pub(crate) ", &err.file, def_file);
                        eprintln!("fallback: {new_text}at {def_file}:{line}:{col}");
                        let end = (at.0, at.1 + written_visibility(&text, at));
                        let edit = FileEdit { path: path.clone(), start: at, end, new_text };
                        match edits_by_file.iter_mut().find(|(p, _)| *p == path) {
                            Some((_, v)) => v.push(edit),
                            None => edits_by_file.push((path, vec![edit])),
                        }
                    }
                    None => {
                        let placed = match &err.private_fields {
                            Some(pf) => match module_file(&env.crate_dir, &pf.module) {
                                Some(def_file) => {
                                    let path = env.crate_dir.join(&def_file);
                                    let text = std::fs::read_to_string(&path)?;
                                    let positions = field_name_positions(&text, &pf.name, &pf.fields);
                                    for (line, col) in &positions {
                                        let at = (line - 1, utf16_col(&text, (*line, *col)));
                                        let new_text = narrow("pub(crate) ", &err.file, &def_file);
                                        eprintln!("fallback: {new_text}at {def_file}:{line}:{col} (field)");
                                        let end = (at.0, at.1 + written_visibility(&text, at));
                                        let edit = FileEdit { path: path.clone(), start: at, end, new_text };
                                        match edits_by_file.iter_mut().find(|(p, _)| *p == path) {
                                            Some((_, v)) => v.push(edit),
                                            None => edits_by_file.push((path.clone(), vec![edit])),
                                        }
                                    }
                                    !positions.is_empty()
                                }
                                None => false,
                            },
                            None => false,
                        };
                        if !placed {
                            unfixed.push(format!("{} {}:{}:{}", err.code, err.file, err.start.0, err.start.1));
                        }
                    }
                },
            }
        }
        lsp.shutdown();
        if edits_by_file.is_empty() {
            bail!("rust-analyzer offered no visibility fix for: {}", unfixed.join(", "));
        }
        for (path, edits) in &edits_by_file {
            let text = std::fs::read_to_string(path)?;
            std::fs::write(path, apply_edits(&text, edits))?;
        }
    }
    bail!("visibility errors remain after {max_rounds} rounds")
}

/// An unused import of the non-test build: file (relative to the crate
/// directory), byte range of the name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnusedImport {
    pub file: String,
    pub start: usize,
    pub end: usize,
}

/// `unused_imports` warnings of the build of `target`: the plain build, or
/// (with `tests`) the test build.
pub fn unused_imports(env: &Env, target: Option<&str>, tests: bool) -> Result<Vec<UnusedImport>> {
    let mut cmd = Command::new("cargo");
    cmd.arg("check").args(&env.cargo_args).arg("--message-format=json");
    if tests {
        cmd.arg("--tests");
    }
    if let Some(t) = target {
        cmd.args(["--target", t]);
    }
    let out = cmd.current_dir(&env.cwd).stderr(Stdio::null()).output().context("running cargo check")?;
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["reason"] != "compiler-message" || v["message"]["code"]["code"] != "unused_imports" {
            continue;
        }
        for span in v["message"]["spans"].as_array().into_iter().flatten() {
            if span["is_primary"] != true {
                continue;
            }
            let abs = env.cwd.join(span["file_name"].as_str().unwrap_or(""));
            let Ok(rel) = abs.strip_prefix(&env.crate_dir) else { continue };
            let item = UnusedImport {
                file: rel.to_string_lossy().replace('\\', "/"),
                start: span["byte_start"].as_u64().unwrap_or(0) as usize,
                end: span["byte_end"].as_u64().unwrap_or(0) as usize,
            };
            if !found.contains(&item) {
                found.push(item);
            }
        }
    }
    Ok(found)
}

/// Tests see the names too: they are indexed for wasm as well, and a name
/// that only native code uses is still one that the tests may use.
const NATIVE_ONLY: &str = "#[cfg(any(test, not(target_family = \"wasm\")))]";

/// Rewrite `use` statements for the unused imports found by the compiler:
/// names in `remove` are deleted; names in `gate` are used by test code only,
/// so they move out of the `use` list into a second, `#[cfg(test)]` statement;
/// names in `native` are used by the native build only (unused on wasm), so
/// they move into a statement gated like the code that uses them.
pub fn rewrite_imports(
    text: &str,
    remove: &[UnusedImport],
    gate: &[UnusedImport],
    native: &[UnusedImport],
) -> Result<String> {
    use ra_ap_syntax::{AstNode, Edition, SourceFile, ast};
    let tree = SourceFile::parse(text, Edition::CURRENT).tree();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for stmt in tree.syntax().descendants().filter_map(ast::Use::cast) {
        let range = stmt.syntax().text_range();
        let (start, end) = (usize::from(range.start()), usize::from(range.end()));
        let inside = |u: &&UnusedImport| start <= u.start && u.end <= end;
        let removed: Vec<&str> = remove.iter().filter(inside).map(|u| &text[u.start..u.end]).collect();
        let gated: Vec<&str> = gate.iter().filter(inside).map(|u| &text[u.start..u.end]).collect();
        let natived: Vec<&str> = native.iter().filter(inside).map(|u| &text[u.start..u.end]).collect();
        if removed.is_empty() && gated.is_empty() && natived.is_empty() {
            continue;
        }
        let stmt_text = &text[start..end];
        let has_attrs = stmt_text.starts_with('#');
        if (!gated.is_empty() || !natived.is_empty()) && has_attrs {
            bail!("`{stmt_text}` already has attributes; gate its test-only imports by hand");
        }
        // The attribute lines (if any) stay with the statement; find where the
        // statement proper starts.
        let proper = stmt_text.find("use ").map_or(0, |i| {
            let before = &stmt_text[..i];
            before.rfind("pub").map_or(i, |p| if before[p..].contains(['\n', ']']) { i } else { p })
        });
        let (attrs, body) = stmt_text.split_at(proper);
        let (Some(open), Some(close)) = (body.find('{'), body.rfind('}')) else {
            // `use a::B;`
            if !removed.is_empty() {
                edits.push((start, line_end(text, end), String::new()));
            } else {
                let gate = if natived.is_empty() { "#[cfg(test)]" } else { NATIVE_ONLY };
                edits.push((start, end, format!("{gate}\n{stmt_text}")));
            }
            continue;
        };
        let head = &body[..=open];
        let items: Vec<&str> = body[open + 1..close].split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        let keep: Vec<&str> = items
            .iter()
            .copied()
            .filter(|i| !removed.contains(i) && !gated.contains(i) && !natived.contains(i))
            .collect();
        let mut out = String::new();
        if !keep.is_empty() {
            out.push_str(&format!("{attrs}{head}{}}};", keep.join(", ")));
        }
        if !gated.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("#[cfg(test)]\n{head}{}}};", gated.join(", ")));
        }
        if !natived.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("{NATIVE_ONLY}\n{head}{}}};", natived.join(", ")));
        }
        if out.is_empty() {
            edits.push((start, line_end(text, end), String::new()));
        } else {
            edits.push((start, end, out));
        }
    }
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut out = text.to_string();
    for (s, e, t) in edits {
        out.replace_range(s..e, &t);
    }
    Ok(out)
}

/// The end of the line that ends at `end`, including its newline.
fn line_end(text: &str, end: usize) -> usize {
    text[end..].find('\n').map_or(text.len(), |i| end + i + 1)
}

/// Remove imports that nothing uses and gate the ones only tests use, until the
/// compiler reports no more unused imports. An import counts as unused only
/// when the plain build (host and wasm) says so; it is removed when the test
/// build says so too (or the statement is `#[cfg(test)]` and the test build
/// says so), and gated otherwise.
pub fn tidy_imports(env: &Env) -> Result<()> {
    for _ in 0..4 {
        let host = unused_imports(env, None, false)?;
        let wasm = unused_imports(env, Some("wasm32-unknown-unknown"), false).ok();
        let mut plain = host.clone();
        let mut native: Vec<UnusedImport> = Vec::new();
        if let Some(wasm) = &wasm {
            plain.retain(|u| wasm.contains(u));
            // Unused on wasm only: used by native code, so import it there only.
            native = wasm.iter().filter(|u| !host.contains(u)).cloned().collect();
            // Unused on the host only, in a statement that wasm does not compile at
            // all: nothing uses it any more.
            for u in host.iter().filter(|u| !wasm.contains(u)) {
                let text = std::fs::read_to_string(env.crate_dir.join(&u.file))?;
                if attributes_above(&text, u.start).iter().any(|a| a.replace(' ', "").contains("not(target_family=\"wasm\")")) {
                    plain.push(u.clone());
                }
            }
        }
        let tests = unused_imports(env, None, true)?;
        let mut remove: Vec<UnusedImport> = plain.iter().filter(|u| tests.contains(u)).cloned().collect();
        let gate: Vec<UnusedImport> = plain.iter().filter(|u| !tests.contains(u)).cloned().collect();
        // Unused in the test build and not compiled in the plain build at all:
        // a `#[cfg(test)]` import that no test needs any more.
        for u in &tests {
            let text = std::fs::read_to_string(env.crate_dir.join(&u.file))?;
            let line_start = text[..u.start].rfind('\n').map_or(0, |i| i + 1);
            let before = text[..line_start].trim_end();
            let gated = before.ends_with("#[cfg(test)]") && !remove.contains(u);
            let in_plain = plain.contains(u);
            if gated && !in_plain {
                remove.push(u.clone());
            }
        }
        if remove.is_empty() && gate.is_empty() && native.is_empty() {
            return Ok(());
        }
        let mut files: Vec<&str> = remove.iter().chain(&gate).chain(&native).map(|u| u.file.as_str()).collect();
        files.sort_unstable();
        files.dedup();
        for file in files {
            let path = env.crate_dir.join(file);
            let text = std::fs::read_to_string(&path)?;
            let r: Vec<UnusedImport> = remove.iter().filter(|u| u.file == file).cloned().collect();
            let g: Vec<UnusedImport> = gate.iter().filter(|u| u.file == file).cloned().collect();
            let n: Vec<UnusedImport> = native.iter().filter(|u| u.file == file).cloned().collect();
            std::fs::write(&path, rewrite_imports(&text, &r, &g, &n)?)?;
        }
    }
    bail!("unused imports remain after four passes")
}

/// The attribute lines directly above the `use` statement that holds `pos`.
fn attributes_above(text: &str, pos: usize) -> Vec<String> {
    let Some(use_at) = text[..pos].rfind("use ") else { return Vec::new() };
    let line_start = text[..use_at].rfind('\n').map_or(0, |i| i + 1);
    let mut attrs = Vec::new();
    let mut end = line_start;
    while end > 0 {
        let prev = text[..end - 1].rfind('\n').map_or(0, |i| i + 1);
        let line = text[prev..end].trim();
        if !line.starts_with("#[") {
            break;
        }
        attrs.push(line.to_string());
        end = prev;
    }
    attrs
}

/// Tidy imports (see [`tidy_imports`]), then `cargo fmt`.
pub fn finish(env: &Env) -> Result<()> {
    tidy_imports(env)?;
    let status = Command::new("cargo")
        .arg("fmt")
        .args(&env.cargo_args)
        .current_dir(&env.cwd)
        .status()
        .context("running cargo fmt")?;
    if !status.success() {
        bail!("cargo fmt failed: {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::written_visibility;

    #[test]
    fn a_written_visibility_is_measured_so_a_fix_replaces_it() {
        let text = "impl A {\n    pub(super) fn f() {}\n    pub fn g() {}\n    fn h() {}\n}\n";
        assert_eq!(written_visibility(text, (1, 4)), "pub(super) ".len() as u32);
        assert_eq!(written_visibility(text, (2, 4)), "pub ".len() as u32);
        assert_eq!(written_visibility(text, (3, 4)), 0);
    }

    use super::*;

    #[test]
    fn modules_of_files() {
        assert_eq!(module_segments("src/store.rs"), ["store"]);
        assert_eq!(module_segments("src/store/requests.rs"), ["store", "requests"]);
        assert_eq!(module_segments("src/ui/mod.rs"), ["ui"]);
        assert!(module_segments("src/main.rs").is_empty());
    }

    #[test]
    fn visibility_is_narrowed_for_users_under_the_same_parent() {
        let new = "pub(crate) count";
        // defined in store::requests; used by store (the parent) or store::hub (a sibling)
        assert_eq!(narrow(new, "src/store.rs", "src/store/requests.rs"), "pub(super) count");
        assert_eq!(narrow(new, "src/store/hub.rs", "src/store/requests.rs"), "pub(super) count");
        // used from elsewhere in the crate: stays pub(crate)
        assert_eq!(narrow(new, "src/ui/start.rs", "src/store/requests.rs"), "pub(crate) count");
        // used inside the defining module itself: no change needed
        assert_eq!(narrow(new, "src/store/requests.rs", "src/store/requests.rs"), "pub(crate) count");
    }

    #[test]
    fn unused_imports_are_removed_or_gated() {
        let text = "use requests::{A, B, C};\nuse other::X;\nuse gone::Y;\npub use more::{P, Q};\nfn f() {}\n";
        let at = |needle: &str| {
            let start = text.find(needle).unwrap();
            UnusedImport { file: "src/a.rs".into(), start, end: start + needle.len() }
        };
        let out = rewrite_imports(text, &[at("Y"), at("P"), at("Q")], &[at("B"), at("X")], &[]).unwrap();
        assert_eq!(
            out,
            "use requests::{A, C};\n#[cfg(test)]\nuse requests::{B};\n#[cfg(test)]\nuse other::X;\nfn f() {}\n"
        );
    }

    #[test]
    fn imports_unused_on_wasm_are_gated_to_native() {
        let text = "pub use prefs::{Prefs, QuickPrefs, PickerLayout};\nuse one::Solo;\nfn f() {}\n";
        let at = |needle: &str| {
            let start = text.find(needle).unwrap();
            UnusedImport { file: "src/a.rs".into(), start, end: start + needle.len() }
        };
        let out = rewrite_imports(text, &[], &[], &[at("QuickPrefs"), at("PickerLayout"), at("Solo")]).unwrap();
        assert_eq!(
            out,
            "pub use prefs::{Prefs};\n#[cfg(any(test, not(target_family = \"wasm\")))]\npub use prefs::{QuickPrefs, PickerLayout};\n#[cfg(any(test, not(target_family = \"wasm\")))]\nuse one::Solo;\nfn f() {}\n"
        );
    }

    #[test]
    fn attributes_above_a_use_are_found() {
        let text = "fn a() {}\n#[cfg(test)]\n#[cfg(not(target_family = \"wasm\"))]\nuse persist::{A, B};\n";
        let pos = text.find('B').unwrap();
        assert_eq!(attributes_above(text, pos), ["#[cfg(not(target_family = \"wasm\"))]", "#[cfg(test)]"]);
        assert!(attributes_above("use a::B;\n", 7).is_empty());
    }

    #[test]
    fn edits_apply_back_to_front() {
        let text = "struct S {\n    count: u32,\n    other: u8,\n}\n";
        let edits = [
            FileEdit { path: "a".into(), start: (1, 4), end: (1, 4), new_text: "pub(super) ".into() },
            FileEdit { path: "a".into(), start: (2, 4), end: (2, 4), new_text: "pub(super) ".into() },
            FileEdit { path: "a".into(), start: (2, 4), end: (2, 4), new_text: "pub(super) ".into() },
        ];
        assert_eq!(
            apply_edits(text, &edits),
            "struct S {\n    pub(super) count: u32,\n    pub(super) other: u8,\n}\n"
        );
    }

    #[test]
    fn private_fields_are_read_from_an_e0451_message() {
        let pf = parse_private_fields(
            "fields `models_read_started` and `models_read_applied` of struct `store::runtime::AgentRuntime` are private",
        )
        .unwrap();
        assert_eq!(pf.module, ["store", "runtime"]);
        assert_eq!(pf.name, "AgentRuntime");
        assert_eq!(pf.fields, ["models_read_started", "models_read_applied"]);
        let one = parse_private_fields("field `a` of struct `T` is private").unwrap();
        assert!(one.module.is_empty() && one.fields == ["a"]);
        assert!(parse_private_fields("function `f` is private").is_none());
    }

    #[test]
    fn field_names_are_located_unless_they_have_a_visibility() {
        let text = "struct Other {\n    a: u8,\n}\n\nstruct T {\n    /// doc\n    a: u8,\n    pub b: u8,\n    é: u8,\n    c: u8,\n}\n";
        let fields = ["a".to_string(), "b".to_string(), "é".to_string(), "c".to_string()];
        // `Other::a` is another struct's; `b` already has a visibility.
        assert_eq!(field_name_positions(text, "T", &fields), vec![(7, 5), (9, 5), (10, 5)]);
    }

    #[test]
    fn private_errors_are_read_from_cargo_json() {
        let line = r#"{"reason":"compiler-message","message":{"level":"error","code":{"code":"E0616"},"rendered":"x","spans":[{"is_primary":true,"file_name":"src/a.rs","line_start":3,"column_start":5,"line_end":3,"column_end":10}]}}"#;
        let other = r#"{"reason":"compiler-message","message":{"level":"error","code":{"code":"E0425"},"rendered":"cannot find","spans":[]}}"#;
        let out = parse_messages(&format!("{line}\n{other}\n"), Path::new("/w"), Path::new("/w")).unwrap();
        assert_eq!(out.private.len(), 1);
        assert_eq!(out.private[0].definition, None);
        assert_eq!(out.private[0].file, "src/a.rs");
        assert_eq!(out.other, ["cannot find"]);
    }
}
