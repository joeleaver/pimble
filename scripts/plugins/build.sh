#!/bin/bash
# Build Pimble plugins as they ship: cargo's release build for wasm32-wasip1,
# then binaryen's wasm-opt (the pinned one, scripts/plugins/wasm-opt.sh) over
# each module, written to plugins/target/wasm32-wasip1/optimized/<crate>.wasm.
#
#   scripts/plugins/build.sh                       # every plugin in plugins/
#   scripts/plugins/build.sh kanban-viewer todo-viewer
#
# install.sh installs from there, the Release workflow signs and ships from
# there, and the plugin host's tests load from there. wasm-opt inlines and
# merges what cargo's build leaves as thousands of small functions and drops
# the names section (the host logs a trap's kind and the SDK's panic hook the
# panic's message and place, neither of which reads names): the kanban viewer
# went from 8,323 functions to about 4,000, and compiling it on one thread
# from 100 MB to 68 MB (docs/EFFICIENCY_STUDY.md, "Smaller plugins").
#
# It runs cargo directly; on this machine install.sh runs it under
# scripts/guarded.sh.
set -euo pipefail
here="$(cd "$(dirname "$0")/../.." && pwd)"
wasm_opt="$("$here/scripts/plugins/wasm-opt.sh")"

packages=()
for p in "$@"; do
  packages+=(-p "$p")
done
# (The +-expansion: an empty array is "unbound" under set -u before bash 4.4.)
(cd "$here/plugins" && cargo build --locked --release --target wasm32-wasip1 ${packages[@]+"${packages[@]}"})

built="$here/plugins/target/wasm32-wasip1/release"
out="$here/plugins/target/wasm32-wasip1/optimized"
mkdir -p "$out"
if [ $# -eq 0 ]; then
  # Every workspace member with a cdylib: the modules cargo just put here.
  # Read whole first, so a failure stops the script (set -e does not see
  # one inside a process substitution).
  listed="$(cd "$here/plugins" && cargo metadata --locked --no-deps --format-version 1 \
    | python3 -c 'import json,sys; [print(t["name"].replace("-", "_")) for p in json.load(sys.stdin)["packages"] for t in p["targets"] if "cdylib" in t["kind"]]')"
  names=()
  while IFS= read -r name; do
    [ -n "$name" ] && names+=("$name")
  done <<< "$listed"
  if [ ${#names[@]} -eq 0 ]; then
    echo "build.sh: no cdylib in plugins/" >&2
    exit 1
  fi
else
  names=()
  for p in "$@"; do
    names+=("${p//-/_}")
  done
fi

for name in "${names[@]}"; do
  # -Oz: size first, which here is also the fewest functions; the module's
  # features are read from its target_features section.
  "$wasm_opt" -Oz "$built/$name.wasm" -o "$out/$name.wasm.partial"
  mv "$out/$name.wasm.partial" "$out/$name.wasm"
  echo "built $name.wasm: $(wc -c < "$built/$name.wasm") bytes -> $(wc -c < "$out/$name.wasm") bytes"
done
