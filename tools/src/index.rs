mod clangd;
mod commands;
mod inputs;
mod model;
mod preamble;

use crate::{
    engine::{Engine, INTERMEDIATE, read_json},
    llvm::Llvm,
};
use anyhow::Result;
pub use clangd::configured_database;
pub use model::LaunchSettings;
use serde::Deserialize;
use std::{
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{BufReader, Read},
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

pub fn user_database(folder: &Path) -> Option<PathBuf> {
    [folder.to_owned(), folder.join("build")]
        .into_iter()
        .find(|dir| database_available(dir))
}

pub fn generated_root(engine: &Engine, project: &Path) -> PathBuf {
    let mut key = DefaultHasher::new();
    (
        &engine.root,
        &engine.version,
        engine.changelist,
        project,
        "TargetDetails",
        PROJECT_SOURCES,
    )
        .hash(&mut key);
    project
        .parent()
        .unwrap()
        .join(INTERMEDIATE)
        .join(format!("{:016x}", key.finish()))
}

impl Database {
    pub fn prepare(
        engine: &Engine,
        project: &Path,
        target: &str,
        config: &str,
        refresh: bool,
    ) -> Result<(Self, LaunchSettings)> {
        let folder = project.parent().unwrap();
        let output = generated_root(engine, project).join(target).join(config);
        let existing = user_database(folder);
        let db = Self {
            llvm: Llvm::resolve(engine)?,
            generated: existing.is_none(),
            dir: existing.unwrap_or_else(|| output.clone()),
        };
        let generate = db.generated && (refresh || !database_available(&db.dir));
        let path = output.join("Launch.json");
        let launch = if !generate && !refresh && path.is_file() {
            read_json(&path)?
        } else {
            fs::create_dir_all(&output)?;
            let launch = db.query(engine, project, target, config, &output, generate)?;
            fs::write(path, serde_json::to_vec(&launch)?)?;
            launch
        };
        db.configure(folder)?;
        Ok((db, launch))
    }

    fn query(
        &self,
        engine: &Engine,
        project: &Path,
        target: &str,
        config: &str,
        output: &Path,
        generate: bool,
    ) -> Result<LaunchSettings> {
        let start = Instant::now();
        let stage = tempfile::tempdir_in(output)?;
        let details = stage.path().join("TargetDetails.json");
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
        if generate {
            args.extend([
                "-Compiler=Clang".into(),
                format!("-CompilerVersion={}", self.llvm.version),
                "-NoVFS".into(),
                "-IncludeHeaders".into(),
            ]);
        } else {
            args.push("-NoIntellisense".into());
        }
        engine.ubt(&args, generate.then_some(self.llvm.root.as_path()))?;
        let ubt = start.elapsed();
        let publish = Instant::now();
        let data = fs::read(details)?;
        let model: model::TargetDetails<'_> = serde_json::from_slice(&data)?;
        if generate {
            let (files, headers, generated, units) =
                commands::publish(&model, output, project.parent().unwrap(), engine)?;
            println!(
                "{files} source commands, {headers} headers, {generated} generated files, {units} background translation units. UBT {:.2}s, database {:.2}s.",
                ubt.as_secs_f64(),
                publish.elapsed().as_secs_f64()
            );
        }
        Ok(model.launch_settings)
    }
}

#[derive(Deserialize)]
struct FirstCommand {
    file: PathBuf,
    directory: PathBuf,
    command: Option<String>,
    arguments: Option<Vec<String>>,
}

pub fn database_available(folder: &Path) -> bool {
    let Ok(file) = File::open(folder.join(CDB)) else {
        return false;
    };
    let mut reader = BufReader::new(file);
    let mut token = [0];
    loop {
        if reader.read_exact(&mut token).is_err() {
            return false;
        }
        if !token[0].is_ascii_whitespace() {
            break;
        }
    }
    if token[0] != b'[' {
        return false;
    }
    serde_json::Deserializer::from_reader(reader)
        .into_iter::<FirstCommand>()
        .next()
        .and_then(Result::ok)
        .is_some_and(|entry| {
            entry.directory.is_dir()
                && entry.directory.join(entry.file).is_file()
                && (entry.command.is_some_and(|s| !s.trim().is_empty())
                    || entry.arguments.is_some_and(|args| {
                        !args.is_empty()
                            && args
                                .iter()
                                .filter_map(|a| a.strip_prefix('@'))
                                .all(|file| entry.directory.join(file).is_file())
                    }))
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
