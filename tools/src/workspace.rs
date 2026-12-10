use crate::engine::{Engine, Target};
use anyhow::{Context, Result};
use jsonc_parser::cst::{CstInputValue as V, CstNode, CstObject, CstRootNode};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const CLANGD: &str = ".clangd";
const INDEX_SECTION: &str = "# Zed Unreal: use UnrealBuildTool's model for this project";
const COMPILE_FLAGS: &str = "CompileFlags:";
const COMPILATION_DB: &str = "  CompilationDatabase: ";

pub fn configured_database(project: &Path) -> Option<PathBuf> {
    let folder = project.parent()?;
    let text = fs::read_to_string(folder.join(CLANGD)).ok()?;
    let mut section = text.lines().skip_while(|line| *line != INDEX_SECTION);
    section.next()?;
    (section.next()? == COMPILE_FLAGS).then_some(())?;
    Some(folder.join(section.next()?.strip_prefix(COMPILATION_DB)?))
}

fn language_task() -> &'static Value {
    use std::sync::LazyLock;
    static TEMPLATE: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str::<Vec<Value>>(include_str!(
            "../../languages/unreal-project/tasks.json"
        ))
        .expect("valid language task")
        .remove(0)
    });
    &TEMPLATE
}
fn input(v: Value) -> V {
    match v {
        Value::Null => V::Null,
        Value::Bool(x) => V::Bool(x),
        Value::String(x) => V::String(x),
        Value::Number(x) => V::Number(x.to_string()),
        Value::Array(a) => V::Array(a.into_iter().map(input).collect()),
        Value::Object(o) => V::Object(o.into_iter().map(|(k, v)| (k, input(v))).collect()),
    }
}
fn read(path: &Path, default: &str) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default.into()),
        Err(e) => Err(e.into()),
    }
}
fn write_if_changed(path: &Path, data: &str) -> Result<()> {
    if fs::read_to_string(path).ok().as_deref() != Some(data) {
        fs::write(path, data).with_context(|| format!("Writing {}", path.display()))?;
    }
    Ok(())
}
fn document(path: &Path, default: &str) -> Result<CstRootNode> {
    CstRootNode::parse(
        read(path, default)?.trim_start_matches('\u{feff}'),
        &Default::default(),
    )
    .with_context(|| format!("Invalid JSONC at {}", path.display()))
}
fn string(n: Option<CstNode>) -> Option<String> {
    n?.as_string_lit()?.decoded_value().ok()
}
fn merge(obj: &CstObject, wanted: &serde_json::Map<String, Value>) {
    for (key, value) in wanted {
        if let Some(prop) = obj.get(key) {
            if let (Some(expected), Some(existing)) =
                (value.as_object(), prop.value().and_then(|v| v.as_object()))
            {
                merge(&existing, expected);
            } else {
                let old = prop.value().map(|v| v.to_string()).unwrap_or_default();
                let parsed: Option<Value> =
                    jsonc_parser::parse_to_serde_value::<Value>(&old, &Default::default()).ok();
                if parsed.as_ref() != Some(value) {
                    prop.set_value(input(value.clone()));
                }
            }
        } else {
            obj.append(key, input(value.clone()));
        }
    }
}
fn entries(path: &Path, values: Vec<Value>) -> Result<()> {
    let doc = document(path, "[]\n")?;
    let arr = doc
        .array_value()
        .context("Zed tasks and launch configs must be arrays")?;
    // Remove only our obsolete build targets for this descriptor. Other task owners are untouched.
    if let Some(project) = values
        .first()
        .and_then(|v| v["env"]["ZED_UNREAL_PROJECT"].as_str())
    {
        for object in arr.elements().into_iter().filter_map(|n| n.as_object()) {
            let label = object.get("label").and_then(|p| string(p.value()));
            let command = object.get("command").and_then(|p| string(p.value()));
            let project_value = object
                .get("env")
                .and_then(|p| p.value())
                .and_then(|n| n.as_object())
                .and_then(|o| o.get("ZED_UNREAL_PROJECT"))
                .and_then(|p| string(p.value()));
            if command.as_deref() == language_task()["command"].as_str()
                && object
                    .get("env")
                    .and_then(|p| p.value())
                    .and_then(|n| n.as_object())
                    .and_then(|o| o.get("ZED_UNREAL_ACTION"))
                    .and_then(|p| string(p.value()))
                    .as_deref()
                    == Some("build")
                && project_value.as_deref() == Some(project)
                && !values
                    .iter()
                    .any(|v| v["label"].as_str() == label.as_deref())
            {
                object.remove();
            }
        }
    }
    for value in values {
        let label = value["label"].as_str().unwrap();
        if let Some(obj) = arr
            .elements()
            .into_iter()
            .filter_map(|n| n.as_object())
            .find(|o| o.get("label").and_then(|p| string(p.value())).as_deref() == Some(label))
        {
            merge(&obj, value.as_object().unwrap());
        } else {
            arr.append(input(value));
        }
    }
    write_if_changed(path, &doc.to_string())
}
fn settings(path: &Path) -> Result<()> {
    let doc = document(path, "{}\n")?;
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
    let mut current = object;
    for k in ["lsp", "clangd", "binary"] {
        current = current
            .object_value_or_create(k)
            .with_context(|| format!("settings key {k} is not an object"))?
    }
    let args = current
        .array_value_or_create("arguments")
        .context("clangd arguments must be an array")?;
    if !args
        .elements()
        .into_iter()
        .any(|e| string(Some(e)).as_deref() == Some("--clang-tidy"))
    {
        args.append("--clang-tidy".into());
    }
    write_if_changed(path, &doc.to_string())
}
fn task(
    label: String,
    action: &str,
    project: &str,
    target: Option<&str>,
    config: &str,
    lint: bool,
) -> Value {
    let mut env = json!({"ZED_UNREAL_ACTION":action,"ZED_UNREAL_PROJECT":project,"ZED_UNREAL_CONFIG":config,"ZED_UNREAL_WORKSPACE":"$ZED_WORKTREE_ROOT"});
    if let Some(t) = target {
        env["ZED_UNREAL_TARGET"] = json!(t)
    }
    if lint {
        env["ZED_UNREAL_FILE"] = json!("$ZED_FILE")
    }
    json!({"label":label,"command":language_task()["command"],"cwd":"$ZED_WORKTREE_ROOT","env":env,"shell":{"program":"powershell.exe"},"save":"all","reveal":"always","show_command":false})
}
pub fn configure(
    root: &Path,
    project: &Path,
    engine: &Engine,
    targets: &[Target],
    index_target: &str,
    config: &str,
    database: &Path,
) -> Result<()> {
    let rel = project
        .strip_prefix(root)
        .with_context(|| {
            format!(
                "{} must be inside the selected Zed worktree {}",
                project.display(),
                root.display()
            )
        })?
        .to_string_lossy()
        .replace('\\', "/");
    let name = Path::new(&rel).with_extension("");
    let name = name.to_string_lossy();
    let prefix = format!("Unreal: {name} /");
    let directory = root.join(".zed");
    fs::create_dir_all(&directory)?;
    let mut tasks = Vec::new();
    for t in targets {
        tasks.push(task(
            format!("{prefix} Build {}", t.name),
            "build",
            &rel,
            Some(&t.name),
            config,
            false,
        ));
    }
    tasks.push(task(
        format!("{prefix} Refresh C++ index"),
        "refresh",
        &rel,
        Some(index_target),
        config,
        false,
    ));
    tasks.push(task(
        format!("{prefix} Lint current C++ file"),
        "lint",
        &rel,
        Some(index_target),
        config,
        true,
    ));
    tasks.push(task(
        format!("{prefix} Open Unreal Editor"),
        "launch",
        &rel,
        None,
        config,
        false,
    ));
    for task in &mut tasks {
        task["env"]["ZED_UNREAL_INDEX_TARGET"] = json!(index_target);
    }
    entries(&directory.join("tasks.json"), tasks)?;
    // The debugger needs an actual executable, not a BAT file or UBT target.
    let debug_label = format!("{prefix} Debug Editor");
    let path = directory.join("debug.json");
    entries(
        &path,
        vec![
            json!({"label":debug_label,"adapter":"CodeLLDB","request":"launch","program":engine.editor(),"args":[project],"cwd":project.parent(),"build":format!("{prefix} Build {index_target}")}),
        ],
    )?;
    settings(&directory.join("settings.json"))?;
    let project_dir = project.parent().unwrap();
    let clang = project_dir.join(CLANGD);
    let mut config = read(&clang, "")?;
    let relative = database
        .strip_prefix(project_dir)?
        .to_string_lossy()
        .replace('\\', "/");
    let line = if relative.is_empty() {
        ".".to_owned()
    } else {
        relative
    };
    let section = format!("{INDEX_SECTION}\n{COMPILE_FLAGS}\n{COMPILATION_DB}{line}\n");
    if let Some(start) = config.find(INDEX_SECTION) {
        let end = config[start..]
            .split_inclusive('\n')
            .take(3)
            .map(str::len)
            .sum::<usize>()
            + start;
        config.replace_range(start..end, &section);
    } else if !database.eq(project_dir) {
        if !config.is_empty() {
            if !config.ends_with('\n') {
                config.push('\n');
            }
            config.push_str("---\n");
        }
        config.push_str(&section);
    }
    if !config.is_empty() {
        write_if_changed(&clang, &config)?;
    }
    if !project_dir
        .ancestors()
        .any(|d| d.join(".clang-tidy").is_file())
    {
        fs::write(
            project_dir.join(".clang-tidy"),
            "Checks: '-*,clang-analyzer-*,bugprone-sizeof-expression,bugprone-use-after-move,performance-for-range-copy,modernize-use-nullptr'\n",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn updating_owned_jsonc_keeps_user_fields_and_comments() {
        let doc = CstRootNode::parse(
            "{ // user note\n \"env\":{\"CUSTOM\":true,\"TARGET\":\"Old\"},\"other\":7 }",
            &Default::default(),
        )
        .unwrap();
        let wanted = json!({"env":{"TARGET":"New"}});
        let obj = doc.object_value().unwrap();
        merge(&obj, wanted.as_object().unwrap());
        let before = doc.to_string();
        assert!(before.contains("// user note"));
        let value: Value =
            jsonc_parser::parse_to_serde_value::<Value>(&before, &Default::default()).unwrap();
        assert_eq!(
            value,
            json!({"env":{"CUSTOM":true,"TARGET":"New"},"other":7})
        );
        merge(&obj, wanted.as_object().unwrap());
        assert_eq!(before, doc.to_string());
    }
}
