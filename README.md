# Postscribe

Postscribe is a Rust library and `postscribe` command-line program that reads page-description languages and common document rasters, paints them through one graphics model, and writes raster or display output.

Postscribe is intended as a fast alternative to Ghostscript. The license is Apache 2.0, which is more permissive than Ghostscript's AGPL.

The language is Rust. The library is the source of behavior. The command-line program is an adapter.

## Build

```sh
cargo test
cargo run -p postscribe-cli -- --help
cargo run -p postscribe-cli -- --media-size 72,72 --set graphics-antialias=1 --output out.png page.ps
```

The first hosts are 64-bit Linux, macOS, and Windows. Rendering uses IEEE-754 binary64. That choice is recorded in `spec-pins.toml`.

## Usage

This section is the command reference. When a flag or subcommand changes, update it in the same commit. `postscribe --help` prints the same options.

With no arguments and a terminal on standard input, Postscribe prints help and exits 2. With no file arguments and a pipe on standard input, it reads that pipe as the job.

`--` ends options. `-` is an input that reads standard input. Repeat `--input` to add files.

### Paint a file

```sh
postscribe --output out.png page.ps
postscribe --media-size 72,72 --set graphics-antialias=1 --output out.png page.ps
postscribe --sink jpeg --output page.jpg scan.pdf
postscribe --pages even --output 'out-{page}.png' book.pdf
cat page.ps | postscribe --output out.png
postscribe --eval '0 0 72 72 rectfill showpage' --media-size 72,72 --output out.png
```

When `--output` is set and `--sink` is omitted, the sink is `png` and `graphics-antialias` defaults to 4. The library default is 1. Pass `--set graphics-antialias=1` when a test needs exact pixels. Without `--output`, the sink is `display` and each page is summarized on standard error.

`{page}` in the output template is the emitted index. `{source}` is the original page. `page-list=even` on a four-page file emits two pages: `{page}` is 1 then 2, and `{source}` is 2 then 4.

### Options

| Option | Meaning |
| --- | --- |
| `-h`, `--help` | Print help and exit 0 |
| `--version` | Print the version, the specification revision, and the feature groups |
| `--sink NAME` | Output sink. See the list below |
| `--output TEMPLATE` | Output path. See `{page}` and `{source}` above |
| `--input PATH` | Add an input. Repeatable |
| `--resolution N` or `X,Y` | Dots per inch. Default `72,72` |
| `--paper NAME` | `letter`, `legal`, `tabloid`, `ledger`, `a3`, `a4`, `a5`, `b5`, `executive` |
| `--media-size W,H` | Page size in points |
| `--pages SPEC` | `1,3-5,8`, `even`, or `odd` |
| `--language NAME` | Force a front end. A mismatch is an error |
| `--password VALUE` | Password. Process arguments are visible to other users on many hosts |
| `--password-file PATH` | Read the password and strip one trailing newline |
| `--sandbox MODE` | `enforce` (default) or `off`. `off` is ignored in a site file and in the environment |
| `--permit-read PATH` | Extra read grant. A trailing separator grants the directory |
| `--permit-write PATH` | Extra write grant |
| `--set NAME=VALUE` | Set a parameter. Repeat the option to replace a value |
| `--eval CODE` | Run `CODE` as PostScript, prefixed with `%!PS` |
| `--quiet` | Hide warnings. Errors are still reported |
| `--strict` | Reject repairs and stop on the first error |
| `--repair` | Allow repairs. This is the default |
| `--fixed-media` | Job media wins over the document page size |
| `--fit-page` | Scale the page uniformly onto the job media |
| `--max-memory BYTES` | Cap for rasters and decodes. Default is 256 MiB (`268435456`) |
| `--max-time SECONDS` | Stored. This build does not stop a job on that limit |
| `--halt-on-error` | Stop the job on the first error |
| `--halt-on-warning` | Exit 6 when the job issued a warning |

`--language` names: `postscript` or `ps`, `eps`, `pdf`, `png`, `jpeg` or `jpg`, `tiff` or `tif`, `pcl5` or `pcl`, `pclxl`, `xps`, `text`.

Sinks this build writes: `png`, `jpeg`, `tiff`, `pnm`, `raw`, `bmp`, `display`, `pdf`, `text`, `bbox`, `ink`. The `pdf` sink writes one file. It writes paths, text, and images as PDF operators, and flattens a page to an image only when that page has no recorded operations. `text` writes shown Unicode in reading order, or in paint order with `--set text-layout=raw`. `bbox` reports the painted box in points. `ink` reports CMYK coverage and tint. `tiff-fax` and `ps` are recognized names and return `E-sink` in this build.

### MCP

The server list comes from `POSTSCRIBE_MCP_CONFIG`. A document cannot open a session. Streamable HTTP returns `E-mcp-http`.

```sh
postscribe mcp list-servers
postscribe mcp list-tools SERVER
postscribe mcp call SERVER TOOL --json '{"ok":true}'
```

`list-servers` prints `name` and `stdio` or `http`, and does not print tokens.

### Environment

| Variable | Effect |
| --- | --- |
| `POSTSCRIBE_CONFIG` | Path of a site file. Assignments look like `paper = "a4"` |
| `POSTSCRIBE_PAPER` | Default paper name |
| `POSTSCRIBE_DEFAULT_SINK` | Sink used when there is no `--output` |
| `POSTSCRIBE_RESOURCE_PATH` | Resource directories, separated as the platform path list |
| `POSTSCRIBE_FONT_PATH` | Font directories, separated as the platform path list |
| `POSTSCRIBE_MCP_CONFIG` | MCP server file for `postscribe mcp` |

Later settings replace earlier ones: built-in, site file, environment, then the command line. `sandbox = off` in a site file or in the environment is rejected. Only `--sandbox off` or `--set sandbox=off` turns the sandbox off.

