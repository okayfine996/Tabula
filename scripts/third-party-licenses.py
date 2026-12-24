#!/usr/bin/env python3
"""Writes the licenses of every crate in the program to one file.

The packages ship this file, because most licenses require a copy of their text. It reads the
sources that Cargo has already downloaded, so run it after a build.
"""
import argparse
import json
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

NAMES = ("license", "licence", "copying", "notice", "copyright", "unlicense")
# A larger file is not a license text.
MAX_BYTES = 512 * 1024


def crates():
    """The packages that the program is built from, without those only used by tests."""
    metadata = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1"],
        check=True, capture_output=True, encoding="utf-8").stdout)
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    packages = {package["id"]: package for package in metadata["packages"]}
    root = metadata["resolve"]["root"]
    found, open_ids = set(), [root]
    while open_ids:
        for dependency in nodes[open_ids.pop()]["deps"]:
            shipped = any(kind["kind"] is None for kind in dependency["dep_kinds"])
            if shipped and dependency["pkg"] not in found:
                found.add(dependency["pkg"])
                open_ids.append(dependency["pkg"])
    found.discard(root)
    return sorted((packages[id] for id in found), key=lambda p: (p["name"], p["version"]))


def texts(package):
    folder = Path(package["manifest_path"]).parent
    for path in sorted(folder.iterdir()):
        if (path.is_file() and path.name.lower().startswith(NAMES)
                and path.suffix not in (".rs", ".html") and path.stat().st_size <= MAX_BYTES):
            yield path.read_text(encoding="utf-8", errors="replace").strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    output = parser.parse_args().output
    packages = crates()
    users, unnamed = defaultdict(list), []
    for package in packages:
        label = f"{package['name']} {package['version']}"
        if not (package["license"] or package["license_file"]):
            unnamed.append(label)
        for text in set(texts(package)):
            users[text].append(label)
    if unnamed:
        sys.exit("These crates name no license: " + ", ".join(unnamed))
    rule = "=" * 80
    lines = ["Tabula contains these open-source components.", ""]
    for package in packages:
        source = package["repository"] or package["homepage"] or ""
        license = package["license"] or "see the text below"
        lines.append(f"{package['name']} {package['version']}: {license} {source}".rstrip())
    for text, labels in sorted(users.items(), key=lambda item: item[1]):
        lines += ["", rule, "Used by: " + ", ".join(sorted(labels)), rule, "", text]
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"{output}: {len(packages)} components, {len(users)} license texts")


if __name__ == "__main__":
    main()
