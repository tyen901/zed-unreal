use crate::{Args, engine, index, job, llvm::Llvm, workspace, workspace_root};
use anyhow::{Context, Result};
use crossbeam_channel::{Sender, select};
use lsp_server::{Connection, Message, Notification, ReqQueue};
use lsp_types::{
    DidOpenTextDocumentParams, MessageActionItem, MessageType, ServerCapabilities,
    ShowMessageParams, ShowMessageRequestParams, TextDocumentSyncCapability,
    TextDocumentSyncOptions,
    notification::{DidOpenTextDocument, Notification as _, ShowMessage},
    request::{Request as _, ShowMessageRequest},
};
use serde_json::to_value;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const GENERATE: &str = "Generate";
const RETRY: &str = "Retry";
const DECLINE: &str = "Not now";

struct Setup {
    project: PathBuf,
    root: PathBuf,
}

fn ready(project: &Path, root: &Path, args: &Args) -> Result<bool> {
    let descriptor: engine::Descriptor = crate::files::read_json(project)?;
    let engine = descriptor.engine(project, args.engine.as_deref())?;
    let llvm = Llvm::preferred(&engine)?;
    let clangd = llvm.bin("clangd.exe");
    let Some(path) = workspace::configured_database(root, &clangd) else {
        return Ok(false);
    };
    let Some(targets) = engine.cached_targets() else {
        return Ok(false);
    };
    let target = engine::pick(&targets, args.target.as_deref())?;
    let config = args.config.as_deref().unwrap_or("Development");
    let output = engine.cache_dir.join(&target.name).join(config);
    let db = index::Database::resolve(llvm, project, &output);
    Ok(path == db.dir && clangd.is_file() && db.available())
}

fn configure(sender: Sender<(Setup, Result<bool>)>, setup: Setup, args: &Args) -> Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("configure")
        .arg("--project")
        .arg(&setup.project)
        .arg("--workspace")
        .arg(&setup.root)
        .stdin(Stdio::null());
    if let Some(engine) = &args.engine {
        command.arg("--engine").arg(engine);
    }
    if let Some(target) = &args.target {
        command.arg("--target").arg(target);
    }
    if let Some(config) = &args.config {
        command.arg("--config").arg(config);
    }

    std::thread::spawn(move || {
        let result = match command.output().context("Starting Unreal workspace setup") {
            Ok(output) if output.status.code() == Some(job::CANCELLED) => Ok(false),
            Ok(output) if output.status.success() => Ok(true),
            Ok(output) => Err(anyhow::anyhow!(
                "{} {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            Err(error) => Err(error),
        };
        let _ = sender.send((setup, result));
    });
    Ok(())
}

fn prompt(message: String, typ: MessageType, action: &str) -> ShowMessageRequestParams {
    ShowMessageRequestParams {
        typ,
        message,
        actions: Some(
            [action, DECLINE]
                .into_iter()
                .map(|title| MessageActionItem {
                    title: title.into(),
                    properties: HashMap::new(),
                })
                .collect(),
        ),
    }
}

fn status(connection: &Connection, message: &str) -> Result<()> {
    connection.sender.send(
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

fn opened_project(params: serde_json::Value, args: &Args) -> Option<Setup> {
    let opened: DidOpenTextDocumentParams = serde_json::from_value(params).ok()?;
    let path = opened.text_document.uri.to_file_path().ok()?;
    let project = engine::descriptor(&path).ok()?;
    let root = workspace_root(args.workspace.as_deref(), &project).ok()?;
    Some(Setup { project, root })
}

pub fn serve(args: &Args) -> Result<()> {
    let (connection, threads) = Connection::stdio();
    connection.initialize(to_value(ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                ..Default::default()
            },
        )),
        ..Default::default()
    })?)?;

    let mut pending = HashSet::new();
    let mut requests = ReqQueue::<(), _>::default();
    let (results, finished) = crossbeam_channel::unbounded::<(Setup, Result<bool>)>();
    loop {
        let event = select! {
            recv(connection.receiver) -> message => match message {
                Ok(message) => message,
                Err(_) => break,
            },
            recv(finished) -> result => {
                let (setup, result) = result?;
                match result {
                    Ok(completed) => {
                        pending.remove(&setup.project);
                        if completed {
                            status(&connection, "Compile commands ready. Open a C++ file to start clangd indexing.")?;
                        }
                    }
                    Err(error) => {
                        let request = requests.outgoing.register(
                            ShowMessageRequest::METHOD.into(),
                            prompt(format!("Unreal setup failed. {error:#}"), MessageType::ERROR, RETRY),
                            (setup, RETRY),
                        );
                        connection.sender.send(request.into())?;
                    }
                }
                continue;
            }
        };
        match event {
            Message::Request(request) => {
                if connection.handle_shutdown(&request)? {
                    break;
                }
                connection.sender.send(
                    lsp_server::Response::new_err(
                        request.id,
                        lsp_server::ErrorCode::MethodNotFound as i32,
                        "Method not supported".into(),
                    )
                    .into(),
                )?;
            }
            Message::Notification(event) if event.method == DidOpenTextDocument::METHOD => {
                let Some(setup) = opened_project(event.params, args) else {
                    continue;
                };
                if pending.contains(&setup.project)
                    || ready(&setup.project, &setup.root, args).unwrap_or(false)
                {
                    continue;
                }
                pending.insert(setup.project.clone());
                let request = requests.outgoing.register(
                    ShowMessageRequest::METHOD.into(),
                    prompt(
                        "Generate the Unreal C++ index? This downloads the engine's preferred LLVM if needed.".into(),
                        MessageType::INFO,
                        GENERATE,
                    ),
                    (setup, GENERATE),
                );
                connection.sender.send(request.into())?;
            }
            Message::Response(response) => {
                if let Some((setup, action)) = requests.outgoing.complete(response.id) {
                    let accepted = response
                        .result
                        .and_then(|value| serde_json::from_value::<MessageActionItem>(value).ok())
                        .is_some_and(|choice| choice.title == action);
                    if accepted {
                        status(
                            &connection,
                            "Preparing Unreal C++ compile commands and installing LLVM if needed...",
                        )?;
                        configure(results.clone(), setup, args)?;
                    } else {
                        pending.remove(&setup.project);
                    }
                }
            }
            Message::Notification(_) => {}
        }
    }
    drop(connection);
    threads.join()?;
    Ok(())
}
