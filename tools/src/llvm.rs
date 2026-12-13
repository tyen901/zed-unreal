mod install;

use crate::{engine::Engine, files::read_json};
use anyhow::{Context, Result};
use semver::Version;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize)]
struct WindowsSdk {
    #[serde(rename = "PreferredClangVersions")]
    preferred: Vec<String>,
}

// Match MicrosoftPlatformSDK.GetLatestPreferredVersion.
fn preferred_version(sdk: &WindowsSdk) -> Result<Version> {
    let mut preferred = None;
    for range in &sdk.preferred {
        let minimum = range.split_once('-').map_or(range.as_str(), |(min, _)| min);
        preferred = preferred.max(Some(Version::parse(minimum)?));
    }
    preferred.context("No preferred Clang version in Windows_SDK.json")
}

pub struct Llvm {
    pub root: PathBuf,
    pub version: Version,
}

impl Llvm {
    pub fn preferred(engine: &Engine) -> Result<Self> {
        let sdk = engine.root.join("Engine/Config/Windows/Windows_SDK.json");
        let version = preferred_version(&read_json(&sdk)?)?;
        let root = crate::files::data_dir()?.join(format!("LLVM-{version}"));
        Ok(Self { root, version })
    }

    pub fn ensure(engine: &Engine) -> Result<Self> {
        let llvm = Self::preferred(engine)?;
        install::install(&llvm.root, &llvm.version).with_context(|| {
            format!(
                "UE {} requires LLVM {} in {}",
                engine.version,
                llvm.version,
                llvm.root.display()
            )
        })?;
        Ok(llvm)
    }

    pub fn bin(&self, tool: &str) -> PathBuf {
        self.root.join("bin").join(tool)
    }
}

fn has_tools(root: &Path, version: &Version) -> bool {
    ["clang-cl.exe", "clangd.exe", "clang-tidy.exe"]
        .iter()
        .all(|tool| matches_version(&root.join("bin").join(tool), version))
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
