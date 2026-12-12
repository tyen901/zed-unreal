# Unreal Engine for Zed

Build, debug and navigate Unreal C++ projects on Windows.

## Setup

1. Install Zed, Rust, Visual Studio C++ tools and Unreal Engine 5.8 or later.
2. Install the LLVM version listed in `Engine/Config/Windows/Windows_SDK.json` under `PreferredClangVersions`. UE 5.8 uses [LLVM 20.1.8 for Windows x64](https://github.com/llvm/llvm-project/releases/tag/llvmorg-20.1.8). Set `LLVM_PATH` to the folder containing `bin/clang-cl.exe`, `bin/clangd.exe` and `bin/clang-tidy.exe` if installed outside `%ProgramFiles%\LLVM` or `%LOCALAPPDATA%\ZedUnreal\LLVM-20.1.8`.
3. Clone this repository and select it with **Install Dev Extension** in Zed.
4. Open and trust your project folder. Open the `.uproject` and choose **Generate**.

Set `UE_ENGINE_ROOT` for an unregistered engine build or `ZED_UNREAL_TARGET` to select an editor target.

## Build and debug

- Press **Alt+Shift+T** and pick your editor build task, such as **Build OrbitEditor**. The default is Win64 Development.
- Set a breakpoint in C++, press **F4** and select **Debug Editor**. [Zed](https://zed.dev/docs/debugger#build-tasks) runs the matching build task, then launches the project under CodeLLDB.
- **Open Unreal Editor** launches without debugging.

For unoptimized game code, set `ZED_UNREAL_CONFIG=DebugGame` before starting Zed and refresh from the `.uproject`.

## C++ index

Open a C++ file to start clangd. **Generate** prepares shared headers once. Open files reuse them while clangd indexes the project in the background.

After upgrading, open the `.uproject` and choose **Generate**. Each release builds a fresh cache under `Intermediate/Zed/<version>`. Restart clangd if C++ files were open.

After changing targets, build rules or source files, run **Unreal: Refresh C++ index** beside `FileVersion`. An existing `compile_commands.json` in the project root or `build/` takes precedence. Use **Lint current C++ file** for clang-tidy.
