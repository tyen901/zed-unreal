use crate::{Args, engine, index, workspace_root};
use anyhow::{Context, Result};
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
    path::Path,
    process::{Command, Stdio},
};

const GENERATE: &str = "Generate";
const DECLINE: &str = "Not now";

fn ready(project: &Path, args: &Args) -> bool {
    let Some(folder) = project.parent() else {
        return false;
    };
    let Some(path) = index::configured_database(project) else {
        return index::user_database(folder).is_some();
    };
    if path == folder || path == folder.join("build") {
        return index::database_available(&path);
    }
    let Ok(engine) = engine::read_json::<engine::Descriptor>(project)
        .and_then(|descriptor| descriptor.engine(project, args.engine.as_deref()))
    else {
        return false;
    };
    let root = index::generated_root(&engine, project);
    let Ok(variant) = path.strip_prefix(root) else {
        return false;
    };
    let mut parts = variant.iter();
    let (Some(target), Some(config), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    args.target
        .as_deref()
        .is_none_or(|t| target.eq_ignore_ascii_case(t))
        && args
            .config
            .as_deref()
            .is_none_or(|c| config.eq_ignore_ascii_case(c))
        && index::database_available(&path)
}

fn configure(connection: &Connection, project: &Path, root: &Path, args: &Args) -> Result<()> {
    // The descriptor server's stdout belongs exclusively to the LSP transport.
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("configure")
        .arg("--project")
        .arg(project)
        .arg("--workspace")
        .arg(root)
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

    let sender = connection.sender.clone();
    std::thread::spawn(move || {
        let notify = |typ, message| {
            let _ = sender.send(
                Notification::new(
                    ShowMessage::METHOD.into(),
                    ShowMessageParams { typ, message },
                )
                .into(),
            );
        };
        notify(
            MessageType::INFO,
            "Preparing Unreal C++ compile commands...".into(),
        );
        match command.output().context("Starting Unreal workspace setup") {
            Ok(output) if output.status.success() => notify(
                MessageType::INFO,
                "Compile commands ready. Open a C++ file to start clangd indexing.".into(),
            ),
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let mut details = stdout
                    .lines()
                    .chain(stderr.lines())
                    .rev()
                    .filter(|line| !line.trim().is_empty())
                    .take(5)
                    .collect::<Vec<_>>();
                details.reverse();
                let details = details.join("\n");
                notify(
                    MessageType::ERROR,
                    format!("Unreal setup failed. {details}"),
                );
            }
            Err(error) => notify(
                MessageType::ERROR,
                format!("Unreal setup failed: {error:#}"),
            ),
        }
    });
    Ok(())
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

    let mut seen = HashSet::new();
    let mut requests = ReqQueue::<(), _>::default();
    for event in &connection.receiver {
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
                let Ok(opened) = serde_json::from_value::<DidOpenTextDocumentParams>(event.params)
                else {
                    continue;
                };
                let Ok(path) = opened.text_document.uri.to_file_path() else {
                    continue;
                };
                let Ok(project) = engine::descriptor(&path) else {
                    continue;
                };
                if !seen.insert(project.clone()) || ready(&project, args) {
                    continue;
                }
                let Ok(root) = workspace_root(args.workspace.as_deref(), &project) else {
                    continue;
                };
                let request = requests.outgoing.register(
                    ShowMessageRequest::METHOD.into(),
                    ShowMessageRequestParams {
                        typ: MessageType::INFO,
                        message: "Generate the Unreal C++ index?".into(),
                        actions: Some(
                            [GENERATE, DECLINE]
                                .into_iter()
                                .map(|title| MessageActionItem {
                                    title: title.into(),
                                    properties: HashMap::new(),
                                })
                                .collect(),
                        ),
                    },
                    (project, root),
                );
                connection.sender.send(request.into())?;
            }
            Message::Response(response) => {
                if let Some((project, root)) = requests.outgoing.complete(response.id)
                    && response
                        .result
                        .and_then(|value| serde_json::from_value::<MessageActionItem>(value).ok())
                        .is_some_and(|choice| choice.title == GENERATE)
                {
                    configure(&connection, &project, &root, args)?;
                }
            }
            Message::Notification(_) => {}
        }
    }
    drop(connection);
    threads.join()?;
    Ok(())
}
