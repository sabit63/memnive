use std::io::{self, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).unwrap_or_else(|| "/".into());
    let asset = memnive::dashboard_assets::get(&path).ok_or("asset not found")?;
    io::stdout().lock().write_all(asset.bytes)?;
    Ok(())
}
