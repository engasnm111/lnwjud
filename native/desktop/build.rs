fn main() {
    println!("cargo:rerun-if-changed=../../apps/desktop/dist/native-desktop");
    println!("cargo:rerun-if-env-changed=LNWJUD_DESKTOP_RELEASE_READY");
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(&["desktop_request"])),
    )
    .expect("build desktop resources and IPC permissions");
}
