# Unreal Engine for Zed

**Windows:** Zed, Rust, LLVM, Visual Studio C++ tools, and Unreal Engine 5.8 or newer.

1. Clone this repository and select it in Zed's **Install Dev Extension** command. Zed builds the companion tool with the extension.
2. Open and trust your Unreal project folder, then open its **.uproject**. If its C++ index is missing, choose **Generate**. This prepares completion, linting and navigation without compiling the game. **Not now** leaves the project untouched.
3. Use the Run button beside `FileVersion` or **task: spawn** for **Build Editor** and **Refresh C++ index**. After setup, the project's tasks are available from C++ files. Opening a prepared project does not rerun UnrealBuildTool.

**Rebuild** on the Extensions page rebuilds the extension, not your Unreal project. Set `UE_ENGINE_ROOT` only for an unregistered source build, or `ZED_UNREAL_TARGET` if your project has several editor targets without a default.

Try [Orbit](samples/Orbit/Orbit.uproject). Extension layout: [EditorConfig for Zed](https://github.com/notpeter/editorconfig-zed).
