# Baxter

Search for and download comics from [getcomics.org](https://getcomics.org/). Baxter is the engine and command line of [RustComic](https://github.com/BorNaja/RustComic) without its terminal UI, as the base for a desktop GUI.

**Status:** early. The `search`, `get` and `sync` commands work; the GUI is not wired up yet.

## Build

Needs Rust 1.91 or newer and a C compiler.

```bash
cargo build --release
```

The binary is `target/release/baxter`.

## Usage

```bash
# Search, pick some, download them
baxter search "saga" --limit 50 | fzf -m | baxter get

# Download some books of a page that has several
baxter get --pick 1,3-5 <URL>

# See what a sync would send, then send it
baxter sync --dry-run
baxter sync
```

`baxter <command> --help` lists all options. Comics are saved to `~/Downloads/Comics` unless set otherwise. `sync` needs `rsync` or a Komga server set up in the settings.

## Settings

Settings are read from `~/.config/baxter/config.toml`; every key is optional. A `config.toml` from RustComic works as it is: keys that only its terminal UI used are ignored.

```toml
output_dir = "~/Comics"
convert_cbr = true
rsync_destination = "nas:/comics"
```

`convert_cbr` needs `unrar`, `7z` or `bsdtar`. RustComic's [CONFIGURATION.md](https://github.com/BorNaja/RustComic/blob/main/CONFIGURATION.md) describes the shared settings.

## Development

`src/lib.rs` exports the engine, and `src/main.rs` is the command line on top of it.

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

GPL v2. See [LICENSE](LICENSE).
