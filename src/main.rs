use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    if args.next().is_some() {
        return ExitCode::from(2);
    }
    match command.as_deref().and_then(|s| s.to_str()) {
        Some("--help" | "-h") => println!(
            "gway-box [--help | --version]\nP0 contracts only. No backup operations available."
        ),
        Some("--version") => println!("gway-box {}", env!("CARGO_PKG_VERSION")),
        _ => {
            eprintln!("Unsupported command. See gway-box --help");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
