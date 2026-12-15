# postscribe

postscribe is a Rust library and `postscribe` command-line program that reads page-description languages and common document rasters, paints them through one graphics model, and writes raster or display output.

The language is Rust. The library is the source of behavior. The command-line program is an adapter.

## Build

```sh
cargo test
cargo run -p postscribe-cli -- --help
cargo run -p postscribe-cli -- --media-size 72,72 --set graphics-antialias=1 --output out.png page.ps
```

The first hosts are 64-bit Linux, macOS, and Windows. Rendering uses IEEE-754 binary64. That choice is recorded in `spec-pins.toml`.

## What this tree paints

The library is the source of behavior. A job is a parameter map, a sandbox policy, and one or more inputs. Front ends paint through one graphics model. Sinks consume the raster.

Working now:

- Job parameters, paper sizes, page lists, and output templates
- Default-deny sandbox for file, process, and network entry points
- Path fills, strokes, clips, and images at pixel centers, including banded opaque pages
- PNG, PNM, raw, and BMP output
- A PostScript subset: paths, color, text, control, and sandboxed file operators
- A PDF subset: classic xref, Flate streams, path painting, line cap, join, miter, clip, separate fill and stroke color (`g`/`G`, `rg`/`RG`, `k`/`K`), positioned text (`Tf`, `Td`, `Tm`, `Tj`, `TJ`, `Tc`, `Tw`, `TL`, `T*`), 8-bit DeviceGray, DeviceRGB, and DeviceCMYK image XObjects and inline images, and form XObjects. Image masks, dashes, and inline filters are not painted yet.
- Plain text, PNG, JPEG, and TIFF input
- PNG, JPEG, TIFF, PNM, raw, BMP, and PDF output. The PDF sink writes one file and flattens each page to an image.
- A text sink that writes shown Unicode in reading order, or in paint order with `text-layout=raw`
- `bbox` and `ink` measurement sinks. `bbox` reports the painted box in points. `ink` reports CMYK coverage and tint.
- PCL 5 text, plus detection for PJL `ENTER LANGUAGE`
- XPS fixed-page paths. DIP coordinates are converted to y-up points
- The `postscribe` command, including help, version, and exit classes
- An MCP stdio client: `postscribe mcp list-servers`, `list-tools`, and `call`

PCL XL reads the binary operator stream: sessions, pages, paths, RGB color, text, and uncompressed images. Unknown operators warn in repair mode and stop in strict mode. The stream cannot open a host path. ICC profiles, a full font set, vector writers, and a native window are not in this build yet. PDF image masks and soft masks are not painted. Streamable HTTP MCP is refused with `E-mcp-http`. A document cannot open a session. Encrypted PDF returns `E-pdf-encrypt`.

The command-line PNG sink defaults `graphics-antialias` to 4. Pass `--set graphics-antialias=1` when a test needs exact pixels. The library default is 1.

## Version numbers

Every commit bumps the patch number, starting at `0.1.1`:

`0.1.1`, `0.1.2`, `0.1.3`, ...

The number lives in the workspace `Cargo.toml` and in `VERSION`. `postscribe --version` prints the same value. Do not leave those two files on different numbers.

## License

Apache License 2.0. See `LICENSE` and `NOTICE`.

## Layout

| Path | Role |
| --- | --- |
| `crates/postscribe` | Embeddable library |
| `crates/postscribe-cli` | `postscribe` program |
| `spec-pins.toml` | Pinned external specifications and the numeric format |
| `SRS/` | Local specification. Git ignores it. |

Upstream: <https://github.com/adamlwalker/PDLEngine>
