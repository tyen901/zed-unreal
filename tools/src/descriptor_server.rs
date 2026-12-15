use crate::{
    Args, engine, index, job,
    llvm::Llvm,
    profile::{Configuration, Profile},
    workspace, workspace_root,
};
use anyhow::{Context, Result, ensure};
use crossbeam_channel::select;
use lsp_server::{Connection, ErrorCode, Message, Notification, ReqQueue, Request, Response};
use lsp_types::{
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, ExecuteCommandOptions,
    ExecuteCommandParams, MessageActionItem, MessageType, ServerCapabilities, ShowMessageParams,
    ShowMessageRequestParams, TextDocumentSyncCapability, TextDocumentSyncOptions, Url,
    notification::{DidCloseTextDocument, DidOpenTextDocument, Notification as _, ShowMessage},
    request::{ExecuteCommand, Request as _, ShowMessageRequest},
};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    process::{Command, Stdio},
};

const REINDEX: &str = "Unreal: Reindex C++";
const SELECT: &str = "Unreal: Select Build Configuration";

#[derive(Clone)]
struct Document {
    project: PathBuf,
    root: PathBuf,
}

impl Document {
    fn open(uri: &Url, args: &Args) -> Option<Self> {
        let project = engine::descriptor(&uri.to_file_path().ok()?).ok()?;
        let root = workspace_root(args.workspace.as_deref(), &project).ok()?;
        Some(Self { project, root })
    }

    fn ready(&self, args: &Args) -> Result<bool> {
        let descriptor: engine::Descriptor = crate::files::read_json(&self.project)?;
        let engine = descriptor.engine(&self.project, args.engine.as_deref())?;
        let llvm = Llvm::preferred(&engine)?;
        let clangd = llvm.bin("clangd.exe");
        let Some(path) = workspace::configured_database(&self.root, &clangd) else {
            return Ok(false);
        };
        let Some(targets) = engine.cached_targets() else {
            return Ok(false);
        };
        let target = engine::pick(&targets, args.target.as_deref())?;
        let profile = Profile::load(&self.project)?;
        let output = engine
            .cache_dir
            .join(&target.name)
            .join(profile.configuration.name());
        let db = index::Database::resolve(llvm, &self.project, &output);
        Ok(path == db.dir && clangd.is_file() && db.available())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Generate,
    Reindex,
    Select,
    Switch(Configuration),
}

type Job = (Document, Operation);
type Choices = BTreeMap<String, Job>;

struct Session<'a> {
    connection: &'a Connection,
    open: HashMap<Url, Document>,
    prompts: ReqQueue<(), Choices>,
}

