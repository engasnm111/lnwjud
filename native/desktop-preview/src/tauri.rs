#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ready;

#[tauri::command]
fn preview_ready() -> Result<(), String> {
    ready::signal().map_err(|error| error.to_string())
}

fn main() -> tauri::Result<()> {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![preview_ready])
        .run(tauri::generate_context!())
}
