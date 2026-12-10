#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Zero-GPL / permissive-only Cargo dependency license gate for mgo.

Zero external dependencies (Python 3 standard library only).

Runs `cargo metadata --format-version 1 --locked` and evaluates the SPDX
license expression of every workspace and transitive package in `Cargo.lock`
using a strict recursive-descent parser:
  - Understands SPDX `OR` (and legacy `/` Cargo shorthand), `AND`, `WITH`, and
    parentheses with standard precedence (`WITH` > `AND` > `OR`).
  - Passes a package iff its license expression has at least one completely
    permissive disjunctive branch (for example,
    `MIT OR Apache-2.0 OR LGPL-2.1-or-later` passes via MIT / Apache-2.0).
  - Fails closed on any copyleft-only or required-copyleft crate
    (GPL, AGPL, LGPL, MPL, SSPL, CPAL, etc.), unknown license identifier,
    missing license metadata, or malformed SPDX expression.

Usage:
  python3 scripts/check-licenses.py --self-test
  python3 scripts/check-licenses.py
  python3 scripts/check-licenses.py --json
"""

from __future__ import annotations

import argparse
import collections
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

# Strict allowlist of permissive SPDX license identifiers permitted in mgo.
# Copyleft licenses (GPL, AGPL, LGPL, MPL, SSPL, CPAL, EPL, CDDL, etc.) are
# intentionally excluded so any required copyleft term fails closed.
ALLOWED_LICENSES: frozenset[str] = frozenset(
    {
        "0BSD",
        "Apache-2.0",
        "BSD-1-Clause",
        "BSD-2-Clause",
        "BSD-3-Clause",
        "BSL-1.0",
        "BlueOak-1.0.0",
        "CC0-1.0",
        "ISC",
        "MIT",
        "MIT-0",
        "Unicode-3.0",
        "Unicode-DFS-2016",
        "Unlicense",
        "Zlib",
        "bzip2-1.0.6",
    }
)

# Strict allowlist of permissive SPDX `WITH` exceptions.
ALLOWED_EXCEPTIONS: frozenset[str] = frozenset(
    {
        "LLVM-exception",
        "Unicode-3.0",
    }
)

_TOKEN_RE = re.compile(r"\s*(?:([()/])|([A-Za-z0-9.+-]+))")


class SpdxParseError(ValueError):
    """Raised when an SPDX license expression cannot be parsed cleanly."""


def tokenize_spdx(expr: str) -> list[str]:
    """Tokenize an SPDX license expression into parens, operators, and identifiers."""
    tokens: list[str] = []
    pos = 0
    length = len(expr)
    while pos < length:
        if expr[pos].isspace():
            pos += 1
            continue
        match = _TOKEN_RE.match(expr, pos)
        if not match:
            raise SpdxParseError(
                f"unexpected character {expr[pos]!r} at offset {pos} in {expr!r}"
            )
        punct, word = match.groups()
        tokens.append(punct if punct is not None else word)
        pos = match.end()
    if not tokens:
        raise SpdxParseError("empty SPDX license expression")
    return tokens


class _SpdxParser:
    """Recursive-descent parser and permissive-branch evaluator for SPDX expressions.

    Grammar (SPDX 2.3 precedence: WITH > AND > OR):
      expr     := and_expr ( ('OR' | '/') and_expr )*
      and_expr := primary  ( 'AND' primary )*
      primary  := '(' expr ')' | atom
      atom     := LICENSE_ID ( 'WITH' EXCEPTION_ID )?
    """

    def __init__(self, tokens: list[str]) -> None:
        self._tokens = tokens
        self._pos = 0

    def _peek(self) -> str | None:
        if self._pos < len(self._tokens):
            return self._tokens[self._pos]
        return None

    def _consume(self) -> str:
        tok = self._tokens[self._pos]
        self._pos += 1
        return tok

    def parse(self) -> tuple[bool, set[str]]:
        """Return (has_permissive_branch, referenced_license_ids)."""
        ok, ids = self._parse_or()
        if self._peek() is not None:
            raise SpdxParseError(f"unexpected trailing token {self._peek()!r}")
        return ok, ids

    def _parse_or(self) -> tuple[bool, set[str]]:
        left_ok, ids = self._parse_and()
        while self._peek() in ("OR", "/"):
            self._consume()
            right_ok, right_ids = self._parse_and()
            left_ok = left_ok or right_ok
            ids |= right_ids
        return left_ok, ids

    def _parse_and(self) -> tuple[bool, set[str]]:
        left_ok, ids = self._parse_primary()
        while self._peek() == "AND":
            self._consume()
            right_ok, right_ids = self._parse_primary()
            left_ok = left_ok and right_ok
            ids |= right_ids
        return left_ok, ids

    def _parse_primary(self) -> tuple[bool, set[str]]:
        tok = self._peek()
        if tok is None:
            raise SpdxParseError("unexpected end of SPDX expression")
        if tok == "(":
            self._consume()
            ok, ids = self._parse_or()
            if self._peek() != ")":
                raise SpdxParseError("missing closing ')' in SPDX expression")
            self._consume()
            return ok, ids
        if tok in (")", "/", "AND", "OR", "WITH"):
            raise SpdxParseError(f"unexpected operator/delimiter {tok!r}")
        return self._parse_atom()

    def _parse_atom(self) -> tuple[bool, set[str]]:
        license_id = self._consume()
        if license_id in ("(", ")", "/", "AND", "OR", "WITH"):
            raise SpdxParseError(f"expected license identifier, got {license_id!r}")
        exception_id: str | None = None
        if self._peek() == "WITH":
            self._consume()
            exc = self._peek()
            if exc is None or exc in ("(", ")", "/", "AND", "OR", "WITH"):
                raise SpdxParseError("expected exception identifier after 'WITH'")
            exception_id = self._consume()

        base_ok = license_id in ALLOWED_LICENSES
        exc_ok = exception_id is None or exception_id in ALLOWED_EXCEPTIONS
        ids = {f"{license_id} WITH {exception_id}" if exception_id else license_id}
        return (base_ok and exc_ok), ids


def evaluate_license_expression(expr: str | None) -> tuple[bool, str]:
    """Evaluate whether an SPDX license expression satisfies the permissive policy.

    Returns `(allowed, reason)`. Always fails closed on missing, unknown,
    copyleft-required, or syntactically invalid expressions.
    """
    if expr is None or not isinstance(expr, str) or not expr.strip():
        return False, "missing or empty license metadata"
    try:
        tokens = tokenize_spdx(expr)
        ok, ids = _SpdxParser(tokens).parse()
    except SpdxParseError as exc:
        return False, f"invalid SPDX expression: {exc}"

    if ok:
        return True, "permissive disjunctive branch satisfied"

    disallowed = sorted(
        ident
        for ident in ids
        if (
            ident.split(" WITH ", 1)[0] not in ALLOWED_LICENSES
            or (
                " WITH " in ident
                and ident.split(" WITH ", 1)[1] not in ALLOWED_EXCEPTIONS
            )
        )
    )
    if disallowed:
        return (
            False,
            f"no permissive disjunctive branch (disallowed/unapproved terms: {', '.join(disallowed)})",
        )
    return False, "no permissive disjunctive branch"


def run_self_test() -> int:
    """Deterministically verify SPDX parsing and permissive-branch evaluation."""
    should_pass = [
        "MIT",
        "Apache-2.0",
        "BSD-2-Clause",
        "BSD-3-Clause",
        "ISC",
        "Zlib",
        "Unicode-3.0",
        "MIT OR Apache-2.0",
        "MIT/Apache-2.0",
        "Apache-2.0/MIT",
        "Unlicense/MIT",
        "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
        "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
        "(MIT OR Apache-2.0) AND Unicode-3.0",
        "MIT AND BSD-3-Clause",
        "0BSD OR MIT OR Apache-2.0",
        "Apache-2.0 OR BSL-1.0",
        "CC0-1.0",
        "(GPL-3.0-only AND MIT) OR Apache-2.0",
    ]

    should_fail: list[str | None] = [
        "GPL-3.0-only",
        "GPL-2.0-or-later",
        "AGPL-3.0-or-later",
        "LGPL-2.1-only",
        "LGPL-3.0-or-later",
        "MPL-2.0",
        "SSPL-1.0",
        "CPAL-1.0",
        "MIT AND GPL-3.0",
        "MIT AND GPL-2.0",
        "(MIT OR Apache-2.0) AND GPL-3.0-only",
        "(MIT OR GPL-3.0-only) AND LGPL-2.1-only",
        "GPL-2.0-only WITH Classpath-exception-2.0",
        "Apache-2.0 WITH Unknown-Exception",
        "Unknown-Custom-License",
        "",
        "   ",
        None,
        "MIT OR",
        "(MIT",
        "MIT AND",
        "()",
        "MIT or Apache-2.0",
        "MIT, Apache-2.0",
    ]

    failures: list[str] = []
    for expr in should_pass:
        ok, reason = evaluate_license_expression(expr)
        if not ok:
            failures.append(f"EXPECTED PASS, GOT FAIL for {expr!r}: {reason}")

    for expr in should_fail:
        ok, reason = evaluate_license_expression(expr)
        if ok:
            failures.append(f"EXPECTED FAIL, GOT PASS for {expr!r}: {reason}")

    total = len(should_pass) + len(should_fail)
    if failures:
        print(
            f"FAIL: license parser self-test ({len(failures)}/{total} failed)",
            file=sys.stderr,
        )
        for line in failures:
            print(f"  - {line}", file=sys.stderr)
        return 1

    print(
        f"PASS: license parser self-test ({total}/{total} cases verified: "
        f"{len(should_pass)} pass, {len(should_fail)} fail-closed)"
    )
    return 0


def audit_cargo_workspace(manifest_path: str | None) -> dict[str, Any]:
    """Run `cargo metadata --format-version 1 --locked` and audit every package."""
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked"]
    if manifest_path:
        cmd.extend(["--manifest-path", manifest_path])

    proc = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="strict",
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"`{' '.join(cmd)}` failed (exit {proc.returncode}): {proc.stderr.strip()}"
        )

    metadata = json.loads(proc.stdout)
    packages = metadata.get("packages", [])
    if not packages:
        raise RuntimeError("cargo metadata returned zero packages")

    expr_counts: collections.Counter[str] = collections.Counter()
    violations: list[dict[str, Any]] = []
    dual_with_copyleft_alt: list[dict[str, str]] = []

    for pkg in packages:
        name = pkg.get("name", "<unknown>")
        version = pkg.get("version", "<unknown>")
        lic = pkg.get("license")
        lic_file = pkg.get("license_file")
        ok, reason = evaluate_license_expression(lic)
        expr_label = lic if isinstance(lic, str) and lic.strip() else "<missing>"
        expr_counts[expr_label] += 1

        if not ok:
            violations.append(
                {
                    "name": name,
                    "version": version,
                    "license": lic,
                    "license_file": lic_file,
                    "reason": reason,
                }
            )
        elif isinstance(lic, str) and any(
            marker in lic.upper() for marker in ("GPL", "MPL", "SSPL", "CPAL")
        ):
            dual_with_copyleft_alt.append(
                {"name": name, "version": version, "license": lic}
            )

    return {
        "ok": len(violations) == 0,
        "total_packages": len(packages),
        "unique_expressions": len(expr_counts),
        "expression_counts": dict(expr_counts.most_common()),
        "dual_licensed_permissive_branch": sorted(
            dual_with_copyleft_alt, key=lambda x: (x["name"], x["version"])
        ),
        "violations": sorted(
            violations, key=lambda x: (x["name"], x["version"])
        ),
    }


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Zero-GPL / permissive-only Cargo dependency license gate for mgo."
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in deterministic SPDX parser/evaluator unit tests and exit.",
    )
    parser.add_argument(
        "--manifest-path",
        default=None,
        help="Optional path to Cargo.toml (defaults to repository root Cargo.toml).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON audit report.",
    )
    args = parser.parse_args()

    if args.self_test:
        return run_self_test()

    manifest_path = args.manifest_path
    if manifest_path is None:
        default_manifest = Path(__file__).resolve().parents[1] / "Cargo.toml"
        if default_manifest.is_file():
            manifest_path = str(default_manifest)

    try:
        report = audit_cargo_workspace(manifest_path)
    except Exception as exc:
        if args.json:
            print(json.dumps({"ok": False, "error": str(exc)}, indent=2))
        else:
            print(f"FAIL: license audit error: {exc}", file=sys.stderr)
        return 1

    if args.json:
        print(json.dumps(report, indent=2))
        return 0 if report["ok"] else 1

    if not report["ok"]:
        print(
            f"FAIL: {len(report['violations'])} package(s) violated the mgo "
            f"permissive-only license policy (audited {report['total_packages']} packages):",
            file=sys.stderr,
        )
        for v in report["violations"]:
            print(
                f"  - {v['name']} {v['version']}: license={v['license']!r} ({v['reason']})",
                file=sys.stderr,
            )
        return 1

    print(
        f"PASS: audited {report['total_packages']} locked Cargo packages across "
        f"{report['unique_expressions']} unique SPDX expressions -- 0 GPL/AGPL/copyleft-only crates."
    )
    for dual in report["dual_licensed_permissive_branch"]:
        print(
            f"  note: {dual['name']} {dual['version']} ({dual['license']}) "
            "satisfied via permissive OR branch"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
