//! Repository tasks. `cargo xtask schema` writes the protocol schema;
//! `cargo xtask sdk` generates the TypeScript and Python SDK types from it.

mod sdk;

use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn schema(check: bool) -> anyhow::Result<()> {
    let path = root().join("schema/stewpot.schema.json");
    let text = serde_json::to_string_pretty(&stewpot_protocol::schema::document())? + "\n";
    if check {
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        anyhow::ensure!(current == text, "schema/stewpot.schema.json is stale: run `cargo xtask schema`");
        println!("schema is up to date");
    } else {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, text)?;
        println!("wrote {}", path.display());
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("schema") => schema(args.iter().any(|a| a == "--check")),
        Some("sdk") => sdk::run(&root(), args.iter().any(|a| a == "--check")),
        _ => {
            eprintln!("usage: cargo xtask <schema|sdk> [--check]");
            std::process::exit(2);
        }
    }
}
