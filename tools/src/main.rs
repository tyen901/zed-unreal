mod descriptor_server;
mod engine;
mod files;
mod index;
mod job;
mod llvm;
mod workspace;

use anyhow::{Result, ensure};
use clap::{Parser, ValueEnum};
use engine::{pick, query};
use std::path::{Path, PathBuf};

#[derive(Clone, ValueEnum)]
enum Action {
    Serve,
    Configure,
    Info,
    /// Install or locate the engine's preferred LLVM.
    InstallLlvm,
    Build,
    /// Force a full rebuild of the target before debugging.
    Rebuild,
    /// Build the editor target and run the uncooked game without a debugger.
    RunGame,
    Refresh,
}

#[derive(Parser)]
#[command(
    version,
    about = "Use UnrealBuildTool and clangd in a native Zed workspace"
)]
struct Args {
    #[arg(value_enum)]
    action: Action,
    /// A .uproject or its directory.
    #[arg(long, env = "ZED_UNREAL_PROJECT", default_value = ".")]
    project: PathBuf,
    /// Zed worktree root (defaults to the project directory).
    #[arg(long, env = "ZED_UNREAL_WORKSPACE")]
    workspace: Option<PathBuf>,
    /// Explicit engine root for an unregistered source build.
    #[arg(long, env = "UE_ENGINE_ROOT")]
    engine: Option<PathBuf>,
    /// UBT target (defaults to the editor target).
    #[arg(long, env = "ZED_UNREAL_TARGET")]
    target: Option<String>,
    #[arg(
        long,
        env = "ZED_UNREAL_CONFIG",
        value_parser = ["Debug", "DebugGame", "Development", "Test", "Shipping"],
        ignore_case = true
    )]
    config: Option<String>,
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

fn main() -> Result<()> {
    let args = Args::parse();
    if matches!(args.action, Action::Serve) {
        job::own_children()?;
        return descriptor_server::serve(&args);
    }

    let project = engine::descriptor(&args.project)?;
    let descriptor: engine::Descriptor = files::read_json(&project)?;
    let engine = descriptor.engine(&project, args.engine.as_deref())?;
    println!(
        "{}: UE {} at {}",
        project.display(),
        engine.version,
        engine.root.display()
    );
    if matches!(args.action, Action::Info) {
        for module in descriptor.modules {
            println!("module: {} ({})", module.name, module.kind);
        }
        if let Some(targets) = engine.cached_targets() {
            for target in targets {
                println!("target: {} ({})", target.name, target.kind);
            }
        }
        return Ok(());
    }
    if matches!(args.action, Action::InstallLlvm) {
        let llvm = llvm::Llvm::ensure(&engine)?;
        println!("LLVM {} at {}", llvm.version, llvm.root.display());
        return Ok(());
    }

    let config = args.config.as_deref().unwrap_or("Development");
    let refresh = matches!(args.action, Action::Refresh);
    if matches!(args.action, Action::Configure | Action::Refresh) {
        job::replace_index(&project)?;
    }
    let targets = if !refresh && let Some(cached) = engine.cached_targets() {
        cached
    } else {
        query(&engine, &project)?
    };
    let target = pick(&targets, args.target.as_deref())?;
    if matches!(
        args.action,
        Action::Build | Action::Rebuild | Action::RunGame
    ) {
        let run_game = matches!(args.action, Action::RunGame);
        ensure!(
            !run_game || target.kind == "Editor",
            "Run Game requires an editor target"
        );
        let mut build = engine.ubt(&[
            target.name.clone(),
            "Win64".into(),
            config.into(),
            format!("-Project={}", project.display()),
            "-NoHotReloadFromIDE".into(),
        ]);
        if matches!(args.action, Action::Rebuild) {
            build.arg("-Rebuild");
        }
        let exit = build.status()?;
        ensure!(exit.success(), "UnrealBuildTool exited {exit}");
        if run_game {
            let launch =
                index::LaunchSettings::load(&engine, &project, &target.name, config, false, None)?;
            let exit = std::process::Command::new(&launch.binary_path)
                .current_dir(project.parent().unwrap())
                .args(launch.game_arguments())
                .status()?;
            ensure!(exit.success(), "Unreal Editor exited {exit}");
        }
        return Ok(());
    }

    let root = workspace_root(args.workspace.as_deref(), &project)?;
    let (db, launch) = index::Database::prepare(&engine, &project, &target.name, config, refresh)?;
    workspace::configure(&root, &project, launch, &targets, target, config, &db)?;
    println!("{} ({config}), {}", target.name, db.dir.display());
    Ok(())
}
