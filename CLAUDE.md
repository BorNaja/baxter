# baxter

Searches for and downloads comics from getcomics.org: an engine (`src/*.rs`), a CLI (`src/cli.rs`) and an iced GUI (`src/gui/`).

## Checks

Run all three before calling a change done:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

After a change to `src/gui/`, also use the `gui-check` skill.

## Rules

- `baxter search`, `get` and `sync` stay headless: they never touch iced, a window or the GPU. Only bare `baxter` opens the GUI.
- Use the iced 0.14 API. When unsure, read `~/.cargo/registry/src/*/iced*-0.14*`, not examples for 0.12 or 0.13.
- Keep iced's `image-without-codecs` feature, never `image`: that one turns on more codecs in the shared `image` crate and so changes how the engine checks archives.
- Keep iced on `wgpu`, never `tiny-skia`: scrolling in Browse was terrible with it.
- Do not force `WGPU_BACKEND=vulkan` in code. It saves about 19 MB of RSS (OpenGL is not loaded), but iced does not fall back: without a Vulkan driver the window does not open. The README documents it instead.
- In the GUI, `Action` is what the user does: it is `Clone`, and views return `Element<Action>`. `Message` is all that reaches `App::update`: actions, and results of background work, which need not be `Clone`.
- Never edit `Cargo.lock` by hand; let cargo change it.
