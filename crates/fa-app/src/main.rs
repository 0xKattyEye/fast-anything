fn main() {
    let args: Vec<String> = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    // The first two are this program at work for itself, in a process that can be stopped with all it started.
    let code = match args.first().map(String::as_str) {
        Some(fa_worker::ENGINE) => fa_worker::run(&args[1..]),
        Some("--service-driver") => fa_app::service::driver(&args[1..]),
        Some(fa_app::mcp::CALL) => fa_app::mcp::answer(),
        _ => fa_app::cli::run(&args),
    };
    std::process::exit(code);
}
