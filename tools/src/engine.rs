use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Descriptor {
    #[serde(default)]
    pub modules: Vec<Module>,
    #[serde(default)]
    engine_association: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Module {
    pub name: String,
    #[serde(rename = "Type")]
    pub kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BuildVersion {
    #[serde(default)]
    changelist: u64,
    major_version: u32,
    minor_version: u32,
    patch_version: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Launcher {
    installation_list: Vec<Installation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Installation {
    app_name: String,
    install_location: PathBuf,
}

const BUILD_VERSION: &str = "Engine/Build/Build.version";
const BUILD_SCRIPT: &str = "Engine/Build/BatchFiles/Build.bat";
const INTERMEDIATE: &str = concat!("Intermediate/Zed/", env!("CARGO_PKG_VERSION"));

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let data = fs::read(path).with_context(|| format!("Reading {}", path.display()))?;
    let json = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
    serde_json::from_slice(json).with_context(|| format!("Invalid JSON in {}", path.display()))
}

pub fn descriptor(input: &Path) -> Result<PathBuf> {
    let path = dunce::canonicalize(input)
        .with_context(|| format!("Project not found: {}", input.display()))?;
    let is_project = |p: &Path| {
        p.extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("uproject"))
    };
    if path.is_file() {
        ensure!(is_project(&path), "Select a .uproject: {}", path.display());
        return Ok(path);
    }
    let mut found = None;
    for entry in fs::read_dir(&path)? {
        let candidate = entry?.path();
        if is_project(&candidate) && candidate.is_file() {
            ensure!(
                found.is_none(),
                "Multiple projects in {}. Select a .uproject explicitly.",
                path.display()
            );
            found = Some(candidate);
        }
    }
    found.with_context(|| format!("No .uproject in {}", path.display()))
}

fn registered_engine(id: &str) -> Option<PathBuf> {
    let valid = |root: &PathBuf| root.join(BUILD_VERSION).is_file();
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"SOFTWARE\Epic Games\Unreal Engine\Builds")
        .and_then(|key| key.get_value::<String, _>(id))
        .ok()
        .map(PathBuf::from)
        .filter(valid)
        .or_else(|| {
            RegKey::predef(HKEY_LOCAL_MACHINE)
                .open_subkey_with_flags(
                    format!(r"SOFTWARE\EpicGames\Unreal Engine\{id}"),
                    KEY_READ | KEY_WOW64_64KEY,
                )
                .and_then(|key| key.get_value::<String, _>("InstalledDirectory"))
                .ok()
                .map(PathBuf::from)
                .filter(valid)
        })
        .or_else(|| {
            let path = PathBuf::from(env::var_os("ProgramData")?)
                .join("Epic/UnrealEngineLauncher/LauncherInstalled.dat");
            let launcher: Launcher = read_json(&path).ok()?;
            let name = format!("UE_{id}");
            launcher
                .installation_list
                .into_iter()
                .find(|item| {
                    item.app_name.eq_ignore_ascii_case(&name) && valid(&item.install_location)
                })
                .map(|item| item.install_location)
        })
}

pub struct Engine {
    pub root: PathBuf,
    pub version: String,
    pub changelist: u64,
}

impl Descriptor {
    pub fn engine(&self, project: &Path, explicit: Option<&Path>) -> Result<Engine> {
        let id = self.engine_association.trim();
        let path = if let Some(root) = explicit {
            Some(root.to_owned())
        } else if id.is_empty() {
            project
                .ancestors()
                .skip(1)
                .find(|dir| dir.join(BUILD_VERSION).is_file())
                .map(Path::to_owned)
        } else {
            registered_engine(id)
        }
        .with_context(|| {
            format!(
                "No installed engine for {} (EngineAssociation={id:?}). Register the build with UnrealVersionSelector or set UE_ENGINE_ROOT.",
                project.display()
            )
        })?;
        let root = dunce::canonicalize(path)?;
        let ver: BuildVersion = read_json(&root.join(BUILD_VERSION))?;
        ensure!(
            (ver.major_version, ver.minor_version) >= (5, 8),
            "UE 5.8 or later is required. Found {}.{} at {}",
            ver.major_version,
            ver.minor_version,
            root.display()
        );
        ensure!(
            root.join(BUILD_SCRIPT).is_file(),
            "No native Build.bat under {}",
            root.display()
        );
        Ok(Engine {
            root,
            changelist: ver.changelist,
            version: format!(
                "{}.{}.{}",
                ver.major_version, ver.minor_version, ver.patch_version
            ),
        })
    }
}

impl Engine {
    pub fn cache_dir(&self, project: &Path) -> PathBuf {
        let mut key = DefaultHasher::new();
        (&self.root, &self.version, self.changelist, project).hash(&mut key);
        project
            .parent()
            .unwrap()
            .join(INTERMEDIATE)
            .join(format!("{:016x}", key.finish()))
    }

    pub fn ubt(&self, args: &[String], llvm: Option<&Path>) -> Result<()> {
        let build = self.root.join(BUILD_SCRIPT);
        let mut command = Command::new(build);
        if let Some(root) = llvm {
            command.env("LLVM_PATH", root);
        }
        let exit = command
            .args(args)
            .arg("-WaitMutex")
            .status()
            .context("Starting native UnrealBuildTool")?;
        ensure!(exit.success(), "UnrealBuildTool exited {exit}");
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Target {
    pub name: String,
    #[serde(rename = "Type")]
    pub kind: String,
    #[serde(rename = "DefaultTarget")]
    pub is_default: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Targets {
    targets: Vec<Target>,
}

pub fn cached(engine: &Engine, project: &Path) -> Result<Option<Vec<Target>>> {
    let path = engine.cache_dir(project).join("Targets.json");
    if !path.is_file() {
        return Ok(None);
    }
    let targets = read_json::<Targets>(&path)?.targets;
    Ok((!targets.is_empty()).then_some(targets))
}

pub fn query(engine: &Engine, project: &Path) -> Result<Vec<Target>> {
    let dir = engine.cache_dir(project);
    fs::create_dir_all(&dir)?;
    let out = dir.join("Targets.json");
    let mut args = vec![
        "-Mode=QueryTargets".into(),
        format!("-Project={}", project.display()),
        format!("-Output={}", out.display()),
        "-IncludeAllTargets".into(),
        "-DontIncludeParentAssembly".into(),
    ];
    engine.ubt(&args, None)?;
    let mut targets = read_json::<Targets>(&out)?.targets;
    if targets.is_empty() {
        // Content-only projects inherit engine targets.
        args.pop();
        args.push("-DontIncludeProgramTargets".into());
        engine.ubt(&args, None)?;
        targets = read_json::<Targets>(&out)?.targets;
    }
    ensure!(!targets.is_empty(), "UnrealBuildTool reported no targets");
    Ok(targets)
}

pub fn pick<'a>(targets: &'a [Target], requested: Option<&str>) -> Result<&'a Target> {
    if let Some(name) = requested {
        return targets
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .with_context(|| format!("UBT did not report target {name}"));
    }
    let editors: Vec<_> = targets.iter().filter(|t| t.kind == "Editor").collect();
    if let Some(t) = editors.iter().find(|t| t.is_default == Some(true)) {
        return Ok(t);
    }
    match editors.as_slice() {
        [t] => Ok(t),
        [] => bail!("No editor target; choose an actual project target with --target"),
        _ => bail!(
            "Multiple editor targets: {}. Set --target to the one to index.",
            editors
                .iter()
                .map(|v| v.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(name: &str, default: Option<bool>) -> Target {
        Target {
            name: name.into(),
            kind: "Editor".into(),
            is_default: default,
        }
    }

    #[test]
    fn selects_ubt_default_not_the_descriptor_or_module_name() {
        let targets = [
            editor("ToolsEditor", Some(false)),
            editor("GameEditor", Some(true)),
        ];
        assert_eq!(pick(&targets, None).unwrap().name, "GameEditor");
        assert_eq!(
            pick(&targets, Some("toolseditor")).unwrap().name,
            "ToolsEditor"
        );
        assert!(pick(&[editor("One", None), editor("Two", None)], None).is_err());
    }
}
