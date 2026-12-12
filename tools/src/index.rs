mod clangd;
mod commands;
mod inputs;
mod model;
mod preamble;

use crate::{
    engine::{Engine, INTERMEDIATE},
    llvm::Llvm,
};
use anyhow::Result;
pub use clangd::configured_database;
use serde::Deserialize;
use std::{
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{BufReader, Read},
    path::{Path, PathBuf},
    time::Instant,
};

const CDB: &str = "compile_commands.json";
// clangd PathMatch uses full, project-relative paths with forward slashes.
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
    ) -> Result<Self> {
        let folder = project.parent().unwrap();
        let existing = user_database(folder);
        let db = Self {
            llvm: Llvm::resolve(engine)?,
            generated: existing.is_none(),
            dir: existing
                .unwrap_or_else(|| generated_root(engine, project).join(target).join(config)),
        };
        if db.generated && (refresh || !database_available(&db.dir)) {
            db.generate(engine, project, target, config)?;
        }
        db.configure(folder)?;
        Ok(db)
    }

    fn generate(&self, engine: &Engine, project: &Path, target: &str, config: &str) -> Result<()> {
        let llvm = &self.llvm;
        let start = Instant::now();
        fs::create_dir_all(&self.dir)?;
        let stage = tempfile::tempdir_in(&self.dir)?;
        let details = stage.path().join("TargetDetails.json");
        println!("LLVM {} at {}", llvm.version, llvm.root.display());
        // GenerateClangDatabase forces -NoPCH, dropping headers required by
        // real UE modules. TargetDetails exports UBT's actual IDE environment.
        engine.ubt(
            &[
                "-Mode=Query".into(),
                "-Query=TargetDetails".into(),
                format!("-Target={target}"),
                "-Platform=Win64".into(),
                format!("-Configuration={config}"),
                format!("-Project={}", project.display()),
                format!("-OutputPath={}", details.display()),
                format!("-LogDirectory={}", self.dir.display()),
                "-Compiler=Clang".into(),
                format!("-CompilerVersion={}", llvm.version),
                "-NoVFS".into(),
                "-IncludeHeaders".into(),
            ],
            Some(&llvm.root),
        )?;
        let ubt = start.elapsed();
        let publish = Instant::now();
        let (files, headers, generated, units) =
            commands::publish(&details, &self.dir, project.parent().unwrap(), engine)?;
        println!(
            "{files} source commands, {headers} headers, {generated} generated files, {units} background translation units. UBT {:.2}s, database {:.2}s.",
            ubt.as_secs_f64(),
            publish.elapsed().as_secs_f64()
        );
        Ok(())
    }
}

#[derive(Deserialize)]
struct FirstCommand {
    file: PathBuf,
    directory: PathBuf,
    command: Option<String>,
    arguments: Option<Vec<String>>,
}

// Parse only one command to reject missing, empty, or clearly stale data without reading the index.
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
