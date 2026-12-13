use crate::{
    engine::Target,
    index::{Database, LaunchSettings},
};
use anyhow::{Context, Result};
use jsonc_parser::{
    ParseOptions,
    cst::{CstInputValue as Value, CstObject, CstRootNode},
    json,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const PROJECT_COMMAND: &str = "& $env:ZED_UNREAL_TOOL $env:ZED_UNREAL_ACTION; exit $LASTEXITCODE";
const DATABASE_ARG: &str = "--compile-commands-dir=";
const DISABLE_JIT: &str = "settings set plugin.jit-loader.gdb.enable off";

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
        crate::files::publish(path, updated.as_bytes())?;
    }
    Ok(())
}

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
                    if key == "initCommands"
                        && let Some(commands) = object.array_value(&key)
                    {
                        let configured = commands
                            .elements()
                            .into_iter()
                            .filter_map(|node| node.as_string_lit()?.decoded_value().ok())
                            .any(|cmd| cmd.contains("plugin.jit-loader.gdb.enable"));
                        if !configured {
                            commands.insert(0, DISABLE_JIT.into());
                        }
                        continue;
                    }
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

pub fn configured_database(root: &Path, clangd: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(root.join(".zed/settings.json")).ok()?;
    let settings = CstRootNode::parse(&text, &ParseOptions::default())
        .ok()?
        .to_serde_value()?;
    let binary = &settings["lsp"]["clangd"]["binary"];
    if Path::new(binary["path"].as_str()?) != clangd {
        return None;
    }
    let args = binary["arguments"].as_array()?;
    args.iter().find_map(|arg| {
        let path = arg.as_str()?.strip_prefix(DATABASE_ARG)?;
        Some(root.join(path))
    })
}

fn option_name(arg: &str) -> &str {
    let flag = arg.trim_start_matches('-');
    // LLVM accepts -j4, -j=4 and -j 4.
    if flag
        .strip_prefix('j')
        .is_some_and(|n| n.parse::<u32>().is_ok())
    {
        return "j";
    }
    flag.split_once('=').map_or(flag, |(name, _)| name)
}

fn settings(path: &Path, clangd: &Path, db: &Path) -> Result<()> {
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
        // Engine headers sit outside the project .clangd search path.
        let database = format!("{DATABASE_ARG}{}", db.display());
        let mut installed = false;
        let mut defaults = vec!["--pch-storage=memory", "--clang-tidy=false", "-j=4"];
        let mut skip_value = false;
        for arg in args.elements() {
            let Some(lit) = arg.as_string_lit() else {
                continue;
            };
            let value = lit.decoded_value()?;
            if std::mem::take(&mut skip_value) && !value.starts_with('-') {
                lit.remove();
            } else if option_name(&value) == "compile-commands-dir" {
                skip_value = !value.contains('=');
                if installed {
                    lit.remove();
                } else if value != database {
                    lit.replace_with(database.clone().into());
                }
                installed = true;
            } else {
                defaults.retain(|arg| option_name(arg) != option_name(&value));
            }
        }
        if !installed {
            args.append(database.into());
        }
        for default in defaults {
            args.append(default.into());
        }
        Ok(())
    })
}

pub fn configure(
    root: &Path,
    project: &Path,
    launch: LaunchSettings,
    targets: &[Target],
    selected: &Target,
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
    let mut task = |title: &str, command: &str, env: Value, replace: bool| {
        let label = format!("{prefix} {title}");
        let mut definition = json!({
            "label": (label.as_str()),
            "command": command,
            "cwd": "$ZED_WORKTREE_ROOT",
            "env": env,
            "shell": {"program": "powershell.exe"},
            "save": "all",
            "reveal": "always",
            "show_command": false
        });
        if replace && let Value::Object(fields) = &mut definition {
            fields.push(("allow_concurrent_runs".into(), true.into()));
        }
        tasks.insert(label, definition);
    };

    let tool = std::env::current_exe()?;
    let companion = |action: &str, target: &str| {
        json!({
            "ZED_UNREAL_TOOL": (tool.to_string_lossy().as_ref()),
            "ZED_UNREAL_ACTION": action,
            "ZED_UNREAL_PROJECT": (relative.as_str()),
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
            false,
        );
    }
    task(
        "Refresh C++ index",
        PROJECT_COMMAND,
        companion("refresh", &selected.name),
        true,
    );

    task(
        "Lint current C++ file",
        "& $env:ZED_UNREAL_TIDY -p $env:ZED_UNREAL_DB $env:ZED_UNREAL_FILE; exit $LASTEXITCODE",
        json!({
            "ZED_UNREAL_TIDY": (db.llvm.bin("clang-tidy.exe").to_string_lossy().as_ref()),
            "ZED_UNREAL_DB": (db.dir.to_string_lossy().as_ref()),
            "ZED_UNREAL_FILE": "$ZED_FILE"
        }),
        false,
    );
    if selected.kind == "Editor" {
        task(
            "Open Unreal Editor",
            "& $env:ZED_UNREAL_EDITOR $env:ZED_UNREAL_PROJECT",
            json!({"ZED_UNREAL_EDITOR": (launch.binary_path.as_str()), "ZED_UNREAL_PROJECT": (project.to_string_lossy().as_ref())}),
            false,
        );
    }
    entries(&directory.join("tasks.json"), &relative, tasks)?;

    let label = format!("{prefix} Debug {}", selected.kind);
    let build = format!("{prefix} Build {}", selected.name);
    let cwd = project.parent().unwrap().to_string_lossy().into_owned();
    let debug = json!({
        "label": (label.as_str()),
        "adapter": "CodeLLDB",
        "initCommands": [DISABLE_JIT],
        "request": "launch",
        "program": (launch.binary_path),
        "args": (launch.arguments),
        "cwd": cwd,
        "build": build
    });
    entries(
        &directory.join("debug.json"),
        &relative,
        BTreeMap::from([(label, debug)]),
    )?;
    settings(
        &directory.join("settings.json"),
        &db.llvm.bin("clangd.exe"),
        &db.dir,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_files_use_native_preambles_and_respect_user_options() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join(".zed/settings.json");
        fs::create_dir(path.parent().unwrap())?;
        let clangd = Path::new("C:/LLVM/bin/clangd.exe");
        let db = temp.path().join("Project With Spaces");
        let arg = format!("--compile-commands-dir={}", db.display());
        settings(&path, clangd, &db)?;
        assert_eq!(configured_database(temp.path(), clangd), Some(db.clone()));
        let defaults: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(
            defaults["lsp"]["clangd"]["binary"]["arguments"],
            serde_json::json!([arg, "--pch-storage=memory", "--clang-tidy=false", "-j=4"])
        );
        fs::write(
            &path,
            r#"{"lsp":{"clangd":{"binary":{"arguments":["-pch-storage=disk","--compile-commands-dir=old","--clang-tidy","-compile-commands-dir","old","-j8"]}}}}"#,
        )?;
        settings(&path, clangd, &db)?;
        let updated = fs::read(&path)?;
        settings(&path, clangd, &db)?;
        assert_eq!(updated, fs::read(&path)?);
        let custom: serde_json::Value = serde_json::from_slice(&updated)?;
        assert_eq!(
            custom["lsp"]["clangd"]["binary"]["arguments"],
            serde_json::json!(["-pch-storage=disk", arg, "--clang-tidy", "-j8"])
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
