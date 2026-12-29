# GWay Box Rust

On-demand recovery for Linux devices. Design and development only.

The public CLI provides help and version information. P1b adds a library
supervisor and an internal simulation worker. It has no backup engine,
installation, Remote endpoint or media operations. Do not deploy it.

- [Device profile review and synthetic examples](docs/profiles.md)
- [Architecture and handoff](docs/architecture.md)
- [State and recovery flows](docs/state.md)
- [Roadmap and release gates](docs/roadmap.md)

## Development

Use the pinned Rust toolchain and committed lockfile.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

CI compares clean release builds in separate output directories on each
native Linux runner. That checks repeatability within one runner image.
Different linkers or runner images may produce different bytes.

See the [direct rsync lab](docs/direct-copy.md) for test prerequisites and scope.

## Licensing

This independent scaffold imports no legacy sources or history. Neither
reference repository (GWay Box and GWay Remote Rust) provided a verified
license to inherit at project initialization. No license is granted here.
Publishing a crate remains disabled pending an explicit licensing decision.
