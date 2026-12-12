use super::{Database, PROJECT_SOURCES};
use anyhow::Result;
use std::{fs, path::Path};

const MARKER: &str = "# Zed Unreal";
const PROJECT_FLAGS: &str = "CompileFlags:\n  Add: [-DZED_UNREAL_PCH]\n";

fn user_config(text: &str) -> String {
    let mut user = String::new();
    let mut generated = false;
    let mut start = true;
    for line in text.split_inclusive('\n') {
        if start {
            generated = line.trim_end() == MARKER;
        }
        if !generated {
            user.push_str(line);
        }
        start = line.trim_end() == "---";
    }
    user
}

impl Database {
    pub(super) fn configure(&self, folder: &Path) -> Result<()> {
        let path = folder.join(".clangd");
        let original = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let mut config = user_config(&original);
        if self.generated {
            // The standalone STL pass would reparse Unreal's forced headers on startup.
            let standard_library = if config.contains("StandardLibrary:") {
                ""
            } else {
                "Index:\n  StandardLibrary: false\n"
            };
            if !config.is_empty() {
                if !config.ends_with('\n') {
                    config.push('\n');
                }
                if !config.trim_end().ends_with("---") {
                    config.push_str("---\n");
                }
            }
            config = format!(
                "{config}{MARKER}\n{PROJECT_FLAGS}{standard_library}---\n\
                 {MARKER}\nIf:\n  PathMatch: '{PROJECT_SOURCES}'\nIndex:\n  Background: Skip\n"
            );
        }
        if config != original {
            fs::write(path, config)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llvm::Llvm;

    #[test]
    fn generated_settings_are_idempotent_and_leave_user_fragments_alone() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let folder = temp.path();
        let file = folder.join(".clangd");
        let mut db = Database {
            dir: folder.join("Intermediate/Zed"),
            generated: true,
            llvm: Llvm {
                root: folder.into(),
                version: semver::Version::new(20, 1, 8),
            },
        };
        db.configure(folder)?;
        let original = fs::read_to_string(&file)?;
        assert!(original.contains("StandardLibrary: false"));
        assert!(original.contains(PROJECT_FLAGS));
        assert!(!original.contains("CompilationDatabase:"));
        db.configure(folder)?;
        assert_eq!(original, fs::read_to_string(&file)?);
        let user = "# Zed Unreal custom settings\r\nIndex:\r\n  StandardLibrary: true\r\n---\r\n";
        fs::write(&file, format!("{user}{}", original.replace('\n', "\r\n")))?;
        db.configure(folder)?;
        let updated = fs::read_to_string(&file)?;
        assert!(updated.starts_with(user));
        assert_eq!(updated.matches("StandardLibrary:").count(), 1);
        assert_eq!(updated.matches("Background: Skip").count(), 1);
        db.generated = false;
        db.dir = folder.join("build");
        db.configure(folder)?;
        assert_eq!(fs::read_to_string(&file)?, user);
        Ok(())
    }
}
