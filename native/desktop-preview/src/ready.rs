pub fn signal() -> std::io::Result<()> {
    if let Some(path) = std::env::var_os("LNWJUD_PREVIEW_READY") {
        std::fs::write(path, b"ready")?;
    }
    Ok(())
}
