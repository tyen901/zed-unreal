mod clangd;
mod commands;
mod inputs;
mod model;
mod preamble;

use crate::{
    engine::Engine,
    files::{publish, read_json},
    llvm::Llvm,
};
use anyhow::Result;
pub use model::LaunchSettings;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

const CDB: &str = "compile_commands.json";
const PROJECT_SOURCES: &str = r"(Source/.*|Plugins/.*/Source/.*)\.cpp";

pub struct Database {
    pub dir: PathBuf,
    pub llvm: Llvm,
    generated: bool,
}

impl Database {
    pub fn resolve(llvm: Llvm, project: &Path, output: &Path) -> Self {
        let folder = project.parent().unwrap();
        let existing = [folder.to_owned(), folder.join("build")]
            .into_iter()
            .find(|dir| database_available(dir));
        Self {
            llvm,
            generated: existing.is_none(),
            dir: existing.unwrap_or_else(|| output.to_owned()),
        }
    }

    pub fn available(&self) -> bool {
        !self.generated || generated_database_available(&self.dir, &self.llvm)
    }

    pub fn prepare(
        engine: &Engine,
        project: &Path,
        target: &str,
        config: &str,
        refresh: bool,
    ) -> Result<(Self, LaunchSettings)> {
        let folder = project.parent().unwrap();
        let output = engine.cache_dir.join(target).join(config);
        let db = Self::resolve(Llvm::ensure(engine)?, project, &output);
        let generate = db.generated && (refresh || !db.available());
        let launch = LaunchSettings::load(
            engine,
            project,
            target,
            config,
            refresh,
            generate.then_some(&db.llvm),
        )?;
        db.configure(folder)?;
        Ok((db, launch))
    }
}

impl LaunchSettings {
    pub fn game_arguments(&self) -> Vec<String> {
        let mut args = self.arguments.clone();
        if !args.iter().any(|arg| arg.eq_ignore_ascii_case("-game")) {
            args.push("-game".into());
        }
        args
    }

    pub fn load(
        engine: &Engine,
        project: &Path,
        target: &str,
        config: &str,
        refresh: bool,
        generate: Option<&Llvm>,
    ) -> Result<Self> {
        let output = engine.cache_dir.join(target).join(config);
        let path = output.join("Launch.json");
        if generate.is_none()
            && !refresh
            && let Ok(launch) = read_json(&path)
        {
            return Ok(launch);
        }
        // Run Game can query launch details while an index refresh is in progress.
        let _lock = crate::files::lock(&output.join("TargetDetails.lock"))?;
        let start = Instant::now();
        let details = crate::files::pending(output.join("TargetDetails.pending.json"))?;
        // GenerateClangDatabase forces -NoPCH and drops required headers.
        let mut args = vec![
            "-Mode=Query".into(),
            "-Query=TargetDetails".into(),
            format!("-Target={target}"),
            "-Platform=Win64".into(),
            format!("-Configuration={config}"),
            format!("-Project={}", project.display()),
            format!("-OutputPath={}", details.display()),
            format!("-LogDirectory={}", output.display()),
        ];
        if let Some(llvm) = generate {
            args.extend([
                "-Compiler=Clang".into(),
                format!("-CompilerVersion={}", llvm.version),
                "-NoVFS".into(),
                "-IncludeHeaders".into(),
            ]);
        } else {
            args.push("-NoIntellisense".into());
        }
        engine.query(&args, generate.map(|llvm| llvm.root.as_path()))?;
        let ubt = start.elapsed();
        let publish_start = Instant::now();
        let data = fs::read(details)?;
        let model: model::TargetDetails<'_> = serde_json::from_slice(&data)?;
        if let Some(llvm) = generate {
            let (files, headers, generated, units) = commands::publish(
                &model,
                &output,
                project.parent().unwrap(),
                engine,
                &llvm.bin("clang-cl.exe"),
            )?;
            println!(
                "{files} source commands, {headers} headers, {generated} generated files, {units} background translation units. UBT {:.2}s, database {:.2}s.",
                ubt.as_secs_f64(),
                publish_start.elapsed().as_secs_f64()
            );
        }
        publish(&path, &serde_json::to_vec(&model.launch_settings)?)?;
        Ok(model.launch_settings)
    }
}

#[derive(Deserialize, serde::Serialize)]
struct CompileCommand {
    file: PathBuf,
    directory: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default)]
    arguments: Vec<String>,
}

impl CompileCommand {
    fn live(&self) -> bool {
        let args = &self.arguments;
        self.directory.is_dir()
            && self.directory.join(&self.file).is_file()
            && (self.command.as_ref().is_some_and(|s| !s.trim().is_empty())
                || (args.first().is_some_and(|tool| !tool.trim().is_empty())
                    && args
                        .iter()
                        .filter_map(|a| a.strip_prefix('@'))
                        .all(|file| self.directory.join(file).is_file())))
    }
}

// Validate the whole JSON document without expanding all of a user's command lines.
fn database_available(folder: &Path) -> bool {
    let Ok(data) = fs::read(folder.join(CDB)) else {
        return false;
    };
    let json = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
    serde_json::from_slice::<Vec<&RawValue>>(json).is_ok_and(|entries| {
        entries.iter().any(|raw| {
            serde_json::from_str::<CompileCommand>(raw.get()).is_ok_and(|entry| entry.live())
        })
    })
}

fn generated_database_available(folder: &Path, llvm: &Llvm) -> bool {
    let compiler = llvm.bin("clang-cl.exe");
    compiler.is_file()
        && read_json::<Vec<CompileCommand>>(&folder.join(CDB)).is_ok_and(|entries| {
            !entries.is_empty()
                && entries.iter().all(|entry| {
                    entry
                        .arguments
                        .first()
                        .is_some_and(|path| Path::new(path) == compiler)
                        && entry.live()
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn only_an_index_with_a_live_compile_entry_is_available() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(CDB);
        fs::write(&path, "[  ]").unwrap();
        assert!(!database_available(folder.path()));
        let entries = json!([{
            "directory": folder.path(),
            "file": "Live.cpp",
            "arguments": ["clang-cl", "@shared.rsp", "Live.cpp"]
        }]);
        fs::write(&path, entries.to_string()).unwrap();
        assert!(!database_available(folder.path()));
        fs::write(folder.path().join("Live.cpp"), "").unwrap();
        assert!(!database_available(folder.path()));
        fs::write(folder.path().join("shared.rsp"), "/DUE").unwrap();
        assert!(database_available(folder.path()));
    }
}
