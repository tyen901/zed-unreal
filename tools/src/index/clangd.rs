use super::{Database, PROJECT_SOURCES};
use anyhow::Result;
use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const DATABASE: &str = "# Zed Unreal: use UnrealBuildTool's model for this project
CompileFlags:
  CompilationDatabase: ";

// clangd would otherwise parse a synthetic translation unit containing the
// entire STL and the forced Unreal header on every language server start.
const STANDARD_LIBRARY: &str = "# Zed Unreal: index standard headers through project includes
Index:
  StandardLibrary: false
---
";

static BACKGROUND: LazyLock<String> = LazyLock::new(|| {
    format!(
        "# Zed Unreal: index project and plugin sources through their unity commands
If:
  PathMatch: '{PROJECT_SOURCES}'
Index:
  Background: Skip
---
"
    )
});

// Replace only a complete section we wrote. Keep every user fragment byte-for-byte.
fn section(config: &str) -> Option<(Range<usize>, &str)> {
    let (before, after) = config
        .split_once(DATABASE)
        .or_else(|| config.split_once(&DATABASE.replace('\n', "\r\n")))?;
    let line = after.split_inclusive('\n').next()?;
    let before = before
        .strip_suffix(STANDARD_LIBRARY)
        .or_else(|| before.strip_suffix(&STANDARD_LIBRARY.replace('\n', "\r\n")))
        .unwrap_or(before);
    let start = before
        .strip_suffix(BACKGROUND.as_str())
        .or_else(|| before.strip_suffix(&BACKGROUND.replace('\n', "\r\n")))
        .unwrap_or(before)
        .len();
    let end = config.len() - after.len() + line.len();
    Some((start..end, line.trim_end()))
}

pub fn configured_database(project: &Path) -> Option<PathBuf> {
    let folder = project.parent()?;
    let text = fs::read_to_string(folder.join(".clangd")).ok()?;
    Some(folder.join(section(&text)?.1))
}

impl Database {
    pub(super) fn configure(&self, folder: &Path) -> Result<()> {
        let path = folder.join(".clangd");
        let mut config = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let relative = self
            .dir
            .strip_prefix(folder)?
            .to_string_lossy()
            .replace('\\', "/");
        let directory = if relative.is_empty() { "." } else { &relative };
        let background = if self.generated {
            BACKGROUND.as_str()
        } else {
            ""
        };
        let managed = section(&config).map(|(range, _)| range);
        let user_preference = config.match_indices("StandardLibrary:").any(|(offset, _)| {
            managed
                .as_ref()
                .is_none_or(|range| !range.contains(&offset))
        });
        let standard_library = if self.generated && !user_preference {
            STANDARD_LIBRARY
        } else {
            ""
        };
        let desired = format!("{background}{standard_library}{DATABASE}{directory}\n");
        if let Some(range) = managed {
            if &config[range.clone()] == desired.as_str() {
                return Ok(());
            }
            config.replace_range(range, &desired);
        } else {
            if self.dir == folder {
                return Ok(());
            }
            if !config.is_empty() {
                if !config.ends_with('\n') {
                    config.push('\n');
                }
                config.push_str("---\n");
            }
            config.push_str(&desired);
        }
        fs::write(path, config)?;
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
        db.configure(folder)?;
        assert_eq!(original, fs::read_to_string(&file)?);
        let user = "Index:\r\n  StandardLibrary: true\r\n---\r\n";
        fs::write(&file, format!("{user}{}", original.replace('\n', "\r\n")))?;
        db.configure(folder)?;
        let updated = fs::read_to_string(&file)?;
        assert!(updated.starts_with(user));
        assert_eq!(updated.matches("StandardLibrary:").count(), 1);
        assert_eq!(updated.matches("Background: Skip").count(), 1);
        db.generated = false;
        db.dir = folder.join("build");
        db.configure(folder)?;
        assert_eq!(
            fs::read_to_string(&file)?,
            format!("{user}{DATABASE}build\n")
        );
        Ok(())
    }
}
