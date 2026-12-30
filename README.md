# GlassBoxes

Glass boxes on the Windows desktop, each showing a real folder. Rounded,
frosted panels that blur your wallpaper, with smooth hover and roll-up
motion, dark and light themes, and boxes you can dock along the edges of the
screen or in one long pill across the top.

Made by **Comet** ([GitHub](https://github.com/cxmt-stack), Discord `cxmt`).
Its look is inspired by [Smooth](https://github.com/fursonek/smooth) (see
[Credits](#credits)).

It is a native Windows app written in Rust: plain Win32 windows, DWM for the
blur, Direct2D and DirectWrite for drawing, DirectComposition to put it on
screen. No browser engine, one small exe, low memory use.

![GlassBoxes: open boxes and closed tiles on the desktop](docs/screenshots/boxes-dark.png)

## Screenshots

| Top pill | Top pill (light) |
|---|---|
| ![The Top pill with one box open as a drop-down](docs/screenshots/pill-dark.png) | ![The Top pill in the light theme](docs/screenshots/pill-light.png) |

| Light theme | Glass menus |
|---|---|
| ![Boxes in the light theme](docs/screenshots/boxes-light.png) | ![The box, file and tray menus](docs/screenshots/menu-dark.png) |

| Settings: Look | Settings: Look (light) |
|---|---|
| ![Settings, Look page](docs/screenshots/settings-look-dark.png) | ![Settings, Look page in the light theme](docs/screenshots/settings-look-light.png) |

| Settings: Desktop | Settings: About |
|---|---|
| ![Settings, Desktop page with the dock options](docs/screenshots/settings-desktop-dark.png) | ![Settings, About page](docs/screenshots/settings-about-dark.png) |

The pictures are drawn by GlassBoxes itself, off-screen, with sample apps
(see [Build](#build)); on your desktop the glass blurs your own wallpaper.

## Requirements

- Windows 11, 64-bit (x64). It's made and tested on Windows 11; Windows 10
  hasn't been tested.

## Install

1. Download `GlassBoxes-<version>-windows-x64.zip` from the
   [Releases](https://github.com/cxmt-stack/GlassBoxes/releases) page.
2. Unzip it into a folder of your own that you'll keep, for example
   `%LOCALAPPDATA%\Programs\GlassBoxes`.
3. Run `GlassBoxes.exe`.

The exe isn't signed, so Windows SmartScreen may warn the first time: choose
**More info**, then **Run anyway**.

The first time, it makes three boxes, **Apps**, **Games** and **Work**, for the
folders `%USERPROFILE%\GlassBoxes\Apps`, `\Games` and `\Work`. They're ordinary
folders, so your files stay where they are when the app is closed.

To start it with Windows, turn on **Settings > Desktop > Start with Windows**.
GlassBoxes then starts from a Task Scheduler sign-in task (named
`GlassBoxes`), so it's there as soon as you sign in instead of waiting for the
usual startup delay.

## Use

| Do this | What happens |
|---|---|
| Drag files onto a box | Moves them into its folder (hold Ctrl to copy). Shortcuts to apps, and special items like the Recycle Bin, become shortcuts. |
| Drag an icon within a box | Rearranges it: the icon lifts, the others slide aside, and it drops into the gap. **Reset order** in the box menu goes back to the Sort setting. |
| Drag an icon past a box's edge | Moves it to the desktop, Explorer or another box. |
| Double-click an icon | Opens it (or a single click, if you choose that). The app comes straight to the front. |
| Click a box's title | Rolls the box up into a tile, or opens it again (single or double click, your choice). |
| Drag a title or empty space | Moves the box; it snaps to screen edges and other boxes. |
| Drag an edge or corner | Resizes the box. |
| Right-click an icon | Open, Open file location, Show in folder, Move to Desktop, Delete (to the Recycle Bin), Empty Recycle Bin, Properties, and More options for Explorer's full menu. |
| Right-click a box | Open folder, rename, colour, roll up, reset order, icons in the pill, dock, remove, theme, lock, settings. |
| Click the tray icon, or run the exe again | Opens Settings. |

Menus are drawn in the same glass style as the boxes and work with the mouse
or the arrow keys, Enter and Esc.

### Docks

Rolled-up boxes become tiles showing their first icons, like folders on a
phone. Click one to open it.

- **Left, Right or Both** (Settings > Desktop > Side dock) stack every box in
  a column on one edge or on both, all the same width. Opening or closing a
  box slides the ones below it. Drag a box by its title to another slot, or
  away from the dock to free it. An optional glass panel behind the column
  lets clicks pass through to the desktop.
- **Top** lines the boxes up as one long pill across the top of the screen,
  each box a section showing its first icons. A box opens as a drop-down
  under its section, one at a time; click the pill again to close it. The
  pill can stay visible or slide away until you point at the top of the
  screen.

**Icons per box** sets how many icons each pill section shows (1 to 4);
right-click a box to give it its own number. **Roundness** shapes the dock:
for the Top pill, from soft corners to a full pill; for the side docks,
**Box roundness** and **Tile roundness** separately, up to round tiles.

## Settings

Changes apply at once and are saved.

- **Look**: theme (match Windows, dark, light), glass (frosted, blur, clear,
  solid), tint, corners, accent colour, motion style and speed.
- **Icons & text**: icon size, show the whole folder, labels, item count,
  text size, font.
- **Behaviour**: single or double click to open, what clicking a title does,
  sorting, folders first, hidden files, snapping, locking boxes in place.
- **Boxes**: rename each box, give it a colour, roll it up, open its folder or
  remove it (the folder is kept), and add new boxes. **Add box** makes an
  empty box at once, in a new folder inside `%USERPROFILE%\GlassBoxes`.
- **Desktop**: the docks and their sizes, tiles, hiding Explorer's own
  desktop icons (they come back when you quit), and start with Windows.
- **About**: version, author and credits.

Everything is saved in `%USERPROFILE%\GlassBoxes\.glassboxes\layout.json`, a
hidden folder beside your box folders. You can edit it by hand; anything
missing goes back to its default. Errors, if any, go to `log.txt` there.

GlassBoxes also mends shortcuts in your boxes when an app updates itself
into a new version folder (Roblox and WPS Office do this), so they keep
opening and showing their real icons.

## Uninstall

1. Turn off **Settings > Desktop > Start with Windows** (this removes the
   sign-in task).
2. Right-click the tray icon and choose **Quit**.
3. Delete the folder you unzipped GlassBoxes into.
4. Optionally delete `%USERPROFILE%\GlassBoxes`. It holds your box folders
   and their files, so move anything you want to keep first.

## Build

You need [Rust](https://rustup.rs) (stable, with the MSVC toolchain).

```powershell
cargo build --release
```

The exe is `target\release\glassboxes.exe`. The icon is drawn by
`python assets/make_icon.py` (`assets/glassboxes.ico`) and built into the exe,
with its version details, by `build.rs`. To check the settings layout without
opening windows, run `glassboxes.exe --snapshot <folder>`: it draws each page
and the menus, in dark and light, to BMP files. `glassboxes.exe
--snapshot-boxes <folder> <demo>` draws sample boxes the same way, from the
folders `Apps`, `Tools`, `Files` and `Games` inside `<demo>`, and
`--snapshot-pill <folder> <demo>` draws the Top pill (it also uses a `Web`
folder); that's how the screenshots above are made.

### Source

- `src/boxwin.rs`: one box: drawing, hover springs, roll-up, move and resize
- `src/dock.rs`: the side docks and the top pill behind the boxes
- `src/settings.rs`: the settings window
- `src/menu.rs`: glass pop-up menus and their line icons
- `src/surface.rs`: shared glass window plumbing (swap chain, DWM blur, corners)
- `src/app.rs`: box list, settings state, tray icon, menus, saving, start with Windows
- `src/config.rs`: the saved settings and layout
- `src/shell.rs`: folder listing and sorting, icons, shortcuts, folder watching, file moves
- `src/drop.rs`: drag-and-drop target
- `src/desktop.rs`: hiding and showing Explorer's desktop icons
- `src/theme.rs`: palettes and colour swatches
- `src/gfx.rs`: the shared Direct2D / DirectComposition / DirectWrite stack

## Credits

Made by Comet.

GlassBoxes' look (frosted glass islands, the pill-shaped bar, springy motion,
glass menus and settings) is inspired by
[Smooth](https://github.com/fursonek/smooth) by fursonek and the Smooth
contributors, a native Rust shell for Windows 11. Thank you for the design.

GlassBoxes is a separate program written from scratch: it contains no code
from Smooth. It is not made by, affiliated with or endorsed by the Smooth
project.

GlassBoxes is not affiliated with or endorsed by Microsoft. Windows is a
trademark of Microsoft.

## Licence

Copyright (C) 2026 Comet

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU General Public License as published by the Free Software
Foundation, version 3.

This program is distributed in the hope that it will be useful, but WITHOUT ANY
WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A
PARTICULAR PURPOSE. See the [GNU General Public License](LICENSE) for more
details.
