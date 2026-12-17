use crate::{
    Project,
    index::{Database, LaunchSettings},
    profile::{Mode, Profile},
};
use anyhow::{Context, Result};
use jsonc_parser::{
    ParseOptions,
    cst::{CstInputValue as Value, CstObject, CstRootNode},
    json,
};
use semver::Version;
use std::{collections::BTreeMap, fs, path::Path};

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

fn entries(path: &Path, mut wanted: BTreeMap<String, Value>) -> Result<()> {
    edit(path, "[]\n", |doc| {
        let array = doc
            .array_value()
            .context("Zed tasks and launch configs must be arrays")?;
        for object in array.elements().into_iter().filter_map(|n| n.as_object()) {
            let Some(label) = object
                .get("label")
                .and_then(|prop| prop.value()?.as_string_lit())
            else {
                continue;
            };
            let Some(Value::Object(fields)) = wanted.remove(&label.decoded_value()?) else {
                continue;
            };
            for (key, value) in fields {
                if key != "initCommands" {
                    set(&object, &key, value);
                }
            }
        }
        for value in wanted.into_values() {
            array.append(value);
        }
        Ok(())
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Setup {
    New,
    Outdated,
    Current,
}

fn read_jsonc(path: &Path) -> Result<serde_json::Value> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(serde_json::Value::Null);
        }
        Err(error) => return Err(error).with_context(|| format!("Reading {}", path.display())),
    };
    let doc = CstRootNode::parse(
        text.trim_start_matches('\u{feff}'),
        &ParseOptions::default(),
    )
    .with_context(|| format!("Invalid JSONC at {}", path.display()))?;
    Ok(doc.to_serde_value().unwrap_or_default())
}

// Inspect generated settings, not the presence of a machine-local index or toolchain.
pub fn setup(root: &Path, project: &Path) -> Result<Setup> {
    let tasks = read_jsonc(&root.join(".zed/tasks.json"))?;
    let mut projects = tasks
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| task["env"]["ZED_UNREAL_PROJECT"].as_str())
        .peekable();
    let has_projects = projects.peek().is_some();
    let generated = projects.any(|path| root.join(path) == project);
    if !generated && (has_projects || project.parent() != Some(root)) {
        return Ok(Setup::New);
    }

    let settings = read_jsonc(&root.join(".zed/settings.json"))?;
    let binary = &settings["lsp"]["clangd"]["binary"];
    let data = crate::files::data_dir()?;
    let server = binary["path"]
        .as_str()
        .map(Path::new)
        .and_then(|path| path.strip_prefix(&data).ok())
        .filter(|path| path.ends_with("bin/clangd.exe"))
        .and_then(|path| path.iter().next()?.to_str());
    if server.is_some_and(|name| name.starts_with("LLVM-")) {
        return Ok(Setup::Outdated);
    }
    let index = data.join("Index");
    let version = binary["arguments"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|arg| {
            let path = Path::new(arg.as_str()?.strip_prefix(DATABASE_ARG)?);
            let version = path.strip_prefix(&index).ok()?.iter().next()?.to_str()?;
            Version::parse(version).ok()
        });
    let current = Version::parse(env!("EXTENSION_VERSION"))?;
    if version.as_ref().is_some_and(|version| version < &current) {
        return Ok(Setup::Outdated);
    }
    if generated || version.is_some() || server.is_some_and(|name| name.starts_with("clangd-")) {
        Ok(Setup::Current)
    } else {
        Ok(Setup::New)
    }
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

fn task_definition(label: &str, command: &str, env: Value) -> Value {
    json!({
        "label": label,
        "command": command,
        "cwd": "$ZED_WORKTREE_ROOT",
        "env": env,
        "shell": {"program": "powershell.exe"},
        "save": "all",
        "reveal": "always",
        "show_command": false
    })
}

fn save_profile(project: &Project<'_>) -> Result<()> {
    let path = Profile::path(project.path);
    fs::create_dir_all(path.parent().unwrap())?;
    edit(&path, "{}\n", |doc| {
        let object = doc
            .object_value()
            .context("Expected an Unreal settings object")?;
        set(
            &object,
            "configuration",
            project.profile.configuration.name().into(),
        );
        for mode in ["editor", "game"] {
            if object.get(mode).is_none() {
                object.append(mode, json!({"arguments": []}));
            }
        }
        Ok(())
    })
}

