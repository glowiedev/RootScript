//! The server: protocol lifecycle, open documents and request dispatch.
//!
//! Everything runs on one thread. Messages are handled one at a time and
//! every handler is synchronous; RootScript files are small and analysing
//! one takes far less time than a keystroke.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};

use lsp_server::{ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{self as notification, Notification as _};
use lsp_types::request::{self as request, Request as _};
use lsp_types::{
    CompletionOptions, CompletionParams, CompletionResponse, CompletionTriggerKind, DidChangeWatchedFilesRegistrationOptions, FileSystemWatcher,
    GlobPattern, GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverParams, HoverProviderCapability, InitializeResult, OneOf,
    PositionEncodingKind, PublishDiagnosticsParams, Registration, RegistrationParams, SemanticTokens, SemanticTokensFullOptions, SemanticTokensOptions,
    SemanticTokensParams, SemanticTokensResult, SemanticTokensServerCapabilities, ServerCapabilities, ServerInfo, SignatureHelp, SignatureHelpOptions,
    SignatureHelpParams, TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions, Uri,
};
use serde_json::Value;

use crate::document::{apply_change, Document};
use crate::idls::IdlCache;
use crate::transport::{self, ReadError};
use crate::{completion, convert, definition, hover, semantic_tokens};

/// The glob registered with the client for IDL changes.
pub const IDL_GLOB: &str = "**/idls/*.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Waiting for `initialize`.
    Uninitialized,
    Running,
    /// `shutdown` was received; waiting for `exit`.
    ShuttingDown,
}

#[derive(Default)]
struct ClientSupport {
    /// The client can register file watchers dynamically.
    watched_files: bool,
    snippets: bool,
}

pub struct Server {
    state: State,
    exit_code: Option<u8>,
    documents: HashMap<Uri, Document>,
    idls: IdlCache,
    client: ClientSupport,
    outbox: Vec<Message>,
    next_request_id: i32,
    /// Client URIs that had to be escaped to parse, by escaped form (see
    /// `convert::escape_uri`), so replies can use the client's spelling.
    uri_spellings: HashMap<String, String>,
}

/// Serves one client over `input`/`output` until it sends `exit` or closes
/// the input. Returns the process exit code: 0 after a proper `shutdown`,
/// 1 otherwise.
pub fn run(mut input: impl BufRead, mut output: impl Write) -> u8 {
    let mut server = Server::new();
    loop {
        match transport::read_message(&mut input) {
            Ok(Some(message)) => server.handle(message),
            Ok(None) => {
                log!("the client closed the connection");
                break;
            }
            Err(ReadError::Malformed(reason)) => log!("skipping a malformed message: {reason}"),
            Err(ReadError::Io(error)) => {
                log!("cannot read from the client: {error}");
                break;
            }
        }
        for message in server.take_outbox() {
            if let Err(error) = transport::write_message(&mut output, message) {
                log!("cannot write to the client: {error}");
                return 1;
            }
        }
        if let Some(code) = server.exit_code {
            return code;
        }
    }
    if server.state == State::ShuttingDown {
        0
    } else {
        1
    }
}

type HandlerResult = Result<Value, (ErrorCode, String)>;

impl Server {
    pub fn new() -> Self {
        Server {
            state: State::Uninitialized,
            exit_code: None,
            documents: HashMap::new(),
            idls: IdlCache::default(),
            client: ClientSupport::default(),
            outbox: Vec::new(),
            next_request_id: 1,
            uri_spellings: HashMap::new(),
        }
    }

    /// The messages to send, with URIs spelled as the client spelled them.
    pub fn take_outbox(&mut self) -> Vec<Message> {
        let mut messages = std::mem::take(&mut self.outbox);
        for message in &mut messages {
            match message {
                Message::Notification(Notification { params, .. }) | Message::Request(Request { params, .. }) => convert::restore_uris(params, &self.uri_spellings),
                Message::Response(Response { response_result: Ok(result), .. }) => convert::restore_uris(result, &self.uri_spellings),
                Message::Response(_) => {}
            }
        }
        messages
    }

    #[cfg(test)]
    pub fn exit_code(&self) -> Option<u8> {
        self.exit_code
    }

