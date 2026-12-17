use super::{Llvm, matches_version};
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

#[derive(Clone, Copy)]
enum Package {
    Llvm,
    Clangd,
}

impl Package {
    fn ready(self, root: &Path, version: &Version) -> bool {
        let tools: &[&str] = match self {
            Self::Llvm => &["clang-cl.exe", "clang-tidy.exe"],
            Self::Clangd => &["clangd.exe"],
        };
        root.join(format!("lib/clang/{}/include/stddef.h", version.major))
            .is_file()
            && tools
                .iter()
                .all(|tool| matches_version(&root.join("bin").join(tool), version))
    }
}

#[derive(Deserialize)]
struct Release {
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
}

pub fn install(llvm: &Llvm) -> Result<()> {
    let cache = llvm.root.parent().context("Missing LLVM cache parent")?;
    let _lock = crate::files::lock(&cache.join(format!("LLVM-{}.lock", llvm.version)))?;
    install_package(Package::Llvm, &llvm.root, &llvm.version)?;
    install_package(Package::Clangd, &llvm.clangd_root(), &llvm.version)
}

fn install_package(kind: Package, root: &Path, version: &Version) -> Result<()> {
    if kind.ready(root, version) {
        return Ok(());
    }
    let (project, tag, package) = match kind {
        Package::Llvm => (
            "llvm/llvm-project",
            format!("llvmorg-{version}"),
            format!("clang+llvm-{version}-x86_64-pc-windows-msvc.tar.xz"),
        ),
        // The standalone Windows build avoids the LLVM distribution's rpmalloc caches.
        Package::Clangd => (
            "clangd/clangd",
            version.to_string(),
            format!("clangd-windows-{version}.zip"),
        ),
    };
    let cache = root.parent().unwrap();
    let archive = crate::files::pending(cache.join(format!("{package}.part")))?;
    println!("Downloading {package} from GitHub...");
    download(project, &tag, &package, &archive)?;

    let stage = tempfile::tempdir_in(cache)?;
    let extract = stage.path().join("extract");
    fs::create_dir(&extract)?;
    match kind {
        Package::Llvm => {
            let reader = XzReader::new(BufReader::new(File::open(&archive)?), true);
            tar::Archive::new(reader)
                .unpack(&extract)
                .context("Extracting the LLVM release archive")?;
        }
        Package::Clangd => {
            let output = system_tool("tar.exe")?
                .arg("-xf")
                .arg(&archive)
                .arg("-C")
                .arg(&extract)
                .output()
                .context("Extracting standalone clangd with Windows tar.exe")?;
            ensure!(
                output.status.success(),
                "Extracting {package}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    }
    let candidate = fs::read_dir(&extract)?
        .next()
        .transpose()?
        .with_context(|| format!("Empty archive: {package}"))?
        .path();
    ensure!(
        kind.ready(&candidate, version),
        "{package} is missing the required version {version} tools or headers"
    );
    let incomplete = stage.path().join("incomplete");
    if root.exists() {
        fs::rename(root, &incomplete)
            .with_context(|| format!("Moving incomplete {} aside", root.display()))?;
    }
    if let Err(error) = fs::rename(candidate, root) {
        if incomplete.exists() && fs::rename(&incomplete, root).is_err() {
            let _ = stage.keep();
            return Err(error).with_context(|| {
                format!(
                    "Could not install {package}. Previous cache at {}",
                    incomplete.display()
                )
            });
        }
        return Err(error).with_context(|| format!("Publishing verified {package}"));
    }
    Ok(())
}

fn download(project: &str, tag: &str, package: &str, archive: &Path) -> Result<()> {
    let metadata = fetch(
        &format!("https://api.github.com/repos/{project}/releases/tags/{tag}"),
        None,
    )
    .with_context(|| format!("Reading {project} release metadata for {tag}"))?;
    let release: Release = serde_json::from_slice(&metadata)?;
    let digest = release
        .assets
        .into_iter()
        .find(|asset| asset.name == package)
        .and_then(|asset| asset.digest)
        .with_context(|| format!("{package} or its SHA-256 is unavailable"))?;
    let url = format!(
        "https://github.com/{project}/releases/download/{tag}/{}",
        package.replace('+', "%2B")
    );
    fetch(&url, Some(archive)).with_context(|| format!("Downloading {package}"))?;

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
        "The SHA-256 of {package} does not match the GitHub release"
    );
    Ok(())
}

fn system_tool(name: &str) -> Result<Command> {
    Ok(Command::new(
        PathBuf::from(env::var_os("SystemRoot").context("SystemRoot is unset")?)
            .join("System32")
            .join(name),
    ))
}

fn fetch(url: &str, file: Option<&Path>) -> Result<Vec<u8>> {
    let mut curl = system_tool("curl.exe")?;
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
