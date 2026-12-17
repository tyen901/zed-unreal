use super::{CDB, commands::write_content};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};

fn portable(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Prefix {
    pub editor: String,
    pub background: String,
}

fn module_flags(dir: &Path, header: &Path) -> Result<Prefix> {
    // Engine headers borrow project commands, but must not import themselves.
    let header = portable(header);
    let wrapper = write_content(
        dir,
        "h",
        &format!("#ifdef ZED_UNREAL_PCH\n#include \"{header}\"\n#undef CURRENT_FILE_ID\n#endif\n"),
    )?;
    let wrapper = portable(&wrapper);
    let map = write_content(
        dir,
        "modulemap",
        &format!("module ZedUnreal {{ header \"{wrapper}\" export * }}\n"),
    )?;
    let flags = format!(
        "/FI\"{wrapper}\"\n\
         /clang:-fmodules\n\
         /clang:-fno-implicit-module-maps\n\
         \"/clang:-fmodule-map-file={}\"\n\
         \"/clang:-fmodules-cache-path={}/Modules\"\n",
        portable(&map),
        portable(dir),
    );
    Ok(Prefix {
        editor: format!("@{}", write_content(dir, "rsp", &flags)?.display()),
        background: format!("/FI{wrapper}"),
    })
}

// clangd strips /Yu, so cache the shared header as a Clang module.
pub(super) fn prepare(
    dir: &Path,
    cwd: &Path,
    compiler: &Path,
    clangd: &Path,
    header: &Path,
    response: &Path,
) -> Result<Prefix> {
    let start = Instant::now();
    let prefix = module_flags(dir, header)?;

    // Even at the same version, clang-cl and standalone clangd use different module keys.
    // Parse just the forced includes, without publishing a synthetic project source.
    let temp = tempfile::tempdir_in(dir)?;
    let source = temp.path().join("warmup.cpp");
    fs::write(&source, "// Shared Unreal header\n")?;
    let commands = serde_json::json!([{
        "directory": cwd,
        "file": source,
        "arguments": [compiler, prefix.editor, format!("@{}", response.display()), "-DZED_UNREAL_PCH", source]
    }]);
    fs::write(temp.path().join(CDB), serde_json::to_vec(&commands)?)?;
    let output = Command::new(clangd)
        .current_dir(cwd)
        .arg(format!("--compile-commands-dir={}", temp.path().display()))
        .arg(format!("--check={}", source.display()))
        .args([
            "--enable-config=false",
            "--clang-tidy=false",
            "--check-locations=false",
            "--log=error",
        ])
        .stdin(Stdio::null())
        .output()
        .context("Preparing the shared Unreal header with standalone clangd")?;
    ensure!(
        output.status.success(),
        "clangd {}: {}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    println!(
        "Shared Unreal header ready in {:.2}s",
        start.elapsed().as_secs_f64()
    );
    Ok(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_uses_the_ubt_variant_and_keeps_the_uht_file_id_private() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let shared = dir.path().join("Unreal Ed/SharedPCH.UnrealEd.Cpp20.h");
        let prefix = module_flags(dir.path(), &shared)?;
        assert_eq!(prefix, module_flags(dir.path(), &shared)?);
        assert_ne!(
            prefix,
            module_flags(dir.path(), &shared.with_file_name("SharedPCH.Core.h"))?
        );
        let args = fs::read_to_string(prefix.editor.strip_prefix('@').unwrap())?;
        let wrapper = args.split('"').nth(1).unwrap();
        assert_eq!(prefix.background, format!("/FI{wrapper}"));
        let map = args
            .split("-fmodule-map-file=")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        assert!(fs::read_to_string(map)?.contains(wrapper));
        assert_eq!(
            fs::read_to_string(wrapper)?,
            format!(
                "#ifdef ZED_UNREAL_PCH\n#include \"{}\"\n#undef CURRENT_FILE_ID\n#endif\n",
                portable(&shared)
            )
        );
        assert!(args.contains("/clang:-fno-implicit-module-maps"));
        assert!(!args.contains("-skip-function-bodies"));
        Ok(())
    }
}