    pub fn handle(&mut self, message: Message) {
        match message {
            Message::Request(mut request) => {
                convert::normalize_uris(&mut request.params, &mut self.uri_spellings);
                self.on_request(request);
            }
            Message::Notification(mut notification) => {
                convert::normalize_uris(&mut notification.params, &mut self.uri_spellings);
                self.on_notification(notification);
            }
            Message::Response(response) => {
                if let Err(error) = response.response_result {
                    log!("the client rejected request {}: {} ({})", response.id, error.message, error.code);
                }
            }
        }
    }

    fn on_request(&mut self, request: Request) {
        debug!("request {} `{}`", request.id, request.method);
        match (self.state, request.method.as_str()) {
            (State::Uninitialized, request::Initialize::METHOD) => self.initialize(request),
            (State::Uninitialized, _) => self.respond_error(request.id, ErrorCode::ServerNotInitialized, "the server has not been initialized yet".into()),
            (State::ShuttingDown, _) => self.respond_error(request.id, ErrorCode::InvalidRequest, "the server is shutting down".into()),
            (State::Running, request::Initialize::METHOD) => self.respond_error(request.id, ErrorCode::InvalidRequest, "the server is already initialized".into()),
            (State::Running, request::Shutdown::METHOD) => {
                self.state = State::ShuttingDown;
                self.respond(request.id, Value::Null);
            }
            (State::Running, _) => {
                let (id, method) = (request.id.clone(), request.method.clone());
                // A crash while answering one request must not take the
                // server down; handlers only read state, so nothing is left
                // half-updated.
                match catch_unwind(AssertUnwindSafe(|| self.route(request))) {
                    Ok(Ok(result)) => self.respond(id, result),
                    Ok(Err((code, message))) => self.respond_error(id, code, message),
                    Err(_) => {
                        log!("internal error: handling `{method}` panicked");
                        self.respond_error(id, ErrorCode::InternalError, format!("internal error while handling `{method}`"));
                    }
                }
            }
        }
    }

    fn route(&self, request: Request) -> HandlerResult {
        match request.method.as_str() {
            request::HoverRequest::METHOD => self.call::<request::HoverRequest>(request, Self::hover),
            request::Completion::METHOD => self.call::<request::Completion>(request, Self::completion),
            request::SignatureHelpRequest::METHOD => self.call::<request::SignatureHelpRequest>(request, Self::signature_help),
            request::GotoDefinition::METHOD => self.call::<request::GotoDefinition>(request, Self::definition),
            request::SemanticTokensFullRequest::METHOD => self.call::<request::SemanticTokensFullRequest>(request, Self::semantic_tokens),
            method => Err((ErrorCode::MethodNotFound, format!("unsupported request `{method}`"))),
        }
    }

    fn call<R: request::Request>(&self, request: Request, handler: impl FnOnce(&Self, R::Params) -> R::Result) -> HandlerResult {
        let params: R::Params =
            serde_json::from_value(request.params).map_err(|error| (ErrorCode::InvalidParams, format!("invalid parameters for `{}`: {error}", R::METHOD)))?;
        serde_json::to_value(handler(self, params)).map_err(|error| (ErrorCode::InternalError, error.to_string()))
    }

    fn initialize(&mut self, request: Request) {
        // Only a few client capabilities matter, and they are read straight
        // from the JSON: a strict parse of the whole `InitializeParams` can
        // fail on details this server does not use (an unusual root URI, say).
        let client = &request.params["capabilities"];
        let flag = |pointer: &str| client.pointer(pointer).and_then(Value::as_bool).unwrap_or(false);
        self.client.watched_files = flag("/workspace/didChangeWatchedFiles/dynamicRegistration");
        self.client.snippets = flag("/textDocument/completion/completionItem/snippetSupport");

        let result = InitializeResult {
            capabilities: capabilities(),
            server_info: Some(ServerInfo { name: crate::NAME.into(), version: Some(crate::VERSION.into()) }),
        };
        self.state = State::Running;
        match serde_json::to_value(result) {
            Ok(result) => self.respond(request.id, result),
            Err(error) => self.respond_error(request.id, ErrorCode::InternalError, error.to_string()),
        }
    }

