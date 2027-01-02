# baxter

Search for and download comics from [getcomics.org](https://getcomics.org/). baxter is a desktop app on the engine of [RustComic](https://github.com/BorNaja/RustComic), which is the one for the terminal and for scripts.

**Status:** early. It browses, downloads, syncs and shows the pages of finished `.cbz` downloads, and has a form for the settings.

## Install

From 0.2.0 on, the [releases](https://github.com/BorNaja/baxter/releases) have these packages, and `SHA256SUMS.txt` to check them with:

| System | File | |
|---|---|---|
| Linux (x86_64, glibc 2.35 or newer) | `.AppImage` | Open it with [Gear Lever](https://github.com/mijorus/gearlever), which adds it to the app menu, or make it executable with `chmod +x` and run it |
| | `.tar.gz` | The binary, the menu entry and the icons |
| macOS 11 or newer | `.dmg` | Open it and drag baxter to Applications |
| Windows (x86_64) | `-setup.exe` | Installs for you only, without administrator rights |
| | `.zip` | The program alone, to run from any folder |

The macOS and Windows packages are not signed with a paid certificate, so the system warns the first time. On macOS, try to open baxter once, then choose **Open Anyway** in System Settings, Privacy & Security. On Windows, choose **More info**, then **Run anyway**.

### From source

Needs Rust 1.91 or newer, a C compiler and `git`. The scripts are for Linux.

```bash
git clone https://github.com/BorNaja/baxter
cd baxter
./install.sh
```

`install.sh` builds the release binary, copies it to `~/.local/bin/baxter` and adds a menu entry with an icon.

`./update.sh` clones the newest code from GitHub, copies it over the folder and installs it again. It lists what differs, asks first and saves the old folder as `baxter-backup-<time>.tar.gz` beside it.

`./uninstall.sh` removes the binary, the menu entry and the icon. It keeps your comics, settings, history and cache. With `--purge` it also removes the settings, history, cache and unfinished downloads, but never your comics; `--dry-run` only says what would go. In a terminal it asks.

To only build it, run `cargo build --release`. The binary is `target/release/baxter`.

## Usage

Start baxter from the menu, or run `baxter`. It needs a display, and Vulkan or OpenGL. Comics are saved to `~/Downloads/Comics` unless set otherwise. Syncing needs `rsync` or a Komga server set up in the settings.

### Command line and scripts

**Breaking change in 0.2.0:** the `search`, `get` and `sync` commands of 0.1.0 are gone. baxter ignores any arguments and opens its window, so change scripts and timers that call them.

Use [`rustcomic`](https://github.com/BorNaja/RustComic) instead, which has the same commands:

```bash
rustcomic search "saga" --limit 50 | fzf -m | rustcomic get
```

It has its own settings and download history, so `rustcomic sync` does not send what baxter downloaded. Only one baxter runs at a time.

### Less memory

With a working Vulkan driver, this saves about 19 MB, as it then does not load OpenGL too:

```bash
WGPU_BACKEND=vulkan baxter
```

Without one, the window does not open, so baxter does not set this itself. If a software Vulkan driver such as lavapipe is installed too, `VK_LOADER_DRIVERS_DISABLE='*lvp*'` keeps it from loading.

## Settings

The GUI has a Settings tab, with the parts Downloads, Appearance, Integrations, and Data & storage. What was edited in one stays while another is shown, and all is saved together. Saving applies at once, except to downloads that are already queued or running; these take only the speed limit and the number of connections. A paused one takes the new settings when it is resumed, but keeps its download directory.

Settings are kept in `~/.config/baxter/config.toml`; every key is optional. A `config.toml` from RustComic works as it is: keys that only its terminal UI used are ignored, and kept when the GUI saves. Comments are not kept. A file that is broken, or whose settings were changed while baxter ran, is first copied to `config.corrupt-*.toml` or `config.backup-*.toml` beside it.

```toml
output_dir = "~/Comics"
convert_cbr = true
rsync_destination = "nas:/comics"
```

Below the switches for names and folders, an example shows where a comic would be saved with them, before anything is saved.

Data & storage, in the Settings tab, shows what baxter stores and clears it: the caches, the history of ended downloads, leftover staging folders, old copies of the settings, and the settings themselves. `Clear all` clears everything but the settings. It never touches your comics. Each asks first; `Esc` takes the question back. A reset of the settings is written at once.

`theme` sets the colors of the GUI: `system` (follows the desktop), `dark` (the default), `light`, or one of RustComic's: `catppuccin`, `gruvbox`, `tokyo-night`, `nord`, `rose-pine`, `dracula`, `silver-age`, `halftone`, `newsprint`. Anything else, such as RustComic's `terminal`, is `dark`.

`grid_max_columns` (2 to 12, 6 by default) is the most covers beside each other in Browse, and `grid_visible_rows` (1 to 6, 3 by default) how many rows are to fit in the window. Covers get smaller for that, but never narrower than a card of 180 pixels, so that a small window may show fewer rows. `"auto"` rows set no limit, and `"auto"` columns fill the width with covers of the size that the rows ask for. With both set, a page of the Grid view has as many comics as the two make; else it has 12. In Settings, these two are saved as soon as they are picked.

`touchpad_scroll_speed` (0.5 to 4, 1.6 by default, or 1 on macOS) is how fast a touchpad scrolls. In Settings, under Appearance, it is tried out at once and kept once saved. The wheel of a mouse stays as it is. On Windows and X11 touchpads count as one.

`speed_limit_kib` is how fast all downloads together may be, in KiB per second; `0`, the default, is no limit. It is picked in the Downloads tab, and applies and is saved at once.

`download_segments` (1 to 8, 4 by default) is over how many connections one file downloads at once, if it has at least 16 MiB and its server sends parts of files; `1` is a single stream. A server that refuses so many gets fewer. In Settings it is `Connections per download`, and once saved it applies to running downloads too. What is there of a paused download is noted in a `.part.ranges` file beside its `.part` file; both belong together.

`convert_cbr` needs `unrar`, `7z` or `bsdtar`. RustComic's [CONFIGURATION.md](https://github.com/BorNaja/RustComic/blob/main/CONFIGURATION.md) describes the shared settings.

## Keyboard

| Keys | |
|---|---|
| `Ctrl+1`, `Ctrl+2`, `Ctrl+3` | Browse, Downloads, Settings (also `Ctrl+,`) |
| `Ctrl+L` | Search |
| `Ctrl+R`, `F5` | Refresh the results, and the pages of comics opened before |
| `Ctrl+S` | Save the settings |
| `Ctrl+A` | Select all results, or those of the page in Grid and List |
| `Enter` | Open the selected comic, if it is the only one |
| `Tab`, `Shift+Tab` | Next or previous text input |
| `Space` | In Downloads, pause or resume the selected download |
| `Esc` | Close what is on top, or clear the selection |
| `Ctrl+Q`, `Alt+F4` | Quit |

In Browse, a click opens a comic beside the results: what its page says, its books, and the first pages once it is downloaded. The box in the corner of a comic selects it, as `Ctrl`+click does, and `Shift`+click selects all from the last one clicked. A drag draws a box that selects what it touches: `Shift` adds that to the selection, and `Ctrl` toggles it. A click between the comics clears the selection, and a right click opens a menu. The bar at the bottom queues what is selected. `Activity`, or what that bar says of the queue, opens the downloads below the results. `Filters` also has the order of what is loaded so far: by year or file size.

In Downloads, a click on a download opens its inspector: how fast it was in the last minute, which step it is at, its mirrors, and what happened to it in this session. For one that waits or is paused, `Move up` and `Move down` change its place in the queue, and `Download next` puts it first; this order is kept. `Check pages` reads every page of a finished `.cbz` again. With a Komga server set up, `Refresh Komga` below `Completed` asks it anew which comics it has and which were read; nothing is changed there. `Retry all failed` below `Failed` queues those again.

On macOS it is `Cmd` instead of `Ctrl`. Quitting during a download or sync asks first, unless that is turned off in the settings.

## Development

`src/lib.rs` exports the engine, `src/gui/` is the [iced](https://iced.rs) GUI, and `src/main.rs` starts it.

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

GPL v2. See [LICENSE](LICENSE).