impl Session<'_> {
    fn prompt(&mut self, typ: MessageType, message: String, choices: Choices) -> Result<()> {
        let actions = choices
            .keys()
            .cloned()
            .chain(["Not now".into()])
            .map(|title| MessageActionItem {
                title,
                properties: HashMap::new(),
            })
            .collect();
        let request = self.prompts.outgoing.register(
            ShowMessageRequest::METHOD.into(),
            ShowMessageRequestParams {
                typ,
                message,
                actions: Some(actions),
            },
            choices,
        );
        self.connection.sender.send(request.into())?;
        Ok(())
    }

    fn status(&self, message: &str) -> Result<()> {
        self.connection.sender.send(
            Notification::new(
                ShowMessage::METHOD.into(),
                ShowMessageParams {
                    typ: MessageType::INFO,
                    message: message.into(),
                },
            )
            .into(),
        )?;
        Ok(())
    }

    fn notification(&mut self, event: Notification, args: &Args) -> Result<()> {
        match event.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let Ok(opened) = serde_json::from_value::<DidOpenTextDocumentParams>(event.params)
                else {
                    return Ok(());
                };
                let uri = opened.text_document.uri;
                let Some(doc) = Document::open(&uri, args) else {
                    return Ok(());
                };
                if self.open.insert(uri, doc.clone()).is_none() && !doc.ready(args).unwrap_or(false)
                {
                    self.prompt(MessageType::INFO,
                        "Generate the Unreal C++ index? This downloads the engine's preferred LLVM if needed.".into(),
                        Choices::from([("Generate".into(), (doc, Operation::Generate))]))?;
                }
            }
            DidCloseTextDocument::METHOD => {
                if let Ok(closed) =
                    serde_json::from_value::<DidCloseTextDocumentParams>(event.params)
                {
                    self.open.remove(&closed.text_document.uri);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn command(&self, params: serde_json::Value) -> Result<Operation> {
        let params: ExecuteCommandParams = serde_json::from_value(params)?;
        ensure!(
            params.arguments.is_empty(),
            "Unreal commands take no arguments"
        );
        ensure!(!self.open.is_empty(), "Open a .uproject first");
        match params.command.as_str() {
            REINDEX => Ok(Operation::Reindex),
            SELECT => Ok(Operation::Select),
            _ => anyhow::bail!("Unknown command: {}", params.command),
        }
    }

    fn request(&mut self, request: Request) -> Result<Option<Job>> {
        let id = request.id;
        let operation = if request.method == ExecuteCommand::METHOD {
            self.command(request.params)
                .map_err(|e| (ErrorCode::InvalidParams, e.to_string()))
        } else {
            Err((ErrorCode::MethodNotFound, "Method not supported".into()))
        };
        let operation = match operation {
            Ok(op) => op,
            Err((code, message)) => {
                self.connection
                    .sender
                    .send(Response::new_err(id, code as i32, message).into())?;
                return Ok(None);
            }
        };
        // Acknowledge before opening a picker or starting a long UBT query.
        self.connection
            .sender
            .send(Response::new_ok(id, ()).into())?;
        // Zed sends no document URI with workspace/executeCommand.
        if self.open.len() == 1 {
            return Ok(self
                .open
                .values()
                .next()
                .map(|doc| (doc.clone(), operation)));
        }
        let mut choices = Choices::new();
        for doc in self.open.values() {
            let label = doc.project.strip_prefix(&doc.root)?.display().to_string();
            choices.insert(label, (doc.clone(), operation));
        }
        self.prompt(
            MessageType::INFO,
            "Select an Unreal project".into(),
            choices,
        )?;
        Ok(None)
    }

    fn selected(&mut self, response: Response) -> Option<Job> {
        let mut choices = self.prompts.outgoing.complete(response.id)?;
        let choice: MessageActionItem = serde_json::from_value(response.result?).ok()?;
        let job = choices.remove(&choice.title)?;
        self.open
            .values()
            .any(|doc| doc.project == job.0.project)
            .then_some(job)
    }

    fn select_config(&mut self, doc: &Document) -> Result<()> {
        let profile = match Profile::load(&doc.project) {
            Ok(profile) => profile,
            Err(error) => return self.status(&format!("{error:#}")),
        };
        let choices = [Configuration::Development, Configuration::DebugGame]
            .into_iter()
            .map(|config| {
                (
                    config.name().into(),
                    (doc.clone(), Operation::Switch(config)),
                )
            })
            .collect();
        self.prompt(
            MessageType::INFO,
            format!(
                "Select build configuration (current: {})",
                profile.configuration.name()
            ),
            choices,
        )
    }
}

fn index_command((doc, operation): &Job, args: &Args) -> Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg(if *operation == Operation::Reindex {
            "refresh"
        } else {
            "configure"
        })
        .arg("--project")
        .arg(&doc.project)
        .arg("--workspace")
        .arg(&doc.root)
        .stdin(Stdio::null());
    if let Operation::Switch(config) = operation {
        command.arg("--config").arg(config.name());
    }
    if let Some(engine) = &args.engine {
        command.arg("--engine").arg(engine);
    }
    if let Some(target) = &args.target {
        command.arg("--target").arg(target);
    }
    Ok(command)
}

