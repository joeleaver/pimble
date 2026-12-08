#!/usr/bin/env bash
# The three cargo workspaces (the root, web/ and plugins/) each have their own
# lock, and all three must build against the same rinch: the plugins compile
# pimble-crdt, which calls rinch's editor crates. Moving the pin in the root
# and web/ but not plugins/ (PR #21, 2026-12-08) passed CI and failed the
# v0.36.0 release's plugin build. This fails when the locks name different
# rinch revisions.
set -euo pipefail
cd "$(dirname "$0")/../.."

pins() {
  local found
  found=$(grep -o 'git+https://github.com/joeleaver/rinch.git[^"]*' "$1" | sed 's/.*#//' | sort -u || true)
  if [ -z "$found" ]; then
    echo "$1 names no rinch revision." >&2
    exit 1
  fi
  printf '%s\n' "$found"
}

expected=$(pins Cargo.lock)
if [ "$(printf '%s\n' "$expected" | wc -l)" -ne 1 ]; then
  echo "Cargo.lock names more than one rinch revision:" >&2
  printf '  %s\n' $expected >&2
  exit 1
fi

status=0
for lock in web/Cargo.lock plugins/Cargo.lock; do
  found=$(pins "$lock")
  if [ "$found" != "$expected" ]; then
    echo "$lock pins rinch at $(echo $found), Cargo.lock at $expected." >&2
    echo "  Move it: (cd $(dirname "$lock") && cargo update -p rinch --precise $expected)" >&2
    status=1
  fi
done
[ $status -eq 0 ] && echo "rinch pinned at $expected in all three locks."
exit $status
