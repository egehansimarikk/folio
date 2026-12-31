# AGENTS.md

Guidelines for coding agents working on Folio (`egehansimarikk/folio`).

## Workspace Layout

- `crates/folio-core` — domain models, shared utilities, and core logic
- `crates/folio-storage` — SQLite persistence (WAL + FTS5) and content-addressed SHA-256 attachment storage
- `crates/folio-editor` — rich text editor engine powered by `cosmic-text` and `tiny-skia`
- `crates/folio-app` — Slint desktop UI, window integration, and binary entry point (`folio`)

## Stack

- Rust (edition `2024`, `unsafe_code = "deny"`)
- Slint (`winit-0.30` / Wayland, `femtovg` + software renderers)
- `cosmic-text` and `tiny-skia`
- SQLite via bundled `rusqlite` (WAL + FTS5)

## Wayland & UI Rules

- Keep native `WindowMoveArea` and `resize-border-width`. Do **not** reintroduce manual `TouchArea` drag/resize handlers calling `drag_window()` on pointer-down.
- Keep `TrafficLights` hit targets stationary.
- Gate animated overlays with `visible: <open> || self.opacity > 0.01;` so frame-0 `.focus()` works.
- Keep `APP_ID = "folio"` aligned with `crates/folio-app/assets/folio.desktop` (`StartupWMClass=folio`, `Icon=folio`).

## Concurrency & Hygiene

- Keep heavy I/O (SHA-256 blob hashing/writes, thumbnail generation, SQL queries, and update checks via `curl`) off the Slint UI thread.
- Use Turkish/Unicode-safe case folding and tag normalization; avoid naive `'İ'.to_lowercase()`.
- Follow workspace Clippy lints (`all` and `pedantic` enabled).

## Verification

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Versioning

- Increment the patch version only unless explicitly asked otherwise.
