#!/usr/bin/env python3
"""Which tests a pull request into `develop` runs (the per-PR tier).

Prints the `cargo test` package arguments for the files a change touches:
`--workspace` when it may touch anything, `-p <crate> ...` for the crates it
changes and every workspace crate that depends on them, or nothing when no
Rust test can see the change. The full suite still runs on every push to
`develop` (the per-landing tier, CLAUDE.md "CI"); this only keeps a pull
request's own run short.

    scripts/ci/test_scope.py <base> [<head>]

Conservative by rule: a file it cannot place runs the whole workspace.
"""

import json
import subprocess
import sys

# Paths no Rust test reads. `web/` has its own job (check and wasm tests).
NO_RUST_TESTS = ("docs/", "site/", "web/", "diagnostics/", "tools/")

# Tests that use another crate without a Cargo dependency on it, so cargo
# metadata cannot see the edge: crate -> the crates its tests use. Add a line
# whenever a test reads another crate's files or runs its binary.
#
# pimble-server's sharing tests (tests/share.rs, tests/vault_link.rs) run the
# pimble-cloud binary and read its schema.rhype.
TEST_USES = {"pimble-server": {"pimble-cloud"}}

# pimble-server's tests/test_isolation.rs scans the sources of every crate, so
# any change under crates/ runs it (the workflow's own step, not this scope).


def changed_files(base, head):
    out = subprocess.run(
        ["git", "diff", "--name-only", f"{base}...{head}"],
        check=True, capture_output=True, text=True,
    ).stdout
    return [line for line in out.splitlines() if line]


def workspace():
    """Each workspace crate's directory (relative to the root) and the
    workspace crates it depends on, dev and build dependencies included."""
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        check=True, capture_output=True, text=True,
    ).stdout)
    root = meta["workspace_root"].rstrip("/") + "/"
    names = {p["name"] for p in meta["packages"]}
    dirs, deps = {}, {}
    for p in meta["packages"]:
        manifest_dir = p["manifest_path"].rsplit("/", 1)[0]
        dirs[p["name"]] = manifest_dir[len(root):] + "/"
        deps[p["name"]] = {d["name"] for d in p["dependencies"] if d["name"] in names}
    return dirs, with_test_uses(deps, TEST_USES)


def with_test_uses(deps, uses):
    """`deps` with the edges only tests see added; every name must be a crate."""
    for name, used in uses.items():
        unknown = ({name} | used) - deps.keys()
        if unknown:
            raise SystemExit(f"test_scope.py: TEST_USES names no crate called {sorted(unknown)}")
        deps[name] = deps[name] | used
    return deps


def scope(files, dirs, deps):
    """None for the whole workspace, else the set of crates to test."""
    touched = set()
    for f in files:
        # No crate includes a Markdown file (no `include_str!` of a README for
        # its docs); one that starts to must come out of this rule.
        if f.endswith(".md") or f.startswith(NO_RUST_TESTS):
            continue
        owner = max((n for n, d in dirs.items() if f.startswith(d)),
                    key=lambda n: len(dirs[n]), default=None)
        if owner is None:
            return None  # Cargo.lock, assets, scripts, plugins, CI: anything.
        touched.add(owner)
    # Every crate that depends on a touched one, transitively.
    out = set(touched)
    grew = True
    while grew:
        grew = False
        for name, ds in deps.items():
            if name not in out and ds & out:
                out.add(name)
                grew = True
    return out


def main(argv):
    if len(argv) not in (2, 3):
        print(__doc__, file=sys.stderr)
        return 2
    base, head = argv[1], argv[2] if len(argv) == 3 else "HEAD"
    dirs, deps = workspace()
    crates = scope(changed_files(base, head), dirs, deps)
    if crates is None:
        print("--workspace")
    else:
        print(" ".join(f"-p {c}" for c in sorted(crates)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
