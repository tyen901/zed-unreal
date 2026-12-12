# Unreal Engine for Zed

On Windows, install Zed, Rust, Visual Studio C++ tools and Unreal Engine 5.8 or newer.

Install the engine's preferred Windows LLVM release. For UE 5.8, use [LLVM 20.1.8 for Windows x64](https://github.com/llvm/llvm-project/releases/tag/llvmorg-20.1.8). The extension checks `LLVM_PATH`, then `%LOCALAPPDATA%\ZedUnreal\LLVM-20.1.8`, then `%ProgramFiles%\LLVM`. The selected directory must contain `bin/clang-cl.exe`, `bin/clangd.exe` and `bin/clang-tidy.exe` from the same release.

1. Clone this repository and select it in Zed's **Install Dev Extension** command. Zed builds the companion tool with the extension.
2. Open and trust the project folder, open its **.uproject** and choose **Generate**. This prepares compile commands without building the game. **Not now** leaves the project untouched.
3. Open a C++ file to start [Zed's built-in clangd](https://zed.dev/docs/languages/cpp). Use the Run button beside `FileVersion` or **task: spawn** for **Build Editor** and **Refresh C++ index**. After setup, the project's tasks are available from C++ files.

**Upgrading an existing workspace?** Open the `.uproject` and run **Unreal: Refresh C++ index** once from the Run button beside `FileVersion`. If you want on-demand linting in a workspace that already has `--clang-tidy`, change it to `--clang-tidy=false` in `.zed/settings.json`. Restart the language server if C++ files were already open.

## C++ navigation

Zed sends open tabs straight to [clangd's dynamic index](https://clangd.llvm.org/design/indexing). They can resolve symbols in the open files and their includes while the rest of the project indexes at lower priority. Use **editor: switch source header** to jump to a matching file immediately. Full workspace references become available as the background queue finishes.

With [Zed's default Windows shortcuts](https://github.com/zed-industries/zed/blob/main/assets/keymaps/default-windows.json), press **Ctrl+Shift+O** for the current file's outline or **Ctrl+T** to search project symbols. On a prepared workspace, project symbol search can use the saved index while clangd is still parsing the open tabs.

New setups keep the parsed includes for open files in memory and run clang-tidy on demand. Text completions are available while clangd prepares semantic results. To reduce RAM use, set `--pch-storage=disk` in `lsp.clangd.binary.arguments`. The existing choices for storage, linting, worker count and priority are preserved.

clangd automatically sizes its worker pool for the host CPU. Adding `-j=4` to the same arguments limits parallel parsing on memory-constrained machines. It applies to both background indexing and interactive requests. Increasing the worker count also increases the number of Unreal headers clangd can parse simultaneously.

The extension reads `PreferredClangVersions` from the engine's `Engine/Config/Windows/Windows_SDK.json`. It selects the highest preferred minimum, following UnrealBuildTool's `MicrosoftPlatformSDK.GetLatestPreferredVersion`. UnrealBuildTool's IDE query, Zed's project-local clangd and the lint task use the same LLVM release. Ordinary Unreal builds keep their configured compiler.

## How indexing works

On generation or refresh, UnrealBuildTool's `-Mode=Query -Query=TargetDetails` supplies the active modules, language options and forced includes. The tool copies each module's native compiler flags from its `.Shared.rsp` file so clangd sees the same system include paths and shared Unreal headers. An existing project or `build/` compilation database takes precedence and stays untouched.

Each authored source keeps its own command for editing and header lookup. For background indexing, clangd parses batches of project and plugin `.cpp` files together with their module's generated reflection code. The tool checks Unreal's unity map to avoid adding reflection files already included by a source file. Each batch shares the work of parsing Unreal headers. As with a unity build, file-local macros or duplicate names can affect the background index. The standalone command always applies to an open source file.

UnrealBuildTool's `-IncludeHeaders` identifies headers that can compile independently, including those no source file includes. These go at the end of the matching batch so normal include guards can skip headers already loaded. They need no additional background jobs.

Generated workspaces index standard headers as they are included. To request completions for unreferenced standard-library symbols in an empty file, set [`Index.StandardLibrary`](https://clangd.llvm.org/config#standardlibrary) to `true` in your own `.clangd` fragment. This enables an extra pass at language server startup.

Opening a prepared project reuses the database. **Build** runs UnrealBuildTool without regenerating compile commands. Use **Refresh C++ index** after changing modules, build rules, targets or the set of source files. The generated commands, response files and unity sources live under `Intermediate/Zed`. An unchanged refresh leaves the database in place.

**Lint current C++ file** runs clang-tidy directly against the selected database. Setup preserves existing clangd arguments and leaves automatic linting to your settings. **Open Unreal Editor** starts the resolved editor executable with the full project path.

**Rebuild** on the Extensions page rebuilds the extension and its companion tool. Set `UE_ENGINE_ROOT` only for an unregistered source build, or `ZED_UNREAL_TARGET` if your project has several editor targets without a default.

Try [Orbit](samples/Orbit/Orbit.uproject). The extension layout follows [EditorConfig for Zed](https://github.com/notpeter/editorconfig-zed).
