# Unreal Engine for Zed

On Windows, install Zed, Rust, Visual Studio C++ tools and Unreal Engine 5.8 or newer.

Install the engine's preferred Windows LLVM release. For UE 5.8, use [LLVM 20.1.8 for Windows x64](https://github.com/llvm/llvm-project/releases/tag/llvmorg-20.1.8). The extension checks `LLVM_PATH`, then `%LOCALAPPDATA%\ZedUnreal\LLVM-20.1.8`, then `%ProgramFiles%\LLVM`. The selected directory must contain `bin/clang-cl.exe`, `bin/clangd.exe` and `bin/clang-tidy.exe` from the same release.

1. Clone this repository and select it in Zed's **Install Dev Extension** command. Zed builds the companion tool with the extension.
2. Open and trust the project folder, open its **.uproject** and choose **Generate**. This prepares compile commands without building the game. **Not now** leaves the project untouched.
3. Open a C++ file to start [Zed's built-in clangd](https://zed.dev/docs/languages/cpp). Use the Run button beside `FileVersion` or **task: spawn** for **Build Editor** and **Refresh C++ index**. After setup, the project's tasks are available from C++ files.

**Upgrading an existing workspace?** Open the `.uproject` and run **Unreal: Refresh C++ index** once from the Run button beside `FileVersion`. If C++ files were already open, restart the language server in Zed.

## C++ navigation

Zed sends open tabs straight to [clangd's dynamic index](https://clangd.llvm.org/design/indexing). They can resolve symbols in the open files and their includes while the rest of the project indexes at lower priority. Use **editor: switch source header** to jump to a matching file immediately. Full workspace references become available as the background queue finishes.

New setups keep the parsed includes for open files in memory and run clang-tidy on demand. To trade memory for disk space, set `--pch-storage=disk` in `lsp.clangd.binary.arguments`. Existing choices for preamble storage, linting and thread priority are preserved.

The extension reads `PreferredClangVersions` from the engine's `Engine/Config/Windows/Windows_SDK.json`. It selects that release for UnrealBuildTool's Clang database, Zed's project-local clangd and the lint task. Ordinary Unreal builds keep their configured compiler.

Each source file keeps its own compile command for editing and header lookup. For [background indexing](https://clangd.llvm.org/design/indexing), clangd parses groups of project and plugin sources with identical options together. This shares the work of parsing Unreal headers. Generated files keep their separate commands. As with a unity build, file-local macros or duplicate names can affect a group's index. An existing project or `build/` compilation database takes precedence and stays untouched.

Opening a prepared project reuses the database. **Build** runs UnrealBuildTool without regenerating compile commands. Use **Refresh C++ index** after changing modules, build rules, targets or the set of source files. The generated commands, response files and unity sources live under `Intermediate/Zed`. An unchanged refresh leaves the database in place.

**Lint current C++ file** runs clang-tidy directly against the selected database. Setup preserves existing clangd arguments and leaves automatic linting to your settings. **Open Unreal Editor** starts the resolved editor executable with the full project path.

**Rebuild** on the Extensions page rebuilds the extension and its companion tool. Set `UE_ENGINE_ROOT` only for an unregistered source build, or `ZED_UNREAL_TARGET` if your project has several editor targets without a default.

Try [Orbit](samples/Orbit/Orbit.uproject). The extension layout follows [EditorConfig for Zed](https://github.com/notpeter/editorconfig-zed).
