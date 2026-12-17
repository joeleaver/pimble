# CI: what runs when, landing and promotion

(moved from `CLAUDE.md` 2026-12-17; the tiers are summed up there.)


Work lands on `develop`; `master` is what ships (`~/.claude/rules/batched-ci.md`). GitHub's
default branch is `develop`, so pull requests and new worktrees start from it.
`.github/workflows/ci.yml` has four jobs, `cargo check` (the workspace with all targets,
the plugin index tool, the plugins workspace in wasm, the one rinch pin in all three locks,
the one-path check, the test-scope script's own tests), `cargo check (web, wasm)` (the
browser workspace, checked and tested in wasm), `cargo test`
(`--release`, against a built rhypedb-server and the pimble-cloud binary) and
`cargo test (windows)` (the tests of `pimble-host`, the disk layer, on Windows: the only
tests that run there).

| Tier | When | What runs | Time |
| --- | --- | --- | --- |
| Per PR | a pull request into `develop` | all four jobs; `cargo test` only for the crates the PR changes and every crate depending on them (`scripts/ci/test_scope.py`; a file outside every crate, such as `Cargo.lock`, `assets/` or a workflow, runs the whole workspace; docs, `site/` and `web/` run none) | minutes for most PRs |
| Per landing | every push to `develop`, and a pull request into `master` | all four jobs, `cargo test --workspace --release`, then the `landing` commit status, green only when all four passed; a newer push cancels a run still going | about 25-40 minutes |
| Per release | a `v*` tag on `master` | `release.yml`: the Linux and Windows packages and the signed plugin library, then the GitHub release | about 15 minutes |

- **Landing.** Branch from `develop`, open a pull request into it, have it reviewed
  (`~/.claude/rules/git-autonomy.md`), and merge it when the per-PR tier is green. The
  author's CI watch ends at that merge. Before merging, run locally what CI does not:
  `cargo check`, and the tests of what you changed (`rust-test-cadence.md`); never the
  whole suite.
- **Watching `develop` and promoting** belong to the master session. Promotion
  fast-forwards `master` to a `develop` commit whose landing run passed:
  `git push origin <sha>:master` (it fails unless it is a fast-forward, and branch
  protection refuses a commit without a passing `landing` commit status from GitHub
  Actions, which only a full run posts (a push to `develop`, a pull request into
  `master`, or a manual dispatch of CI): a pull request into `develop` reports `cargo test` for
  its scoped tests, so that name proves nothing about the whole suite). Promote
  whenever `develop` is green and has something worth shipping, and always before a
  release.
- **A red `develop` stops the line.** Find the merge that broke it, revert it at once
  through a pull request (`git revert -m 1 <merge>`), and send the failure to its author,
  who fixes it in a new pull request. No fixing forward while others merge on top.
- **An urgent fix for what is live** goes through `develop` and promotion too. If `develop`
  cannot be promoted in time, open the pull request against `master` (it runs the landing
  tier itself), merge it when green, then merge `master` back into `develop`.
- **A release** is a version bump landed and promoted like any change, then the tag and
  the deploy from `master` (`docs/DEPLOY.md`, "A desktop release with every version").
