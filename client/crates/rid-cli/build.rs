fn main() {
    // Without this rid.exe needs the Visual C++ runtime, which a new Windows does not have. The window's
    // program gets the same from tauri-build.
    static_vcruntime::metabuild();
}
