use anyhow::{Context, Result, ensure};
use lsp_server::Message;
use lsp_types::Url;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};
use walkdir::WalkDir;

const TOOL: &str = env!("CARGO_BIN_EXE_zed-unreal");
const PROJECT: &str = "Orbit.uproject";

fn orbit() -> Result<tempfile::TempDir> {
    let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples/Orbit");
    let temp = tempfile::tempdir()?;
    fs::copy(sample.join(PROJECT), temp.path().join(PROJECT))?;
    for entry in WalkDir::new(sample.join("Source")) {
        let entry = entry?;
        let dest = temp.path().join(entry.path().strip_prefix(&sample)?);
        if entry.file_type().is_dir() {
            fs::create_dir(dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(temp)
}

fn companion(action: &str) -> Command {
    let mut command = Command::new(TOOL);
    command.arg(action).env_remove("ZED_UNREAL_TARGET");
    command
}

#[test]
fn server_offers_generation_and_configuration_for_orbit() -> Result<()> {
    let temp = orbit()?;
    let project = temp.path().join(PROJECT);
    let uri = Url::from_file_path(&project).unwrap();
    let mut child = companion("serve")
        .arg("--workspace")
        .arg(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let select = "Unreal: Select Build Configuration";
    let mut input = child.stdin.take().unwrap();
    for message in [
        json!({"id": 1, "method": "initialize", "params": {"capabilities": {}}}),
        json!({"method": "initialized", "params": {}}),
        json!({"method": "textDocument/didOpen", "params": {"textDocument": {
            "uri": uri, "languageId": "Unreal Project", "version": 1,
            "text": fs::read_to_string(project)?
        }}}),
        json!({"id": 2, "method": "textDocument/codeAction", "params": {
            "textDocument": {"uri": uri}, "context": {"diagnostics": []},
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}
        }}),
        json!({"id": 3, "method": "workspace/executeCommand", "params": {"command": select, "arguments": [uri]}}),
        json!({"id": 4, "method": "shutdown"}),
        json!({"method": "exit"}),
    ] {
        serde_json::from_value::<Message>(message)?.write(&mut input)?;
    }
    drop(input);
    let output = child.wait_with_output()?;
    ensure!(output.status.success(), "serve exited {}", output.status);
    let mut stdout = output.stdout.as_slice();
    let mut next = || -> Result<Value> {
        let message = Message::read(&mut stdout)?.context("Missing language server message")?;
        Ok(serde_json::to_value(message)?)
    };
    let capabilities = &next()?["result"]["capabilities"];
    assert_eq!(capabilities["codeActionProvider"], true);
    let commands = &capabilities["executeCommandProvider"]["commands"];
    assert_eq!(commands, &json!(["Unreal: Reindex C++", select]));
    let generate = next()?;
    assert_eq!(generate["method"], "window/showMessageRequest");
    assert_eq!(generate["params"]["actions"][0]["title"], "Generate");
    let actions = next()?;
    assert_eq!(actions["id"], 2);
    assert_eq!(actions["result"].as_array().unwrap().len(), 2);
    for (action, title) in actions["result"]
        .as_array()
        .unwrap()
        .iter()
        .zip(commands.as_array().unwrap())
    {
        assert_eq!(&action["title"], title);
        assert_eq!(&action["command"], title);
        assert_eq!(action["arguments"], json!([uri]));
    }
    let response = next()?;
    assert_eq!(response["id"], 3);
    assert!(response.get("error").is_none(), "{response}");
    let picker = next()?;
    assert_eq!(picker["method"], "window/showMessageRequest");
    let actions = picker["params"]["actions"].as_array().unwrap();
    for title in ["Development", "DebugGame"] {
        assert!(actions.iter().any(|action| action["title"] == title));
    }
    Ok(())
}

fn check_workspace(root: &Path, config: &str, source: &str) -> Result<()> {
    let read = |file: &str| -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            root.join(".zed").join(file),
        )?)?)
    };
    assert_eq!(read("unreal.json")?["configuration"], config);
    let settings = read("settings.json")?;
    let args = &settings["lsp"]["clangd"]["binary"]["arguments"];
    let db = args
        .as_array()
        .unwrap()
        .iter()
        .find_map(|arg| arg.as_str()?.strip_prefix("--compile-commands-dir="))
        .context("Missing clangd database path")?;
    let db = Path::new(db);
    assert!(db.ends_with(Path::new("OrbitEditor").join(config)));
    let entries: Vec<Value> = serde_json::from_slice(&fs::read(db.join("compile_commands.json"))?)?;
    let file = root.join(source);
    assert!(
        entries
            .iter()
            .any(|entry| entry["file"].as_str().map(Path::new) == Some(&file)),
        "{} missing from {}",
        file.display(),
        db.display()
    );

    let tasks = read("tasks.json")?;
    let tasks = tasks.as_array().unwrap();
    assert_eq!(tasks.len(), 6);
    for action in [
        "build",
        "run-editor",
        "run-editor --no-build",
        "run-game",
        "run-game --no-build",
    ] {
        let command = format!("& $env:ZED_UNREAL_TOOL {action}; exit $LASTEXITCODE");
        let task = tasks
            .iter()
            .find(|t| t["command"] == command)
            .with_context(|| format!("Missing {action} task"))?;
        assert_eq!(
            Path::new(task["env"]["ZED_UNREAL_TOOL"].as_str().unwrap()),
            Path::new(TOOL)
        );
        assert_eq!(task["env"]["ZED_UNREAL_TARGET"], "OrbitEditor");
        assert_eq!(task["env"]["ZED_UNREAL_PROJECT"], PROJECT);
    }
    let debug = read("debug.json")?;
    let launches = debug.as_array().unwrap();
    assert_eq!(launches.len(), 2);
    for (name, game) in [("Editor", false), ("Game (Editor)", true)] {
        let label = format!("Unreal: Orbit / Debug {name}");
        let launch = launches
            .iter()
            .find(|l| l["label"] == label)
            .context(label)?;
        assert_eq!(launch["adapter"], "CodeLLDB");
        assert_eq!(
            launch["args"].as_array().unwrap().contains(&json!("-game")),
            game
        );
        assert_eq!(
            Path::new(launch["build"]["env"]["ZED_UNREAL_TOOL"].as_str().unwrap()),
            Path::new(TOOL)
        );
        assert_eq!(
            launch["build"]["command"],
            "& $env:ZED_UNREAL_TOOL rebuild; exit $LASTEXITCODE"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires Unreal Engine 5.8+ and the Windows C++ toolchain"]
fn generate_reindex_and_switch_orbit_configuration() -> Result<()> {
    let temp = orbit()?;
    let root = dunce::canonicalize(temp.path())?;
    let run = |action: &str, args: &[&str]| -> Result<()> {
        let status = companion(action)
            .arg("--project")
            .arg(&root)
            .args(args)
            .status()?;
        ensure!(status.success(), "{action} exited {status}");
        Ok(())
    };
    run("configure", &[])?;
    check_workspace(&root, "Development", "Source/Orbit/Orbit.cpp")?;

    let new_source = "Source/Orbit/Added.cpp";
    fs::write(root.join(new_source), "#include \"OrbitBeacon.h\"\n")?;
    run("refresh", &[])?;
    check_workspace(&root, "Development", new_source)?;
    run("configure", &["--config", "DebugGame"])?;
    check_workspace(&root, "DebugGame", new_source)
}
