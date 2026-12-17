use crate::files::read_json;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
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
    pub cache_dir: PathBuf,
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
        let version = format!(
            "{}.{}.{}",
            ver.major_version, ver.minor_version, ver.patch_version
        );
        let mut key = DefaultHasher::new();
        (&root, &version, ver.changelist, project).hash(&mut key);
        let cache_dir = crate::files::data_dir()?
            .join("Index")
            .join(env!("EXTENSION_VERSION"))
            .join(format!("clangd-{:016x}", key.finish()));
        Ok(Engine {
            root,
            version,
            cache_dir,
        })
    }
}

impl Engine {
    pub fn cached_targets(&self) -> Option<Vec<Target>> {
        let targets = read_json::<Targets>(&self.cache_dir.join("Targets.json"))
            .ok()?
            .targets;
        (!targets.is_empty()).then_some(targets)
    }

    pub fn ubt(&self, args: &[String]) -> Command {
        let mut command = Command::new(self.root.join(BUILD_SCRIPT));
        command.args(args).arg("-WaitMutex");
        command
    }

    pub fn query(&self, args: &[String], llvm: Option<&Path>) -> Result<()> {
        let mut command = self.ubt(args);
        if let Some(root) = llvm {
            command.env("LLVM_PATH", root);
        }
        // Installed engines share MarketplaceRules.dll across versions, but
        // Unreal's -WaitMutex is per engine. Retry only this sharing violation.
        let mut retried = false;
        loop {
            let mut output = command.output().context("Starting UnrealBuildTool query")?;
            output.stdout.extend(output.stderr);
            let log = String::from_utf8_lossy(&output.stdout);
            if !output.status.success() && !retried && wait_for_rules(&log)? {
                retried = true;
                continue;
            }
            io::stdout().write_all(&output.stdout)?;
            if output.status.success() {
                return Ok(());
            }
            let reason = log
                .lines()
                .find(|line| {
                    line.contains("Unhandled exception:")
                        || line.contains("error ")
                        || line.starts_with("Error:")
                })
                .unwrap_or("See the UnrealBuildTool log");
            bail!("UnrealBuildTool exited {}. {reason}", output.status);
        }
    }
}

fn wait_for_rules(log: &str) -> Result<bool> {
    let Some(path) = log
        .lines()
        .filter(|line| line.contains("being used by another process"))
        .flat_map(|line| line.split('\''))
        .map(Path::new)
        .find(|path| path.ends_with("MarketplaceRules.dll") && path.is_absolute())
    else {
        return Ok(false);
    };
    println!(
        "Waiting for another Unreal process to release {}...",
        path.display()
    );
    let start = Instant::now();
    // Probe without creating or truncating the assembly.
    loop {
        match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
        {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(e)
                if matches!(
                    e.raw_os_error().map(i32::cast_unsigned),
                    Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                ) =>
            {
                ensure!(
                    start.elapsed() < Duration::from_mins(2),
                    "{} is still locked. Retry after the other Unreal job finishes.",
                    path.display()
                );
                thread::sleep(Duration::from_millis(500));
            }
            Err(e) => return Err(e).with_context(|| format!("Checking {}", path.display())),
        }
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

pub fn query(engine: &Engine, project: &Path) -> Result<Vec<Target>> {
    let dir = &engine.cache_dir;
    // A build without a cache can query targets during an index refresh.
    let _lock = crate::files::lock(&dir.join("Targets.lock"))?;
    let out = crate::files::pending(dir.join("Targets.pending.json"))?;
    let mut args = vec![
        "-Mode=QueryTargets".into(),
        format!("-Project={}", project.display()),
        format!("-Output={}", out.display()),
        "-IncludeAllTargets".into(),
        "-DontIncludeParentAssembly".into(),
    ];
    engine.query(&args, None)?;
    let mut targets = read_json::<Targets>(&out)?.targets;
    if targets.is_empty() {
        // Content-only projects inherit engine targets.
        args.pop();
        args.push("-DontIncludeProgramTargets".into());
        engine.query(&args, None)?;
        targets = read_json::<Targets>(&out)?.targets;
    }
    ensure!(!targets.is_empty(), "UnrealBuildTool reported no targets");
    out.persist(dir.join("Targets.json"))?;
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
