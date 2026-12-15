# Unreal Engine for Zed

Build, debug and navigate Unreal C++ projects on Windows.

## Setup

1. Install Zed, Rust, Visual Studio C++ tools and Unreal Engine 5.8 or later.
2. Clone this repository. In Zed, run **zed: install dev extension** and select the folder containing `extension.toml`.
3. Open and trust your project folder. Open the `.uproject` and choose **Generate**. If setup fails, choose **Retry** to run it again.

Setup downloads and verifies the exact Windows x64 LLVM release selected by Unreal's `PreferredClangVersions`. UE 5.8 uses [LLVM 20.1.8](https://github.com/llvm/llvm-project/releases/tag/llvmorg-20.1.8). The extension owns the install at `%LOCALAPPDATA%\ZedUnreal\LLVM-<version>` and sets `LLVM_PATH` for index generation. The companion's `install-llvm` command prepares the tools without generating an index.

Set `UE_ENGINE_ROOT` for an unregistered engine build or `ZED_UNREAL_TARGET` to select an editor target.

After editing the extension, run **zed: rebuild dev extension**. The build also compiles the native Windows companion.

## Build and debug

Builds default to **Win64 Development**. Press **Alt+Shift+T** for tasks or **F4** for debugging.

- **Build OrbitEditor** builds the sample project's editor target.
- **Build and Run Game** builds the editor target incrementally and runs the standalone game with `-game`. You can also run it beside `FileVersion` in the `.uproject`.
- **Open Unreal Editor** opens the project without building or debugging.
- **Debug Editor** and **Debug Game (Editor)** save all files and rebuild the target with `-Rebuild` before starting CodeLLDB.

Generated launches disable LLDB's GDB JIT loader to prevent stalls during NVIDIA shader compilation. To debug JIT-generated code, set `settings set plugin.jit-loader.gdb.enable on` in `.zed/debug.json`. Refresh leaves `initCommands` unchanged.

For unoptimized game code, set `ZED_UNREAL_CONFIG=DebugGame` before starting Zed and refresh from the `.uproject`.

## C++ index

Open a C++ file to start clangd. **Generate** prepares shared headers once. Open files reuse them while clangd indexes the project in the background.

The generated compilation database, Clang modules and background index live under `%LOCALAPPDATA%\ZedUnreal\Index`. Each extension version, project, engine build, target and configuration gets a separate cache. After upgrading, open the `.uproject` and choose **Generate**. Restart clangd if C++ files were open.

The extension defaults to four clangd workers. To change this, edit `-j=4` in `lsp.clangd.binary.arguments` in the workspace's `.zed/settings.json`. Refresh preserves an explicit worker count.

After changing targets, build rules or source files, run **Unreal: Refresh C++ index** beside `FileVersion`. An existing `compile_commands.json` in the project root or `build/` takes precedence. Use **Lint current C++ file** for clang-tidy.

Starting setup or refresh again stops the previous index generation for that project, including its UnrealBuildTool processes. Other builds keep running. If another Unreal process locks `MarketplaceRules.dll`, setup waits up to two minutes for the file and retries the blocked query once.
