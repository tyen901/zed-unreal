use super::{
    CDB, PROJECT_SOURCES,
    inputs::Inputs,
    model::{CompileSettings, Module, TargetDetails},
    preamble,
};
use crate::engine::Engine;
use anyhow::{Result, ensure};
use regex_lite::Regex;
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    path::{Path, PathBuf},
};

// TargetRules.NumIncludedBytesPerUnityCPP in UE 5.8.
const UNITY_BYTES: u64 = 384 * 1024;

#[derive(Serialize)]
struct Entry {
    file: PathBuf,
    directory: PathBuf,
    arguments: Vec<String>,
}

struct Publisher<'a> {
    output: &'a Path,
    project: &'a Path,
    engine: &'a Path,
    sources: Regex,
    entries: Vec<Entry>,
    preambles: HashMap<PathBuf, String>,
    authored: usize,
    headers: usize,
    generated: usize,
    units: usize,
}

fn add_headers(groups: &mut [Vec<PathBuf>], headers: BTreeSet<PathBuf>) {
    // Include a header after its implementation so normal include guards
    // can skip it. Unreferenced headers share the first job in their module.
    let mut owners = HashMap::new();
    for (index, files) in groups.iter().enumerate() {
        for file in files {
            if let Some(stem) = file.file_stem().and_then(|name| name.to_str()) {
                owners.insert(stem.strip_suffix(".gen").unwrap_or(stem).to_owned(), index);
            }
        }
    }
    for file in headers {
        let owner = file
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|stem| owners.get(stem))
            .copied()
            .unwrap_or_default();
        groups[owner].push(file);
    }
}

pub(super) fn publish(
    details: &Path,
    dir: &Path,
    root: &Path,
    engine: &Engine,
) -> Result<(usize, usize, usize, usize)> {
    let data = fs::read(details)?;
    let target: TargetDetails<'_> = serde_json::from_slice(&data)?;
    let mut db = Publisher {
        output: dir,
        project: root,
        engine: &engine.root.join("Engine"),
        sources: Regex::new(&format!("(?i)^{PROJECT_SOURCES}$"))?,
        entries: Vec::new(),
        preambles: HashMap::new(),
        authored: 0,
        headers: 0,
        generated: 0,
        units: 0,
    };
    for module in target.modules(root)?.into_values() {
        db.module(&module)?;
    }
    ensure!(db.authored > 0, "UBT reported no project C++ sources");

    // Publish only after all referenced files exist. Do not wake clangd's
    // database watcher when the model is unchanged.
    let path = dir.join(CDB);
    let data = serde_json::to_vec(&db.entries)?;
    if fs::read(&path).ok().as_deref() != Some(data.as_slice()) {
        let mut stage = tempfile::NamedTempFile::new_in(dir)?;
        stage.write_all(&data)?;
        stage.persist(path)?;
    }
    Ok((db.authored, db.headers, db.generated, db.units))
}

impl Publisher<'_> {
    fn entry(&mut self, module: &Module, response: &Path, prefix: Option<&str>, file: PathBuf) {
        let mut arguments = vec![module.settings.compiler_path.display().to_string()];
        if let Some(prefix) = prefix {
            arguments.push(prefix.to_owned());
        }
        arguments.push(format!("@{}", response.display()));
        arguments.push(file.display().to_string());
        self.entries.push(Entry {
            arguments,
            directory: self.engine.join("Source"),
            file,
        });
    }

    fn editor_prefix(
        &mut self,
        settings: &CompileSettings,
        header: &Path,
        response: &Path,
    ) -> Result<String> {
        if let Some(prefix) = self.preambles.get(header) {
            return Ok(prefix.clone());
        }
        let prefix = preamble::prepare(
            self.output,
            &self.engine.join("Source"),
            &settings.compiler_path,
            header,
            response,
        )?;
        self.preambles.insert(header.to_owned(), prefix.clone());
        Ok(prefix)
    }

    fn module(&mut self, module: &Module) -> Result<()> {
        let Inputs {
            sources,
            headers,
            generated,
        } = Inputs::collect(module)?;
        if sources.is_empty() && headers.is_empty() {
            return Ok(());
        }

        let settings = &module.settings;
        let cpp = write_content(self.output, "rsp", &settings.response("cpp")?)?;
        // clangd consumes the same UBT flags for both kinds of command. Only
        // interactive commands import a module. The indexer must enter each
        // header to record the include graph (clangd IndexAction.cpp).
        let header = settings.shared_header();
        let include = header.map(|path| format!("/FI{}", path.display()));
        let editor = header
            .map(|path| self.editor_prefix(settings, path, &cpp))
            .transpose()?;
        let mut c = None;
        let mut groups = Vec::<Vec<PathBuf>>::new();
        let mut bytes = 0;
        self.authored += sources.len();
        self.headers += headers.len();
        for file in sources {
            let relative = file
                .strip_prefix(self.project)?
                .to_string_lossy()
                .replace('\\', "/");
            let is_c = file.extension().is_some_and(|ext| ext == "c");
            if is_c && c.is_none() {
                c = Some(write_content(self.output, "rsp", &settings.response("c")?)?);
            }
            let prefix = if self.sources.is_match(&relative) {
                if groups.is_empty() || bytes >= UNITY_BYTES {
                    groups.push(Vec::new());
                    bytes = 0;
                }
                bytes += file.metadata()?.len();
                groups.last_mut().unwrap().push(file.clone());
                editor.as_deref()
            } else {
                self.units += 1;
                if is_c { None } else { include.as_deref() }
            };
            let response = if is_c { c.as_ref().unwrap() } else { &cpp };
            self.entry(module, response, prefix, file);
        }

        // Use the same module flags for UHT output. Spread generated code
        // across the existing jobs so it does not need a second header parse.
        self.generated += generated.len();
        if groups.is_empty() && (!generated.is_empty() || !headers.is_empty()) {
            groups.push(Vec::new());
        }
        let count = groups.len();
        for (i, file) in generated.into_iter().enumerate() {
            groups[i % count].push(file);
        }
        add_headers(&mut groups, headers);
        for files in groups {
            // The command is part of the batch identity, including its shared header.
            let mut text = format!(
                "// {} @{}\n",
                include.as_deref().unwrap_or_default(),
                cpp.display()
            );
            for file in files {
                writeln!(
                    text,
                    "#include \"{}\"",
                    file.to_string_lossy().replace('\\', "/")
                )?;
            }
            let unit = write_content(self.output, "cpp", &text)?;
            self.entry(module, &cpp, include.as_deref(), unit);
            self.units += 1;
        }
        Ok(())
    }
}

