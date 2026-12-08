#!/usr/bin/env python3
"""Skill-package and custom-script gate.

`skills/mgo-device-control/` and `examples/scripts/` are the surface a third
party reads to drive mgo. Nothing used to check that the names they tell an
agent to use still exist. This checker derives every expected value from the
shipped code and fails when a document names something the code does not have.

Sources (read, never modified):

* ``crates/mgo-mcp/src/phase1.rs`` — the opt-in ``mgo-mcp --phase1`` surface:
  ``phase1_tools()`` and ``command_for_tool()``.
* ``crates/mgo-mcp/src/lib.rs`` — the default legacy surface: ``tools()`` and
  ``request_for_tool()``.
* ``crates/mgo-mcp/src/main.rs`` — the ``--phase1`` mode selector.
* ``crates/mgo-cli/src/phase1.rs`` — ``USAGE`` command list, ``accepted_fields``
  flags and the global/metadata flags.
* ``crates/mgo-harness/src/phase1.rs`` — ``Phase1Command::from_name`` dispatch
  names, ``SURFACE_TOOLS``, ``PHONE_API_VERSION`` and the WP1 ``api_version``.
* ``crates/mgo-core/src/phase1/version.rs`` — ``ProtocolVersion::CURRENT``.

Every list is extracted from the code, not hardcoded. When the extraction
cannot be performed the checker exits 2 ("cannot verify") rather than passing.

Exit codes: 0 verified, 1 drift, 2 cannot verify (fail closed).
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

SKILL_ROOT = "skills/mgo-device-control"
SCRIPT_ROOT = "examples/scripts"

REQUIRED_FILES = (
    "skills/mgo-device-control/SKILL.md",
    "skills/mgo-device-control/README.md",
    "skills/mgo-device-control/examples/ai-action.md",
    "skills/mgo-device-control/examples/desktop-direction.md",
    "skills/mgo-device-control/examples/discover-and-observe.md",
    "skills/mgo-device-control/examples/human-takeover-and-fence.md",
    "skills/mgo-device-control/examples/recover.md",
    "examples/scripts/README.md",
    "examples/scripts/submit-ai-operation.md",
    "examples/scripts/submit-human-operation.md",
    "examples/scripts/unknown-outcome-reconciliation.md",
)

SOURCE_FILES = (
    "crates/mgo-mcp/src/phase1.rs",
    "crates/mgo-mcp/src/lib.rs",
    "crates/mgo-mcp/src/main.rs",
    "crates/mgo-cli/src/phase1.rs",
    "crates/mgo-harness/src/phase1.rs",
    "crates/mgo-harness/src/desktop.rs",
    "crates/mgo-mcp/src/desktop.rs",
    "crates/mgo-cli/src/desktop.rs",
    "crates/mgo-desktop-runtime/src/api/mod.rs",
    "crates/mgo-daemon/src/main.rs",
    "crates/mgo-core/src/phase1/version.rs",
)

NUMBER_WORDS = {
    "ten": 10,
    "eleven": 11,
    "twelve": 12,
    "thirteen": 13,
    "fourteen": 14,
    "fifteen": 15,
    "sixteen": 16,
}


class CannotVerify(Exception):
    """The checker could not read the expected values out of the code."""


def read_text(root: Path, relative: str) -> str:
    path = root / relative
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        raise CannotVerify(f"cannot read {relative}: {error}") from error


def mask_rust(text: str) -> str:
    """Blank string literals and comments, preserving offsets and newlines.

    Brace/bracket matching is done on the masked text so a ``{`` inside a JSON
    literal or a comment cannot move the function boundary.
    """
    out: list[str] = []
    index = 0
    in_string = False
    in_line_comment = False
    in_block_comment = False
    while index < len(text):
        char = text[index]
        if in_line_comment:
            if char == "\n":
                in_line_comment = False
                out.append("\n")
            else:
                out.append(" ")
            index += 1
            continue
        if in_block_comment:
            if text.startswith("*/", index):
                in_block_comment = False
                out.append("  ")
                index += 2
                continue
            out.append("\n" if char == "\n" else " ")
            index += 1
            continue
        if in_string:
            if char == "\\":
                out.append("  ")
                index += 2
                continue
            if char == '"':
                in_string = False
                out.append('"')
            else:
                out.append("\n" if char == "\n" else " ")
            index += 1
            continue
        if text.startswith("//", index):
            in_line_comment = True
            out.append("  ")
            index += 2
            continue
        if text.startswith("/*", index):
            in_block_comment = True
            out.append("  ")
            index += 2
            continue
        if char == '"':
            in_string = True
        out.append(char)
        index += 1
    return "".join(out)


def balanced_span(masked: str, start: int, label: str) -> tuple[int, int]:
    """Return the (inner_start, inner_end) of the bracket opened at ``start``."""
    pairs = {"{": "}", "[": "]"}
    opener = masked[start]
    if opener not in pairs:
        raise CannotVerify(f"{label}: expected '{{' or '[' at offset {start}")
    closer = pairs[opener]
    depth = 0
    for index in range(start, len(masked)):
        if masked[index] == opener:
            depth += 1
        elif masked[index] == closer:
            depth -= 1
            if depth == 0:
                return start + 1, index
    raise CannotVerify(f"{label}: unbalanced {opener!r} after offset {start}")


def body_of(text: str, masked: str, signature: str, label: str) -> str:
    """Return the brace body of the function whose signature is ``signature``."""
    start = masked.find(signature)
    if start < 0:
        raise CannotVerify(f"cannot locate {label} (looking for {signature!r})")
    brace = masked.find("{", start)
    if brace < 0:
        raise CannotVerify(f"cannot locate the body of {label}")
    inner_start, inner_end = balanced_span(masked, brace, label)
    return text[inner_start:inner_end]


def const_array(text: str, masked: str, name: str) -> str:
    start = masked.find(f"const {name}")
    if start < 0:
        raise CannotVerify(f"cannot locate constant {name}")
    equals = masked.find("=", start)
    if equals < 0:
        raise CannotVerify(f"cannot locate the value of {name}")
    bracket = masked.find("[", equals)
    if bracket < 0:
        raise CannotVerify(f"cannot locate the array of {name}")
    inner_start, inner_end = balanced_span(masked, bracket, name)
    return text[inner_start:inner_end]


def sorted_names(names: set[str]) -> str:
    return ", ".join(sorted(names))


def extract_phase1_mcp(root: Path) -> set[str]:
    source = read_text(root, "crates/mgo-mcp/src/phase1.rs")
    masked = mask_rust(source)
    tools = set(
        re.findall(
            r'tool\(\s*"(mgo_[a-z0-9_]+)"',
            body_of(source, masked, "fn phase1_tools(", "phase1_tools"),
        )
    )
    dispatched = set(
        re.findall(
            r'"(mgo_[a-z0-9_]+)"\s*=>',
            body_of(source, masked, "fn command_for_tool(", "command_for_tool"),
        )
    )
    harness = read_text(root, "crates/mgo-harness/src/phase1.rs")
    surface = set(
        re.findall(
            r'"(mgo_[a-z0-9_]+)"',
            const_array(harness, mask_rust(harness), "SURFACE_TOOLS"),
        )
    )
    if not tools:
        raise CannotVerify("phase1_tools() exists but no tool names could be read from it")
    if tools != dispatched:
        raise CannotVerify(
            "phase1_tools() and command_for_tool() disagree; only in tools(): "
            f"{sorted_names(tools - dispatched)}; only in dispatch: "
            f"{sorted_names(dispatched - tools)}"
        )
    if tools != surface:
        raise CannotVerify(
            "phase1_tools() and SURFACE_TOOLS disagree; only in tools(): "
            f"{sorted_names(tools - surface)}; only in SURFACE_TOOLS: "
            f"{sorted_names(surface - tools)}"
        )
    return tools


def extract_legacy_mcp(root: Path) -> set[str]:
    source = read_text(root, "crates/mgo-mcp/src/lib.rs")
    masked = mask_rust(source)
    tools = set(
        re.findall(
            r'tool\(\s*"(mgo_[a-z0-9_]+)"',
            body_of(source, masked, "fn tools(", "tools"),
        )
    )
    dispatched = set(
        re.findall(
            r'"(mgo_[a-z0-9_]+)"\s*=>',
            body_of(source, masked, "fn request_for_tool(", "request_for_tool"),
        )
    )
    if not tools:
        raise CannotVerify("tools() exists but no tool names could be read from it")
    if tools != dispatched:
        raise CannotVerify(
            "legacy tools() and request_for_tool() disagree; only in tools(): "
            f"{sorted_names(tools - dispatched)}; only in dispatch: "
            f"{sorted_names(dispatched - tools)}"
        )
    return tools


def extract_cli(root: Path) -> tuple[set[str], dict[str, set[str]], set[str]]:
    source = read_text(root, "crates/mgo-cli/src/phase1.rs")
    masked = mask_rust(source)

    # Dispatch names come from the shared parser in mgo-harness; the CLI's own
    # help text must agree with it, or one of the two command lists is stale.
    harness = read_text(root, "crates/mgo-harness/src/phase1.rs")
    harness_masked = mask_rust(harness)
    from_name = body_of(harness, harness_masked, "fn from_name(", "from_name")
    variant_to_name: dict[str, str] = {}
    for match in re.finditer(
        r'"([a-z][a-z0-9-]*)"\s*=>\s*Self::Phone\(\s*PhoneApiRoute::(\w+)\s*\)',
        from_name,
    ):
        variant_to_name[f"Phone:{match.group(2)}"] = match.group(1)
    for match in re.finditer(
        r'"([a-z][a-z0-9-]*)"\s*=>\s*Self::(\w+)\s*[,}]', from_name
    ):
        if match.group(2) == "Phone":
            continue
        variant_to_name[f"Command:{match.group(2)}"] = match.group(1)
    if not variant_to_name:
        raise CannotVerify("from_name() exists but no command names could be read")

    start = source.find('pub const USAGE: &str = "')
    if start < 0:
        raise CannotVerify("cannot locate the CLI USAGE text")
    start += len('pub const USAGE: &str = "')
    end = source.find('";', start)
    if end < 0:
        raise CannotVerify("cannot locate the end of the CLI USAGE text")
    usage = source[start:end]
    if "Commands:" not in usage or "Options:" not in usage:
        raise CannotVerify("CLI USAGE does not carry a Commands/Options section")
    commands_section = usage.split("Commands:", 1)[1].split("Options:", 1)[0]
    usage_commands = set(
        re.findall(r"^\s{2}([a-z][a-z0-9-]*)\s+", commands_section, re.MULTILINE)
    )
    dispatch_commands = set(variant_to_name.values())
    if usage_commands != dispatch_commands:
        raise CannotVerify(
            "CLI USAGE command list and from_name() dispatch disagree; only in "
            f"USAGE: {sorted_names(usage_commands - dispatch_commands)}; only in "
            f"dispatch: {sorted_names(dispatch_commands - usage_commands)}"
        )

    accepted_body = body_of(
        source, masked, "fn accepted_fields(", "accepted_fields"
    )
    masked_accepted = mask_rust(accepted_body)
    phone_marker = masked_accepted.find("Phase1Command::Phone(route)")
    if phone_marker < 0:
        raise CannotVerify("accepted_fields() has no Phone(route) arm")
    phone_brace = masked_accepted.find("{", phone_marker)
    if phone_brace < 0:
        raise CannotVerify("cannot locate the Phone(route) match body")
    phone_start, phone_end = balanced_span(
        masked_accepted, phone_brace, "accepted_fields Phone(route)"
    )
    phone_block = accepted_body[phone_start:phone_end]
    without_phone = accepted_body[:phone_brace] + accepted_body[phone_end + 1 :]

    fields_by_variant: dict[str, set[str]] = {}
    for match in re.finditer(
        r"phase1::PhoneApiRoute::(\w+)\s*=>\s*&\[(.*?)\]", phone_block, re.DOTALL
    ):
        fields_by_variant[f"Phone:{match.group(1)}"] = set(
            re.findall(r'"([a-z][a-z0-9_]*)"', match.group(2))
        )
    for match in re.finditer(
        r"Phase1Command::(\w+)\s*=>\s*&\[(.*?)\]", without_phone, re.DOTALL
    ):
        fields_by_variant[f"Command:{match.group(1)}"] = set(
            re.findall(r'"([a-z][a-z0-9_]*)"', match.group(2))
        )

    if set(fields_by_variant) != set(variant_to_name):
        raise CannotVerify(
            "accepted_fields() arms do not cover the from_name() commands; missing "
            f"arms: {sorted_names(set(variant_to_name) - set(fields_by_variant))}; "
            f"unknown arms: {sorted_names(set(fields_by_variant) - set(variant_to_name))}"
        )

    command_flags: dict[str, set[str]] = {}
    for variant, fields in fields_by_variant.items():
        command_flags[variant_to_name[variant]] = {
            "--" + field.replace("_", "-") for field in fields
        }

    global_flags = set(re.findall(r'"(--[a-z][a-z0-9-]*)"', source))
    if not global_flags:
        raise CannotVerify("no global CLI flags could be read from the parser")
    return usage_commands, command_flags, global_flags


def extract_versions(root: Path) -> tuple[str, str]:
    version_source = read_text(root, "crates/mgo-core/src/phase1/version.rs")
    match = re.search(
        r"CURRENT:\s*Self\s*=\s*Self::new\(\s*(\d+)\s*,\s*(\d+)\s*\)",
        version_source,
    )
    if not match:
        raise CannotVerify("cannot read ProtocolVersion::CURRENT")
    protocol = f"{match.group(1)}.{match.group(2)}"

    harness = read_text(root, "crates/mgo-harness/src/phase1.rs")
    phone_match = re.search(
        r'PHONE_API_VERSION:\s*&str\s*=\s*"([^"]+)"', harness
    )
    if not phone_match:
        raise CannotVerify("cannot read PHONE_API_VERSION")
    phone = phone_match.group(1)
    reported = body_of(
        harness,
        mask_rust(harness),
        "fn api_version(",
        "Phase1Command::api_version",
    )
    literals = set(re.findall(r'"([0-9]+\.[0-9]+)"', reported))
    if protocol not in literals:
        raise CannotVerify(
            f"Phase1Command::api_version reports {sorted_names(literals) or 'nothing'}, "
            f"not ProtocolVersion::CURRENT {protocol}"
        )
    return protocol, phone


def extract_desktop(
    root: Path,
) -> tuple[set[str], dict[str, set[str]], set[str], set[str], set[str], str]:
    """Derive the desktop-direction surface from the shipped code.

    Returns ``(tools, command_flags, commands, cli_global_flags,
    daemon_flags, api_version)``.
    """
    harness = read_text(root, "crates/mgo-harness/src/desktop.rs")
    harness_masked = mask_rust(harness)
    surface = set(
        re.findall(
            r'"(mgo_desktop_[a-z0-9_]+)"',
            const_array(harness, harness_masked, "SURFACE_DESKTOP_TOOLS"),
        )
    )
    if not surface:
        raise CannotVerify("SURFACE_DESKTOP_TOOLS has no desktop tool names")

    surface_body = body_of(
        harness, harness_masked, "pub const fn surface_name(", "surface_name"
    )
    by_variant_tool = dict(
        re.findall(
            r'Self::(\w+)\s*=>\s*"(mgo_desktop_[a-z0-9_]+)"', surface_body
        )
    )
    command_body = body_of(
        harness, harness_masked, "pub const fn command_name(", "command_name"
    )
    by_variant_command = dict(
        re.findall(r'Self::(\w+)\s*=>\s*"([a-z][a-z0-9-]*)"', command_body)
    )
    if set(by_variant_tool) != set(by_variant_command):
        raise CannotVerify(
            "DesktopApiRoute::surface_name() and command_name() cover different "
            f"variants: {sorted_names(set(by_variant_tool) ^ set(by_variant_command))}"
        )
    if set(by_variant_tool.values()) != surface:
        raise CannotVerify(
            "SURFACE_DESKTOP_TOOLS and surface_name() disagree; only in the "
            f"array: {sorted_names(surface - set(by_variant_tool.values()))}; "
            "only in surface_name(): "
            f"{sorted_names(set(by_variant_tool.values()) - surface)}"
        )

    mcp = read_text(root, "crates/mgo-mcp/src/desktop.rs")
    tools = set(
        re.findall(
            r'tool\(\s*"(mgo_desktop_[a-z0-9_]+)"',
            body_of(mcp, mask_rust(mcp), "pub fn desktop_tools(", "desktop_tools"),
        )
    )
    if tools != surface:
        raise CannotVerify(
            "desktop_tools() and SURFACE_DESKTOP_TOOLS disagree; only in "
            f"tools(): {sorted_names(tools - surface)}; only in SURFACE_TOOLS: "
            f"{sorted_names(surface - tools)}"
        )

    cli = read_text(root, "crates/mgo-cli/src/desktop.rs")
    cli_masked = mask_rust(cli)
    declared_commands = set(
        re.findall(
            r'"([a-z][a-z0-9-]*)"',
            const_array(cli, cli_masked, "DESKTOP_COMMANDS"),
        )
    )
    if declared_commands != set(by_variant_command.values()):
        raise CannotVerify(
            "DESKTOP_COMMANDS and DesktopApiRoute::command_name() disagree; only "
            f"in DESKTOP_COMMANDS: "
            f"{sorted_names(declared_commands - set(by_variant_command.values()))}; "
            "only in command_name(): "
            f"{sorted_names(set(by_variant_command.values()) - declared_commands)}"
        )

    usage_start = cli.find('pub const USAGE: &str = "')
    if usage_start < 0:
        raise CannotVerify("cannot locate the desktop CLI USAGE text")
    usage_start += len('pub const USAGE: &str = "')
    usage_end = cli.find('";', usage_start)
    if usage_end < 0:
        raise CannotVerify("cannot locate the end of the desktop CLI USAGE text")
    usage = cli[usage_start:usage_end]
    if "Commands:" not in usage or "Options:" not in usage:
        raise CannotVerify("desktop CLI USAGE does not carry a Commands/Options section")
    commands_section = usage.split("Commands:", 1)[1].split("Options:", 1)[0]
    usage_commands = set(
        re.findall(r"^\s{2}([a-z][a-z0-9-]*)\s+", commands_section, re.MULTILINE)
    )
    if usage_commands != declared_commands:
        raise CannotVerify(
            "desktop CLI USAGE command list and DESKTOP_COMMANDS disagree; only in "
            f"USAGE: {sorted_names(usage_commands - declared_commands)}; only in "
            f"DESKTOP_COMMANDS: {sorted_names(declared_commands - usage_commands)}"
        )

    accepted = body_of(cli, cli_masked, "fn accepted_fields(", "accepted_fields")
    fields_by_variant: dict[str, set[str]] = {}
    for match in re.finditer(
        r"((?:DesktopApiRoute::\w+\s*\|?\s*)+)=>\s*\{?\s*&\[(.*?)\]",
        accepted,
        re.DOTALL,
    ):
        variants = re.findall(r"DesktopApiRoute::(\w+)", match.group(1))
        fields = set(re.findall(r'"([a-z][a-z0-9_]*)"', match.group(2)))
        for variant in variants:
            fields_by_variant[variant] = fields
    if set(fields_by_variant) != set(by_variant_command):
        raise CannotVerify(
            "desktop accepted_fields() arms do not cover the route list; missing "
            f"arms: {sorted_names(set(by_variant_command) - set(fields_by_variant))}; "
            f"unknown arms: {sorted_names(set(fields_by_variant) - set(by_variant_command))}"
        )
    command_flags = {
        by_variant_command[variant]: {
            "--" + field.replace("_", "-") for field in fields
        }
        for variant, fields in fields_by_variant.items()
    }

    cli_global_flags = set(re.findall(r'"(--[a-z][a-z0-9-]*)"', cli))
    if not cli_global_flags:
        raise CannotVerify("no desktop CLI flags could be read from the parser")

    daemon = read_text(root, "crates/mgo-daemon/src/main.rs")
    daemon_flags = set(re.findall(r'"(--[a-z][a-z0-9-]*)"', daemon))
    if "--backend" not in daemon_flags or "--desktop-api" not in daemon_flags:
        raise CannotVerify("cannot read the daemon backend/desktop flags")

    version_source = read_text(root, "crates/mgo-desktop-runtime/src/api/mod.rs")
    version_match = re.search(
        r'DESKTOP_API_VERSION:\s*&str\s*=\s*"([^"]+)"', version_source
    )
    if not version_match:
        raise CannotVerify("cannot read DESKTOP_API_VERSION")
    return (
        tools,
        command_flags,
        declared_commands,
        cli_global_flags,
        daemon_flags,
        version_match.group(1),
    )


def markdown_files(root: Path) -> list[Path]:
    files: list[Path] = []
    for base in (SKILL_ROOT, SCRIPT_ROOT):
        directory = root / base
        if directory.is_dir():
            files.extend(sorted(directory.rglob("*.md")))
    return files


def fenced_sh_blocks(text: str) -> list[list[str]]:
    blocks: list[list[str]] = []
    language = None
    current: list[str] = []
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("```"):
            if language is None:
                language = stripped[3:].strip().lower()
                current = []
            else:
                if language in ("sh", "bash", "shell", "console", ""):
                    blocks.append(current)
                language = None
                current = []
        elif language is not None:
            current.append(line)
    return blocks


def version_pins(text: str) -> tuple[list[str], list[str], list[str]]:
    protocol = []
    protocol += re.findall(r"--version\s+([0-9]+\.[0-9]+)", text)
    protocol += re.findall(r"--client-version\s+([0-9]+\.[0-9]+)", text)
    protocol += re.findall(r"\bversion:\s*([0-9]+\.[0-9]+)", text)
    protocol += re.findall(
        r"WP1 protocol[^\n]{0,40}?\*\*([0-9]+\.[0-9]+)\*\*", text
    )
    phone = []
    desktop_cli = []
    # The two command families share a flag, not a version. Join shell line
    # continuations before classifying each occurrence by its command.
    for line in text.replace("\\\n", " ").splitlines():
        pins = desktop_cli if re.search(r"\bmgo\s+desktop\s", line) else phone
        pins.extend(re.findall(r"--api-version\s+([0-9]+)\b", line))
    phone += re.findall(r'api_version:\s*"([0-9]+)"', text)
    phone += re.findall(
        r"phone\s+API[^\n]{0,40}?\*\*(?:version\s+)?([0-9]+)\*\*", text, re.IGNORECASE
    )
    desktop = desktop_cli
    desktop += re.findall(
        r"desktop\s+API[^\n]{0,40}?\*\*(?:version\s+)?([0-9]+)\*\*",
        text,
        re.IGNORECASE,
    )
    return protocol, phone, desktop


def check(root: Path) -> int:
    failures: list[str] = []

    def fail(message: str) -> None:
        failures.append(message)

    for relative in REQUIRED_FILES:
        if not (root / relative).is_file():
            fail(f"missing required file: {relative}")

    phase1_tools = extract_phase1_mcp(root)
    legacy_tools = extract_legacy_mcp(root)
    cli_commands, command_flags, cli_global_flags = extract_cli(root)
    protocol_version, phone_version = extract_versions(root)
    (
        desktop_tools,
        desktop_command_flags,
        desktop_commands,
        desktop_global_flags,
        daemon_flags,
        desktop_version,
    ) = extract_desktop(root)

    mcp_main = read_text(root, "crates/mgo-mcp/src/main.rs")
    mcp_flags = set(re.findall(r'"(--[a-z][a-z0-9-]*)"', mcp_main))

    all_command_flags: set[str] = set(cli_global_flags)
    for flags in command_flags.values():
        all_command_flags |= flags
    all_desktop_flags: set[str] = set(desktop_global_flags)
    for flags in desktop_command_flags.values():
        all_desktop_flags |= flags
    mentionable_flags = (
        all_command_flags | all_desktop_flags | mcp_flags | daemon_flags
    )

    documents = markdown_files(root)
    if not documents:
        raise CannotVerify(
            f"no markdown documents found under {SKILL_ROOT} or {SCRIPT_ROOT}"
        )

    skill_text = ""
    for path in documents:
        relative = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8")
        if relative == "skills/mgo-device-control/SKILL.md":
            skill_text = text

        for name in sorted(set(re.findall(r"\bmgo_phase1_[a-z0-9_]+", text))):
            if name not in phase1_tools:
                fail(
                    f"{relative}: MCP tool {name!r} is not in the --phase1 server; "
                    f"phase1_tools() has: {sorted_names(phase1_tools)}"
                )
        for name in sorted(set(re.findall(r"\bmgo_desktop_[a-z0-9_]+", text))):
            if name not in desktop_tools:
                fail(
                    f"{relative}: MCP tool {name!r} is not in the --desktop "
                    f"server; desktop_tools() has: {sorted_names(desktop_tools)}"
                )
        for name in sorted(
            set(re.findall(r"\bmgo_(?!phase1_|desktop_)[a-z][a-z0-9_]*\b", text))
        ):
            if name in legacy_tools:
                fail(
                    f"{relative}: MCP tool {name!r} exists only in the default "
                    "server (tools() in lib.rs); this skill targets "
                    "`mgo-mcp --phase1`, whose tools are phase1_tools()"
                )
            else:
                fail(
                    f"{relative}: MCP tool {name!r} does not exist in either MCP "
                    f"server; --phase1 tools: {sorted_names(phase1_tools)}"
                )
        for command in sorted(
            set(re.findall(r"\bmgo\s+phase1\s+([a-z][a-z0-9-]*)", text))
        ):
            if command not in cli_commands:
                fail(
                    f"{relative}: CLI command {command!r} is not in from_name(); "
                    f"commands: {sorted_names(cli_commands)}"
                )
        for command in sorted(
            set(re.findall(r"\bmgo\s+desktop\s+([a-z][a-z0-9-]*)", text))
        ):
            if command not in desktop_commands:
                fail(
                    f"{relative}: desktop CLI command {command!r} is not in "
                    f"DESKTOP_COMMANDS; commands: {sorted_names(desktop_commands)}"
                )
        for flag in sorted(set(re.findall(r"--([a-z][a-z0-9-]*)", text))):
            flag = "--" + flag
            if flag not in mentionable_flags:
                fail(
                    f"{relative}: flag {flag!r} is not parsed by the CLI or the MCP "
                    f"mode selector; known flags: {sorted_names(mentionable_flags)}"
                )

        for block in fenced_sh_blocks(text):
            family: str | None = None
            current: str | None = None
            for line in block:
                stripped = line.strip()
                phone = re.search(r"\bmgo\s+phase1\s+([a-z][a-z0-9-]*)", line)
                desktop = re.search(r"\bmgo\s+desktop\s+([a-z][a-z0-9-]*)", line)
                if phone:
                    family, current = "phase1", phone.group(1)
                elif desktop:
                    family, current = "desktop", desktop.group(1)
                elif "mgo-daemon" in line:
                    family, current = "daemon", None
                elif family is not None:
                    if not stripped or stripped.startswith("#") or not stripped.startswith("--"):
                        family, current = None, None
                        continue
                else:
                    continue

                if family == "daemon":
                    allowed = daemon_flags | mcp_flags
                    label = "mgo-daemon"
                elif family == "desktop":
                    if current not in desktop_command_flags:
                        continue
                    allowed = desktop_command_flags[current] | desktop_global_flags
                    label = f"mgo desktop {current}"
                else:
                    if current not in command_flags:
                        continue
                    allowed = command_flags[current] | cli_global_flags
                    label = f"mgo phase1 {current}"
                for flag in re.findall(r"--([a-z][a-z0-9-]*)", line):
                    flag = "--" + flag
                    if flag not in allowed:
                        fail(
                            f"{relative}: '{label}' does not accept {flag!r}; "
                            f"accepted flags: {sorted_names(allowed)}"
                        )

    if not skill_text:
        raise CannotVerify("SKILL.md was not read")
    front = re.match(r"^---\n(.*?)\n---\n", skill_text, re.DOTALL)
    if not front:
        fail("skills/mgo-device-control/SKILL.md: missing YAML frontmatter")
    else:
        frontmatter = front.group(1)
        if not re.search(r"^name:\s*mgo-device-control\s*$", frontmatter, re.MULTILINE):
            fail("skills/mgo-device-control/SKILL.md: frontmatter name is not mgo-device-control")
        if not re.search(r"^description:\s*\S", frontmatter, re.MULTILINE):
            fail("skills/mgo-device-control/SKILL.md: frontmatter has no description")

    skill_protocol, skill_phone, skill_desktop = version_pins(skill_text)
    if not skill_protocol:
        fail("skills/mgo-device-control/SKILL.md: no WP1 protocol version pin found")
    if not skill_phone:
        fail("skills/mgo-device-control/SKILL.md: no phone API version pin found")
    if not skill_desktop:
        fail("skills/mgo-device-control/SKILL.md: no desktop API version pin found")

    for path in documents:
        relative = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8")
        found_protocol, found_phone, found_desktop = version_pins(text)
        for value in found_protocol:
            if value != protocol_version:
                fail(
                    f"{relative}: WP1 protocol pin {value!r} does not match "
                    f"ProtocolVersion::CURRENT {protocol_version!r}"
                )
        for value in found_phone:
            if value != phone_version:
                fail(
                    f"{relative}: phone API pin {value!r} does not match "
                    f"PHONE_API_VERSION {phone_version!r}"
                )
        for value in found_desktop:
            if value != desktop_version:
                fail(
                    f"{relative}: desktop API pin {value!r} does not match "
                    f"DESKTOP_API_VERSION {desktop_version!r}"
                )

    for surface, expected in (
        ("phase1", len(phase1_tools)),
        ("desktop", len(desktop_tools)),
    ):
        count_match = re.search(
            rf"\b([a-z]+)\s+`mgo_{surface}_\*`\s+tools", skill_text
        )
        if count_match:
            word = count_match.group(1).lower()
            if word not in NUMBER_WORDS:
                raise CannotVerify(
                    f"SKILL.md states {word!r} {surface} tools; cannot map that "
                    "word to a count"
                )
            stated = NUMBER_WORDS[word]
            if stated != expected:
                fail(
                    f"skills/mgo-device-control/SKILL.md: states {stated} "
                    f"{surface} tools, but the code has {expected}"
                )

    if failures:
        for failure in failures:
            print(f"skill package gate: {failure}", file=sys.stderr)
        return 1

    commands = len(cli_commands)
    flags = len(all_command_flags)
    print(
        "skill package gate: verified against the code — "
        f"{len(phase1_tools)} --phase1 MCP tools, {len(desktop_tools)} --desktop "
        f"MCP tools, {len(legacy_tools)} default MCP tools, {commands} CLI "
        f"commands, {len(desktop_commands)} desktop CLI commands, {flags} CLI "
        f"flags, WP1 protocol {protocol_version}, phone API {phone_version}, "
        f"desktop API {desktop_version}"
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        default=str(Path(__file__).resolve().parents[1]),
        help="repository root to validate (default: this checkout)",
    )
    args = parser.parse_args(argv)
    root = Path(args.root).resolve()
    try:
        return check(root)
    except CannotVerify as error:
        print(f"skill package gate: cannot verify: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    raise SystemExit(main())
