# Unreal Engine for Zed

Build, run and debug Unreal C++ projects on Windows. Requires Zed, Rust, Visual Studio C++ tools and Unreal Engine 5.8 or later.

## Installation

1. Clone the [latest release](https://github.com/tyen901/zed-unreal/releases/latest) tag into a dedicated folder. Run **zed: install dev extension** and select that folder, not your development checkout.
2. Open and trust your project folder. Open the `.uproject` and choose **Generate** for a new workspace or **Upgrade** if prompted for an older setup. Current workspaces open without a prompt.
3. Open a C++ file to start clangd.

For an unregistered engine, set `UE_ENGINE_ROOT`. If the project has multiple editor targets, set `ZED_UNREAL_TARGET` to the target name.

## Build and run

Use **Alt+Shift+T** or the gutter beside `FileVersion` in the `.uproject`.

| Launch | Build first | Use existing binaries |
| --- | --- | --- |
| Editor | **Build and Open Unreal Editor** | **Open Unreal Editor** |
| Standalone game | **Build and Run Game** | **Run Game** |

The standalone game runs the editor with `-game` and needs no cooked content. Launch-only tasks pass `-SkipCompile`. Unreal can still prompt for missing or incompatible modules. Use **Build OrbitEditor** to build the sample without launching.

Press **F4** for **Debug Editor** or **Debug Game (Editor)**. Both save all files and force a full rebuild before CodeLLDB starts.

## Configuration and launch arguments

Press **Ctrl+.** anywhere in the `.uproject` to open Zed's code actions for that project:

- **Unreal: Select Build Configuration** switches between **Development** (default) and **DebugGame** (unoptimized game code). The selection updates the Win64 build, launches, debugger and index without restarting Zed.
- **Unreal: Reindex C++** refreshes targets, compile commands and launch settings. Run it after adding or removing source files, changing build rules or editing launch arguments.
- **Unreal: Refresh Workspace** manually regenerates tasks, debug profiles, settings and compile commands. Use it after rebuilding a local extension or clearing the cache, even when no upgrade is required.

Each project stores its settings in `.zed/unreal.json` beside its `.uproject`. Use one string per argument. The extension supplies the project path and `-game`.

```json
{
  "configuration": "Development",
  "editor": { "arguments": ["-log"] },
  "game": { "arguments": ["-windowed", "-ResX=1920", "-ResY=1080"] }
}
```

Tasks read the file on launch. Reindex after editing it to update the generated `.zed/debug.json` profiles. Custom LLDB `initCommands` are left alone. The default disables LLDB's GDB JIT loader to prevent stalls during NVIDIA shader compilation.

## C++ index

**Generate** and **Reindex C++** prepare the compile database. Zed starts clangd when you open a C++ file. The compile commands notification means setup finished, not that clangd finished indexing symbols.

Setup installs the engine's preferred LLVM and the matching standalone [clangd](https://github.com/clangd/clangd/releases) under `%LOCALAPPDATA%\ZedUnreal`. The standalone Windows build reduces memory retained after parsing. UnrealBuildTool and clang-tidy still use the LLVM package. Choose **Upgrade** in workspaces using the previous bundled server to switch to standalone clangd and prepare a fresh index. Custom clangd arguments are preserved.

Setup caches compile commands by engine, target and configuration. A `compile_commands.json` in the project root or `build/` takes precedence. Reindexing replaces any running generation job for that project without stopping builds.

clangd defaults to four workers. Change `-j=4` in `lsp.clangd.binary.arguments` in `.zed/settings.json` to adjust it. Use **Lint current C++ file** for clang-tidy.

## Development

Keep the release installed in Zed. From the root of a separate development checkout, run the local companion with Cargo:

```sh
cargo test --locked --manifest-path tools/Cargo.toml
cargo test --locked --manifest-path tools/Cargo.toml --test orbit -- --ignored
```

The first command includes the language server test and needs no engine. The second uses UnrealBuildTool on a temporary copy of Orbit to check indexing, tasks, debugger launches and configuration changes. It uses the engine's preferred LLVM and matching standalone clangd, downloading them if needed.

To try the local build on the sample itself:

```sh
cargo run --locked --manifest-path tools/Cargo.toml -- configure --project samples/Orbit
cargo run --locked --manifest-path tools/Cargo.toml -- run-editor --project samples/Orbit
cargo run --locked --manifest-path tools/Cargo.toml -- run-game --project samples/Orbit
```

`configure` writes the sample's tasks and debug profiles using the local executable. Zed's Unreal commands still use the installed extension and can regenerate those files.

### Testing the full extension in Zed

Run **zed: install dev extension** on the development checkout, then open `samples/Orbit` as a workspace. Use **zed: rebuild dev extension** after changes. This replaces the installed version for all workspaces. Reinstall the release folder when finished.

`extension.toml` is the only release version source.