pub(super) fn write_content(dir: &Path, extension: &str, text: &str) -> Result<PathBuf> {
    let mut hash = DefaultHasher::new();
    text.hash(&mut hash);
    let path = dir.join(format!("{:016x}.{extension}", hash.finish()));
    if !path.is_file() {
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(text.as_bytes())?;
        tmp.persist(&path)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn uses_ubt_flags_and_indexes_each_input_once() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("Game With Spaces");
        let engine = Engine {
            root: temp.path().join("UE"),
            version: "5.8.4".into(),
            changelist: 1,
        };
        let output = root.join("Intermediate/Zed");
        let details = output.join("TargetDetails.json");
        let mut data = json!({"dirToModule": {}, "moduleToCompileSettings": {}});
        data["dirToModule"][engine.root.display().to_string()] = json!("Engine");
        fs::create_dir_all(&output)?;
        let mut expected = BTreeSet::new();
        for (name, folder) in [("Game", "Source/Game"), ("Tools", "Plugins/P/Source/Tools")] {
            let source = root.join(folder);
            let inc = root.join("Intermediate/Inc").join(name);
            let build = root.join("Intermediate/Build").join(name);
            for dir in [&source, &inc.join("UHT"), &build] {
                fs::create_dir_all(dir)?;
            }
            for file in [
                source.join(format!("{name}.cpp")),
                inc.join(format!("UHT/{name}.init.gen.cpp")),
                build.join("PerModuleInline.gen.cpp"),
            ] {
                fs::write(&file, "")?;
                expected.insert(file);
            }
            fs::write(inc.join("UHT/Inline.gen.cpp"), "")?;
            let standalone = source.join("Unpaired.h");
            fs::write(&standalone, "#pragma once")?;
            expected.insert(standalone);
            fs::write(source.join("Excluded.h"), "")?;
            fs::create_dir_all(build.join("H/0"))?;
            fs::write(build.join("H/0/Unpaired.h.cpp"), "")?;
            if name == "Game" {
                // The IDE target has a native unity map.
                fs::write(
                    build.join("LiveCodingInfo.json"),
                    r#"{"RemapUnityFiles":{"Module.Game.gen.cpp.obj":["Game.init.gen.cpp.obj"]}}"#,
                )?;
            } else {
                fs::write(
                    source.join("Tools.cpp"),
                    "#include UE_INLINE_GENERATED_CPP_BY_NAME(Inline)\n",
                )?;
            }
            fs::write(
                build.join(format!("{name}.Shared.rsp")),
                format!("/c\n/Z7\n/Ox\n/D{name}\n/I \"ThirdParty/User\"\n/imsvc \"SDK\"\n"),
            )?;
            for dir in [&source, &inc] {
                data["dirToModule"][dir.display().to_string()] = json!(name);
            }
            data["moduleToCompileSettings"][name] = json!({
                "compilerPath": "clang-cl.exe",
                "compilerAdditionalArgs": {"cpp": ["/TP", "/std:c++20"], "c": ["/TC"]},
                "defines": [],
                "forcedIncludes": ["SharedPCH.Engine.h", build.join(format!("Definitions.{name}.h"))]
            });
        }
        fs::write(root.join("Source/Game/Native.c"), "")?;
        fs::write(&details, data.to_string())?;
        assert_eq!(publish(&details, &output, &root, &engine)?, (3, 2, 4, 3));
        let database = fs::read(output.join(CDB))?;
        let entries: Vec<Value> = serde_json::from_slice(&database)?;
        assert_eq!(entries.len(), 5);
        for entry in entries {
            let path = Path::new(entry["file"].as_str().unwrap());
            let flags = fs::read_to_string(&entry["arguments"][1].as_str().unwrap()[1..])?;
            assert!(flags.contains("/I \"ThirdParty/User\"\n/imsvc \"SDK\""));
            assert!(flags.starts_with("/Ox\n"));
            if path.ends_with("Native.c") {
                assert!(flags.contains("/TC\n") && flags.contains("Definitions.c.h"));
                assert!(!flags.contains("SharedPCH"));
            } else {
                assert!(flags.contains("/std:c++20\n/FI\"SharedPCH.Engine.h\"\n/FI"));
            }
            if path.starts_with(&output) {
                let contents = fs::read_to_string(path)?;
                for line in contents.lines().skip(1) {
                    let member = Path::new(line.split('"').nth(1).unwrap());
                    assert!(expected.remove(member));
                    let module = member.parent().unwrap().file_name().unwrap();
                    if module != "UHT" {
                        assert!(flags.contains(&format!("/D{}\n", module.to_string_lossy())));
                    }
                }
            }
        }
        assert!(expected.is_empty());
        publish(&details, &output, &root, &engine)?;
        assert_eq!(database, fs::read(output.join(CDB))?);
        Ok(())
    }
}
