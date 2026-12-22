fn main() {
    // The window runs with the user's own rights (asInvoker): administrator work goes to a helper started
    // through UAC when needed (rid_core::worker). An elevated window would get no files dropped from
    // Explorer and would put every action of the page behind an administrator token. The manifest also
    // declares per-monitor DPI, long paths and the common controls 6 the dialogs use.
    let windows = tauri_build::WindowsAttributes::new().app_manifest(include_str!("app.manifest"));
    println!("cargo:rerun-if-changed=app.manifest");
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows)).expect("failed to run the Tauri build script");
}
