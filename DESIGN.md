# Design and craft guidelines

The look of baxter's GUI, and how its text and code are written. The GUI is flat, dense and quiet, so that the covers are what stands out. All values are in `src/gui/theme.rs`; change them there and here together.

## Palette

Views name no colors. They use the style functions of `theme.rs`, which look them up in the active theme. This is the default, `dark`:

| Role | Value | For |
|---|---|---|
| `window` | `#101012` | The ground of the window, and insets on cards |
| `surface`, `card` | `#16161a` | Bars, inspectors and cards |
| `elevated` | `#1c1c21` | Dialogs, menus and tooltips |
| `raised` | `#25252b` | Buttons, and what is active or hovered |
| `border` | `#28282e` | Frames and hairlines |
| `text`, `text_muted` | `#ececf0`, `#9c9ca8` | Text, and what is lesser |
| `accent` | `#ffb800` | What is active or selected, and the main button |
| `success`, `warning`, `danger` | see `theme.rs` | Status only, never decoration |

The other themes give the same roles other values. Tests in `theme.rs` check the contrast of each in all of them, so a new pair of colors gets a test too.

## Spacing

| Constant | Pixels | For |
|---|---|---|
| `XXS` | 2 | Between segments of a group |
| `XS` | 4 | A label and its hint |
| `S` | 8 | Within a group, and between buttons |
| `M` | 12 | Between groups, and in rows and inspectors |
| `L` | 16 | In and between cards |
| `XL` | 20 | At the edges of the window, and in dialogs |

Padding of controls: `CONTROL` (6, 12), `SEGMENT` (4, 12) in a `theme::group`, `LARGE` (8, 16) in dialogs, `BADGE` (2, 8). The 6 is only for `CONTROL`, which makes buttons, inputs and lists equally high.

What a custom layout measures, such as the lines and cards in `browse.rs`, has named constants there.

## Corners

`RADIUS` (8) for controls, cards and dialogs. `RADIUS_SMALL` (4) for covers, badges, bars and boxes to tick. A `group` has `RADIUS` plus its padding, so that both curves run in parallel. Round only for dots.

## Type

| Constant | Size | For |
|---|---|---|
| `CAPTION` | 12 | Hints, facts and badges |
| `LABEL` | 13 | Buttons, inputs and notes |
| `BODY` | 14 | Titles of comics, names of settings, and text to read |
| `HEADING` | 16 | Titles of cards and dialogs, and numbers that stand out |
| `TITLE` | 20 | The name of the app, and the comic of a dialog |

Monospace only for paths and file names. Facts in a line are joined with ` · `, and what is under way ends in `…`.

## States

- Empty: `browse::empty`, with what it means, a hint, and a button if there is something to do.
- Loading: a `skeleton` in the place of what comes, or a line that ends in `…`.
- Failed: what failed and why, and a way to try again.
- Focus: text inputs get an accent frame. iced 0.14 has no keyboard focus for buttons, so what matters has a shortcut in `keys.rs`.

## Names

| Say | Not |
|---|---|
| Download (the action) | Queue, get |
| View pages | Peek, open, view |
| Show folder | Open folder |
| Remove (from the list) | Dismiss, take off |
| Clear completed | Clear finished |
| Check pages | Verify |

## Interface

- A button says what it does in words, as verb and noun, in sentence case. No emoji or arrow glyphs as icons; `×` to close is the only exception.
- No bordered box in a bordered card. Group with space, or with one `theme::line()`.
- No gradients, shadows, colored edge stripes or ALL-CAPS labels, and no badge or dot that is not a status. Show a status or number once per view where possible.
- No raw numbers for font sizes, spacing or corners in views: use the constants in `theme.rs`.
- No placeholder or duplicate controls. A button that never applies to a state is left out; one that does not apply yet is disabled.
- Empty states and errors say what happened and what to do next.
- Plain words in the UI and the README, without marketing language.

## Code

- Errors reach the user. `let _ =` only for cleanup whose failure changes nothing for the user, or with a comment that says why.
- No `#[allow(...)]` to silence clippy: fix the cause.
- Comments say why something is so, not what the next line does or how the code came about.
- One source for each piece of logic and each label, such as `DownloadStatus` and `Step::label`.
