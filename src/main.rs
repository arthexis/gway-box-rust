use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    if command.as_deref() == Some(std::ffi::OsStr::new("pressure-sample")) {
        return pressure_sample(args);
    }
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
            "gway-box [--help | --version]\ngway-box pressure-sample [--window-ms N] [--source PATH] [--destination PATH] [--psi]\nSimulation only. No backup operations available."
        ),
        Some("--version") => println!("gway-box {}", env!("CARGO_PKG_VERSION")),
        _ => {
            eprintln!("Unsupported command. See gway-box --help");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

fn pressure_sample(mut args: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    use std::{path::PathBuf, time::Duration};
    let invalid = || {
        eprintln!("Invalid pressure-sample arguments. See gway-box --help");
        ExitCode::from(2)
    };
    let (mut source, mut destination, mut millis, mut psi) = (None, None, None, false);
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--source") if source.is_none() => {
                let Some(path) = args.next().map(PathBuf::from).filter(|p| p.is_absolute()) else {
                    return invalid();
                };
                source = Some(path);
            }
            Some("--destination") if destination.is_none() => {
                let Some(path) = args.next().map(PathBuf::from).filter(|p| p.is_absolute()) else {
                    return invalid();
                };
                destination = Some(path);
            }
            Some("--window-ms") if millis.is_none() => {
                let Some(value) = args
                    .next()
                    .and_then(|v| v.to_str()?.parse::<u64>().ok())
                    .filter(|v| (10..=3000).contains(v))
                else {
                    return invalid();
                };
                millis = Some(value);
            }
            Some("--psi") if !psi => psi = true,
            _ => return invalid(),
        }
    }
    let result = gway_box::pressure::sample(
        Duration::from_millis(millis.unwrap_or(1000)),
        source.as_deref(),
        destination.as_deref(),
        psi,
    )
    .and_then(|data| {
        use std::io::Write;
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(&mut stdout, &data)?;
        stdout.write_all(b"\n")
    });
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        eprintln!("Unable to collect a complete pressure sample.");
        ExitCode::FAILURE
    }
}
