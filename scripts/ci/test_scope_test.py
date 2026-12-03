#!/usr/bin/env python3
"""Tests for test_scope.scope: run with `python3 scripts/ci/test_scope_test.py`."""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from test_scope import TEST_USES, scope, with_test_uses  # noqa: E402

DIRS = {
    "core": "crates/core/",
    "crdt": "crates/crdt/",
    "server": "crates/server/",
    "app": "crates/app/",
    "macros": "crates/server/macros/",
}
DEPS = {
    "core": set(),
    "crdt": {"core"},
    "server": {"crdt", "macros"},
    "app": {"server"},
    "macros": set(),
}


class ScopeTest(unittest.TestCase):
    def test_docs_and_web_run_no_rust_tests(self):
        self.assertEqual(scope(["docs/X.md", "web/src/lib.rs", "README.md", "site/a.html"], DIRS, DEPS), set())

    def test_a_crate_runs_itself_and_its_dependents(self):
        self.assertEqual(scope(["crates/crdt/src/tree.rs"], DIRS, DEPS), {"crdt", "server", "app"})

    def test_a_leaf_runs_only_itself(self):
        self.assertEqual(scope(["crates/app/src/x.rs"], DIRS, DEPS), {"app"})

    def test_a_nested_crate_belongs_to_the_innermost_directory(self):
        self.assertEqual(scope(["crates/server/macros/src/lib.rs"], DIRS, DEPS), {"macros", "server", "app"})

    def test_a_markdown_file_inside_a_crate_runs_nothing(self):
        self.assertEqual(scope(["crates/core/README.md"], DIRS, DEPS), set())

    def test_files_outside_every_crate_run_the_workspace(self):
        for f in ["Cargo.lock", "Cargo.toml", "assets/fonts/x.ttf", "plugins/a/guide.json",
                  ".github/workflows/ci.yml", "scripts/ci/test_scope.py"]:
            self.assertIsNone(scope(["crates/app/src/x.rs", f], DIRS, DEPS), f)

    def test_edges_only_tests_see_count(self):
        # The real table, on the real names: a change to pimble-cloud tests
        # pimble-server, whose sharing tests run pimble-cloud.
        dirs = {"pimble-cloud": "crates/pimble-cloud/", "pimble-server": "crates/pimble-server/",
                "pimble-cli": "crates/pimble-cli/"}
        deps = {"pimble-cloud": {"pimble-server"}, "pimble-server": set(), "pimble-cli": {"pimble-server"}}
        deps = with_test_uses(deps, TEST_USES)
        self.assertEqual(scope(["crates/pimble-cloud/schema.rhype"], dirs, deps),
                         {"pimble-cloud", "pimble-server", "pimble-cli"})

    def test_a_test_use_naming_no_crate_stops_the_run(self):
        with self.assertRaises(SystemExit):
            with_test_uses({"a": set()}, {"a": {"gone"}})


if __name__ == "__main__":
    unittest.main()
