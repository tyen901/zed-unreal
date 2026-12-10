use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    env, fs,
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

pub fn metadata(project: &Path) -> Result<Descriptor> {
    serde_json::from_str(fs::read_to_string(project)?.trim_start_matches('\u{feff}'))
        .context("Invalid .uproject JSON")
}
pub fn descriptor(input: &Path) -> Result<PathBuf> {
    let path = dunce::canonicalize(input)
        .with_context(|| format!("Project not found: {}", input.display()))?;
    if path.is_file() {
        ensure!(
            path.extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("uproject")),
            "Select a .uproject, not {}",
            path.display()
        );
        return Ok(path);
    }
    let mut found = fs::read_dir(&path)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("uproject"))
        })
        .collect::<Vec<_>>();
    ensure!(
        found.len() == 1,
        "{} contains {} .uproject files; select the descriptor explicitly.",
        path.display(),
        found.len()
    );
    Ok(found.pop().unwrap())
}
pub struct Engine {
    pub root: PathBuf,
    pub version: String,
    pub changelist: u64,
}
impl Engine {
    pub fn resolve(project: &Path, explicit: Option<&Path>) -> Result<Self> {
        let desc = metadata(project)?;
        let id = desc.engine_association.trim();
        let mut candidates = Vec::new();
        if let Some(explicit) = explicit {
            candidates.push(explicit.to_owned())
        } else if id.is_empty() {
            for dir in project.ancestors().skip(1) {
                if dir.join("Engine/Build/Build.version").is_file() {
                    candidates.push(dir.to_owned());
                    break;
                }
            }
        } else {
            if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(r"SOFTWARE\Epic Games\Unreal Engine\Builds")
                && let Ok(v) = k.get_value::<String, _>(id)
            {
                candidates.push(v.into())
            }
            if let Ok(k) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
                format!(r"SOFTWARE\EpicGames\Unreal Engine\{id}"),
                KEY_READ | KEY_WOW64_64KEY,
            ) && let Ok(v) = k.get_value::<String, _>("InstalledDirectory")
            {
                candidates.push(v.into())
            }
            if let Some(p) = env::var_os("ProgramData") {
                let p = PathBuf::from(p).join("Epic/UnrealEngineLauncher/LauncherInstalled.dat");
                if let Ok(data) = fs::read_to_string(p)
                    && let Ok(l) =
                        serde_json::from_str::<Launcher>(data.trim_start_matches('\u{feff}'))
                {
                    candidates.extend(
                        l.installation_list
                            .into_iter()
                            .filter(|e| e.app_name.eq_ignore_ascii_case(&format!("UE_{id}")))
                            .map(|e| e.install_location),
                    );
                }
            }
        }
        for path in candidates {
            let vf = path.join("Engine/Build/Build.version");
            if !vf.is_file() {
                continue;
            }
            let ver: BuildVersion = serde_json::from_slice(&fs::read(vf)?)?;
            ensure!(
                (ver.major_version, ver.minor_version) >= (5, 8),
                "UE 5.8 or later is required; found {}.{} at {}",
                ver.major_version,
                ver.minor_version,
                path.display()
            );
            let root = dunce::canonicalize(path)?;
            ensure!(
                root.join("Engine/Build/BatchFiles/Build.bat").is_file(),
                "No native Build.bat under {}",
                root.display()
            );
            return Ok(Self {
                root,
                changelist: ver.changelist,
                version: format!(
                    "{}.{}.{}",
                    ver.major_version, ver.minor_version, ver.patch_version
                ),
            });
        }
        bail!(
            "No installed engine for {} (EngineAssociation={id:?}). Register the source build with UnrealVersionSelector or set UE_ENGINE_ROOT to the engine root.",
            project.display()
        )
    }
    pub fn ubt(&self, args: &[String]) -> Result<()> {
        let build = self.root.join("Engine/Build/BatchFiles/Build.bat");
        let exit = Command::new(build)
            .args(args)
            .arg("-WaitMutex")
            .status()
            .context("Starting native UnrealBuildTool")?;
        ensure!(exit.success(), "UnrealBuildTool exited {exit}");
        Ok(())
    }
    pub fn editor(&self) -> PathBuf {
        self.root.join("Engine/Binaries/Win64/UnrealEditor.exe")
    }
}
#[derive(Debug, Deserialize, PartialEq)]
pub enum TargetType {
    Game,
    Editor,
    Client,
    Server,
    Program,
    #[serde(other)]
    Other,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Target {
    pub name: String,
    #[serde(rename = "Type")]
    pub kind: TargetType,
    pub default_target: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Targets {
    targets: Vec<Target>,
}
pub const INTERMEDIATE: &str = "Intermediate/Zed";
fn from_target_file(path: &Path) -> Result<Vec<Target>> {
    Ok(serde_json::from_slice::<Targets>(&fs::read(path)?)?.targets)
}
pub fn cached(project: &Path) -> Result<Option<Vec<Target>>> {
    let dir = project.parent().unwrap();
    for path in [
        dir.join(INTERMEDIATE).join("Targets.json"),
        dir.join("Intermediate/TargetInfo.json"),
    ] {
        if path.is_file() {
            let list = from_target_file(&path)?;
            if !list.is_empty() {
                return Ok(Some(list));
            }
        }
    }
    Ok(None)
}
pub fn query(e: &Engine, p: &Path) -> Result<Vec<Target>> {
    let dir = p.parent().unwrap().join(INTERMEDIATE);
    fs::create_dir_all(&dir)?;
    let out = dir.join("Targets.json");
    let mut args = vec![
        "-Mode=QueryTargets".into(),
        format!("-Project={}", p.display()),
        format!("-Output={}", out.display()),
        "-IncludeAllTargets".into(),
        "-DontIncludeParentAssembly".into(),
    ];
    e.ubt(&args)?;
    let read = || from_target_file(&out);
    let mut targets = read()?;
    if targets.is_empty() {
        // Content-only .uprojects use the engine's targets.
        args.pop();
        args.push("-DontIncludeProgramTargets".into());
        e.ubt(&args)?;
        targets = read()?;
    }
    ensure!(!targets.is_empty(), "UnrealBuildTool reported no targets");
    Ok(targets)
}
pub fn pick<'a>(targets: &'a [Target], requested: Option<&str>) -> Result<&'a str> {
    if let Some(name) = requested {
        return targets
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .map(|t| t.name.as_str())
            .with_context(|| format!("UBT did not report target {name}"));
    }
    let editors: Vec<_> = targets
        .iter()
        .filter(|t| t.kind == TargetType::Editor)
        .collect();
    if let Some(t) = editors.iter().find(|t| t.default_target == Some(true)) {
        return Ok(&t.name);
    }
    match editors.as_slice() {
        [t] => Ok(&t.name),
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
            kind: TargetType::Editor,
            default_target: default,
        }
    }
    #[test]
    fn selects_ubt_default_not_the_descriptor_or_module_name() {
        let targets = [
            editor("ToolsEditor", Some(false)),
            editor("GameEditor", Some(true)),
        ];
        assert_eq!(pick(&targets, None).unwrap(), "GameEditor");
        assert_eq!(pick(&targets, Some("toolseditor")).unwrap(), "ToolsEditor");
        assert!(pick(&[editor("One", None), editor("Two", None)], None).is_err());
    }
}
