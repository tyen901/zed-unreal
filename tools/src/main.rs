mod descriptor_server;
mod engine;
mod index;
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
    Build,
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
    /// Descriptor, or a directory containing exactly one .uproject.
    #[arg(long, env = "ZED_UNREAL_PROJECT", default_value = ".")]
    project: PathBuf,
    /// Zed worktree root; defaults to the directory containing the descriptor.
    #[arg(long, env = "ZED_UNREAL_WORKSPACE")]
    workspace: Option<PathBuf>,
    /// Explicit engine root for an unregistered source build.
    #[arg(long, env = "UE_ENGINE_ROOT")]
    engine: Option<PathBuf>,
    /// A real UBT target (default: the project's default Editor target).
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
    // An explicitly opened descriptor can be a single-file Zed worktree.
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
        return descriptor_server::serve(&args);
    }

    let project = engine::descriptor(&args.project)?;
    let descriptor: engine::Descriptor = engine::read_json(&project)?;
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
        if let Some(targets) = engine::cached(&project)? {
            for target in targets {
                println!("target: {} ({})", target.name, target.kind);
            }
        }
        return Ok(());
    }

    let config = args.config.as_deref().unwrap_or("Development");
    let refresh = matches!(args.action, Action::Refresh);
    let targets = if !refresh && let Some(cached) = engine::cached(&project)? {
        cached
    } else {
        query(&engine, &project)?
    };
    let target = pick(&targets, args.target.as_deref())?;
    if matches!(args.action, Action::Build) {
        return engine.ubt(
            &[
                target.into(),
                "Win64".into(),
                config.into(),
                format!("-Project={}", project.display()),
                "-NoHotReloadFromIDE".into(),
            ],
            None,
        );
    }

    let root = workspace_root(args.workspace.as_deref(), &project)?;
    let db = index::Database::prepare(&engine, &project, target, config, refresh)?;
    workspace::configure(&root, &project, &engine, &targets, target, config, &db)?;
    println!("{target} ({config}), {}", db.dir.display());
    Ok(())
}
