#!/bin/sh
# Builds a release's Mac parts on this Mac, for when GitHub has no Mac free: the
# agents for every platform and the app's DMG, signed and notarized. They go to
# GitHub as a draft release, mac-parts-v<version>, where the release workflow
# finds them: it then builds only Linux and Windows.
#
#   scripts/release.sh 0.2.0 --mac       # tags, runs this, then pushes the tag
#   scripts/release-mac.sh 0.2.0         # just this, for a tag made here
#   scripts/release-mac.sh 0.2.0 --try   # builds and checks, sends nothing to GitHub
#
# It builds the tag's commit in a checkout of its own (target/release-mac), so
# what's uncommitted here isn't in it, and dist/ here is left alone. It stays,
# to make the next one quicker: `git worktree remove --force target/release-mac`
# frees its space.
#
# Needs what RELEASING.md says under "Building the Mac parts here".
set -eu

cd "$(dirname "$0")/.."
usage="usage: scripts/release-mac.sh <version> [--try]"
version=${1:?$usage}
version=${version#v}
try=
case "${2:-}" in
    --try) try=1 ;;
    "") ;;
    *) echo "$usage" >&2; exit 2 ;;
esac

fail() { echo "error: $*" >&2; exit 1; }
[ "$(uname -s)" = Darwin ] || fail "the Mac parts need a Mac"
for tool in cargo zig cargo-zigbuild gh xcrun; do
    command -v "$tool" >/dev/null || fail "$tool isn't installed"
done
tag=v$version
commit=$(git rev-parse -q --verify "refs/tags/$tag^{commit}") || fail "$tag isn't tagged here: run scripts/release.sh $version first"
xcrun notarytool history --keychain-profile "${MUXEN_NOTARY_PROFILE:-muxen}" >/dev/null 2>&1 \
    || fail "can't reach Apple's notary service with the \"${MUXEN_NOTARY_PROFILE:-muxen}\" profile (RELEASING.md, Signing and notarization, step 3)"

# Awake until it's done, and behind whatever else this Mac is doing.
if [ -z "${MUXEN_RELEASE_MAC_AWAKE:-}" ]; then
    MUXEN_RELEASE_MAC_AWAKE=1 exec caffeinate -i nice -n 10 "$0" "$@"
fi

src=target/release-mac
git worktree prune
if [ -e "$src/.git" ]; then
    git -C "$src" checkout --quiet --force --detach "$commit"
    git -C "$src" clean -fdxq -e /target
else
    git worktree add --quiet --detach "$src" "$commit"
fi
cd "$src"
[ "$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)" = "$version" ] || fail "$tag's Cargo.toml says another version"

# As on GitHub: its SDK, and none of this shell's own build settings.
unset RUSTFLAGS CARGO_TARGET_DIR CARGO_BUILD_TARGET MACOSX_DEPLOYMENT_TARGET SDKROOT 2>/dev/null || true
export MUXEN_SDK_VERSION=15.5
echo "▸ building $tag ($(git rev-parse --short HEAD)) in $src"
MUXEN_RELEASE=1 scripts/build-agents.sh
scripts/bundle-macos.sh --release --skip-agents
scripts/notarize-macos.sh

# What GitHub gets is looked over first.
app=dist/Muxin.app
dmg=dist/Muxin-$version-macos.dmg
for f in darwin-aarch64 darwin-x86_64 darwin-aarch64.app.tar darwin-x86_64.app.tar linux-aarch64 linux-x86_64 windows-aarch64.exe windows-x86_64.exe; do
    [ -s "dist/agents/muxen-agent-$f" ] || fail "no agent for $f"
done
codesign --verify --strict "$app"
xcrun stapler validate -q "$app"
xcrun stapler validate -q "$dmg"
spctl --assess --type execute "$app"
[ "$(lipo -archs "$app/Contents/MacOS/muxin" | tr ' ' '\n' | sort | tr '\n' ' ')" = "arm64 x86_64 " ] || fail "the app isn't for both kinds of Mac"
"$app/Contents/MacOS/muxin" --version | grep -qF "$version" || fail "the app says another version"

parts=dist/mac-parts.tar
git rev-parse HEAD > dist/COMMIT
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C dist -cf "$parts" COMMIT agents "$(basename "$dmg")"
echo "▸ built and checked: $(du -h "$parts" | cut -f1)"
if [ -n "$try" ]; then
    echo "Nothing sent. They're in $src/dist."
    exit 0
fi

draft=mac-parts-$tag
if gh release view "$draft" >/dev/null 2>&1; then
    gh release upload "$draft" "$parts" --clobber
else
    gh release create "$draft" "$parts" --draft --title "Mac parts of $version (don't publish)" \
        --notes "Built by scripts/release-mac.sh. The release workflow takes them, then deletes this draft."
fi
echo "▸ on GitHub as the draft $draft. Next: git push origin HEAD $tag"
