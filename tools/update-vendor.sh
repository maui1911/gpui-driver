#!/usr/bin/env bash
# Regenerates vendor/ from the gpui crates published on crates.io and re-applies the
# driver patch (vendor/patches/render-to-image.patch). This is the supported way to
# bump gpui; see AGENTS.md.
#
# Usage:  tools/update-vendor.sh <version>        e.g. tools/update-vendor.sh 0.3.0
# (On Windows, run from Git Bash. It ships with Git for Windows.)
#
# What it does:
#   1. downloads the .crate files and checks them against the crates.io index checksum
#   2. extracts them without what a [patch] does not need: examples, tests, benches,
#      lockfile, original manifest
#   3. applies the patch, before anything in the repo is touched
#   4. replaces the vendored crates (`git rm`, so uncommitted edits there make it stop)
#   5. points the workspace gpui/gpui_platform dependencies at <version>
#
# If step 3 fails, upstream changed the gated lines. The patch only removes the
# `test-support` gates around `render_to_image`, so re-derive it against the unpatched
# sources in the directory the script prints, regenerate the patch file with
# `git diff --no-index`, and re-run. If upstream dropped the gates, delete the patch,
# vendor/ and the [patch.crates-io] sections instead.

set -euo pipefail

version="${1:-}"
if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "usage: tools/update-vendor.sh <gpui version, e.g. 0.3.0>" >&2
    exit 2
fi

crates=(gpui gpui_platform_windows gpui_renderer_d3d11)
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
patch_file="$repo_root/vendor/patches/render-to-image.patch"

# Left in place afterwards, for comparing against upstream.
tmp="$(mktemp -d)"
echo "Working directory: $tmp"

# Sparse index path: first two characters, next two, full name.
index_checksum() {
    curl -fsSL "https://index.crates.io/${1:0:2}/${1:2:2}/$1" \
        | grep -F "\"vers\":\"$version\"" \
        | sed -E 's/.*"cksum":"([0-9a-f]{64})".*/\1/'
}

for crate in "${crates[@]}"; do
    echo "Fetching $crate $version"
    checksum="$(index_checksum "$crate")" \
        || { echo "error: $crate $version is not on crates.io" >&2; exit 1; }
    curl -fsSL "https://static.crates.io/crates/$crate/$crate-$version.crate" \
        -o "$tmp/$crate.crate"
    echo "$checksum  $tmp/$crate.crate" | sha256sum -c --quiet -

    top="$crate-$version"
    mkdir -p "$tmp/src/$crate"
    tar xzf "$tmp/$crate.crate" -C "$tmp/src/$crate" --strip-components=1 \
        --exclude="$top/examples" --exclude="$top/tests" --exclude="$top/benches" \
        --exclude="$top/Cargo.lock" --exclude="$top/Cargo.toml.orig"
    # Drop the [[example]], [[test]] and [[bench]] tables of the files left out above.
    manifest="$tmp/src/$crate/Cargo.toml"
    awk '/^\[/ { skip = ($0 ~ /^\[\[(example|test|bench)\]\]/) } !skip' "$manifest" \
        > "$tmp/Cargo.toml"
    mv "$tmp/Cargo.toml" "$manifest"
done

if ! (cd "$tmp/src" && git -c core.autocrlf=false apply "$patch_file"); then
    echo "error: the patch no longer applies (see the header of this script)." >&2
    echo "Unpatched sources: $tmp/src" >&2
    exit 1
fi

for crate in "${crates[@]}"; do
    git -C "$repo_root" rm -rq --ignore-unmatch "vendor/$crate"
    cp -r "$tmp/src/$crate" "$repo_root/vendor/"
done

sed -i -E "s/^(gpui|gpui_platform) = \"[^\"]+\"/\1 = \"$version\"/" "$repo_root/Cargo.toml"

echo
echo "Done. Now verify:"
echo "  cargo tree -p demo-app -i gpui    # must show the vendor/ path"
echo "  cargo test --workspace"
echo "and run the demo-app screenshot smoke test (method should be 'renderer')."
