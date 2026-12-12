use crate::engine::{Engine, read_json};
use anyhow::{Context, Result, bail};
use semver::Version;
use serde::Deserialize;
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize)]
struct WindowsSdk {
    #[serde(rename = "PreferredClangVersions")]
    preferred: Vec<String>,
}

// MicrosoftPlatformSDK.GetLatestPreferredVersion takes the largest minimum
// among the engine's preferred version ranges. The Windows SDK owns this choice.
fn preferred_version(sdk: &WindowsSdk) -> Result<Version> {
    sdk.preferred
        .iter()
        .map(|range| {
            let minimum = range.split_once('-').map_or(range.as_str(), |(min, _)| min);
            Version::parse(minimum)
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .max()
        .context("No preferred Clang version in Windows_SDK.json")
}

pub struct Llvm {
    pub root: PathBuf,
    pub version: Version,
}

impl Llvm {
    pub fn resolve(engine: &Engine) -> Result<Self> {
        let sdk = engine.root.join("Engine/Config/Windows/Windows_SDK.json");
        let version = preferred_version(&read_json(&sdk)?)?;
        let candidates = [
            env::var_os("LLVM_PATH").map(PathBuf::from),
            env::var_os("LOCALAPPDATA")
                .map(|dir| PathBuf::from(dir).join(format!("ZedUnreal/LLVM-{version}"))),
            env::var_os("ProgramFiles").map(|dir| PathBuf::from(dir).join("LLVM")),
        ];
        for root in candidates.into_iter().flatten() {
            let bin = root.join("bin");
            if ["clang-cl.exe", "clangd.exe", "clang-tidy.exe"]
                .iter()
                .all(|tool| matches_version(&bin.join(tool), &version))
            {
                return Ok(Self {
                    root: dunce::canonicalize(root)?,
                    version,
                });
            }
        }
        bail!(
            "UE {} prefers LLVM {version}. Install the Windows x64 LLVM {version} tools and set LLVM_PATH to their root.",
            engine.version
        )
    }

    pub fn bin(&self, tool: &str) -> PathBuf {
        self.root.join("bin").join(tool)
    }
}

fn matches_version(path: &Path, version: &Version) -> bool {
    path.is_file()
        && Command::new(path)
            .arg("--version")
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).lines().any(|line| {
                        line.split_once("version ")
                            .and_then(|(_, v)| v.split_whitespace().next())
                            .and_then(|v| Version::parse(v).ok())
                            .as_ref()
                            == Some(version)
                    })
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_ubt_preference_in_numeric_order() {
        let sdk = WindowsSdk {
            preferred: ["20.1.0-20.1.7", "19.1.0-19.999", "20.1.8-20.999"]
                .map(String::from)
                .to_vec(),
        };
        assert_eq!(preferred_version(&sdk).unwrap(), Version::new(20, 1, 8));
    }
}
