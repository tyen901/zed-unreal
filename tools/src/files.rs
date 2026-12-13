use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use std::{
    env,
    fs::{self, File},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

pub fn data_dir() -> Result<PathBuf> {
    let local = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .context("LOCALAPPDATA must be an absolute path")?;
    Ok(local.join("ZedUnreal"))
}

pub fn lock(path: &Path) -> Result<File> {
    fs::create_dir_all(path.parent().unwrap())?;
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("Opening {}", path.display()))?;
    file.lock()
        .with_context(|| format!("Locking {}", path.display()))?;
    Ok(file)
}

// The caller owns the corresponding lock. A killed writer cannot run Drop,
// so discard its unfinished output before asking an external tool to write.
pub fn pending(path: PathBuf) -> Result<tempfile::TempPath> {
    if let Err(error) = fs::remove_file(&path)
        && error.kind() != ErrorKind::NotFound
    {
        return Err(error).with_context(|| format!("Clearing {}", path.display()));
    }
    Ok(tempfile::TempPath::try_from_path(path)?)
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let data = fs::read(path).with_context(|| format!("Reading {}", path.display()))?;
    let json = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
    serde_json::from_slice(json).with_context(|| format!("Invalid JSON in {}", path.display()))
}

// A superseded helper can exit at any instruction. Only publish complete files.
pub fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(bytes)?;
    file.persist(path)
        .with_context(|| format!("Publishing {}", path.display()))?;
    Ok(())
}
