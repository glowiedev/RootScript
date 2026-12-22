//! Drives the real `rootscript-language-server` binary over stdio, the way
//! an editor does, against a copy of `examples/memo`.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const TIMEOUT: Duration = Duration::from_secs(20);
const MEMO_ID: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";

struct Client {
    child: Child,
    stdin: ChildStdin,
    incoming: Receiver<Value>,
    /// Messages received while waiting for something else.
    pending: Vec<Value>,
    stderr: Arc<Mutex<String>>,
    next_id: i64,
}

impl Client {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rootscript-language-server"))
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start rootscript-language-server");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut stderr_pipe = child.stderr.take().unwrap();

        let (sender, incoming) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut length = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let line = line.trim_end();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("Content-Length: ") {
                        length = value.parse::<usize>().ok();
                    }
                }
                let mut body = vec![0; length.expect("every message has a Content-Length")];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                let message: Value = serde_json::from_slice(&body).expect("the server writes JSON");
                if sender.send(message).is_err() {
                    return;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = stderr.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr_pipe.read_to_string(&mut text);
            sink.lock().unwrap().push_str(&text);
        });
        Client { child, stdin, incoming, pending: Vec::new(), stderr, next_id: 1 }
    }

    fn send(&mut self, message: Value) {
        let text = message.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{text}", text.len()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn send_raw(&mut self, bytes: &[u8]) {
        self.stdin.write_all(bytes).unwrap();
        self.stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Sends a request and returns its response.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        self.wait_for(&format!("the response to `{method}`"), |message| message["id"] == id && message.get("method").is_none())
    }

    /// Waits for a message matching `wanted`, answering requests from the
    /// server and keeping other messages for later.
    fn wait_for(&mut self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        if let Some(index) = self.pending.iter().position(&wanted) {
            return self.pending.remove(index);
        }
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let message = match self.incoming.recv_timeout(left) {
                Ok(message) => message,
                Err(_) => panic!("timed out waiting for {what}; received {:#?}\nserver stderr:\n{}", self.pending, self.stderr.lock().unwrap()),
            };
            if wanted(&message) {
                return message;
            }
            if message.get("method").is_some() && message.get("id").is_some() {
                // A request from the server, e.g. `client/registerCapability`.
                let id = message["id"].clone();
                self.send(json!({ "jsonrpc": "2.0", "id": id, "result": null }));
            }
            self.pending.push(message);
        }
    }

    fn diagnostics_for(&mut self, uri: &str, version: Option<i64>) -> Vec<Value> {
        let message = self.wait_for(&format!("diagnostics for {uri} (version {version:?})"), |message| {
            message["method"] == "textDocument/publishDiagnostics"
                && message["params"]["uri"] == uri
                && version.is_none_or(|version| message["params"]["version"] == version)
        });
        message["params"]["diagnostics"].as_array().unwrap().clone()
    }

    /// Sends `shutdown` and `exit` and returns the exit code.
    fn shut_down(mut self) -> i32 {
        assert_eq!(self.request("shutdown", Value::Null)["result"], Value::Null);
        self.notify("exit", Value::Null);
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code().unwrap_or(-1);
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("the server did not exit after `exit`");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A copy of `examples/memo` in a fresh temporary directory.
fn memo_project(name: &str) -> PathBuf {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/memo");
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("rootscript-lsp-it-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(root.join("idls")).unwrap();
    for file in ["main.rootscript", "main.root", "idls/memo.json"] {
        std::fs::copy(example.join(file), root.join(file)).unwrap();
    }
    root
}

/// A `file:` URI for a path (the test paths need no escaping beyond spaces).
fn file_uri(path: &Path) -> String {
    let path = path.to_str().unwrap().replace('\\', "/").replace(' ', "%20");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

fn initialize(client: &mut Client, root: &Path) {
    let response = client.request(
        "initialize",
        json!({
            "processId": std::process::id(),
            "rootUri": file_uri(root),
            "capabilities": {
                "workspace": { "didChangeWatchedFiles": { "dynamicRegistration": true } },
                "textDocument": {
                    "completion": { "completionItem": { "snippetSupport": true } },
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "semanticTokens": { "requests": { "full": true }, "tokenTypes": [], "tokenModifiers": [], "formats": ["relative"] }
                }
            }
        }),
    );
    let capabilities = &response["result"]["capabilities"];
    assert_eq!(capabilities["textDocumentSync"]["change"], 1, "{response:#}");
    assert_eq!(capabilities["semanticTokensProvider"]["full"], true);
    assert_eq!(capabilities["definitionProvider"], true);
    client.notify("initialized", json!({}));
    let registration = client.wait_for("the IDL watcher registration", |message| message["method"] == "client/registerCapability");
    assert_eq!(registration["params"]["registrations"][0]["registerOptions"]["watchers"][0]["globPattern"], "**/idls/*.json");
    // `wait_for` only answers requests it skips over; answer this one.
    client.send(json!({ "jsonrpc": "2.0", "id": registration["id"], "result": null }));
}

fn at(uri: &str, line: u32, character: u32) -> Value {
    json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } })
}

