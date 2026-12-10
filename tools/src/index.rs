use crate::CDB;
use serde::Deserialize;
use std::{
    fs::File,
    io::{BufReader, Read},
    path::{Path, PathBuf},
};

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
                    || entry.arguments.is_some_and(|a| !a.is_empty()))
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
        let entries = json!([{"directory":folder.path(),"file":"Live.cpp","arguments":["clang-cl", "Live.cpp"]}]);
        fs::write(&path, entries.to_string()).unwrap();
        assert!(!database_available(folder.path()));
        fs::write(folder.path().join("Live.cpp"), "").unwrap();
        assert!(database_available(folder.path()));
    }
}
