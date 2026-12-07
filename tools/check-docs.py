#!/usr/bin/env python3
"""跨平台文档与文本规范门禁（UTF-8 无 BOM、Markdown 零坏链、术语一致与产品文档清洁度）。"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from urllib.parse import unquote, urlparse


for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        _stream.reconfigure(encoding="utf-8", errors="replace")

ROOT = Path(__file__).resolve().parent.parent
EXCLUDED_PARTS = {
    "target",
    "_reference_repos",
    ".git",
    ".gitnexus",
    "node_modules",
    "dist",
    "__pycache__",
    ".venv",
}
QUALITY_ROOT_FILES = (
    "README.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
    "CODE_OF_CONDUCT.md",
    "CHANGELOG.md",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
)
QUALITY_SCAN_DIRS = ("crates", "packages", "docs", "tools")
QUALITY_SUFFIXES = {".md", ".rs", ".toml", ".json", ".ps1", ".py"}
COMMUNITY_ROOT_DOCS = {
    "README.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
    "CODE_OF_CONDUCT.md",
    "CHANGELOG.md",
}
LINK_PATTERN = re.compile(r"(?<!\!)\[[^\]]+\]\(([^)]+)\)")
TERM_RULES = (
    (re.compile(r"(?<!\.)\bmcp\.json\b"), "MCP config file should be written as .mcp.json"),
    (re.compile(r"UTF-8 with BOM"), "encoding baseline should be UTF-8 without BOM"),
    (re.compile(r"GitNexus"), "Axon must not depend on GitNexus"),
)
PRODUCT_TERM_RULES = (
    (re.compile(r"jarvis_"), "implementation-era identifier is not allowed in product docs"),
    (re.compile(r"\.sqlite3"), "database file name is not allowed in product docs"),
    (re.compile(r"session_events"), "internal table name is not allowed in product docs"),
    (re.compile(r"runtime\.sqlite3"), "database file name is not allowed in product docs"),
    (re.compile(r"crates/"), "source path is not allowed in product docs"),
    (re.compile(r"payload_ref"), "internal field name is not allowed in product docs"),
    (re.compile(r"lane_id"), "internal field name is not allowed in product docs"),
    (re.compile(r"(?i)\bWAL\b"), "storage internal term is not allowed in product docs"),
    (re.compile(r"(?i)\bPRAGMA\b"), "storage internal term is not allowed in product docs"),
)


def fail(message: str) -> None:
    print(message, file=sys.stderr)
    raise SystemExit(1)


def rel(root: Path, path: Path) -> str:
    return path.resolve().relative_to(root.resolve()).as_posix()


def is_excluded(root: Path, path: Path) -> bool:
    return bool(set(path.resolve().relative_to(root.resolve()).parts) & EXCLUDED_PARTS)


def quality_files(root: Path) -> list[Path]:
    candidates = [root / name for name in QUALITY_ROOT_FILES]
    for dir_name in QUALITY_SCAN_DIRS:
        directory = root / dir_name
        if directory.is_dir():
            for path in sorted(directory.rglob("*")):
                if path.is_file() and path.suffix in QUALITY_SUFFIXES:
                    candidates.append(path)
    return [path for path in candidates if path.exists() and not is_excluded(root, path)]


def is_document_scope(root: Path, path: Path) -> bool:
    if path.suffix != ".md":
        return False
    if path.parent == root and path.name in COMMUNITY_ROOT_DOCS:
        return True
    return (root / "docs") in path.parents


def is_product_doc(root: Path, path: Path) -> bool:
    if path.suffix != ".md":
        return False
    docs_root = root / "docs"
    if docs_root not in path.parents:
        return False
    return (docs_root / "design") not in path.parents and (docs_root / "skills") not in path.parents


def resolve_markdown_link(source: Path, target: str) -> Path | None | str:
    normalized = target.strip()
    angle_wrapped = normalized.startswith("<") and normalized.endswith(">")
    if angle_wrapped:
        normalized = normalized[1:-1]
    candidates = [normalized]
    if not angle_wrapped and re.match(r"^\S+\s+.*$", normalized):
        candidates.append(normalized.split(None, 1)[0])
    for candidate in candidates:
        without_anchor = candidate.split("#", 1)[0]
        if not without_anchor:
            continue
        if urlparse(without_anchor).scheme:
            return None
        try:
            resolved = (source.parent / unquote(without_anchor)).resolve()
        except (OSError, ValueError):
            return f"__invalid_path__::{without_anchor}"
        if resolved.exists():
            return resolved
    fallback = candidates[0].split("#", 1)[0]
    if not fallback:
        return None
    try:
        return (source.parent / unquote(fallback)).resolve()
    except (OSError, ValueError):
        return f"__invalid_path__::{fallback}"


def verify_docs(root: Path) -> None:
    paths = quality_files(root)
    bom_hits = [rel(root, path) for path in paths if path.read_bytes().startswith(b"\xef\xbb\xbf")]
    if bom_hits:
        fail("UTF-8 BOM file detected:\n" + "\n".join(bom_hits))

    markdown_files = [path for path in paths if is_document_scope(root, path)]
    broken_links: list[str] = []
    for path in markdown_files:
        content = path.read_text(encoding="utf-8")
        for match in LINK_PATTERN.finditer(content):
            target = match.group(1).strip()
            resolved = resolve_markdown_link(path, target)
            if resolved is not None and (isinstance(resolved, str) or not resolved.exists()):
                broken_links.append(f"{rel(root, path)} -> {target}")
    if broken_links:
        fail("broken local Markdown link detected:\n" + "\n".join(broken_links))

    term_hits: list[str] = []
    for path in markdown_files:
        relative = rel(root, path)
        if relative == "AGENTS.md":
            continue
        for line_number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            for pattern, message in TERM_RULES:
                if pattern.search(line):
                    term_hits.append(f"{relative}:{line_number}: {message}")
    if term_hits:
        fail("terminology consistency issue detected:\n" + "\n".join(term_hits))

    product_hits: list[str] = []
    for path in markdown_files:
        if not is_product_doc(root, path):
            continue
        relative = rel(root, path)
        for line_number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            for pattern, message in PRODUCT_TERM_RULES:
                if pattern.search(line):
                    product_hits.append(f"{relative}:{line_number}: {message}")
    if product_hits:
        fail("product documentation still contains implementation detail:\n" + "\n".join(product_hits))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workspace-root", type=Path, default=ROOT)
    args = parser.parse_args()
    verify_docs(args.workspace_root.resolve())
    print("Documentation verification OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
