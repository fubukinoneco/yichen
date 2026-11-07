use std::env;
use std::fs;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let destination = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("components/STANDARD_TOOL_CATALOG.json"));
    let catalog = yichen_standard_tools::standard_tool_catalog_json()?;
    fs::write(&destination, catalog)?;
    println!("wrote {}", destination.display());
    Ok(())
}
