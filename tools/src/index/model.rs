use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchSettings {
    pub binary_path: String,
    pub arguments: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TargetDetails<'a> {
    pub launch_settings: LaunchSettings,
    dir_to_module: Option<BTreeMap<PathBuf, String>>,
    #[serde(borrow)]
    module_to_compile_settings: Option<HashMap<String, &'a RawValue>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CompileSettings {
    pub compiler_path: PathBuf,
    compiler_additional_args: HashMap<String, Vec<String>>,
    defines: Vec<String>,
    forced_includes: Vec<PathBuf>,
}

pub(super) struct Module {
    pub settings: CompileSettings,
    pub sources: Vec<PathBuf>,
    pub generated: Vec<PathBuf>,
}

impl TargetDetails<'_> {
    pub fn modules(&self, root: &Path) -> Result<BTreeMap<String, Module>> {
        let dirs = self
            .dir_to_module
            .as_ref()
            .context("Missing UBT module paths")?;
        let settings = self
            .module_to_compile_settings
            .as_ref()
            .context("Missing UBT compile settings")?;
        let mut modules = BTreeMap::<String, Module>::new();
        for (dir, name) in dirs {
            let Ok(relative) = dir.strip_prefix(root) else {
                continue;
            };
            let generated = relative
                .iter()
                .any(|part| part.eq_ignore_ascii_case("Intermediate"));
            let directory = if generated {
                dir.join("UHT")
            } else {
                dir.clone()
            };
            if !directory.is_dir() {
                continue;
            }
            let module = match modules.entry(name.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let name = entry.key();
                    let raw = settings
                        .get(name)
                        .with_context(|| format!("Missing UBT compile settings for {name}"))?;
                    let settings = serde_json::from_str(raw.get())
                        .with_context(|| format!("Invalid UBT compile settings for {name}"))?;
                    entry.insert(Module {
                        settings,
                        sources: Vec::new(),
                        generated: Vec::new(),
                    })
                }
            };
            if generated {
                module.generated.push(directory);
            } else {
                module.sources.push(directory);
            }
        }
        Ok(modules)
    }
}

impl CompileSettings {
    // Only a leading shared header is independent of module definitions.
    pub fn shared_header(&self) -> Option<&Path> {
        let path = self.forced_includes.first()?;
        let name = path.file_name()?.to_str()?;
        (name.starts_with("SharedPCH.")
            && path.extension()?.eq_ignore_ascii_case("h")
            && path.is_absolute())
        .then_some(path)
    }

    pub fn intermediate(&self) -> Result<&Path> {
        self.forced_includes
            .iter()
            .find(|file| {
                file.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| {
                        name.starts_with("Definitions.") || name.starts_with("PCH.")
                    })
            })
            .and_then(|file| file.parent())
            .context("UBT did not supply a module definitions header or private PCH")
    }

    pub fn response(&self, language: &str) -> Result<String> {
        // QueryMode loses the distinction between /I and /imsvc.
        let dir = self.intermediate()?;
        let short = dir.file_name().context("Missing UBT module name")?;
        let path = dir.join(format!("{}.Shared.rsp", short.to_string_lossy()));
        let shared = fs::read_to_string(&path)
            .with_context(|| format!("Reading UBT compiler flags from {}", path.display()))?;
        let extra = self
            .compiler_additional_args
            .get(language)
            .with_context(|| format!("Missing UBT compiler arguments for {language}"))?;
        let mut flags = String::with_capacity(shared.len());
        for flag in shared
            .trim_start_matches('\u{feff}')
            .lines()
            .chain(extra.iter().map(String::as_str))
        {
            // SDK path casing must match clangd's dependency hashes.
            if let Some(sdk) = flag
                .strip_prefix("/imsvc \"")
                .and_then(|s| s.strip_suffix('"'))
                && Path::new(sdk).is_absolute()
            {
                let directory = dunce::canonicalize(sdk)
                    .with_context(|| format!("Resolving system include directory {sdk}"))?;
                writeln!(
                    flags,
                    "/imsvc \"{}\"",
                    directory.to_string_lossy().replace('\\', "/")
                )?;
                continue;
            }
            if !matches!(
                flag,
                "/c" | "-Z7"
                    | "/Z7"
                    | "/Zo"
                    | "-fstandalone-debug"
                    | "-fno-eliminate-unused-debug-types"
                    | "-Xclang -gcodeview-ghash"
            ) {
                writeln!(flags, "{flag}")?;
            }
        }
        for define in &self.defines {
            writeln!(flags, "/D\"{}\"", define.replace('"', "\\\""))?;
        }
        if language == "c" {
            writeln!(flags, "/FI\"{}\"", dir.join("Definitions.c.h").display())?;
        }
        // The command prefix supplies the shared header.
        let start = usize::from(self.shared_header().is_some());
        for path in &self.forced_includes[start..] {
            if language == "c"
                && (path.parent() == Some(dir)
                    || path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("SharedPCH.")))
            {
                continue;
            }
            writeln!(flags, "/FI\"{}\"", path.display())?;
        }
        Ok(flags)
    }
}
