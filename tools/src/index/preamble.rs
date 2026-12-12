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

fn module_flags(dir: &Path, header: &Path) -> Result<String> {
    // A module exports its final macros. Do not export the reflection ID
    // of the last engine header into the open file.
    let wrapper = write_content(
        dir,
        "h",
        &format!(
            "#include \"{}\"\n#undef CURRENT_FILE_ID\n",
            portable(header)
        ),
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
    Ok(format!("@{}", write_content(dir, "rsp", &flags)?.display()))
}

// clangd strips /Yu. Ask Clang to cache UBT's shared header as a module.
// Clang owns the option hashes, locking and dependency validation.
pub(super) fn prepare(
    dir: &Path,
    cwd: &Path,
    compiler: &Path,
    header: &Path,
    response: &Path,
) -> Result<String> {
    let start = Instant::now();
    let prefix = module_flags(dir, header)?;

    // Use clangd's preamble options (Compiler.cpp and Preamble.cpp).
    // Empty stdin imports the prefix without compiling a project source.
    let output = Command::new(compiler)
        .current_dir(cwd)
        .arg(&prefix)
        .arg(format!("@{}", response.display()))
        .args([
            "/Zs",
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
        let args = fs::read_to_string(prefix.strip_prefix('@').unwrap())?;
        let wrapper = args.split('"').nth(1).unwrap();
        assert_eq!(
            fs::read_to_string(wrapper)?,
            format!(
                "#include \"{}\"\n#undef CURRENT_FILE_ID\n",
                portable(&shared)
            )
        );
        assert!(args.contains("/clang:-fno-implicit-module-maps"));
        assert!(!args.contains("-skip-function-bodies"));
        Ok(())
    }
}
