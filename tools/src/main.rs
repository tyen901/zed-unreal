mod descriptor_server;
mod engine;
mod index;
mod workspace;
use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use engine::{Engine, pick, query};
use index::database_available;
use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, ValueEnum)]
enum Action {
    Serve,
    Configure,
    Info,
    Build,
    Refresh,
    Lint,
    Launch,
}
#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "verbatim")]
enum Configuration {
    Debug,
    DebugGame,
    Development,
    Test,
    Shipping,
}
impl Configuration {
    fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "Debug",
            Self::DebugGame => "DebugGame",
            Self::Development => "Development",
            Self::Test => "Test",
            Self::Shipping => "Shipping",
        }
    }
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
    /// Index target retained across native tasks when a workspace has several editor targets.
    #[arg(long, env = "ZED_UNREAL_INDEX_TARGET")]
    index_target: Option<String>,
    #[arg(long, env = "ZED_UNREAL_CONFIG", value_enum, ignore_case = true)]
    config: Option<Configuration>,
    #[arg(long, env = "ZED_UNREAL_FILE")]
    file: Option<PathBuf>,
}
const CDB: &str = "compile_commands.json";
fn has_database(dir: &Path) -> bool {
    fs::metadata(dir.join(CDB)).is_ok_and(|f| f.is_file() && f.len() > 2)
}
fn index_dir(e: &Engine, p: &Path, target: &str, config: &str) -> PathBuf {
    let project = p.parent().unwrap();
    // clangd already discovers these standard locations. Never overwrite an existing user database.
    for d in [project.to_path_buf(), project.join("build")] {
        if database_available(&d) {
            return d;
        }
    }
    generated_dir(e, p, target, config)
}
fn generated_root(e: &Engine, p: &Path) -> PathBuf {
    let mut key = DefaultHasher::new();
    (&e.root, &e.version, e.changelist).hash(&mut key);
    p.parent()
        .unwrap()
        .join(engine::INTERMEDIATE)
        .join(format!("{:016x}", key.finish()))
}
fn generated_dir(e: &Engine, p: &Path, target: &str, config: &str) -> PathBuf {
    generated_root(e, p).join(target).join(config)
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
fn database(e: &Engine, p: &Path, target: &str, config: &str, out: &Path) -> Result<()> {
    fs::create_dir_all(out)?;
    let staging = tempfile::tempdir_in(out)?;
    e.ubt(&[
        "-Mode=GenerateClangDatabase".into(),
        target.into(),
        "Win64".into(),
        config.into(),
        format!("-Project={}", p.display()),
        format!("-OutputDir={}", staging.path().display()),
    ])?;
    ensure!(
        has_database(staging.path()),
        "UBT did not emit compile_commands.json"
    );
    freeze_index(staging.path(), out)
}
// Installed UE builds reuse the MSVC intermediate directory even in GenerateClangDatabase mode.
fn freeze_index(from: &Path, to: &Path) -> Result<()> {
    use clang::{Clang, CompilationDatabase};
    use serde::{
        Serialize,
        ser::{SerializeSeq, Serializer},
    };
    use std::io::{BufWriter, Write};
    let _clang = Clang::new()
        .map_err(anyhow::Error::msg)
        .context("Loading LLVM libclang; install LLVM or set LIBCLANG_PATH")?;
    let database = CompilationDatabase::from_directory(from)
        .map_err(|()| anyhow::anyhow!("LLVM could not open the UBT compilation database"))?;
    let commands = database.get_all_compile_commands();
    #[derive(Serialize)]
    struct Entry {
        file: PathBuf,
        directory: PathBuf,
        arguments: Vec<String>,
    }
    let mut stage = tempfile::NamedTempFile::new_in(to)?;
    {
        let mut writer = BufWriter::new(stage.as_file_mut());
        let mut json = serde_json::Serializer::new(&mut writer);
        let mut rows = json.serialize_seq(None)?;
        for cmd in commands.get_commands() {
            let arguments = cmd.get_arguments();
            ensure!(
                !arguments.iter().any(|a| a.starts_with('@')),
                "LLVM could not resolve a UBT response file for {}",
                cmd.get_filename().display()
            );
            rows.serialize_element(&Entry {
                file: cmd.get_filename(),
                directory: cmd.get_directory(),
                arguments,
            })?;
        }
        rows.end()?;
        writer.flush()?;
    }
    stage.persist(to.join(CDB))?;
    Ok(())
}
fn llvm_tool(name: &str) -> Result<PathBuf> {
    let paths = env::var_os("PATH")
        .map(|v| env::split_paths(&v).collect::<Vec<_>>())
        .unwrap_or_default();
    let dirs = env::var_os("LLVM_PATH")
        .map(|p| PathBuf::from(p).join("bin"))
        .into_iter()
        .chain(paths)
        .chain(env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("LLVM/bin")));
    dirs.map(|d| d.join(name))
        .find(|p| p.is_file())
        .with_context(|| {
            format!("{name} not found; install LLVM or set LLVM_PATH to its installation directory")
        })
}
fn run(a: Args) -> Result<()> {
    if matches!(a.action, Action::Serve) {
        return descriptor_server::serve(a.workspace, a.engine, a.target, a.config);
    }
    let p = engine::descriptor(&a.project)?;
    let e = Engine::resolve(&p, a.engine.as_deref())?;
    println!("{}: UE {} at {}", p.display(), e.version, e.root.display());
    let config = a.config.unwrap_or(Configuration::Development).as_str();
    match a.action {
        Action::Serve => unreachable!(),
        Action::Info => {
            let desc = engine::metadata(&p)?;
            for m in desc.modules {
                println!("module: {} ({})", m.name, m.kind);
            }
            if let Some(targets) = engine::cached(&p)? {
                for t in targets {
                    println!("target: {} ({:?})", t.name, t.kind);
                }
            }
        }
        Action::Configure | Action::Build | Action::Refresh => {
            let ws = workspace_root(a.workspace.as_deref(), &p)?;
            let targets = if matches!(a.action, Action::Refresh) {
                query(&e, &p)?
            } else if let Some(existing) = engine::cached(&p)? {
                existing
            } else {
                query(&e, &p)?
            };
            let choice = pick(&targets, a.target.as_deref())?;
            // Building a Game/Server target must not silently replace the editor's selected index.
            let index = if matches!(a.action, Action::Build) {
                if let Some(selected) = a.index_target.as_deref() {
                    pick(&targets, Some(selected))?
                } else {
                    pick(&targets, None).unwrap_or(choice)
                }
            } else {
                choice
            };
            let build_result = if matches!(a.action, Action::Build) {
                e.ubt(&[
                    choice.into(),
                    "Win64".into(),
                    config.into(),
                    format!("-Project={}", p.display()),
                    "-NoHotReloadFromIDE".into(),
                ])
            } else {
                Ok(())
            };
            let db = index_dir(&e, &p, index, config);
            let owned = generated_dir(&e, &p, index, config);
            if (matches!(a.action, Action::Refresh) && db == owned) || !database_available(&db) {
                database(&e, &p, index, config, &db)?;
            }
            // Even after a C++ error, let clangd explain the failed build in the editor.
            workspace::configure(&ws, &p, &e, &targets, index, config, &db)?;
            build_result?;
            println!("{}: {index} ({config}), {}", p.display(), db.display());
        }
        Action::Lint => {
            let file = a
                .file
                .as_deref()
                .context("Choose a C++ source file with --file or open one in Zed")?;
            let targets =
                engine::cached(&p)?.context("Build or refresh the editor target first")?;
            let db = index_dir(&e, &p, pick(&targets, a.target.as_deref())?, config);
            ensure!(database_available(&db), "Run Configure/Refresh first");
            let status = Command::new(llvm_tool("clang-tidy.exe")?)
                .arg("-p")
                .arg(db)
                .arg(dunce::canonicalize(file)?)
                .status()?;
            if !status.success() {
                bail!("clang-tidy exited {status}")
            }
        }
        Action::Launch => {
            Command::new(e.editor())
                .arg(&p)
                .spawn()
                .context("Launching the Unreal Editor")?;
        }
    }
    Ok(())
}
fn main() -> Result<()> {
    run(Args::parse())
}
