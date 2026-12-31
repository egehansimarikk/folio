# Folio

Fast, local-first rich text notes built with Rust, Slint, and `cosmic-text`.

## Features

- **Rich text editor** — smooth, responsive writing powered by `cosmic-text`
- **Inline `#tags`** — organize notes naturally as you write
- **Content-addressed attachments** — deduplicated, SHA-256–backed local attachment storage
- **Smart Folders** — dynamic views to keep related notes grouped automatically
- **Quick Switcher (`Ctrl+P`)** — jump between notes without leaving the keyboard
- **Turkish / Unicode search** — locale-aware, normalized text search across your library
- **Floating pill UI** — clean, macOS 27-inspired floating controls
- **Local-first storage** — your notes live locally in a bundled SQLite database with zero cloud lock-in

## Screenshots

<!-- Drop your screenshots into docs/screenshots/ and these previews will render automatically. -->

| Light Mode | Dark Mode |
| --- | --- |
| ![Folio Light Mode](docs/screenshots/folio-light.png) | ![Folio Dark Mode](docs/screenshots/folio-dark.png) |

> **Note:** Placeholder paths — add `docs/screenshots/folio-light.png` and `docs/screenshots/folio-dark.png` to display screenshots here.

## Installation

Prebuilt Linux (`x86_64`) packages are published on the [GitHub Releases](https://github.com/egehansimarikk/folio/releases) page with a matching `SHA256SUMS.txt`.

### Debian / Ubuntu (`.deb`)

```bash
sudo apt install ./folio_<version>_amd64.deb
```

### Fedora / RHEL (`.rpm`)

```bash
sudo dnf install ./folio-<version>-1.x86_64.rpm
```

### Arch Linux (`.pkg.tar.zst`)

```bash
sudo pacman -U ./folio-<version>-1-x86_64.pkg.tar.zst
```

### Portable Archive (`.tar.gz`)

```bash
tar -xzf folio-<version>-x86_64-unknown-linux-gnu.tar.gz
cd folio-<version>-x86_64-unknown-linux-gnu
./scripts/install-desktop.sh --exec "$PWD/folio"
```

### Build from Source

Requires a recent Rust toolchain supporting edition `2024` and Linux development libraries for Wayland/X11, `fontconfig`, and `xkbcommon`.

```bash
cargo build --release --bin folio
./scripts/install-desktop.sh
```

To run directly during development:

```bash
cargo run --bin folio
```

Run checks and tests:

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+N` | New note |
| `Ctrl+P` | Open Quick Switcher |
| `Ctrl+K` | Open command / quick action palette |
| `Ctrl+F` | Find in current note |
| `Ctrl+Shift+F` | Search across all notes |
| `Ctrl+\` | Toggle sidebar |

## Linux & Wayland Notes

- **Desktop & dock icon setup:** Folio sets its Wayland `app_id` and X11 `WM_CLASS` to `folio` to match [`crates/folio-app/assets/folio.desktop`](crates/folio-app/assets/folio.desktop) (`StartupWMClass=folio`, `Icon=folio`). Because Wayland compositors resolve dock icons from installed `.desktop` entries and the `hicolor` icon theme rather than per-window pixel icons, run [`./scripts/install-desktop.sh`](scripts/install-desktop.sh) once for local builds or tarball installs:
  - `./scripts/install-desktop.sh --exec /path/to/folio` — override the `Exec=` line
  - `./scripts/install-desktop.sh --uninstall` — remove the installed desktop entry and icons
- **File picker & clipboard on Wayland:** Attachment dialogs use the XDG Desktop Portal via `rfd`, and clipboard image/text paste (`Ctrl+V`) works natively on Wayland via `arboard`. Make sure `xdg-desktop-portal` (plus your compositor's portal backend) is installed and running.
- **Debug logs:** To inspect window-control and runtime debug logs (such as minimize events or Wayland interactions):

  ```bash
  RUST_LOG=folio=debug cargo run --bin folio
  ```

## License

Dual-licensed under either of:

- Apache License, Version 2.0
- MIT license

at your option.