fn run(mut command: Command) -> Result<bool> {
    let output = command
        .output()
        .context("Starting Unreal workspace setup")?;
    if output.status.code() == Some(job::CANCELLED) {
        return Ok(false);
    }
    ensure!(
        output.status.success(),
        "{} {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(true)
}

pub fn serve(args: &Args) -> Result<()> {
    let (connection, threads) = Connection::stdio();
    connection.initialize(serde_json::to_value(ServerCapabilities {
        execute_command_provider: Some(ExecuteCommandOptions {
            commands: vec![REINDEX.into(), SELECT.into()],
            ..Default::default()
        }),
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                ..Default::default()
            },
        )),
        ..Default::default()
    })?)?;
    let mut session = Session {
        connection: &connection,
        open: HashMap::new(),
        prompts: ReqQueue::default(),
    };
    let (results, finished) = crossbeam_channel::unbounded::<(Job, Result<bool>)>();
    loop {
        let event = select! {
            recv(connection.receiver) -> message => match message {
                Ok(message) => message,
                Err(_) => break,
            },
            recv(finished) -> result => {
                let (job, result) = result?;
                match result {
                    Ok(true) => match job.1 {
                        Operation::Switch(config) => session.status(&format!("Unreal: Win64 {} ready.", config.name()))?,
                        _ => session.status("Unreal C++ compile commands ready.")?,
                    },
                    Ok(false) => (),
                    Err(error) => session.prompt(MessageType::ERROR, format!("Unreal indexing failed. {error:#}"),
                        Choices::from([("Retry".into(), job)]))?,
                }
                continue;
            }
        };
        let job = match event {
            Message::Request(request) => {
                if connection.handle_shutdown(&request)? {
                    break;
                }
                session.request(request)?
            }
            Message::Notification(event) => {
                session.notification(event, args)?;
                continue;
            }
            Message::Response(response) => session.selected(response),
        };
        let Some(job) = job else { continue };
        if job.1 == Operation::Select {
            session.select_config(&job.0)?;
            continue;
        }
        session.status("Preparing Unreal C++ compile commands...")?;
        let command = index_command(&job, args)?;
        let sender = results.clone();
        std::thread::spawn(move || {
            let _ = sender.send((job, run(command)));
        });
    }
    drop(connection);
    threads.join()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use serde_json::json;

    #[test]
    fn commands_select_an_open_project_and_keep_the_operation() -> Result<()> {
        let (server, client) = Connection::memory();
        let mut session = Session {
            connection: &server,
            open: HashMap::new(),
            prompts: ReqQueue::default(),
        };
        let request = |command| {
            Request::new(
                1.into(),
                ExecuteCommand::METHOD.into(),
                json!({"command":command}),
            )
        };
        assert!(session.request(request(REINDEX))?.is_none());
        assert!(matches!(client.receiver.try_recv()?, Message::Response(r) if r.error.is_some()));
        let root = tempfile::tempdir()?;
        let args = Args::parse_from(["zed-unreal", "serve"]);
        for name in ["A.uproject", "B.uproject"] {
            let path = root.path().join(name);
            std::fs::write(&path, "{}")?;
            let uri = Url::from_file_path(path).unwrap();
            session
                .open
                .insert(uri.clone(), Document::open(&uri, &args).unwrap());
        }
        let select = |session: &mut Session<'_>, title: &str| {
            let Message::Request(prompt) = client.receiver.try_recv().unwrap() else {
                panic!("expected picker")
            };
            session
                .selected(Response::new_ok(prompt.id, json!({"title":title})))
                .unwrap()
        };
        assert!(session.request(request(SELECT))?.is_none());
        assert!(matches!(client.receiver.try_recv()?, Message::Response(r) if r.error.is_none()));
        let (doc, action) = select(&mut session, "B.uproject");
        assert!(doc.project.ends_with("B.uproject"));
        assert_eq!(action, Operation::Select);
        session.select_config(&doc)?;
        let job = select(&mut session, "DebugGame");
        assert_eq!(job.1, Operation::Switch(Configuration::DebugGame));
        let command = index_command(&job, &args)?;
        assert!(command.get_args().any(|arg| arg == "DebugGame"));
        session.open.retain(|_, entry| entry.project == doc.project);
        let job = session.request(request(REINDEX))?.unwrap();
        assert_eq!(
            index_command(&job, &args)?.get_args().next().unwrap(),
            "refresh"
        );
        Ok(())
    }
}
