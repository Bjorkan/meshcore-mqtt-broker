#!/usr/bin/env python3
"""Check tracked local inline Markdown links (not anchors or external URLs)."""
import re
import subprocess
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[2]
LINK = re.compile(r"!?\[[^\]\n]*\]\(\s*(?:<([^>\n]+)>|([^\s)]+))")
FENCE = re.compile(r"^\s{0,3}(`{3,}|~{3,})")


def links(text):
    fence = None
    for line_no, line in enumerate(text.splitlines(), 1):
        marker = FENCE.match(line)
        if marker:
            token = marker.group(1)
            if fence is None:
                fence = token
            elif token[0] == fence[0] and len(token) >= len(fence):
                fence = None
            continue
        if fence is not None:
            continue
        for match in LINK.finditer(line):
            yield line_no, match.group(1) or match.group(2)


def main():
    tracked = subprocess.check_output(
        ["git", "ls-files", "-z"], cwd=ROOT
    ).decode().split("\0")
    failures = []
    checked = 0
    for name in tracked:
        if not name.lower().endswith(".md") or name.startswith("vendor/"):
            continue
        path = ROOT / name
        for line_no, target in links(path.read_text(encoding="utf-8")):
            url = urlsplit(target)
            if url.scheme or url.netloc or not url.path or url.path.startswith("/"):
                continue
            destination = path.parent / unquote(url.path)
            checked += 1
            if not destination.exists():
                failures.append(f"{name}:{line_no}: missing {target}")
    for failure in failures:
        print(failure)
    print(f"Checked {checked} local Markdown links; {len(failures)} missing.")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
