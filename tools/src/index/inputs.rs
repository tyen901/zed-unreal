use super::model::Module;
use crate::engine::read_json;
use anyhow::Result;
use regex_lite::Regex;
use serde::Deserialize;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::PathBuf,
};
use walkdir::WalkDir;

#[derive(Default)]
pub(super) struct Inputs {
    pub sources: BTreeSet<PathBuf>,
    pub headers: BTreeSet<PathBuf>,
    pub generated: BTreeSet<PathBuf>,
}

impl Inputs {
    pub fn collect(module: &Module) -> Result<Self> {
        let mut files = Self::default();
        for dir in &module.sources {
            for item in WalkDir::new(dir) {
                let item = item?;
                if !item.file_type().is_file() {
                    continue;
                }
                let Some(ext) = item.path().extension() else {
                    continue;
                };
                if ["cpp", "cc", "cxx", "c"]
                    .iter()
                    .any(|kind| ext.eq_ignore_ascii_case(kind))
                {
                    files.sources.insert(item.into_path());
                } else if ext.eq_ignore_ascii_case("h") || ext.eq_ignore_ascii_case("hpp") {
                    files.headers.insert(item.into_path());
                }
            }
        }
        if files.headers.is_empty() && files.sources.is_empty() {
            return Ok(files);
        }

        // -IncludeHeaders writes H/<directory index>/<header>.cpp only for
        // headers UBT considers independently compilable for this platform.
        let intermediate = module.settings.intermediate()?;
        let dir = intermediate.join("H");
        let mut eligible = HashSet::new();
        if dir.is_dir() {
            for entry in WalkDir::new(dir).min_depth(2).max_depth(2) {
                let entry = entry?;
                if let Some(name) = entry.path().file_stem() {
                    eligible.insert(name.to_owned());
                }
            }
        }
        files
            .headers
            .retain(|file| file.file_name().is_some_and(|name| eligible.contains(name)));
        files.generated = module.reflection(&files.sources)?;
        let inline = intermediate.join("PerModuleInline.gen.cpp");
        if inline.is_file() {
            files.generated.insert(inline);
        }
        Ok(files)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LiveCodingInfo {
    remap_unity_files: HashMap<String, Vec<String>>,
}

impl Module {
    fn reflection(&self, sources: &BTreeSet<PathBuf>) -> Result<BTreeSet<PathBuf>> {
        let mut generated = BTreeSet::new();
        for dir in &self.generated {
            for item in fs::read_dir(dir)? {
                let item = item?;
                if item.file_name().to_string_lossy().ends_with(".gen.cpp") {
                    generated.insert(item.path());
                }
            }
        }
        if generated.is_empty() {
            return Ok(generated);
        }

        // UEBuildModuleCPP removes inlined reflection code before writing
        // the unity map. The module initializer identifies a UHT unity group.
        let map = self.settings.intermediate()?.join("LiveCodingInfo.json");
        if map.is_file() {
            let info: LiveCodingInfo = read_json(&map)?;
            let members = info
                .remap_unity_files
                .values()
                .flatten()
                .filter_map(|file| file.strip_suffix(".obj"))
                .collect::<HashSet<_>>();
            if members.iter().any(|name| name.ends_with(".init.gen.cpp")) {
                generated.retain(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| members.contains(name))
                });
                return Ok(generated);
            }
        }

        // Shipping and Test omit the map. Match the include directive used
        // by SourceFileMetadataCache without doing another directory walk.
        let inline =
            Regex::new(r"(?m)^\s*#\s*include\s*UE_INLINE_GENERATED_CPP_BY_NAME\(([^)\r\n]+)\)")?;
        for file in sources {
            if !file
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("cpp"))
            {
                continue;
            }
            let bytes = fs::read(file)?;
            let text = String::from_utf8_lossy(&bytes);
            for capture in inline.captures_iter(text.trim_start_matches('\u{feff}')) {
                let name = format!("{}.gen.cpp", capture[1].trim());
                for dir in &self.generated {
                    generated.remove(&dir.join(&name));
                }
            }
        }
        Ok(generated)
    }
}
