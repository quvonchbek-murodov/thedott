"""Writes the licenses of everything the app is built from, as they ask for. Usage: licenses.py <file>"""

import json
import pathlib
import subprocess
import sys

TARGET = "aarch64-apple-darwin"
NAMES = ("LICEN", "COPYING", "NOTICE", "UNLICENSE")
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def used_packages():
    command = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET]
    metadata = json.loads(subprocess.run(command, check=True, capture_output=True).stdout)
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    waiting, found = list(metadata["workspace_members"]), set()
    while waiting:
        current = waiting.pop()
        if current in found:
            continue
        found.add(current)
        # What only tests and build scripts use isn't in the app.
        waiting += [d["pkg"] for d in nodes[current]["deps"] if any(kind["kind"] is None for kind in d["dep_kinds"])]
    others = [packages[package] for package in found if packages[package]["source"]]
    return sorted(others, key=lambda package: (package["name"], package["version"]))


def main():
    texts, sections = {}, []
    for package in used_packages():
        title = f"{package['name']} {package['version']}"
        folder = pathlib.Path(package["manifest_path"]).parent
        files = sorted(file for file in folder.iterdir() if file.is_file() and file.name.upper().startswith(NAMES))
        sections.append(f"{title}\n  {package['license']}\n  {package['repository'] or ''}".rstrip())
        for file in files:
            texts.setdefault(file.read_text(errors="replace").strip(), []).append(title)
        if not files:
            authors = ", ".join(author.split(" <")[0] for author in package["authors"]) or f"the authors of {package['name']}"
            if "MIT" in package["license"]:
                texts.setdefault(f"Copyright (c) {authors}\n\n{MIT}", []).append(title)
    line = "\n\n" + "-" * 80 + "\n\n"
    parts = ["thedott.dev is built from the following software.\n\n" + "\n".join(sections)]
    parts += [f"For {', '.join(titles)}:\n\n{text}" for text, titles in texts.items()]
    pathlib.Path(sys.argv[1]).write_text(line.join(parts) + "\n")


main()
