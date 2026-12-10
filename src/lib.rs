use std::path::Path;
use zed_extension_api as zed;

struct UnrealExtension;
const TOOL: &str = "tools/target/release/zed-unreal.exe";

impl zed::Extension for UnrealExtension {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        _: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> zed::Result<zed::Command> {
        if zed::current_platform().0 != zed::Os::Windows {
            return Err("Unreal workspace tools require Windows".into());
        }

        // The host sets PWD to this extension's work directory in the actual Zed profile.
        let work = std::env::var("PWD").map_err(|error| error.to_string())?;
        let work = Path::new(&work);
        let extensions = work
            .parent()
            .and_then(Path::parent)
            .ok_or("Missing Zed extensions directory")?;
        let id = work.file_name().ok_or("Missing Zed extension ID")?;
        Ok(zed::Command {
            command: extensions
                .join("installed")
                .join(id)
                .join(TOOL)
                .to_string_lossy()
                .into_owned(),
            args: vec!["serve".into(), "--workspace".into(), worktree.root_path()],
            env: Vec::new(),
        })
    }
}

zed::register_extension!(UnrealExtension);
