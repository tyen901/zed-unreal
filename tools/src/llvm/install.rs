use super::has_tools;
use anyhow::{Context, Result, ensure};
use lzma_rust2::XzReader;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write as _,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Command,
};

const PROJECT: &str = "llvm/llvm-project";

#[derive(Deserialize)]
struct Release {
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
}

pub fn install(root: &Path, version: &Version) -> Result<()> {
    let cache = root.parent().context("Missing LLVM cache parent")?;
    let _lock = crate::files::lock(&cache.join(format!("LLVM-{version}.lock")))?;
    if has_tools(root, version) {
        return Ok(());
    }
    let archive = crate::files::pending(cache.join(format!("LLVM-{version}.tar.xz.part")))?;
    println!("Downloading Windows x64 LLVM {version} from GitHub...");
    download(version, &archive)?;

    let stage = tempfile::tempdir_in(cache)?;
    let extract = stage.path().join("extract");
    let reader = XzReader::new(BufReader::new(File::open(&archive)?), true);
    tar::Archive::new(reader)
        .unpack(&extract)
        .context("Extracting the LLVM release archive")?;
    let candidate = fs::read_dir(&extract)?
        .next()
        .transpose()?
        .context("The LLVM release archive is empty")?
        .path();
    ensure!(
        has_tools(&candidate, version),
        "The LLVM archive is missing the required version {version} executables"
    );
    let incomplete = stage.path().join("incomplete");
    if root.exists() {
        fs::rename(root, &incomplete).context("Moving the incomplete LLVM cache aside")?;
    }
    if let Err(error) = fs::rename(candidate, root) {
        if incomplete.exists() && fs::rename(&incomplete, root).is_err() {
            let _ = stage.keep();
            return Err(error).with_context(|| {
                format!(
                    "Could not replace LLVM. Previous cache at {}",
                    incomplete.display()
                )
            });
        }
        return Err(error).context("Publishing the verified LLVM installation");
    }
    Ok(())
}

fn download(version: &Version, archive: &Path) -> Result<()> {
    let tag = format!("llvmorg-{version}");
    let package = format!("clang+llvm-{version}-x86_64-pc-windows-msvc.tar.xz");
    let metadata = fetch(
        &format!("https://api.github.com/repos/{PROJECT}/releases/tags/{tag}"),
        None,
    )
    .context("Reading official LLVM release metadata")?;
    let release: Release = serde_json::from_slice(&metadata)?;
    let digest = release
        .assets
        .into_iter()
        .find(|asset| asset.name == package)
        .and_then(|asset| asset.digest)
        .context("The official Windows x64 LLVM archive or its SHA-256 is unavailable")?;
    let url = format!(
        "https://github.com/{PROJECT}/releases/download/{tag}/{}",
        package.replace('+', "%2B")
    );
    fetch(&url, Some(archive)).context("Downloading the LLVM archive")?;

    let mut reader = BufReader::with_capacity(256 * 1024, File::open(archive)?);
    let mut hash = Sha256::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let consumed = chunk.len();
        hash.update(chunk);
        reader.consume(consumed);
    }
    let mut checksum = String::from("sha256:");
    for byte in hash.finalize() {
        write!(checksum, "{byte:02x}")?;
    }
    ensure!(
        checksum == digest,
        "The LLVM archive SHA-256 does not match the GitHub release"
    );
    Ok(())
}

fn fetch(url: &str, file: Option<&Path>) -> Result<Vec<u8>> {
    let mut curl = Command::new(
        PathBuf::from(env::var_os("SystemRoot").context("SystemRoot is unset")?)
            .join("System32/curl.exe"),
    );
    curl.args([
        "-q",
        "--fail",
        "--location",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "15",
        "--speed-time",
        "60",
        "--speed-limit",
        "1",
        "--retry",
        "2",
        "--user-agent",
        "zed-unreal",
    ]);
    if let Some(file) = file {
        curl.arg("--output").arg(file);
    }
    let output = curl.arg(url).output().context("Running Windows curl.exe")?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}
