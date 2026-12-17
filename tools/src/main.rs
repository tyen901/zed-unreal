mod descriptor_server;
mod engine;
mod files;
mod index;
mod job;
mod llvm;
mod profile;
mod workspace;

use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use engine::{Engine, Target};
use profile::{Configuration, Mode, Profile};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, ValueEnum)]
enum Action {
    Serve,
    Configure,
    Refresh,
    Info,
    InstallLlvm,
    Build,
    Rebuild,
    RunEditor,
    RunGame,
}

#[derive(Parser)]
#[command(version = env!("EXTENSION_VERSION"), about = "Build and launch Unreal projects from Zed")]
struct Args {
    #[arg(value_enum)]
    action: Action,
    /// A .uproject or its directory.
    #[arg(long, env = "ZED_UNREAL_PROJECT", default_value = ".")]
    project: PathBuf,
    /// Zed worktree root (defaults to the project directory).
    #[arg(long)]
    workspace: Option<PathBuf>,
    #[arg(long, env = "UE_ENGINE_ROOT")]
    engine: Option<PathBuf>,
    #[arg(long, env = "ZED_UNREAL_TARGET")]
    target: Option<String>,
    /// Select a configuration when generating the workspace.
    #[arg(long, value_enum, ignore_case = true)]
    config: Option<Configuration>,
    /// Launch using the existing binaries.
    #[arg(long)]
    no_build: bool,
}

fn workspace_root(requested: Option<&Path>, project: &Path) -> Result<PathBuf> {
    let folder = project.parent().unwrap();
    let root = dunce::canonicalize(requested.unwrap_or(folder))?;
    // Zed can open a single file as a worktree.
    let root = if root == project {
        folder.to_owned()
    } else {
        root
    };
    ensure!(
        root.is_dir() && project.starts_with(&root),
        "The Zed worktree must contain the .uproject"
    );
    Ok(root)
}

struct Project<'a> {
    engine: &'a Engine,
    path: &'a Path,
    target: &'a Target,
    profile: Profile,
}

impl Project<'_> {
    fn build(&self, rebuild: bool) -> Result<()> {
        let mut build = self.engine.ubt(&[
            self.target.name.clone(),
            "Win64".into(),
            self.profile.configuration.name().into(),
            format!("-Project={}", self.path.display()),
            "-NoHotReloadFromIDE".into(),
        ]);
        if rebuild {
            build.arg("-Rebuild");
        }
        let exit = build.status()?;
        ensure!(exit.success(), "UnrealBuildTool exited {exit}");
        Ok(())
    }

    fn run(&self, mode: Mode, no_build: bool) -> Result<()> {
        ensure!(
            self.target.kind == "Editor",
            "Launching an uncooked project requires an editor target"
        );
        if !no_build {
            self.build(false)?;
        }
        let launch = index::LaunchSettings::load(
            self.engine,
            self.path,
            &self.target.name,
            self.profile.configuration.name(),
            false,
            None,
        )?;
        let mut command = Command::new(&launch.binary_path);
        command
            .current_dir(&self.engine.root)
            .args(self.profile.arguments(&launch, mode));
        if no_build {
            // Override Unreal's Force Compilation at Startup preference.
            command.arg("-SkipCompile");
        }
        let exit = command
            .status()
            .with_context(|| format!("Launching {}", launch.binary_path))?;
        ensure!(exit.success(), "Unreal Editor exited {exit}");
        Ok(())
    }

    fn configure(&self, root: &Path, refresh: bool) -> Result<()> {
        let config = self.profile.configuration.name();
        let (db, launch) =
            index::Database::prepare(self.engine, self.path, &self.target.name, config, refresh)?;
        workspace::configure(root, self, &launch, &db)?;
        println!("{} ({config}), {}", self.target.name, db.dir.display());
        Ok(())
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    if matches!(args.action, Action::Serve) {
        job::own_children()?;
        return descriptor_server::serve(&args);
    }

    let path = engine::descriptor(&args.project)?;
    let descriptor: engine::Descriptor = files::read_json(&path)?;
    let engine = descriptor.engine(&path, args.engine.as_deref())?;
    println!(
        "{}: UE {} at {}",
        path.display(),
        engine.version,
        engine.root.display()
    );
    if matches!(args.action, Action::InstallLlvm) {
        let llvm = llvm::Llvm::ensure(&engine)?;
        println!("LLVM {} at {}", llvm.version, llvm.root.display());
        println!("Standalone clangd at {}", llvm.clangd().display());
        return Ok(());
    }
    let mut profile = Profile::load(&path)?;
    if let Some(config) = args.config {
        profile.configuration = config;
    }
    if matches!(args.action, Action::Info) {
        println!("configuration: {}", profile.configuration.name());
        for module in descriptor.modules {
            println!("module: {} ({})", module.name, module.kind);
        }
        for target in engine.cached_targets().unwrap_or_default() {
            println!("target: {} ({})", target.name, target.kind);
        }
        return Ok(());
    }
    let refresh = matches!(args.action, Action::Refresh);
    if matches!(args.action, Action::Configure | Action::Refresh) {
        job::replace_index(&path)?;
    }
    let targets = if !refresh && let Some(cached) = engine.cached_targets() {
        cached
    } else {
        engine::query(&engine, &path)?
    };
    let project = Project {
        engine: &engine,
        path: &path,
        target: engine::pick(&targets, args.target.as_deref())?,
        profile,
    };
    match args.action {
        Action::Build => project.build(false),
        Action::Rebuild => project.build(true),
        Action::RunEditor => project.run(Mode::Editor, args.no_build),
        Action::RunGame => project.run(Mode::Game, args.no_build),
        Action::Configure | Action::Refresh => {
            project.configure(&workspace_root(args.workspace.as_deref(), &path)?, refresh)
        }
        Action::Serve | Action::Info | Action::InstallLlvm => unreachable!(),
    }
}
