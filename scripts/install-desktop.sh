#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
ASSETS_DIR="$REPO_ROOT/crates/folio-app/assets"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
APPS_DIR="$DATA_HOME/applications"
ICON_BASE="$DATA_HOME/icons/hicolor"
DESKTOP_FILE="$APPS_DIR/folio.desktop"

ICON_SIZES=(32 64 128 256)
UNINSTALL=0
EXEC_OVERRIDE=""

usage() {
    cat <<'EOF'
Usage: scripts/install-desktop.sh [OPTIONS]

Install Folio's XDG desktop entry and hicolor icons into $XDG_DATA_HOME
(defaults to ~/.local/share) so Wayland docks resolve the Folio icon for
both `cargo run --bin folio` and local installs.

Options:
  --exec <command>   Override the Exec= line in folio.desktop
  --uninstall        Remove installed folio.desktop and icons
  -h, --help         Show this help message
EOF
}

while (($# > 0)); do
    case "$1" in
        --exec)
            if (($# < 2)) || [[ -z "$2" ]]; then
                echo "error: --exec requires a non-empty command" >&2
                exit 1
            fi
            EXEC_OVERRIDE="$2"
            shift 2
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown option: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

refresh_caches() {
    if command -v update-desktop-database >/dev/null 2>&1 && [[ -d "$APPS_DIR" ]]; then
        update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1 && [[ -d "$ICON_BASE" ]]; then
        gtk-update-icon-cache -f -t "$ICON_BASE" >/dev/null 2>&1 || true
    fi
    if command -v xdg-icon-resource >/dev/null 2>&1; then
        xdg-icon-resource forceupdate >/dev/null 2>&1 || true
    fi
}

if ((UNINSTALL)); then
    rm -f "$DESKTOP_FILE"
    for size in "${ICON_SIZES[@]}"; do
        rm -f "$ICON_BASE/${size}x${size}/apps/folio.png"
    done
    rm -f "$ICON_BASE/scalable/apps/folio.svg"
    refresh_caches
    echo "Removed Folio desktop entry and icons from $DATA_HOME."
    exit 0
fi

resolve_exec() {
    if [[ -n "$EXEC_OVERRIDE" ]]; then
        printf '%s' "$EXEC_OVERRIDE"
        return
    fi
    if command -v folio >/dev/null 2>&1; then
        printf '%s' "folio"
        return
    fi
    if [[ -x "$REPO_ROOT/target/release/folio" ]]; then
        printf '%s' "$REPO_ROOT/target/release/folio"
        return
    fi
    if [[ -x "$REPO_ROOT/target/debug/folio" ]]; then
        printf '%s' "$REPO_ROOT/target/debug/folio"
        return
    fi
    # Wayland compositors still match folio.desktop by app_id="folio" / StartupWMClass=folio.
    printf '%s' "folio"
}

EXEC_CMD="$(resolve_exec)"

for size in "${ICON_SIZES[@]}"; do
    install -Dm644 "$ASSETS_DIR/folio-${size}.png" "$ICON_BASE/${size}x${size}/apps/folio.png"
done
install -Dm644 "$ASSETS_DIR/folio.svg" "$ICON_BASE/scalable/apps/folio.svg"

mkdir -p "$APPS_DIR"
EXEC_CMD="$EXEC_CMD" awk '
    /^Exec=/ {
        print "Exec=" ENVIRON["EXEC_CMD"]
        next
    }
    { print }
' "$ASSETS_DIR/folio.desktop" > "$DESKTOP_FILE"
chmod 644 "$DESKTOP_FILE"

refresh_caches

echo "Installed Folio desktop entry: $DESKTOP_FILE (Exec=$EXEC_CMD)"
echo "Installed Folio icons under:   $ICON_BASE"
echo "Restart Folio (e.g. cargo run --bin folio) so your Wayland dock refreshes the icon."