    fn on_notification(&mut self, notification: Notification) {
        debug!("notification `{}`", notification.method);
        if notification.method == notification::Exit::METHOD {
            self.exit_code = Some(if self.state == State::ShuttingDown { 0 } else { 1 });
            return;
        }
        if self.state != State::Running {
            return;
        }
        let method = notification.method.clone();
        if catch_unwind(AssertUnwindSafe(|| self.notification(notification))).is_err() {
            log!("internal error: handling `{method}` panicked");
        }
    }

    fn notification(&mut self, notification: Notification) {
        match notification.method.as_str() {
            notification::Initialized::METHOD => self.register_idl_watcher(),
            notification::DidOpenTextDocument::METHOD => {
                if let Some(params) = parse::<notification::DidOpenTextDocument>(notification) {
                    let item = params.text_document;
                    let document = Document::new(item.uri.clone(), item.version, item.text, &mut self.idls);
                    self.documents.insert(item.uri.clone(), document);
                    self.publish(&item.uri);
                }
            }
            notification::DidChangeTextDocument::METHOD => {
                if let Some(params) = parse::<notification::DidChangeTextDocument>(notification) {
                    let uri = params.text_document.uri;
                    let Some(document) = self.documents.get_mut(&uri) else {
                        log!("ignoring a change to `{}`, which is not open", uri.as_str());
                        return;
                    };
                    let mut text = std::mem::take(&mut document.text);
                    for change in params.content_changes {
                        apply_change(&mut text, change);
                    }
                    document.set_text(params.text_document.version, text, &mut self.idls);
                    self.publish(&uri);
                }
            }
            notification::DidCloseTextDocument::METHOD => {
                if let Some(params) = parse::<notification::DidCloseTextDocument>(notification) {
                    let uri = params.text_document.uri;
                    self.documents.remove(&uri);
                    self.notify_client::<notification::PublishDiagnostics>(PublishDiagnosticsParams { uri, diagnostics: Vec::new(), version: None });
                }
            }
            notification::DidChangeWatchedFiles::METHOD => {
                if let Some(params) = parse::<notification::DidChangeWatchedFiles>(notification) {
                    debug!("{} watched file(s) changed; re-analysing open documents", params.changes.len());
                    self.idls.clear();
                    let uris: Vec<Uri> = self.documents.keys().cloned().collect();
                    for uri in uris {
                        if let Some(document) = self.documents.get_mut(&uri) {
                            document.reanalyse(&mut self.idls);
                        }
                        self.publish(&uri);
                    }
                }
            }
            method => debug!("ignoring notification `{method}`"),
        }
    }

    /// Asks the client to report changes to IDL files, if it can.
    fn register_idl_watcher(&mut self) {
        if !self.client.watched_files {
            debug!("the client cannot register file watchers; IDL changes are noticed on the next edit");
            return;
        }
        let watcher = FileSystemWatcher { glob_pattern: GlobPattern::String(IDL_GLOB.into()), kind: None };
        let options = DidChangeWatchedFilesRegistrationOptions { watchers: vec![watcher] };
        let registration = Registration {
            id: "rootscript-idls".into(),
            method: notification::DidChangeWatchedFiles::METHOD.into(),
            register_options: serde_json::to_value(options).ok(),
        };
        self.request_client::<request::RegisterCapability>(RegistrationParams { registrations: vec![registration] });
    }

    fn publish(&mut self, uri: &Uri) {
        let Some(document) = self.documents.get(uri) else { return };
        let params = PublishDiagnosticsParams { uri: uri.clone(), diagnostics: document.lsp_diagnostics(), version: Some(document.version) };
        self.notify_client::<notification::PublishDiagnostics>(params);
    }

    fn document(&self, uri: &Uri) -> Option<&Document> {
        let document = self.documents.get(uri);
        if document.is_none() {
            debug!("request for `{}`, which is not open", uri.as_str());
        }
        document
    }

    fn hover(&self, params: HoverParams) -> Option<Hover> {
        let position = params.text_document_position_params;
        let document = self.document(&position.text_document.uri)?;
        hover::hover(document, document.offset(position.position))
    }