/// Decodes semantic tokens into (line, column, length, type index).
fn decode_tokens(data: &[Value]) -> Vec<(u64, u64, u64, u64)> {
    let numbers: Vec<u64> = data.iter().map(|value| value.as_u64().unwrap()).collect();
    let (mut line, mut column) = (0, 0);
    numbers
        .chunks(5)
        .map(|chunk| {
            if chunk[0] > 0 {
                line += chunk[0];
                column = chunk[1];
            } else {
                column += chunk[1];
            }
            (line, column, chunk[2], chunk[3])
        })
        .collect()
}

#[test]
fn memo_example_session() {
    let root = memo_project("session");
    let path = root.join("main.rootscript");
    let uri = file_uri(&path);
    let text = std::fs::read_to_string(&path).unwrap();
    let expected_invoke = std::fs::read_to_string(root.join("main.root")).unwrap().lines().nth(2).unwrap().to_string();

    let mut client = Client::start();
    initialize(&mut client, &root);
    client.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "rootscript", "version": 1, "text": text } }));
    assert_eq!(client.diagnostics_for(&uri, Some(1)), Vec::<Value>::new());

    // Hover on `addMemo` (line 2 is `memo.addMemo("Hello, World")`).
    let hover = client.request("textDocument/hover", at(&uri, 2, 7));
    let contents = hover["result"]["contents"]["value"].as_str().unwrap_or_else(|| panic!("{hover:#}"));
    assert_eq!(hover["result"]["contents"]["kind"], "markdown");
    assert!(contents.contains("memo.addMemo(memo: string, { signers?: [] })"), "{contents}");
    assert!(contents.contains(&format!("```root\n{expected_invoke}\n```")), "{contents}");
    assert_eq!(hover["result"]["range"], json!({ "start": { "line": 2, "character": 5 }, "end": { "line": 2, "character": 12 } }));

    // Hover on the alias and on the program id.
    let hover = client.request("textDocument/hover", at(&uri, 2, 1));
    let contents = hover["result"]["contents"]["value"].as_str().unwrap();
    assert!(contents.starts_with("**memo**: program") && contents.contains(MEMO_ID) && contents.contains("3.0.1") && contents.contains("Codama"), "{contents}");
    let hover = client.request("textDocument/hover", at(&uri, 1, 25));
    assert!(hover["result"]["contents"]["value"].as_str().unwrap().contains("memo.json"), "{hover:#}");

    // Completion right after `memo.` in the existing call.
    let completion = client.request("textDocument/completion", at(&uri, 2, 5));
    let items = completion["result"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{completion:#}");
    assert_eq!(items[0]["label"], "addMemo");
    assert_eq!(items[0]["detail"], "addMemo(memo: string, { signers?: [] })");

    // Completion on a new line that does not parse yet, triggered by `.`.
    let edited = text.replace("accept", "memo.\naccept");
    client.notify("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": edited }] }));
    client.diagnostics_for(&uri, Some(2));
    let mut params = at(&uri, 3, 5);
    params["context"] = json!({ "triggerKind": 2, "triggerCharacter": "." });
    let completion = client.request("textDocument/completion", params);
    let labels: Vec<&str> = completion["result"].as_array().unwrap().iter().map(|item| item["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["addMemo"]);

    // Signature help inside the parentheses.
    let help = client.request("textDocument/signatureHelp", at(&uri, 2, 14));
    assert_eq!(help["result"]["signatures"][0]["label"], "addMemo(memo: string, { signers?: [] })", "{help:#}");
    assert_eq!(help["result"]["activeParameter"], 0);

    // Semantic tokens for the whole file.
    let tokens = client.request("textDocument/semanticTokens/full", json!({ "textDocument": { "uri": uri } }));
    let decoded = decode_tokens(tokens["result"]["data"].as_array().unwrap());
    // keyword=0, string=2, namespace=6, function=7, variable=9 in the legend.
    assert_eq!(decoded[..2], [(0, 0, 7, 0), (0, 8, 5, 9)]);
    assert!(decoded.contains(&(1, 7, 4, 6)), "{decoded:?}");
    assert!(decoded.contains(&(1, 17, 45, 2)), "{decoded:?}");
    assert!(decoded.contains(&(2, 0, 4, 6)) && decoded.contains(&(2, 5, 7, 7)), "{decoded:?}");

    // Go to definition: the alias goes to the import, the instruction to its IDL entry.
    let definition = client.request("textDocument/definition", at(&uri, 2, 2));
    assert_eq!(definition["result"]["uri"], uri);
    assert_eq!(definition["result"]["range"]["start"], json!({ "line": 1, "character": 7 }));
    let definition = client.request("textDocument/definition", at(&uri, 2, 8));
    let target = definition["result"]["uri"].as_str().unwrap();
    assert!(target.ends_with("/idls/memo.json"), "{definition:#}");
    let idl = std::fs::read_to_string(root.join("idls/memo.json")).unwrap();
    let line = definition["result"]["range"]["start"]["line"].as_u64().unwrap() as usize;
    assert_eq!(idl.lines().nth(line).unwrap().trim(), "\"name\": \"addMemo\",");

    // Unknown requests get MethodNotFound; the server keeps going.
    let unknown = client.request("textDocument/frobnicate", json!({}));
    assert_eq!(unknown["error"]["code"], -32601);

    client.notify("textDocument/didClose", json!({ "textDocument": { "uri": uri } }));
    assert_eq!(client.diagnostics_for(&uri, None), Vec::<Value>::new());
    assert_eq!(client.shut_down(), 0);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn broken_file_reports_errors_with_utf16_ranges() {
    let root = memo_project("broken");
    let path = root.join("broken.rootscript");
    let uri = file_uri(&path);
    let text = format!(
        "program hello\nimport memo from \"{MEMO_ID}\"\naccount authority signer\nmemo.addMemo(\"🚀\", {{ signerz: [authority] }})\nmemo.addMemoo(\"x\")\nmemo.addMemo(\"unclosed\"\naccept\n"
    );
    std::fs::write(&path, &text).unwrap();

    let mut client = Client::start();
    initialize(&mut client, &root);
    client.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "rootscript", "version": 7, "text": text } }));
    // Only errors are compared exactly: the compiler may add warnings (it
    // warns, for example, about statements after a call).
    let errors = |diagnostics: &[Value]| -> Vec<Value> { diagnostics.iter().filter(|d| d["severity"] == 1).cloned().collect() };
    let diagnostics = errors(&client.diagnostics_for(&uri, Some(7)));
    let summary: Vec<(Value, String)> = diagnostics.iter().map(|d| (d["range"].clone(), d["message"].as_str().unwrap().lines().next().unwrap().to_string())).collect();
    let range = |line: u32, start: u32, end: u32| json!({ "start": { "line": line, "character": start }, "end": { "line": line, "character": end } });
    assert_eq!(
        summary,
        [
            // After the rocket: 21 UTF-16 units in, though 23 bytes in.
            (range(3, 21, 28), "`addMemo` takes no account named `signerz`".to_string()),
            (range(4, 5, 13), "program `memo` has no instruction `addMemoo`".to_string()),
            (range(5, 12, 13), "this `(` is never closed".to_string()),
        ]
    );
    assert!(diagnostics[0]["message"].as_str().unwrap().contains("help: did you mean `signers`?"));

    // A malformed message does not take the server down.
    client.send_raw(b"Content-Length: 5\r\n\r\n{oops");

    // A broken IDL shows up on the import line once the watcher reports it.
    std::fs::write(root.join("idls/zzz.json"), "{").unwrap();
    client.notify("workspace/didChangeWatchedFiles", json!({ "changes": [{ "uri": file_uri(&root.join("idls/zzz.json")), "type": 1 }] }));
    let diagnostics = errors(&client.diagnostics_for(&uri, Some(7)));
    let idl = diagnostics.iter().find(|d| d["message"].as_str().unwrap().contains("invalid IDL `zzz.json`")).unwrap_or_else(|| panic!("{diagnostics:#?}"));
    assert_eq!(idl["range"]["start"], json!({ "line": 1, "character": 0 }));
    assert!(idl["message"].as_str().unwrap().starts_with(&format!("{}: ", Path::new("idls/zzz.json").display())), "{idl:#}");
    assert_eq!(diagnostics.len(), 4);

    assert_eq!(client.shut_down(), 0);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn prints_its_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_rootscript-language-server")).arg("--version").output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), format!("rootscript-language-server {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn exit_without_shutdown_fails_and_closed_input_ends_the_server() {
    let mut client = Client::start();
    client.notify("exit", Value::Null);
    let status = client.child.wait().unwrap();
    assert_eq!(status.code(), Some(1));

    let mut client = Client::start();
    drop(client.stdin);
    let status = client.child.wait().unwrap();
    assert_eq!(status.code(), Some(1));
}
