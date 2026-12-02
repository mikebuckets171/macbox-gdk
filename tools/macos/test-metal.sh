#!/bin/sh
# Run the complete synthetic Metal suite and require hardware cases to execute.
set -eu
cd "$(dirname "$0")/../.."
root=$PWD
bridge="$root/target/metal"
stub="$bridge/x86_64-windows/macbox_metal.dll"
[ -f "$stub" ] && [ -f "$bridge/x86_64-unix/macbox_metal.so" ] || {
    echo "Build the Metal bridge first (see docs/macos.md)." >&2
    exit 1
}
if [ -z "${WINE:-}" ]; then
    for candidate in "$root/target/wine-cx/bin/wine" "$HOME/Library/Caches/macbox-gdk/target/wine-cx/bin/wine"; do
        [ -x "$candidate" ] && { WINE=$candidate; break; }
    done
fi
WINE=${WINE:-$(command -v wine || true)}
[ -x "$WINE" ] || { echo "Set WINE to a Wine executable." >&2; exit 1; }
resources="$(dirname "$WINE")/../lib/external/D3DMetal.framework/Versions/A/Resources"
MACBOX_MSC_LIB=${MACBOX_MSC_LIB:-$resources/libmetalirconverter.dylib}
[ -f "$MACBOX_MSC_LIB" ] || { echo "Set MACBOX_MSC_LIB to the toolkit converter." >&2; exit 1; }
if [ -z "${MACBOX_HELPER_DXC:-}" ]; then
    DXC_LIB=${DXC_LIB:-$resources/libdxcompiler.dylib}
    [ -f "$DXC_LIB" ] || { echo "Set DXC_LIB to the toolkit shader compiler." >&2; exit 1; }
    MACBOX_HELPER_DXC="$root/target/dxc-d3dmetal"
    sh tools/macos/dxc-d3dmetal.sh "$MACBOX_HELPER_DXC"
    export DXC_LIB
fi
MACBOX_GPU=metal
MACBOX_METAL_DLL="Z:$(printf '%s' "$stub" | tr / '\\\\')"
WINEDLLPATH="$bridge${WINEDLLPATH:+:$WINEDLLPATH}"
export WINE MACBOX_GPU MACBOX_MSC_LIB MACBOX_METAL_DLL MACBOX_HELPER_DXC WINEDLLPATH

log=$(mktemp)
trap 'rm -f "$log"' EXIT
if ! tools/macos/test-wine.sh -p gdk-gpu --lib metal:: -- --test-threads=1 --nocapture >"$log" 2>&1; then
    cat "$log"
    exit 1
fi
cat "$log"
if grep -q 'SKIPPED' "$log" || ! grep -q '^test result: ok\. 68 passed; 0 failed; 0 ignored;' "$log"; then
    echo "The complete set of 68 Metal tests must run without skips." >&2
    exit 1
fi
