use crate::{
    engine::{Engine, Target},
    index::Database,
};
use anyhow::{Context, Result};
use jsonc_parser::{
    ParseOptions,
    cst::{CstInputValue as Value, CstObject, CstRootNode},
    json,
};
use std::{collections::BTreeMap, fs, path::Path};

const PROJECT_COMMAND: &str = "& $env:ZED_UNREAL_TOOL $env:ZED_UNREAL_ACTION; exit $LASTEXITCODE";

fn edit(path: &Path, default: &str, apply: impl FnOnce(&CstRootNode) -> Result<()>) -> Result<()> {
    let original = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => default.to_owned(),
        Err(error) => return Err(error.into()),
    };
    let original = original.trim_start_matches('\u{feff}');
    let doc = CstRootNode::parse(original, &ParseOptions::default())
        .with_context(|| format!("Invalid JSONC at {}", path.display()))?;
    apply(&doc)?;
    let updated = doc.to_string();
    if updated != original {
        fs::write(path, updated).with_context(|| format!("Writing {}", path.display()))?;
    }
    Ok(())
}

// Update only the keys owned by the extension. In particular, keep user env and shell options.
fn set(object: &CstObject, key: &str, value: Value) {
    match (object.get(key), value) {
        (Some(prop), Value::Object(fields)) => {
            let nested = prop.object_value_or_set();
            for (key, value) in fields {
                set(&nested, &key, value);
            }
        }
        (Some(prop), value) => prop.set_value(value),
        (None, value) => {
            object.append(key, value);
        }
    }
}

fn entries(path: &Path, project: &str, mut wanted: BTreeMap<String, Value>) -> Result<()> {
    edit(path, "[]\n", |doc| {
        let array = doc
            .array_value()
            .context("Zed tasks and launch configs must be arrays")?;
        for object in array.elements().into_iter().filter_map(|n| n.as_object()) {
            let Some(existing) = object.to_serde_value() else {
                continue;
            };
            let Some(label) = existing["label"].as_str() else {
                continue;
            };
            if let Some(Value::Object(fields)) = wanted.remove(label) {
                for (key, value) in fields {
                    set(&object, &key, value);
                }
            } else if existing["command"] == PROJECT_COMMAND
                && existing["env"]["ZED_UNREAL_ACTION"] == "build"
                && existing["env"]["ZED_UNREAL_PROJECT"] == project
            {
                object.remove();
            }
        }
        for value in wanted.into_values() {
            array.append(value);
        }
        Ok(())
    })
}

fn settings(path: &Path, clangd: &Path) -> Result<()> {
    edit(path, "{}\n", |doc| {
        let object = doc
            .object_value()
            .context("Zed settings must be an object")?;
        let cpp = object
            .object_value_or_create("languages")
            .and_then(|l| l.object_value_or_create("C++"))
            .context("C++ language settings must be an object")?;
        if cpp.get("semantic_tokens").is_none() {
            cpp.append("semantic_tokens", "combined".into());
        }
        let mut binary = object;
        for key in ["lsp", "clangd", "binary"] {
            binary = binary
                .object_value_or_create(key)
                .with_context(|| format!("settings key {key} is not an object"))?;
        }
        set(
            &binary,
            "path",
            clangd.to_string_lossy().into_owned().into(),
        );
        let args = binary
            .array_value_or_create("arguments")
            .context("clangd arguments must be an array")?;
        // clangd schedules each open file separately from its lower-priority
        // background queue. Keep the reusable preambles for those files in RAM.
        let configured: Vec<_> = args
            .elements()
            .into_iter()
            .filter_map(|arg| arg.as_string_lit()?.decoded_value().ok())
            .collect();
        for (option, value) in [("pch-storage", "memory"), ("clang-tidy", "false")] {
            if !configured
                .iter()
                .any(|arg| arg.trim_start_matches('-').split('=').next() == Some(option))
            {
                args.append(format!("--{option}={value}").into());
            }
        }
        Ok(())
    })
}

