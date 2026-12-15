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
    CodeActionParams, CodeActionProviderCapability, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, ExecuteCommandOptions, ExecuteCommandParams, MessageActionItem,
    MessageType, ServerCapabilities, ShowMessageParams, ShowMessageRequestParams,
    TextDocumentSyncCapability, TextDocumentSyncOptions, Url,
    notification::{DidCloseTextDocument, DidOpenTextDocument, Notification as _, ShowMessage},
    request::{CodeActionRequest, ExecuteCommand, Request as _, ShowMessageRequest},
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
                        "Generate Unreal tasks, debug profiles and C++ compile commands? This downloads the engine's preferred LLVM if needed.".into(),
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

    fn actions(&self, params: serde_json::Value) -> Result<Vec<lsp_types::Command>> {
        let params: CodeActionParams = serde_json::from_value(params)?;
        let uri = params.text_document.uri;
        // Never run workspace operations as part of a filtered action such as fix-all on save.
        if params.context.only.is_some() || !self.open.contains_key(&uri) {
            return Ok(Vec::new());
        }
        Ok([REINDEX, SELECT]
            .into_iter()
            .map(|title| lsp_types::Command {
                title: title.into(),
                command: title.into(),
                arguments: Some(vec![uri.as_str().into()]),
            })
            .collect())
    }

    fn command(&self, params: serde_json::Value) -> Result<Job> {
        let params: ExecuteCommandParams = serde_json::from_value(params)?;
        let operation = match params.command.as_str() {
            REINDEX => Operation::Reindex,
            SELECT => Operation::Select,
            _ => anyhow::bail!("Unknown command: {}", params.command),
        };
        let doc = match params.arguments.as_slice() {
            [uri] => self.open.get(&serde_json::from_value::<Url>(uri.clone())?),
            [] if self.open.len() == 1 => self.open.values().next(),
            _ => None,
        }
        .context("Run this action from the open .uproject with Ctrl+.")?;
        Ok((doc.clone(), operation))
    }

    fn request(&self, request: Request) -> Result<Option<Job>> {
        let id = request.id;
        let mut job = None;
        let response = match request.method.as_str() {
            CodeActionRequest::METHOD => self
                .actions(request.params)
                .map(|actions| Response::new_ok(id.clone(), actions)),
            ExecuteCommand::METHOD => self.command(request.params).map(|selected| {
                job = Some(selected);
                Response::new_ok(id.clone(), ())
            }),
            _ => Ok(Response::new_err(
                id.clone(),
                ErrorCode::MethodNotFound as i32,
                "Method not supported".into(),
            )),
        }
        .unwrap_or_else(|error| {
            Response::new_err(id, ErrorCode::InvalidParams as i32, error.to_string())
        });
        self.connection.sender.send(response.into())?;
        Ok(job)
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
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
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
                    Err(error) => session.prompt(MessageType::ERROR, format!("Unreal workspace setup failed. {error:#}"),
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
    fn actions_target_the_open_descriptor_that_requested_them() -> Result<()> {
        let (server, client) = Connection::memory();
        let mut session = Session {
            connection: &server,
            open: HashMap::new(),
            prompts: ReqQueue::default(),
        };
        let request = |command, uri: &Url| {
            Request::new(
                1.into(),
                ExecuteCommand::METHOD.into(),
                json!({"command":command, "arguments": [uri]}),
            )
        };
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
        let uri = Url::from_file_path(root.path().join("B.uproject")).unwrap();
        let (doc, action) = session.request(request(SELECT, &uri))?.unwrap();
        assert!(matches!(client.receiver.try_recv()?, Message::Response(r) if r.error.is_none()));
        assert!(doc.project.ends_with("B.uproject"));
        assert_eq!(action, Operation::Select);
        session.select_config(&doc)?;
        let Message::Request(prompt) = client.receiver.try_recv()? else {
            panic!("expected configuration picker")
        };
        let job = session
            .selected(Response::new_ok(prompt.id, json!({"title":"DebugGame"})))
            .unwrap();
        assert_eq!(job.1, Operation::Switch(Configuration::DebugGame));
        let command = index_command(&job, &args)?;
        assert!(command.get_args().any(|arg| arg == "DebugGame"));
        let job = session.request(request(REINDEX, &uri))?.unwrap();
        assert_eq!(job.0.project, doc.project);
        assert!(matches!(client.receiver.try_recv()?, Message::Response(r) if r.error.is_none()));
        session.open.remove(&uri);
        assert!(session.request(request(REINDEX, &uri))?.is_none());
        assert!(matches!(client.receiver.try_recv()?, Message::Response(r) if r.error.is_some()));
        assert_eq!(
            index_command(&job, &args)?.get_args().next().unwrap(),
            "refresh"
        );
        Ok(())
    }
}
