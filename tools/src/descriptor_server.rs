use crate::{
    Configuration, engine, generated_root, index::database_available, workspace, workspace_root,
};
use anyhow::{Context, Result};
use lsp_server::{Connection, Message, Notification, Request};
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
const DECLINE: &str = "Not now";

fn ready(
    project: &Path,
    engine: Option<&Path>,
    target: Option<&str>,
    config: Option<Configuration>,
) -> bool {
    let Some(folder) = project.parent() else {
        return false;
    };
    if let Some(path) = workspace::configured_database(project) {
        if path == folder || path == folder.join("build") {
            return database_available(&path);
        }
        let Ok(engine) = engine::Engine::resolve(project, engine) else {
            return false;
        };
        let root = generated_root(&engine, project);
        return path.strip_prefix(root).is_ok_and(|variant| {
            let mut parts = variant.iter();
            let selected = parts.next();
            let configuration = parts.next();
            selected.is_some()
                && configuration.is_some()
                && parts.next().is_none()
                && target.is_none_or(|t| selected.is_some_and(|s| s.eq_ignore_ascii_case(t)))
                && config.is_none_or(|c| {
                    configuration.is_some_and(|s| s.eq_ignore_ascii_case(c.as_str()))
                })
                && database_available(&path)
        });
    }
    database_available(folder) || database_available(&folder.join("build"))
}

fn refresh(
    connection: &Connection,
    project: &Path,
    workspace: &Path,
    engine: Option<&Path>,
    target: Option<&str>,
    config: Option<Configuration>,
) {
    let sender = connection.sender.clone();
    let notify = move |typ, text| {
        let _ = sender.send(
            Notification::new(
                ShowMessage::METHOD.into(),
                ShowMessageParams { typ, message: text },
            )
            .into(),
        );
    };
    let cli = (|| -> Result<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("refresh")
            .arg("--project")
            .arg(project)
            .arg("--workspace")
            .arg(workspace);
        if let Some(value) = engine {
            command.arg("--engine").arg(value);
        }
        if let Some(value) = target {
            command.arg("--target").arg(value);
        }
        if let Some(value) = config {
            command.arg("--config").arg(value.as_str());
        }
        command.stdin(Stdio::null());
        Ok(command)
    })();
    std::thread::spawn(move || {
        notify(
            MessageType::INFO,
            "Generating the Unreal C++ index...".into(),
        );
        let result =
            cli.and_then(|mut command| command.output().context("Start Unreal index refresh"));
        match result {
            Ok(output) if output.status.success() => {
                notify(MessageType::INFO, "Unreal C++ index ready.".into())
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let details = stdout
                    .lines()
                    .chain(stderr.lines())
                    .filter(|line| !line.trim().is_empty())
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    );
                notify(
                    MessageType::ERROR,
                    format!("Unreal C++ indexing failed. {details}"),
                );
            }
            Err(error) => notify(
                MessageType::ERROR,
                format!("Unreal C++ indexing failed: {error:#}"),
            ),
        }
    });
}

pub fn serve(
    workspace: Option<PathBuf>,
    engine: Option<PathBuf>,
    target: Option<String>,
    config: Option<Configuration>,
) -> Result<()> {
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

    let mut offered = HashSet::new();
    let mut pending = HashMap::new();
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
                if !path.is_file() {
                    continue;
                }
                let Ok(project) = engine::descriptor(&path) else {
                    continue;
                };
                let Ok(root) = workspace_root(workspace.as_deref(), &project) else {
                    continue;
                };
                if offered.contains(&project)
                    || ready(&project, engine.as_deref(), target.as_deref(), config)
                {
                    continue;
                }
                offered.insert(project.clone());
                let id: lsp_server::RequestId = format!("unreal-index/{}", offered.len()).into();
                pending.insert(id.clone(), (project, root));
                connection.sender.send(
                    Request::new(
                        id,
                        ShowMessageRequest::METHOD.into(),
                        ShowMessageRequestParams {
                            typ: MessageType::INFO,
                            message: "Generate the Unreal C++ index?".into(),
                            actions: Some(
                                [GENERATE, DECLINE]
                                    .into_iter()
                                    .map(|title| MessageActionItem {
                                        title: title.into(),
                                        properties: Default::default(),
                                    })
                                    .collect(),
                            ),
                        },
                    )
                    .into(),
                )?;
            }
            Message::Response(response) => {
                if let Some((project, root)) = pending.remove(&response.id)
                    && response
                        .result
                        .and_then(|value| serde_json::from_value::<MessageActionItem>(value).ok())
                        .is_some_and(|choice| choice.title == GENERATE)
                {
                    refresh(
                        &connection,
                        &project,
                        &root,
                        engine.as_deref(),
                        target.as_deref(),
                        config,
                    );
                }
            }
            _ => {}
        }
    }
    drop(connection);
    threads.join()?;
    Ok(())
}
