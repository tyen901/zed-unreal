# Unreal Engine for Zed

**Windows:** Zed, Rust, LLVM, the Visual Studio C++ toolchain, and Unreal Engine 5.8 or newer.

1. Clone this repository. In Zed, run **zed: install dev extension** and select its root folder.
2. Open your Unreal project folder and select its `.uproject`. Run **task: spawn > Unreal: Build Editor**. The first build prepares clangd, linting, code navigation and each real UBT target. For code intelligence without a build, choose **Unreal: Refresh C++ index** instead. No installer or hand-written settings.
3. Reopen normally. **Refresh C++ index** after changing targets or module rules. **Lint current C++ file** and **Debug Editor** are available in Zed.

Engine selection follows the descriptor; set `UE_ENGINE_ROOT` only for unregistered source builds. Use `ZED_UNREAL_TARGET` to select an editor target when UBT has no default. The linked extension builds its Windows tool on demand in Zed’s own extension cache; opening other files or reopening a prepared project runs nothing.

Try [Orbit](samples/Orbit/Orbit.uproject). Extension layout: [EditorConfig for Zed](https://github.com/notpeter/editorconfig-zed).
