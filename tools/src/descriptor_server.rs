use crate::{
    Args, engine, job,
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
const REFRESH: &str = "Unreal: Refresh Workspace";
const ACTIONS: [&str; 3] = [REINDEX, SELECT, REFRESH];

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Generate,
    Upgrade,
    Refresh,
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
                if self.open.insert(uri, doc.clone()).is_some() {
                    return Ok(());
                }
                let (title, operation, message) = match workspace::setup(&doc.root, &doc.project) {
                    Ok(workspace::Setup::New) => (
                        "Generate",
                        Operation::Generate,
                        "Generate Unreal tasks, debug profiles and C++ compile commands?",
                    ),
                    Ok(workspace::Setup::Outdated) => (
                        "Upgrade",
                        Operation::Upgrade,
                        "Upgrade this Unreal workspace and prepare a fresh C++ index with standalone clangd?",
                    ),
                    Ok(workspace::Setup::Current) => return Ok(()),
                    Err(error) => return self.status(&format!("{error:#}")),
                };
                self.prompt(
                    MessageType::INFO,
                    message.into(),
                    Choices::from([(title.into(), (doc, operation))]),
                )?;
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
        Ok(ACTIONS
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
            REFRESH => Operation::Refresh,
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
        .arg(match operation {
            Operation::Upgrade | Operation::Refresh | Operation::Reindex => "refresh",
            _ => "configure",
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
            commands: ACTIONS.into_iter().map(String::from).collect(),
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
                        Operation::Upgrade => session.status("Unreal workspace upgraded.")?,
                        Operation::Refresh => session.status("Unreal workspace refreshed.")?,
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
        session.status(match job.1 {
            Operation::Upgrade => "Upgrading Unreal workspace...",
            Operation::Refresh => "Refreshing Unreal workspace...",
            _ => "Preparing Unreal C++ compile commands...",
        })?;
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
    fn bundled_clangd_prompts_for_upgrade_and_current_setup_opens_silently() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("Orbit.uproject");
        std::fs::write(&project, "{}")?;
        std::fs::create_dir(temp.path().join(".zed"))?;
        let uri = Url::from_file_path(&project).unwrap();
        let args = Args::parse_from(["zed-unreal", "serve"]);
        let (server, client) = Connection::memory();
        let mut session = Session {
            connection: &server,
            open: HashMap::new(),
            prompts: ReqQueue::default(),
        };
        let open = |distribution: &str| -> Result<Notification> {
            let path = crate::files::data_dir()?
                .join(distribution)
                .join("bin/clangd.exe");
            std::fs::write(temp.path().join(".zed/settings.json"), json!({
                "lsp":{"clangd":{"binary":{"path":path,"arguments":["--compile-commands-dir=build"]}}}
            }).to_string())?;
            Ok(Notification::new(
                DidOpenTextDocument::METHOD.into(),
                json!({
                    "textDocument":{"uri":uri,"languageId":"Unreal Project","version":1,"text":"{}"}
                }),
            ))
        };
        session.notification(open("LLVM-20.1.8")?, &args)?;
        let Message::Request(prompt) = client.receiver.try_recv()? else {
            panic!("expected upgrade prompt");
        };
        assert_eq!(
            prompt.params["actions"],
            json!([{"title":"Upgrade"},{"title":"Not now"}])
        );
        let job = session
            .selected(Response::new_ok(prompt.id, json!({"title":"Upgrade"})))
            .unwrap();
        assert_eq!(job.1, Operation::Upgrade);
        assert_eq!(
            index_command(&job, &args)?.get_args().next().unwrap(),
            "refresh"
        );
        session.open.clear();
        session.notification(open("clangd-20.1.8")?, &args)?;
        assert!(client.receiver.try_recv().is_err());
        let job = session.command(json!({"command":REFRESH,"arguments":[uri]}))?;
        assert_eq!(job.1, Operation::Refresh);
        assert_eq!(
            index_command(&job, &args)?.get_args().next().unwrap(),
            "refresh"
        );
        Ok(())
    }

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
