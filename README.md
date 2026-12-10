# Unreal Engine for Zed

**Windows:** Zed, Rust, LLVM, the Visual Studio C++ toolchain, and Unreal Engine 5.8 or newer.

1. Clone this repository. In Zed, run **zed: install dev extension** and select the clone.
2. Open and trust your Unreal project folder, then make its **.uproject tab** active. Use the Run button beside `FileVersion`, or press **Ctrl+Shift+P > task: spawn**. Pick **Unreal: Refresh C++ index** for completion, linting and navigation without a build, or **Unreal: Build Editor** to build as well.
3. Once prepared, the project's build, refresh and lint tasks are available from C++ files. Normal reopening never launches UnrealBuildTool.

**Rebuild** on the Extensions page only reloads the extension. It does not build or index the Unreal project.

Engine selection follows the descriptor; set `UE_ENGINE_ROOT` only for an unregistered source build, or `ZED_UNREAL_TARGET` if UBT lists several editor targets without a default. No separate installer.

Try [Orbit](samples/Orbit/Orbit.uproject). Extension layout: [EditorConfig for Zed](https://github.com/notpeter/editorconfig-zed).