    fn completion(&self, params: CompletionParams) -> Option<CompletionResponse> {
        let position = params.text_document_position;
        let document = self.document(&position.text_document.uri)?;
        let trigger = params
            .context
            .as_ref()
            .filter(|context| context.trigger_kind == CompletionTriggerKind::TRIGGER_CHARACTER)
            .and_then(|context| context.trigger_character.as_deref());
        let items = completion::completion(document, document.offset(position.position), trigger, self.client.snippets);
        Some(CompletionResponse::Array(items))
    }

    fn signature_help(&self, params: SignatureHelpParams) -> Option<SignatureHelp> {
        let position = params.text_document_position_params;
        let document = self.document(&position.text_document.uri)?;
        completion::signature_help(document, document.offset(position.position))
    }

    fn definition(&self, params: GotoDefinitionParams) -> Option<GotoDefinitionResponse> {
        let position = params.text_document_position_params;
        let document = self.document(&position.text_document.uri)?;
        definition::definition(document, document.offset(position.position)).map(GotoDefinitionResponse::Scalar)
    }

    fn semantic_tokens(&self, params: SemanticTokensParams) -> Option<SemanticTokensResult> {
        let document = self.document(&params.text_document.uri)?;
        let tokens = rootscript::highlight(&document.text, &document.analysis);
        let data = semantic_tokens::encode(&document.text, &document.index, &tokens);
        Some(SemanticTokensResult::Tokens(SemanticTokens { result_id: None, data }))
    }

    fn respond(&mut self, id: RequestId, result: Value) {
        self.outbox.push(Response { id, response_result: Ok(result) }.into());
    }

    fn respond_error(&mut self, id: RequestId, code: ErrorCode, message: String) {
        debug!("request {id} failed: {message}");
        self.outbox.push(Response::new_err(id, code as i32, message).into());
    }

    fn notify_client<N: notification::Notification>(&mut self, params: N::Params) {
        match serde_json::to_value(params) {
            Ok(params) => self.outbox.push(Notification { method: N::METHOD.into(), params }.into()),
            Err(error) => log!("cannot encode `{}`: {error}", N::METHOD),
        }
    }

    fn request_client<R: request::Request>(&mut self, params: R::Params) {
        let id = RequestId::from(self.next_request_id);
        self.next_request_id += 1;
        match serde_json::to_value(params) {
            Ok(params) => self.outbox.push(Request { id, method: R::METHOD.into(), params }.into()),
            Err(error) => log!("cannot encode `{}`: {error}", R::METHOD),
        }
    }
}

/// A notification's parameters, or `None` (logged) when they do not parse.
fn parse<N: notification::Notification>(notification: Notification) -> Option<N::Params> {
    let method = notification.method;
    match serde_json::from_value(notification.params) {
        Ok(params) => Some(params),
        Err(error) => {
            log!("ignoring `{method}` with invalid parameters: {error}");
            None
        }
    }
}

