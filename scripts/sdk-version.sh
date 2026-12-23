#!/bin/sh
# Marks a Mac binary as built with another SDK: macOS goes by that number for
# how windows look and what some calls do, so the app stays the same wherever
# it's built. Does nothing unless MUXEN_SDK_VERSION is set (15.5, say), which
# scripts/release-mac.sh does. Before signing: it breaks a signature.
#
#   MUXEN_SDK_VERSION=15.5 scripts/sdk-version.sh <binary>...
set -eu

[ -n "${MUXEN_SDK_VERSION:-}" ] || exit 0
for file in "$@"; do
    for arch in $(lipo -archs "$file"); do
        build=$(vtool -arch "$arch" -show-build "$file")
        # Older targets say it another way (LC_VERSION_MIN_MACOSX).
        min=$(printf '%s\n' "$build" | awk '$1 == "minos" || $1 == "version" { print $2; exit }')
        case "$build" in
            *LC_VERSION_MIN_MACOSX*) how=-set-version-min ;;
            *LC_BUILD_VERSION*) how=-set-build-version ;;
            *) echo "error: $file ($arch) doesn't say what it was built with" >&2; exit 1 ;;
        esac
        # (It warns that the signature is gone: signing comes next.)
        vtool -arch "$arch" "$how" macos "$min" "$MUXEN_SDK_VERSION" -replace -output "$file.sdk" "$file" 2>/dev/null
        mv "$file.sdk" "$file"
        now=$(vtool -arch "$arch" -show-build "$file" | awk '$1 == "sdk" { print $2; exit }')
        [ "$now" = "$MUXEN_SDK_VERSION" ] || { echo "error: $file ($arch) still says SDK $now" >&2; exit 1; }
    done
    chmod +x "$file"
done