### Exit status

| Status | Class |
| --- | --- |
| 0 | Success |
| 2 | Usage |
| 3 | Unsupported |
| 4 | Security |
| 5 | Password |
| 6 | Language |
| 7 | Resource |
| 8 | I/O |
| 9 | Limit |
| 10 | Cancelled |
| 11 | Internal |

## What this tree paints

The library is the source of behavior. A job is a parameter map, a sandbox policy, and one or more inputs. Front ends paint through one graphics model. Sinks consume the raster.

Working now:

- Job parameters, paper sizes, page lists, and output templates
- Default-deny sandbox for file, process, and network entry points
- Path fills, strokes, clips, and images at pixel centers, including banded opaque pages
- PNG, PNM, raw, and BMP output
- A PostScript subset: paths, color, text, control, and sandboxed file operators
- A PDF subset: classic xref tables, xref streams, object streams, indirect stream lengths, Flate (including PNG and TIFF predictors), ASCIIHex, ASCII85, and run-length streams, path painting, line cap, join, miter, dash, clip, separate fill and stroke color (`g`/`G`, `rg`/`RG`, `k`/`K`), positioned text (`Tf`, `Td`, `Tm`, `Tj`, `TJ`, `Tc`, `Tw`, `TL`, `T*`, WinAnsi, and ToUnicode). The standard 14 names use Postscribe outlines with the standard widths, 8-bit DeviceGray, DeviceRGB, and DeviceCMYK image XObjects, DCTDecode JPEG images, inline images, and form XObjects. Image masks paint the current color, and a color-key mask knocks out a sample range. A CMYK JPEG image is painted from the decoder's RGB conversion. Inline images accept Flate, ASCII hex, ASCII85, run-length, and DCT filters.
- Plain text, PNG, JPEG, and TIFF input
- PNG, JPEG, TIFF, PNM, raw, BMP, and PDF output. The PDF sink writes paths, text, and images as vectors, and flattens a page to an image only when it has no recorded operations
- A text sink, plus `bbox` and `ink` measurement sinks
- PCL 5 text, plus detection for PJL `ENTER LANGUAGE`
- XPS fixed-page paths. DIP coordinates are converted to y-up points
- The `postscribe` command, including help, version, and exit classes
- An MCP stdio client: `postscribe mcp list-servers`, `list-tools`, and `call`

PCL XL reads the binary operator stream: sessions, pages, paths, RGB color, text, and uncompressed images. Unknown operators warn in repair mode and stop in strict mode. The stream cannot open a host path. ICC profiles, Adobe font outlines, and a native window are not in this build yet. Inline image masks are not painted. A document cannot open a session. Encrypted PDF returns `E-pdf-encrypt`.

## Version numbers

Every commit bumps the patch number, starting at `0.1.1`:

`0.1.1`, `0.1.2`, `0.1.3`, ...

The number lives in the workspace `Cargo.toml` and in `VERSION`. `postscribe --version` prints the same value. Do not leave those two files on different numbers.

## License

Apache License 2.0. See `LICENSE` and `NOTICE`.

## Publishing

The package homepage is <https://github.com/adamlwalker/PDLEngine>. The crates.io token stays in the local Cargo credentials file and is not part of this tree.

crates.io requires a verified email address on the publishing account before the first upload. After that account is verified, publish the library and then the command:

```sh
cargo publish -p postscribe
cargo publish -p postscribe-cli
```

Install once those versions are on crates.io:

```sh
cargo add postscribe
cargo install postscribe-cli
```

The embedder API is [`Engine`](https://docs.rs/postscribe), the job types, [`Error`](https://docs.rs/postscribe), [`Warning`](https://docs.rs/postscribe), and the parameter types those methods use. Public types implement `Debug`. Debug output redacts passwords and MCP tokens. `Error` implements `std::error::Error`. The crate forbids unsafe code and denies missing documentation. This build does not implement Serde. Front ends stay private to the crate. From a clean commit, check the package before uploading:

```sh
cargo package -p postscribe --list
cargo publish -p postscribe --dry-run
cargo publish -p postscribe-cli --dry-run
```

## Releases

Pushing a tag `vX.Y.Z` that matches `VERSION` runs `.github/workflows/release.yml`. The workflow tests the workspace, builds the `postscribe` binary, and attaches the archives to that GitHub release. It does not publish to crates.io.

| Target | Runner | Build |
| --- | --- | --- |
| `x86_64-unknown-linux-gnu` | Ubuntu | host `cargo` |
| `x86_64-unknown-linux-musl` | Ubuntu | `cargo-zigbuild` |
| `aarch64-unknown-linux-gnu` | Ubuntu | `cargo-zigbuild` |
| `aarch64-unknown-linux-musl` | Ubuntu | `cargo-zigbuild` |
| `aarch64-apple-darwin` | macOS | host `cargo` |
| `x86_64-apple-darwin` | macOS | `cargo` cross compile |
| `x86_64-pc-windows-msvc` | Windows | host `cargo` |

Linux targets other than the Ubuntu host are cross-compiled with `cargo-zigbuild`, which keeps the current Cargo and supports this crate's 2024 edition. The macOS job also cross-compiles the x86_64 Apple target. Each archive is named `postscribe-<tag>-<target>`, includes `LICENSE`, `NOTICE`, and `README.md`, and is uploaded with a SHA-256 checksum.

## Layout

| Path | Role |
| --- | --- |
| `crates/postscribe` | Embeddable library |
| `crates/postscribe-cli` | `postscribe` program |
| `spec-pins.toml` | Pinned external specifications and the numeric format |
| `SRS/` | Local specification. Git ignores it. |

Upstream: <https://github.com/adamlwalker/PDLEngine>
