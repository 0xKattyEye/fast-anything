//! Development aid: prints the problems of saved sessions, one JSON line for each file on the command line.

fn main() -> anyhow::Result<()> {
    for path in std::io::stdin().lines() {
        let path = path?;
        let session: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        match serde_json::from_value::<fa_app::scan::Scan>(session["scan"].clone()) {
            Ok(scan) => {
                let found = fa_app::findings::findings(&scan);
                let explained: Vec<_> = (1..=found.findings.len())
                    .map(|n| fa_app::findings::explain(&scan, &found, Some(&n.to_string())).ok())
                    .collect();
                println!("{}", serde_json::json!({"path": path, "found": found, "explained": explained}));
            }
            Err(error) => println!("{}", serde_json::json!({"path": path, "error": error.to_string()})),
        }
    }
    Ok(())
}
