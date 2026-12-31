//! The engine on its own, for the development scripts. `fast` holds it as `fast --engine`.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).filter(|arg| arg != fa_worker::ENGINE).collect();
    std::process::exit(fa_worker::run(&args));
}
