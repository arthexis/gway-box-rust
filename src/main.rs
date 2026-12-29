use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    if command.as_deref() == Some(std::ffi::OsStr::new("simulate-worker")) {
        let Some(hex) = args.next().and_then(|v| v.into_string().ok()) else {
            return ExitCode::from(2);
        };
        if args.next().is_some()
            || hex.len() != 32
            || !hex
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return ExitCode::from(2);
        }
        let Ok(id) = u128::from_str_radix(&hex, 16) else {
            return ExitCode::from(2);
        };
        return match gway_box::systemd::local()
            .and_then(|s| s.simulate(gway_box::JobId(id.to_be_bytes())))
        {
            Ok(_) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    if args.next().is_some() {
        return ExitCode::from(2);
    }
    match command.as_deref().and_then(|s| s.to_str()) {
        Some("--help" | "-h") => println!(
            "gway-box [--help | --version]\nSimulation only. No backup operations available."
        ),
        Some("--version") => println!("gway-box {}", env!("CARGO_PKG_VERSION")),
        _ => {
            eprintln!("Unsupported command. See gway-box --help");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
