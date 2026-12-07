#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 L3Digital LLC
# SPDX-License-Identifier: GPL-3.0-only
"""Unit tests for rule 5a of check-boundaries.py, run on source text.

Usage: python3 .github/scripts/test_check_boundaries.py

The cases call `scan_source` directly, so they need no `cargo metadata`, no
git checkout and no workspace; the CI `boundaries` job runs this file before
the real check. They pin every 5a form (`cfg(`, `cfg!(`, `cfg_attr(` and the
`cfg_select!` arm heads), so removing any one branch of the rule fails here
even while the real workspace, which uses none of them outside
fuzzy-dedupe-platform, still reports clean.

Requirements: Python 3.11 or newer with only the standard library, for the
same reason as the script under test (it imports `tomllib`).

The script's hyphenated file name is not importable by module name, so it is
loaded by path; this file must stay beside it.
"""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path
from types import ModuleType

# Must precede _load_checker(): the test runs inside the checkout, in CI and
# locally, and must not leave an untracked __pycache__ beside the script.
sys.dont_write_bytecode = True


def _load_checker() -> ModuleType:
    path = Path(__file__).resolve().with_name("check-boundaries.py")
    spec = importlib.util.spec_from_file_location("check_boundaries", path)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    # Registered before execution: `@dataclass` resolves the checker's
    # postponed annotations through `sys.modules[cls.__module__]`, and on
    # Python 3.14 (the CI runner's) a module absent from it fails to load.
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


checker = _load_checker()


def scan_5a(src: str) -> list[tuple[int, str]]:
    """Return only the 5a findings, so other sub-rules cannot mask a change."""
    return [f for f in checker.scan_source(src) if f[1].startswith("(5a)")]


class CfgSelectTest(unittest.TestCase):
    def test_platform_arms_reported_on_their_lines(self) -> None:
        src = (
            "fn f() {\n"
            "    cfg_select! {\n"
            "        unix => { a(); }\n"
            '        target_os = "windows" => { b(); }\n'
            "        _ => { c(); }\n"
            "    }\n"
            "}\n"
        )
        self.assertEqual(
            scan_5a(src),
            [
                (3, "(5a) cfg_select arm predicate names unix"),
                (4, "(5a) cfg_select arm predicate names target_os"),
            ],
        )

    def test_expression_position_arm(self) -> None:
        src = "let x = cfg_select! {\n    unix => 1,\n    _ => 2,\n};\n"
        self.assertEqual(
            scan_5a(src), [(2, "(5a) cfg_select arm predicate names unix")]
        )

    def test_path_qualified_and_other_delimiters(self) -> None:
        self.assertEqual(
            scan_5a("core::cfg_select! { windows => { a(); } _ => {} }\n"),
            [(1, "(5a) cfg_select arm predicate names windows")],
        )
        self.assertEqual(
            scan_5a('cfg_select!(target_family = "unix" => { a() } _ => {});\n'),
            [(1, "(5a) cfg_select arm predicate names target_family")],
        )

    def test_wildcard_arm_alone_is_clean(self) -> None:
        self.assertEqual(scan_5a("cfg_select! {\n    _ => { a(); }\n}\n"), [])

    def test_non_platform_predicates_are_clean(self) -> None:
        # 5a reports only OS_CFG_NAMES; feature, test and debug_assertions
        # are portable conditions every crate may use.
        src = (
            "cfg_select! {\n"
            '    feature = "x" => { a(); }\n'
            "    test => { b(); }\n"
            "    debug_assertions => { c(); }\n"
            "    _ => { d(); }\n"
            "}\n"
        )
        self.assertEqual(scan_5a(src), [])

    def test_arm_bodies_never_become_predicates(self) -> None:
        # The body holds a `match` with its own `=>` arms and nested braces,
        # and names `unix` and `windows` as ordinary identifiers. A split
        # that lost track of the body would read them as arm heads.
        src = (
            "cfg_select! {\n"
            '    feature = "x" => {\n'
            "        match v { Some(unix) => { windows() } None => {} }\n"
            "    }\n"
            "    _ => { let windows = 1; }\n"
            "}\n"
        )
        self.assertEqual(scan_5a(src), [])

    def test_strings_and_comments_are_not_scanned(self) -> None:
        # By design: the lexer drops comments and collapses every literal to
        # an opaque token before any rule runs (see `tokenize`), so text that
        # merely mentions cfg_select is never a finding.
        src = (
            'const S: &str = "cfg_select! { unix => {} }";\n'
            "// cfg_select! { unix => {} }\n"
            "/* cfg_select! { windows => {} } */\n"
            "fn a() {}\n"
        )
        self.assertEqual(scan_5a(src), [])


class OlderCfgFormsTest(unittest.TestCase):
    def test_cfg_attribute(self) -> None:
        self.assertEqual(
            scan_5a("#[cfg(unix)]\nfn a() {}\n"),
            [(1, "(5a) cfg predicate names unix")],
        )

    def test_cfg_macro(self) -> None:
        self.assertEqual(
            scan_5a("fn a() {\n    if cfg!(windows) {}\n}\n"),
            [(2, "(5a) cfg predicate names windows")],
        )

    def test_cfg_attr_checks_only_its_predicate(self) -> None:
        # Only the text before cfg_attr's first top-level comma is the
        # predicate; `windows` in the attribute list must not count.
        self.assertEqual(
            scan_5a('#[cfg_attr(target_os = "linux", allow(dead_code))]\nfn a() {}\n'),
            [(1, "(5a) cfg_attr predicate names target_os")],
        )
        self.assertEqual(scan_5a("#[cfg_attr(test, allow(windows))]\nfn a() {}\n"), [])


if __name__ == "__main__":
    unittest.main()
