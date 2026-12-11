#!/bin/bash
# Print the path of the wasm-opt every plugin build optimizes with: binaryen's
# own release, one pinned version, downloaded once into the user's cache and
# checked against the checksum written here. Pinned so that a plugin built on
# this computer and the one the Release workflow ships are the same module
# (docs/EFFICIENCY_STUDY.md, "Smaller plugins").
#
#   scripts/plugins/wasm-opt.sh            # the path, downloading it if needed
#
# To move to a newer binaryen, change VERSION and the checksums below to the
# release's own (each asset has a .sha256 beside it on
# https://github.com/WebAssembly/binaryen/releases).
set -euo pipefail

VERSION=version_133

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) platform=x86_64-linux; sum=2dc9c7813f5375db93d96ead4b78222fcc3e2677bbb832297af4797782a37489 ;;
  Linux-aarch64) platform=aarch64-linux; sum=89c07ea56faf38d0fbecf36ca8ec0721756716185f265b568e133d427f299bf8 ;;
  Darwin-arm64) platform=arm64-macos; sum=ad66da82ac13f163e424b1643f16c6dfcccc98b5966296b43e52d3cab04f84a8 ;;
  Darwin-x86_64) platform=x86_64-macos; sum=13a9b90be775c6389ce3d1f879cb8627bea56708ba8c122983941d53a8199b95 ;;
  *)
    echo "wasm-opt.sh: no binaryen $VERSION for $(uname -s) $(uname -m)" >&2
    exit 1
    ;;
esac

if [ "$(uname -s)" = "Darwin" ]; then
  cache="${XDG_CACHE_HOME:-$HOME/Library/Caches}"
else
  cache="${XDG_CACHE_HOME:-$HOME/.cache}"
fi
home="$cache/pimble/binaryen-$VERSION-$platform"
bin="$home/binaryen-$VERSION/bin/wasm-opt"

if [ ! -x "$bin" ]; then
  archive="binaryen-$VERSION-$platform.tar.gz"
  url="https://github.com/WebAssembly/binaryen/releases/download/$VERSION/$archive"
  mkdir -p "$home"
  tmp="$(mktemp -d "$home/download.XXXXXX")"
  trap 'rm -rf -- "$tmp"' EXIT
  echo "wasm-opt.sh: downloading binaryen $VERSION ($platform)" >&2
  curl -fsSL --retry 3 -o "$tmp/$archive" "$url"
  if command -v sha256sum >/dev/null; then
    got="$(sha256sum "$tmp/$archive" | cut -d' ' -f1)"
  else
    got="$(shasum -a 256 "$tmp/$archive" | cut -d' ' -f1)"
  fi
  if [ "$got" != "$sum" ]; then
    echo "wasm-opt.sh: $archive has checksum $got, not $sum; not used" >&2
    exit 1
  fi
  tar -xzf "$tmp/$archive" -C "$tmp"
  # Moved into place whole, so a second build never sees half of it. A run
  # that started beside this one may have put its copy there first: that one
  # stays (it may be running). Only a copy without a working wasm-opt (an
  # interrupted older layout) is replaced.
  if [ ! -x "$bin" ]; then
    rm -rf -- "$home/binaryen-$VERSION"
    mv "$tmp/binaryen-$VERSION" "$home/binaryen-$VERSION"
  fi
fi
echo "$bin"
