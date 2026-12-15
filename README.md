# Parchment

Parchment is a Rust library and `parchment` command-line program that reads page-description languages and common document rasters, paints them through one graphics model, and writes raster or display output.

The language is Rust. The library is the source of behavior. The command-line program is an adapter.

## Build

```sh
cargo test
cargo run -p parchment-cli -- --help
```

The first hosts are 64-bit Linux, macOS, and Windows. Rendering uses IEEE-754 binary64. That choice is recorded in `spec-pins.toml`.

## Version numbers

Every commit bumps the patch number, starting at `0.1.1`:

`0.1.1`, `0.1.2`, `0.1.3`, ...

The number lives in the workspace `Cargo.toml` and in `VERSION`. `parchment --version` prints the same value. Do not leave those two files on different numbers.

## License

Apache License 2.0. See `LICENSE` and `NOTICE`.

## Layout

| Path | Role |
| --- | --- |
| `crates/parchment` | Embeddable library |
| `crates/parchment-cli` | `parchment` program |
| `spec-pins.toml` | Pinned external specifications and the numeric format |
| `SRS/` | Local specification. Git ignores it. |

Upstream: <https://github.com/adamlwalker/PDLEngine>
