//! Development aid: makes a private copy of a folder and prints what it is made of.
//! `copy <project> <store>`

use std::path::Path;
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let vault = fa_app::vault::Vault::open(Path::new(&args[0]), Some(Path::new(&args[1])))?;
    let start = Instant::now();
    let taken = vault.snapshot(&|_| {})?;
    println!(
        "{} {} modules={} {:.2}s",
        taken.tree,
        vault.home()?.display(),
        taken.modules.join(","),
        start.elapsed().as_secs_f64()
    );
    Ok(())
}
