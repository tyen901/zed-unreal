use super::commands::write_content;
use anyhow::{Context, Result, ensure};
use std::{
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
    header: &Path,
    response: &Path,
) -> Result<Prefix> {
    let start = Instant::now();
    let prefix = module_flags(dir, header)?;

    // Match clangd's preamble flags so it can reuse the module.
    let output = Command::new(compiler)
        .current_dir(cwd)
        .arg(&prefix.editor)
        .arg(format!("@{}", response.display()))
        .args([
            "/Zs",
            "-DZED_UNREAL_PCH",
            "/clang:-fparse-all-comments",
            "-Xclang",
            "-fretain-comments-from-system-headers",
            "-Xclang",
            "-skip-function-bodies",
            "-",
        ])
        .stdin(Stdio::null())
        .output()
        .context("Preparing the shared Unreal header with clang-cl")?;
    ensure!(
        output.status.success(),
        "clang-cl {}: {}{}",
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
    use std::fs;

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