pub fn configure(
    root: &Path,
    project: &Project<'_>,
    launch: &LaunchSettings,
    db: &Database,
) -> Result<()> {
    let relative = project
        .path
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/");
    let name = Path::new(&relative).with_extension("");
    let prefix = format!("Unreal: {} /", name.display());
    let directory = root.join(".zed");
    fs::create_dir_all(&directory)?;
    let tool = std::env::current_exe()?;
    let target = &project.target.name;
    let companion = |label: &str, action: &str| {
        task_definition(
            label,
            &format!("& $env:ZED_UNREAL_TOOL {action}; exit $LASTEXITCODE"),
            json!({
                "ZED_UNREAL_TOOL": (tool.to_string_lossy().as_ref()),
                "ZED_UNREAL_PROJECT": (relative.as_str()),
                "ZED_UNREAL_TARGET": (target.as_str())
            }),
        )
    };

    let mut tasks = BTreeMap::new();
    let mut task = |title: &str, action: &str| {
        let label = format!("{prefix} {title}");
        let mut definition = companion(&label, action);
        if let Value::Object(fields) = &mut definition {
            fields.push(("tags".into(), json!(["unreal-project-tools"])));
        }
        tasks.insert(label, definition);
    };
    task(&format!("Build {target}"), "build");
    if project.target.kind == "Editor" {
        task("Build and Open Unreal Editor", "run-editor");
        task("Open Unreal Editor", "run-editor --no-build");
        task("Build and Run Game", "run-game");
        task("Run Game", "run-game --no-build");
    }
    let lint = format!("{prefix} Lint current C++ file");
    let definition = task_definition(
        &lint,
        "& $env:ZED_UNREAL_TIDY -p $env:ZED_UNREAL_DB $env:ZED_UNREAL_FILE; exit $LASTEXITCODE",
        json!({
            "ZED_UNREAL_TIDY": (db.llvm.bin("clang-tidy.exe").to_string_lossy().as_ref()),
            "ZED_UNREAL_DB": (db.dir.to_string_lossy().as_ref()),
            "ZED_UNREAL_FILE": "$ZED_FILE"
        }),
    );
    tasks.insert(lint, definition);
    entries(&directory.join("tasks.json"), tasks)?;

    let mut launches = BTreeMap::new();
    let mut debug = |kind: &str, args: Vec<String>| {
        let label = format!("{prefix} Debug {kind}");
        let build = companion(&format!("{prefix} Rebuild {target}"), "rebuild");
        let definition = json!({
            "label": (label.as_str()),
            "adapter": "CodeLLDB",
            "initCommands": [DISABLE_JIT],
            "request": "launch",
            "program": (launch.binary_path.as_str()),
            "args": args,
            "cwd": (project.engine.root.to_string_lossy().as_ref()),
            "build": build
        });
        launches.insert(label, definition);
    };
    if project.target.kind == "Editor" {
        debug("Editor", project.profile.arguments(launch, Mode::Editor));
        debug(
            "Game (Editor)",
            project.profile.arguments(launch, Mode::Game),
        );
    } else {
        debug(&project.target.kind, launch.arguments.clone());
    }
    entries(&directory.join("debug.json"), launches)?;
    settings(&directory.join("settings.json"), &db.llvm.clangd(), &db.dir)?;
    save_profile(project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::{Engine, Target},
        profile::Configuration,
    };

    #[test]
    fn one_profile_drives_tasks_and_debug_launches() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let path = root.join("My Game/Orbit.uproject");
        let engine = Engine {
            root: root.join("Engine Root"),
            version: "5.8".into(),
            cache_dir: root.join("Index"),
        };
        let db = Database::resolve(
            crate::llvm::Llvm {
                root: root.join("LLVM"),
                version: semver::Version::new(20, 1, 8),
            },
            &path,
            &engine.cache_dir,
        );
        let target = Target {
            name: "OrbitEditor".into(),
            kind: "Editor".into(),
            is_default: None,
        };
        let mut project = Project {
            path: &path,
            engine: &engine,
            target: &target,
            profile: Profile::load(&path)?,
        };
        let launch = LaunchSettings {
            binary_path: "UnrealEditor.exe".into(),
            arguments: vec!["My Game/Orbit.uproject".into()],
        };
        configure(root, &project, &launch, &db)?;
        assert_eq!(
            Profile::load(&path)?.configuration,
            Configuration::Development
        );
        let settings = Profile::path(&path);
        fs::write(
            &settings,
            r#"{ // custom flags
            "editor": {"arguments": ["-log"]},
            "game": {"arguments": ["-windowed", "-Name=My Player"]}
        }"#,
        )?;
        project.profile = Profile::load(&path)?;
        project.profile.configuration = Configuration::DebugGame;
        configure(root, &project, &launch, &db)?;
        let saved = Profile::load(&path)?;
        assert_eq!(saved.configuration, Configuration::DebugGame);
        assert!(fs::read_to_string(&settings)?.contains("// custom flags"));
        let tasks: Vec<serde_json::Value> = crate::files::read_json(&root.join(".zed/tasks.json"))?;
        assert_eq!(tasks.len(), 6);
        for (title, action) in [
            ("Build and Open Unreal Editor", "run-editor"),
            ("Open Unreal Editor", "run-editor --no-build"),
            ("Build and Run Game", "run-game"),
            ("Run Game", "run-game --no-build"),
        ] {
            let task = tasks
                .iter()
                .find(|t| t["label"] == format!("Unreal: My Game/Orbit / {title}"))
                .unwrap();
            assert_eq!(
                task["command"],
                format!("& $env:ZED_UNREAL_TOOL {action}; exit $LASTEXITCODE")
            );
            assert_eq!(task["tags"][0], "unreal-project-tools");
            assert_eq!(task["env"]["ZED_UNREAL_TARGET"], "OrbitEditor");
        }
        let debug: Vec<serde_json::Value> = crate::files::read_json(&root.join(".zed/debug.json"))?;
        assert_eq!(debug.len(), 2);
        assert_eq!(
            debug[0]["args"],
            serde_json::json!(["My Game/Orbit.uproject", "-log"])
        );
        assert_eq!(
            debug[1]["args"],
            serde_json::json!([
                "My Game/Orbit.uproject",
                "-game",
                "-windowed",
                "-Name=My Player"
            ])
        );
        for entry in debug {
            assert_eq!(entry["initCommands"][0], DISABLE_JIT);
            assert_eq!(entry["build"]["save"], "all");
            assert!(
                entry["build"]["command"]
                    .as_str()
                    .unwrap()
                    .contains(" rebuild;")
            );
        }
        Ok(())
    }
    #[test]
    fn setup_is_project_scoped_and_only_upgrades_known_older_settings() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let project = root.join("My Game/Orbit.uproject");
        let data = crate::files::data_dir()?;
        fs::create_dir(root.join(".zed"))?;
        let path = root.join(".zed/settings.json");
        let clangd = data.join("clangd-20.1.8/bin/clangd.exe");
        let index = data.join("Index");
        assert_eq!(setup(root, &project)?, Setup::New);
        fs::write(
            root.join(".zed/tasks.json"),
            r#"[{"env":{"ZED_UNREAL_PROJECT":"My Game/Orbit.uproject"}}]"#,
        )?;
        assert_eq!(setup(root, &project)?, Setup::Current);
        settings(&path, &clangd, &index.join("0.1.0/cache"))?;
        assert_eq!(setup(root, &project)?, Setup::Outdated);
        assert_eq!(setup(root, &root.join("Other.uproject"))?, Setup::New);
        for db in [
            index.join(env!("EXTENSION_VERSION")).join("missing"),
            index.join("999.0.0/cache"),
            root.join("build"),
        ] {
            settings(&path, &clangd, &db)?;
            assert_eq!(setup(root, &project)?, Setup::Current);
        }
        settings(
            &path,
            &root.join("custom/bin/clangd.exe"),
            &root.join("build"),
        )?;
        assert_eq!(setup(root, &project)?, Setup::Current);
        Ok(())
    }

    #[test]
    fn switching_to_standalone_clangd_preserves_user_options() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join(".zed/settings.json");
        fs::create_dir(path.parent().unwrap())?;
        let llvm = crate::llvm::Llvm {
            root: temp.path().join("LLVM-20.1.8"),
            version: semver::Version::new(20, 1, 8),
        };
        let legacy = llvm.bin("clangd.exe");
        let clangd = &llvm.clangd();
        assert_eq!(clangd, &temp.path().join("clangd-20.1.8/bin/clangd.exe"));
        let db = temp.path().join("Project With Spaces");
        let arg = format!("--compile-commands-dir={}", db.display());
        settings(&path, &legacy, &db)?;
        let defaults: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(
            defaults["lsp"]["clangd"]["binary"]["arguments"],
            serde_json::json!([arg, "--pch-storage=memory", "--clang-tidy=false", "-j=4"])
        );
        fs::write(
            &path,
            r#"{"lsp":{"clangd":{"binary":{"arguments":["-pch-storage=disk","--compile-commands-dir=old","--clang-tidy","-compile-commands-dir","old","-j8"]}}}}"#,
        )?;
        settings(&path, &legacy, &db)?;
        settings(&path, clangd, &db)?;
        assert_eq!(
            read_jsonc(&path)?["lsp"]["clangd"]["binary"]["path"],
            clangd.to_string_lossy().as_ref()
        );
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
