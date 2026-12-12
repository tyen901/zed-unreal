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
        let desired = format!("{background}{DATABASE}{directory}\n");
        if let Some((range, _)) = section(&config) {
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
