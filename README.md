# Folio

Fast, local-first rich text notes built with Rust, Slint, and `cosmic-text`.

## Build & Run

```bash
cargo run --bin folio
```

Run checks and tests:

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Linux / Wayland Desktop & Dock Icon

Folio sets its Wayland `app_id` and X11 `WM_CLASS` to `folio` to match
[`crates/folio-app/assets/folio.desktop`](crates/folio-app/assets/folio.desktop)
(`StartupWMClass=folio`, `Icon=folio`).

Because Wayland compositors resolve dock icons from installed `.desktop` entries
and the `hicolor` icon theme rather than per-window pixel icons, run the helper
script once so `cargo run --bin folio` and local installs display the real Folio
icon in the dock:

```bash
./scripts/install-desktop.sh
```

Options:

- `./scripts/install-desktop.sh --exec /path/to/folio` — override the `Exec=` line
- `./scripts/install-desktop.sh --uninstall` — remove the installed desktop entry and icons

To inspect window-control debug logs (such as minimize events):

```bash
RUST_LOG=folio=debug cargo run --bin folio
```
