use super::{CDB, PROJECT_SOURCES};
use crate::engine::read_json;
use anyhow::{Context, Result, ensure};
use regex_lite::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry as CacheEntry},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    path::{Path, PathBuf},
};

// TargetRules.NumIncludedBytesPerUnityCPP in UE 5.8.
const UNITY_BYTES: u64 = 384 * 1024;

pub(super) fn publish(from: &Path, dir: &Path, root: &Path) -> Result<(usize, usize)> {
    let commands: Vec<UbtCommand> = read_json(&from.join(CDB))?;
    ensure!(
        !commands.is_empty(),
        "UBT did not emit any project compile commands"
    );
    let mut groups = BTreeMap::<Flags, Vec<PathBuf>>::new();
    for command in commands {
        groups
            .entry(command.flags()?)
            .or_default()
            .push(command.file);
    }

    let sources = Regex::new(&format!("(?i)^{PROJECT_SOURCES}$"))?;
    let mut shared = HashMap::new();
    let mut entries = Vec::new();
    let mut files = 0;
    let mut combined = 0;
    for (flags, mut members) in groups {
        // Expand shared options once per group, after grouping the small per-file records.
        let response = write_content(dir, "rsp", &flags.response(&mut shared)?)?;
        members.sort_unstable();
        members.dedup();
        files += members.len();
        let mut members = members.into_iter().peekable();
        let mut batch = String::new();
        let mut bytes = 0;
        while let Some(file) = members.next() {
            if let Ok(path) = file.strip_prefix(root)
                && sources.is_match(&path.to_string_lossy().replace('\\', "/"))
            {
                combined += 1;
                bytes += file.metadata()?.len();
                if batch.is_empty() {
                    // New options must invalidate the previous background shard.
                    batch.push_str("// ");
                    batch.push_str(&response.to_string_lossy());
                    batch.push('\n');
                }
                batch.push_str("#include \"");
                batch.push_str(&file.to_string_lossy().replace('\\', "/"));
                batch.push_str("\"\n");
            }
            // Open files and inferred header commands always use the real source.
            entries.push(flags.entry(file, &response));
            if !batch.is_empty() && (bytes >= UNITY_BYTES || members.peek().is_none()) {
                let unit = write_content(dir, "cpp", &batch)?;
                entries.push(flags.entry(unit, &response));
                batch.clear();
                bytes = 0;
            }
        }
    }

    // Publish last. On an identical refresh, leave clangd's file watcher asleep.
    let path = dir.join(CDB);
    let data = serde_json::to_vec(&entries)?;
    if fs::read(&path).ok().as_deref() != Some(data.as_slice()) {
        let mut stage = tempfile::NamedTempFile::new_in(dir)?;
        stage.write_all(&data)?;
        stage.persist(path)?;
    }
    Ok((files, entries.len() - combined))
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Flags {
    directory: PathBuf,
    compiler: String,
    args: String,
}

#[derive(Serialize)]
struct Entry {
    file: PathBuf,
    directory: PathBuf,
    arguments: [String; 3],
}

#[derive(Deserialize)]
struct UbtCommand {
    file: PathBuf,
    directory: PathBuf,
    command: String,
}

impl UbtCommand {
    // UBT writes clang-cl @file.cpp.obj.rsp with one input or flag per line.
    // Leave quoting and tokenization of C++ arguments to LLVM.
    fn flags(&self) -> Result<Flags> {
        let (compiler, rsp) =
            self.command.trim().split_once(" @").with_context(|| {
                format!("Expected UBT response file for {}", self.file.display())
            })?;
        let path = self.directory.join(rsp.trim_matches('"'));
        let mut args = String::new();
        let mut found = false;
        let text =
            fs::read_to_string(&path).with_context(|| format!("Reading {}", path.display()))?;
        for line in options(&text) {
            if Path::new(line.trim_matches('"')) == self.file {
                found = true;
            } else if !line.starts_with("/Fo") && !line.starts_with("/clang:-MD /clang:-MF") {
                args.push_str(line);
                args.push('\n');
            }
        }
        ensure!(
            found,
            "Missing {} in {}",
            self.file.display(),
            path.display()
        );
        Ok(Flags {
            directory: self.directory.clone(),
            compiler: compiler.trim_matches('"').to_owned(),
            args,
        })
    }
}

fn options(text: &str) -> impl Iterator<Item = &str> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| *line != "/c")
}

impl Flags {
    // A subsequent MSVC build can replace UBT's shared response files.
    fn response(&self, shared: &mut HashMap<PathBuf, String>) -> Result<String> {
        let mut args = String::new();
        for line in self.args.lines() {
            if let Some(reference) = line.strip_prefix('@') {
                let path = self.directory.join(reference.trim_matches('"'));
                let text = match shared.entry(path) {
                    CacheEntry::Occupied(entry) => entry.into_mut(),
                    CacheEntry::Vacant(entry) => {
                        let text = fs::read_to_string(entry.key())
                            .with_context(|| format!("Reading {}", entry.key().display()))?;
                        entry.insert(options(&text).collect::<Vec<_>>().join("\n"))
                    }
                };
                args.push_str(text);
            } else {
                args.push_str(line);
            }
            args.push('\n');
        }
        Ok(args)
    }

    fn entry(&self, file: PathBuf, response: &Path) -> Entry {
        Entry {
            arguments: [
                self.compiler.clone(),
                format!("@{}", response.display()),
                file.display().to_string(),
            ],
            directory: self.directory.clone(),
            file,
        }
    }
}

fn write_content(dir: &Path, extension: &str, text: &str) -> Result<PathBuf> {
    let mut hash = DefaultHasher::new();
    text.hash(&mut hash);
    let path = dir.join(format!("{:016x}.{extension}", hash.finish()));
    if !path.is_file() {
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(text.as_bytes())?;
        tmp.persist(&path)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn group_only_matching_sources_and_keep_real_commands() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path();
        let out = tempfile::tempdir_in(root)?;
        fs::write(root.join("Shared Options.rsp"), "/c\n/DNAME=\"A B\"")?;
        let mut commands = Vec::new();
        for (path, flag) in [
            ("Source/A.cpp", "/DONE"),
            ("Source/B.cpp", "/DONE"),
            ("Plugins/Test/Source/C.cpp", "/DTWO"),
            ("Intermediate/Generated.cpp", "/DONE"),
        ] {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(&file, "")?;
            let rsp = file.with_extension("rsp");
            fs::write(
                &rsp,
                format!(
                    "@\"Shared Options.rsp\"\n{flag}\n\"{}\"\n/Fo\"{path}.obj\"",
                    file.display()
                ),
            )?;
            commands.push(json!({
                "directory": root,
                "file": file,
                "command": format!("\"clang-cl.exe\" @\"{}\"", rsp.display())
            }));
        }
        commands.push(commands[0].clone());
        fs::write(root.join(CDB), serde_json::to_vec(&commands)?)?;
        assert_eq!(publish(root, out.path(), root)?, (4, 3));

        let output = fs::read(out.path().join(CDB))?;
        let entries: Vec<serde_json::Value> = serde_json::from_slice(&output)?;
        assert_eq!(entries.len(), 6);
        for command in &commands {
            assert!(entries.iter().any(|entry| entry["file"] == command["file"]));
        }
        commands.reverse();
        fs::write(root.join(CDB), serde_json::to_vec(&commands)?)?;
        publish(root, out.path(), root)?;
        assert_eq!(fs::read(out.path().join(CDB))?, output);
        Ok(())
    }
}