pub fn configure(
    root: &Path,
    project: &Path,
    engine: &Engine,
    targets: &[Target],
    index_target: &str,
    config: &str,
    db: &Database,
) -> Result<()> {
    let relative = project
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/");
    let name = Path::new(&relative).with_extension("");
    let prefix = format!("Unreal: {} /", name.display());
    let directory = root.join(".zed");
    fs::create_dir_all(&directory)?;
    let mut tasks = BTreeMap::new();
    let mut task = |title: &str, command: &str, env: Value| {
        let label = format!("{prefix} {title}");
        tasks.insert(
            label.clone(),
            json!({
                "label": label,
                "command": command,
                "cwd": "$ZED_WORKTREE_ROOT",
                "env": env,
                "shell": {"program": "powershell.exe"},
                "save": "all",
                "reveal": "always",
                "show_command": false
            }),
        );
    };

    let tool = std::env::current_exe()?;
    let tool = tool.to_string_lossy();
    let tool: &str = tool.as_ref();
    let relative_project = relative.as_str();
    let companion = |action: &str, target: &str| {
        json!({
            "ZED_UNREAL_TOOL": tool,
            "ZED_UNREAL_ACTION": action,
            "ZED_UNREAL_PROJECT": relative_project,
            "ZED_UNREAL_CONFIG": config,
            "ZED_UNREAL_WORKSPACE": "$ZED_WORKTREE_ROOT",
            "ZED_UNREAL_TARGET": target
        })
    };
    for target in targets {
        task(
            &format!("Build {}", target.name),
            PROJECT_COMMAND,
            companion("build", &target.name),
        );
    }
    task(
        "Refresh C++ index",
        PROJECT_COMMAND,
        companion("refresh", index_target),
    );

    let tidy = db.llvm.bin("clang-tidy.exe").to_string_lossy().into_owned();
    let database = db.dir.to_string_lossy().into_owned();
    task(
        "Lint current C++ file",
        "& $env:ZED_UNREAL_TIDY -p $env:ZED_UNREAL_DB $env:ZED_UNREAL_FILE; exit $LASTEXITCODE",
        json!({
            "ZED_UNREAL_TIDY": tidy,
            "ZED_UNREAL_DB": database,
            "ZED_UNREAL_FILE": "$ZED_FILE"
        }),
    );
    let program = engine.editor().to_string_lossy().into_owned();
    let editor = program.as_str();
    let descriptor = project.to_string_lossy().into_owned();
    let absolute_project = descriptor.as_str();
    task(
        "Open Unreal Editor",
        "& $env:ZED_UNREAL_EDITOR $env:ZED_UNREAL_PROJECT",
        json!({"ZED_UNREAL_EDITOR": editor, "ZED_UNREAL_PROJECT": absolute_project}),
    );
    entries(&directory.join("tasks.json"), &relative, tasks)?;

    let label = format!("{prefix} Debug Editor");
    let build = format!("{prefix} Build {index_target}");
    let cwd = project.parent().unwrap().to_string_lossy().into_owned();
    let title = label.as_str();
    let debug = json!({
        "label": title,
        "adapter": "CodeLLDB",
        "request": "launch",
        "program": program,
        "args": [descriptor],
        "cwd": cwd,
        "build": build
    });
    entries(
        &directory.join("debug.json"),
        &relative,
        BTreeMap::from([(label, debug)]),
    )?;
    settings(&directory.join("settings.json"), &db.llvm.bin("clangd.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_files_use_native_preambles_and_respect_user_options() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("settings.json");
        let clangd = Path::new("C:/LLVM/bin/clangd.exe");
        settings(&path, clangd)?;
        let defaults: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(
            defaults["lsp"]["clangd"]["binary"]["arguments"],
            serde_json::json!(["--pch-storage=memory", "--clang-tidy=false"])
        );
        fs::write(
            &path,
            r#"{"lsp":{"clangd":{"binary":{"arguments":["-pch-storage=disk","--clang-tidy","-j=4"]}}}}"#,
        )?;
        settings(&path, clangd)?;
        let updated = fs::read(&path)?;
        settings(&path, clangd)?;
        assert_eq!(updated, fs::read(&path)?);
        let custom: serde_json::Value = serde_json::from_slice(&updated)?;
        assert_eq!(
            custom["lsp"]["clangd"]["binary"]["arguments"],
            serde_json::json!(["-pch-storage=disk", "--clang-tidy", "-j=4"])
        );
        Ok(())
    }

    #[test]
    fn updating_owned_jsonc_keeps_user_fields_and_comments() {
        let doc = CstRootNode::parse(
            "{ // user note\n \"env\":{\"CUSTOM\":true,\"TARGET\":\"Old\"},\"other\":7 }",
            &ParseOptions::default(),
        )
        .unwrap();
        let obj = doc.object_value().unwrap();
        set(&obj, "env", json!({"TARGET": "New"}));
        let before = doc.to_string();
        assert!(before.contains("// user note"));
        assert_eq!(
            doc.to_serde_value().unwrap(),
            serde_json::json!({"env":{"CUSTOM":true,"TARGET":"New"},"other":7})
        );
        set(&obj, "env", json!({"TARGET": "New"}));
        assert_eq!(before, doc.to_string());
    }
}
