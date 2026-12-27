# baxter

Search for and download comics from [getcomics.org](https://getcomics.org/). baxter is the engine and command line of [RustComic](https://github.com/BorNaja/RustComic) without its terminal UI, with a desktop GUI on top.

**Status:** early. The `search`, `get` and `sync` commands work. The GUI browses, downloads, syncs and shows the pages of finished `.cbz` downloads, and has a form for the settings.

## Install

Needs Rust 1.91 or newer, a C compiler and `git`. The scripts are for Linux.

```bash
git clone https://github.com/BorNaja/baxter
cd baxter
./install.sh
```

`install.sh` builds the release binary, copies it to `~/.local/bin/baxter` and adds a menu entry with an icon.

`./update.sh` clones the newest code from GitHub, copies it over the folder and installs it again. It lists what differs, asks first and saves the old folder as `baxter-backup-<time>.tar.gz` beside it.

`./uninstall.sh` removes the binary, the menu entry and the icon. It keeps your comics, settings, history and cache.

To only build it, run `cargo build --release`. The binary is `target/release/baxter`.

## Usage

`baxter` without a command opens the GUI, which needs Vulkan or OpenGL. The commands work without a display:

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

### Less memory

With a working Vulkan driver, this saves the GUI about 19 MB, as it then does not load OpenGL too:

```bash
WGPU_BACKEND=vulkan baxter
```

Without one, the window does not open, so baxter does not set this itself. If a software Vulkan driver such as lavapipe is installed too, `VK_LOADER_DRIVERS_DISABLE='*lvp*'` keeps it from loading.

## Settings

The GUI has a Settings tab. Saving there applies at once, except to downloads that are already queued or running.

Settings are kept in `~/.config/baxter/config.toml`; every key is optional. A `config.toml` from RustComic works as it is: keys that only its terminal UI used are ignored, and kept when the GUI saves. Comments are not kept.

```toml
output_dir = "~/Comics"
convert_cbr = true
rsync_destination = "nas:/comics"
```

`theme` sets the colors of the GUI: `system` (follows the desktop), `dark` (the default), `light`, or one of RustComic's: `catppuccin`, `gruvbox`, `tokyo-night`, `nord`, `rose-pine`, `dracula`, `silver-age`, `halftone`, `newsprint`. Anything else, such as RustComic's `terminal`, is `dark`.

`convert_cbr` needs `unrar`, `7z` or `bsdtar`. RustComic's [CONFIGURATION.md](https://github.com/BorNaja/RustComic/blob/main/CONFIGURATION.md) describes the shared settings.

## Keyboard

| Keys | |
|---|---|
| `Ctrl+1`, `Ctrl+2`, `Ctrl+3` | Browse, Downloads, Settings (also `Ctrl+,`) |
| `Ctrl+L` | Search |
| `Ctrl+R`, `F5` | Refresh the results |
| `Ctrl+S` | Save the settings |
| `Tab`, `Shift+Tab` | Next or previous text input |
| `Esc` | Close what is on top |
| `Ctrl+Q`, `Alt+F4` | Quit |

On macOS it is `Cmd` instead of `Ctrl`. Quitting during a download or sync asks first, unless that is turned off in the settings.

## Development

`src/lib.rs` exports the engine, `src/gui/` is the [iced](https://iced.rs) GUI, and `src/main.rs` starts it or a command.

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

GPL v2. See [LICENSE](LICENSE).
