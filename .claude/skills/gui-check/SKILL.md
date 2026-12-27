---
name: gui-check
description: Run baxter's GUI headlessly with isolated config and data, drive it with clicks and keys, and take screenshots. Use after changing src/gui/, or to see how the GUI looks or behaves.
---

# Check the GUI

`scripts/gui.py` runs the debug build in a headless gamescope, away from the user's desktop, settings and downloads. Everything it writes is in `target/gui-check/`. Needs `gamescope`, `gamescopectl` and `libXtst`.

```bash
G=.claude/skills/gui-check/scripts/gui.py
python3 $G start --fresh          # build, wipe the old state, open the window
python3 $G do click:695,280 wait:2 shot:detail
python3 $G do key:Escape click:700,82 type:saga key:Return wait:4 shot:search
python3 $G stop                   # close the window, stop the test server
```

Then read `target/gui-check/<name>.png`. The window is 1200x820, or as `start --size=1440,900` says, and coordinates are pixels in the screenshot, so take one before clicking.

Steps for `do`: `click:X,Y`, `scroll:X,Y,TICKS` (negative is up), `type:text` (lower case and digits only), `key:Keysym` (also with `ctrl`, `alt` or `shift` held, as in `key:ctrl+q`), `close` (like the user closing the window, which asks first while something downloads or syncs), `resize:W,H`, `wait:SECONDS`, `shot:NAME`.

## Downloads

Do not download real comics for a test. `start --download` queues a slow 60 MB file from a local server, which takes about 15 seconds. To check that closing keeps the partial file and the next start resumes it:

```bash
python3 $G start --fresh --download
python3 $G do click:245,27 wait:1 shot:running
python3 $G close                  # stops the downloads without the question; the server stays
python3 $G start                  # without --fresh, so that it resumes
python3 $G do click:245,27 wait:1 shot:resumed
python3 $G stop
```

`target/gui-check/server.log` then shows a request with `Range: bytes=N-`.

## Notes

- Browsing uses the live site, so results differ from run to run.
- To test a setting, edit `target/gui-check/config/baxter/config.toml` between `close` and `start`.
- The GUI's own output is in `target/gui-check/gui.log`.
- Always end with `stop`.
