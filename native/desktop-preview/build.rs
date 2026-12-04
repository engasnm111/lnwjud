fn main() {
    #[cfg(feature = "native-ui")]
    slint_build::compile("dashboard.slint").expect("compile the dashboard preview");

    #[cfg(feature = "web-ui")]
    tauri_build::build();
}