fn capabilities() -> ServerCapabilities {
    ServerCapabilities {
        position_encoding: Some(PositionEncodingKind::UTF16),
        text_document_sync: Some(TextDocumentSyncCapability::Options(TextDocumentSyncOptions {
            open_close: Some(true),
            change: Some(TextDocumentSyncKind::FULL),
            ..Default::default()
        })),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(completion::TRIGGER_CHARACTERS.iter().map(|c| c.to_string()).collect()),
            resolve_provider: Some(false),
            ..Default::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".into(), ",".into()]),
            retrigger_characters: None,
            work_done_progress_options: Default::default(),
        }),
        definition_provider: Some(OneOf::Left(true)),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(SemanticTokensOptions {
            legend: semantic_tokens::legend(),
            full: Some(SemanticTokensFullOptions::Bool(true)),
            range: Some(false),
            ..Default::default()
        })),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{temp_dir, MEMO_ID, MEMO_IDL, VAULT_ID, VAULT_IDL};
    use serde_json::json;

    fn request(id: i32, method: &str, params: Value) -> Message {
        Request { id: id.into(), method: method.into(), params }.into()
    }

    fn notification(method: &str, params: Value) -> Message {
        Notification { method: method.into(), params }.into()
    }

    /// The result or error code of the single response in `messages`.
    fn response(messages: &[Message]) -> Result<Value, i32> {
        match messages {
            [Message::Response(response)] => response.response_result.clone().map_err(|error| error.code),
            other => panic!("expected one response, got {other:?}"),
        }
    }

    fn started(capabilities: Value) -> Server {
        let mut server = Server::new();
        server.handle(request(1, "initialize", json!({ "processId": null, "rootUri": null, "capabilities": capabilities })));
        assert!(response(&server.take_outbox()).is_ok());
        server.handle(notification("initialized", json!({})));
        server
    }

    fn diagnostics(messages: &[Message]) -> Vec<(String, Value)> {
        messages
            .iter()
            .filter_map(|message| match message {
                Message::Notification(n) if n.method == "textDocument/publishDiagnostics" => Some((n.params["uri"].as_str().unwrap().to_string(), n.params["diagnostics"].clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn follows_the_lifecycle() {
        let mut server = Server::new();
        server.handle(request(1, "textDocument/hover", json!({})));
        assert_eq!(response(&server.take_outbox()), Err(ErrorCode::ServerNotInitialized as i32));
        server.handle(notification("textDocument/didOpen", json!({ "textDocument": { "uri": "untitled:a", "languageId": "rootscript", "version": 1, "text": "accept" } })));
        assert!(server.take_outbox().is_empty());

        // A root URI the URI parser rejects does not stop initialization.
        server.handle(request(2, "initialize", json!({ "processId": 1, "rootUri": "::not a uri::", "capabilities": { "general": { "positionEncodings": ["utf-8"] } } })));
        let result = response(&server.take_outbox()).unwrap();
        assert_eq!(result["capabilities"]["positionEncoding"], "utf-16");
        assert_eq!(result["capabilities"]["textDocumentSync"]["change"], 1);
        assert_eq!(result["capabilities"]["completionProvider"]["triggerCharacters"], json!([".", "\"", "{", ",", " "]));
        assert_eq!(result["capabilities"]["signatureHelpProvider"]["triggerCharacters"], json!(["(", ","]));
        assert_eq!(result["capabilities"]["semanticTokensProvider"]["full"], true);
        assert_eq!(result["capabilities"]["semanticTokensProvider"]["legend"]["tokenTypes"][6], "namespace");
        assert_eq!(result["serverInfo"]["name"], "rootscript-language-server");

        server.handle(request(3, "initialize", json!({ "capabilities": {} })));
        assert_eq!(response(&server.take_outbox()), Err(ErrorCode::InvalidRequest as i32));
        server.handle(request(4, "workspace/symbol", json!({ "query": "" })));
        assert_eq!(response(&server.take_outbox()), Err(ErrorCode::MethodNotFound as i32));
        server.handle(request(5, "textDocument/hover", json!({ "bogus": true })));
        assert_eq!(response(&server.take_outbox()), Err(ErrorCode::InvalidParams as i32));
        server.handle(notification("$/setTrace", json!({ "value": "off" })));
        server.handle(notification("textDocument/didOpen", json!({ "nonsense": 1 })));
        server.handle(notification("textDocument/didChange", json!({ "textDocument": { "uri": "untitled:never-opened", "version": 2 }, "contentChanges": [] })));
        server.handle(Response::new_err(RequestId::from(99), -1, "nope".into()).into());
        assert!(server.take_outbox().is_empty());
        // Requests about documents that are not open answer `null`.
        let position = json!({ "textDocument": { "uri": "file:///nowhere.rootscript" }, "position": { "line": 0, "character": 0 } });
        server.handle(request(6, "textDocument/hover", position.clone()));
        assert_eq!(response(&server.take_outbox()), Ok(Value::Null));

        server.handle(request(7, "shutdown", Value::Null));
        assert_eq!(response(&server.take_outbox()), Ok(Value::Null));
        server.handle(request(8, "textDocument/hover", position));
        assert_eq!(response(&server.take_outbox()), Err(ErrorCode::InvalidRequest as i32));
        assert_eq!(server.exit_code(), None);
        server.handle(notification("exit", Value::Null));
        assert_eq!(server.exit_code(), Some(0));
    }

    #[test]
    fn serves_paths_whose_uris_lsp_types_rejects() {
        // Zed spells this `file:///…/Projects%20[old]/…`: the brackets stay.
        let root = temp_dir("uri").join("Projects [old]");
        std::fs::create_dir_all(root.join("idls")).unwrap();
        std::fs::write(root.join("idls/memo.json"), MEMO_IDL).unwrap();
        let uri = crate::convert::path_to_uri(&root.join("main.rootscript")).unwrap().as_str().replace("%5B", "[").replace("%5D", "]");
        assert!(uri.parse::<Uri>().is_err(), "{uri}");

        let mut server = started(json!({}));
        let text = format!("import memo from \"{MEMO_ID}\"\nmemo.addMemoo(\"x\")\n");
        server.handle(notification("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "rootscript", "version": 1, "text": text } })));
        let published = diagnostics(&server.take_outbox());
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].0, uri, "diagnostics must use the client's spelling");
        assert_eq!(published[0].1[0]["message"].as_str().unwrap().lines().next(), Some("program `memo` has no instruction `addMemoo`"));
        // The alias's definition is in the same document, under the same spelling.
        server.handle(request(2, "textDocument/definition", json!({ "textDocument": { "uri": uri }, "position": { "line": 1, "character": 1 } })));
        assert_eq!(response(&server.take_outbox()).unwrap()["uri"], uri.as_str());
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn exit_without_shutdown_is_an_error() {
        let mut server = started(json!({}));
        server.handle(notification("exit", Value::Null));
        assert_eq!(server.exit_code(), Some(1));
    }

    #[test]
    fn registers_the_idl_watcher_when_the_client_can() {
        let mut server = Server::new();
        server.handle(request(1, "initialize", json!({ "capabilities": { "workspace": { "didChangeWatchedFiles": { "dynamicRegistration": true } } } })));
        server.take_outbox();
        server.handle(notification("initialized", json!({})));
        let out = server.take_outbox();
        let [Message::Request(registration)] = &out[..] else { panic!("{out:?}") };
        assert_eq!(registration.method, "client/registerCapability");
        let registration = &registration.params["registrations"][0];
        assert_eq!(registration["method"], "workspace/didChangeWatchedFiles");
        assert_eq!(registration["registerOptions"]["watchers"][0]["globPattern"], IDL_GLOB);

        let mut server = started(json!({ "workspace": { "didChangeWatchedFiles": { "dynamicRegistration": false } } }));
        assert!(server.take_outbox().is_empty());
    }

    #[test]
    fn publishes_diagnostics_and_follows_idl_changes() {
        let root = temp_dir("server");
        std::fs::create_dir(root.join("idls")).unwrap();
        std::fs::write(root.join("idls/memo.json"), MEMO_IDL).unwrap();
        let uri = crate::convert::path_to_uri(&root.join("main.rootscript")).unwrap();
        let uri = uri.as_str();
        let mut server = started(json!({}));

        let text = format!("program hello\nimport memo from \"{MEMO_ID}\"\nmemo.addMemo(\"Hello\")\naccept\n");
        server.handle(notification("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "rootscript", "version": 1, "text": text } })));
        assert_eq!(diagnostics(&server.take_outbox()), [(uri.to_string(), json!([]))]);

        // Full-text change with a typo.
        let text = text.replace("addMemo", "addMemoo");
        server.handle(notification("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": text }] })));
        let published = diagnostics(&server.take_outbox());
        let errors = published[0].1.as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["range"], json!({ "start": { "line": 2, "character": 5 }, "end": { "line": 2, "character": 13 } }));
        assert_eq!(errors[0]["severity"], 1);
        assert!(errors[0]["message"].as_str().unwrap().ends_with("help: did you mean `addMemo`?"));

        // Ranged change fixing it again.
        let change = json!({ "range": { "start": { "line": 2, "character": 12 }, "end": { "line": 2, "character": 13 } }, "text": "" });
        server.handle(notification("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": 3 }, "contentChanges": [change] })));
        assert_eq!(diagnostics(&server.take_outbox()), [(uri.to_string(), json!([]))]);

        // A broken IDL appears: re-analysed on the watcher notification.
        std::fs::write(root.join("idls/vault.json"), &VAULT_IDL[..40]).unwrap();
        let idl_uri = crate::convert::path_to_uri(&root.join("idls/vault.json")).unwrap();
        server.handle(notification("workspace/didChangeWatchedFiles", json!({ "changes": [{ "uri": idl_uri.as_str(), "type": 1 }] })));
        let published = diagnostics(&server.take_outbox());
        let problems = published[0].1.as_array().unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0]["range"]["start"], json!({ "line": 1, "character": 0 }));
        let message = problems[0]["message"].as_str().unwrap();
        assert!(message.starts_with(&format!("{}: invalid IDL `vault.json`", std::path::Path::new("idls/vault.json").display())), "{message}");

        // The IDL is fixed and imported; hover and completion see it.
        std::fs::write(root.join("idls/vault.json"), VAULT_IDL).unwrap();
        server.handle(notification("workspace/didChangeWatchedFiles", json!({ "changes": [{ "uri": idl_uri.as_str(), "type": 2 }] })));
        assert_eq!(diagnostics(&server.take_outbox()), [(uri.to_string(), json!([]))]);
        let text = format!("import vault from \"{VAULT_ID}\"\nvault.\n");
        server.handle(notification("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": 4 }, "contentChanges": [{ "text": text }] })));
        server.take_outbox();
        let at = |line: u32, character: u32| json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } });
        server.handle(request(10, "textDocument/completion", at(1, 6)));
        let items = response(&server.take_outbox()).unwrap();
        let labels: Vec<&str> = items.as_array().unwrap().iter().map(|item| item["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["transfer", "configure", "ping"]);
        server.handle(request(11, "textDocument/hover", at(0, 9)));
        let hover = response(&server.take_outbox()).unwrap();
        assert!(hover["contents"]["value"].as_str().unwrap().starts_with("**vault**: program"), "{hover}");
        server.handle(request(12, "textDocument/semanticTokens/full", json!({ "textDocument": { "uri": uri } })));
        let tokens = response(&server.take_outbox()).unwrap();
        assert_eq!(tokens["data"].as_array().unwrap()[..5], [json!(0), json!(0), json!(6), json!(0), json!(0)]);

        server.handle(notification("textDocument/didClose", json!({ "textDocument": { "uri": uri } })));
        assert_eq!(diagnostics(&server.take_outbox()), [(uri.to_string(), json!([]))]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn frame(message: Message) -> Vec<u8> {
        let mut out = Vec::new();
        transport::write_message(&mut out, message).unwrap();
        out
    }

    #[test]
    fn runs_a_session_over_bytes() {
        let mut input = Vec::new();
        input.extend(frame(request(1, "initialize", json!({ "capabilities": {} }))));
        input.extend(frame(notification("initialized", json!({}))));
        input.extend(b"Content-Length: 9\r\n\r\n{ broken ");
        input.extend(frame(notification("textDocument/didOpen", json!({ "textDocument": { "uri": "untitled:x", "languageId": "rootscript", "version": 1, "text": "memo.addMemo(" } }))));
        input.extend(frame(request(2, "shutdown", Value::Null)));
        input.extend(frame(notification("exit", Value::Null)));
        input.extend(frame(request(3, "never/read", Value::Null)));
        let mut output = Vec::new();
        assert_eq!(run(&input[..], &mut output), 0);

        let mut reader = &output[..];
        let mut seen = Vec::new();
        while let Ok(Some(message)) = transport::read_message(&mut reader) {
            seen.push(match message {
                Message::Response(response) => format!("response {}", response.id),
                Message::Notification(notification) => notification.method,
                Message::Request(request) => request.method,
            });
        }
        assert_eq!(seen, ["response 1", "textDocument/publishDiagnostics", "response 2"]);

        // Input that just stops counts as an unclean exit.
        let mut output = Vec::new();
        assert_eq!(run(&frame(request(1, "initialize", json!({})))[..], &mut output), 1);
    }

    /// Every feature, at every cursor position of partial and garbled
    /// files, must answer without panicking.
    #[test]
    fn never_panics_on_partial_or_garbled_input() {
        let root = temp_dir("robustness");
        std::fs::create_dir(root.join("idls")).unwrap();
        std::fs::write(root.join("idls/memo.json"), MEMO_IDL).unwrap();
        std::fs::write(root.join("idls/vault.json"), VAULT_IDL).unwrap();
        let uri = crate::convert::path_to_uri(&root.join("main.rootscript")).unwrap();
        let mut cache = IdlCache::default();

        let full = format!(
            "program vault\ninput amount:u64\n// header\nimport memo from \"{MEMO_ID}\"\nimport vault from \"{VAULT_ID}\"\naccount payer signer mut\naccount box mut # the box\ncallee system \"11111111111111111111111111111111\"\n\
             memo.addMemo(\"Hello, 🚀 Wörld\", {{ signers: [payer] }})\nvault.transfer(\n    amount * 2, # data (\n    {{\n        source: box,\n        destination: box,\n        authority: payer,\n        system_program: system,\n        extras: [box],\n    }}\n);\n\
             vault.configure({{ limit: 5, open: true }}, {{ admin: payer }})\nlet s = 'it''s # not' // c\naccept\n"
        );
        let odd = "program x\r\nimport memo from \"Memo\r\nmemo.addMemo(\"é\", {\r\n\tsigners: [\r\n})\r\n#\r\n\"\r\nmemo.\r\nimport\r\nvault.transfer(1, { a: [b, { c: d }], e }, f(g(h)) ))]}\r\n\u{feff}\u{1F680}.\u{1F680}(";
        let exercise = |doc: &Document, offset: usize| {
            for trigger in [None, Some("."), Some("\""), Some("{"), Some(","), Some(" ")] {
                completion::completion(doc, offset, trigger, true);
                completion::completion(doc, offset, trigger, false);
            }
            completion::signature_help(doc, offset);
            hover::hover(doc, offset);
            definition::definition(doc, offset);
        };
        let whole = |doc: &Document| {
            doc.lsp_diagnostics();
            semantic_tokens::encode(&doc.text, &doc.index, &rootscript::highlight(&doc.text, &doc.analysis));
        };
        let boundaries = |text: &str| (0..=text.len()).filter(|&i| text.is_char_boundary(i)).collect::<Vec<_>>();

        let mut core_panics = Vec::new();
        let mut check_core = |text: &str| {
            let registry = &crate::test_support::registry();
            if catch_unwind(AssertUnwindSafe(|| rootscript::analyze(text, registry))).is_err() {
                core_panics.push(text.to_string());
            }
        };

        for sample in [full.as_str(), odd] {
            // Typed one character at a time, cursor at the end.
            for end in boundaries(sample) {
                let text = &sample[..end];
                check_core(text);
                let doc = Document::new(uri.clone(), 1, text.to_string(), &mut cache);
                whole(&doc);
                exercise(&doc, end);
            }
            // The whole text, cursor everywhere (and past the end).
            let doc = Document::new(uri.clone(), 1, sample.to_string(), &mut cache);
            for offset in boundaries(sample).into_iter().chain([sample.len() + 5]) {
                exercise(&doc, offset);
            }
            // Garbled copies.
            let inserts = ["\"", "'", "(", ")", "{", "}", "[", "]", ",", ".", ":", "#", "//", "\\", "\n", "\r\n", "🚀", "é", " ", "memo.", "import "];
            let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
            let mut next = move || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            let mut text = sample.to_string();
            for _ in 0..300 {
                let points = boundaries(&text);
                let at = points[(next() % points.len() as u64) as usize];
                if next() % 3 == 0 && at < text.len() {
                    let len = text[at..].chars().next().map_or(0, char::len_utf8);
                    text.replace_range(at..at + len, "");
                } else {
                    text.insert_str(at, inserts[(next() % inserts.len() as u64) as usize]);
                }
                check_core(&text);
                let doc = Document::new(uri.clone(), 1, text.clone(), &mut cache);
                whole(&doc);
                let points = boundaries(&text);
                for _ in 0..8 {
                    exercise(&doc, points[(next() % points.len() as u64) as usize]);
                }
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
        assert!(core_panics.is_empty(), "rootscript::analyze panicked on {} input(s), first: {:?}", core_panics.len(), core_panics.first());
    }
}
