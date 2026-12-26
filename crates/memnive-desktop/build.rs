fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "dashboard_request",
            "dashboard_cancel",
            "dashboard_save_export",
        ]),
    ))
    .expect("Tauri configuration");
}
