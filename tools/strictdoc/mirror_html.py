#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Mirror a StrictDoc HTML export into requirements_html/.

StrictDoc writes ``<export>/html/requirements/srs/SRS001.sdoc.html``.
CLAUDE.md (StrictDoc, Directories) requires the generated HTML to mirror
the source tree: ``requirements/srs/SRS001.sdoc`` generates
``requirements_html/srs/SRS001.html``. This script moves each page to
its mirrored path, rewrites links to match, and makes the output
byte-for-byte reproducible so the pre-commit hook can tell when the
committed HTML is stale.

Usage: mirror_html.py EXPORT_HTML_DIR SOURCE_DIR CONFIG OUTPUT_DIR

Reproducibility steps:
- StrictDoc gives nodes without a MID a random 32-hex id on every run;
  those ids are renumbered in first-seen order over the sorted output.
- The search-index timestamp meta tag is fixed to 0, and the search
  index lists, which StrictDoc fills from sets, are sorted.
- MathJax, Mermaid and PlantUML are not used by these documents; their
  script tags and asset folders are dropped (about 9 MB).

A sources manifest (``.sources.sha256``) records the SHA-256 of every
``.sdoc`` file and of the StrictDoc configuration, so the pre-commit hook
can detect HTML that is out of date without regenerating.
"""

import hashlib
import json
import os
import re
import shutil
import sys

DROPPED_STATIC_DIRS = ("mathjax", "mermaid", "plantuml")
TEXT_SUFFIXES = (".html", ".js", ".css")
# Files StrictDoc generates per run; library assets are copied untouched
# so a 32-hex constant inside a library is never renumbered.
GENERATED_STATIC = ("project_map.js", "static_html_search_index.js")
HEX_ID = re.compile(r"(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])")
DROPPED_SCRIPT = re.compile(
    r'[ \t]*<script[^>]*src="[^"]*_static/(?:%s)/[^"]*"[^>]*>\s*</script>\n?'
    % "|".join(DROPPED_STATIC_DIRS)
)
TIMESTAMP = re.compile(
    r'(<meta name="strictdoc-search-index-timestamp" content=")[^"]*(")'
)
# <stem>.sdoc<view>.html -> <stem><view>.html
SDOC_PAGE = re.compile(r"([A-Za-z0-9_]+)\.sdoc((?:-[A-Z-]+)?)\.html")
# requirements/<dir>/ at the HTML root -> <dir>/
ROOT_DOC_DIR = re.compile(r"(?<![A-Za-z0-9_./-])requirements/(?=[a-z]+/)")


SEARCH_INDEX = re.compile(r"^(window\.StrictDoc\.search\.index = )(\{.*\});$", re.M)


def sort_search_index(text):
    """Sort the search index: StrictDoc fills its lists from sets."""

    def ordered(match):
        index = json.loads(match.group(2))
        for key in index:
            index[key] = sorted(index[key])
        return match.group(1) + json.dumps(
            index, sort_keys=True, separators=(",", ":")
        ) + ";"

    return SEARCH_INDEX.sub(ordered, text)


def mirrored_name(name):
    """Map ``SRS001.sdoc-TABLE.html`` to ``SRS001-TABLE.html``."""
    return re.sub(r"\.sdoc((?:-[A-Z-]+)?)\.html$", r"\1.html", name)


def rewrite_links(text, depth_before, depth_after):
    """Rewrite relative links for a page moved between directory depths."""
    if depth_before != depth_after:
        old_up = "../" * depth_before
        new_up = "../" * depth_after
        text = text.replace(old_up + "requirements/", new_up)
        text = text.replace(old_up, new_up)
    text = ROOT_DOC_DIR.sub("", text)
    return SDOC_PAGE.sub(r"\1\2.html", text)


def collect(export_html):
    """Return [(source_path, output_relpath, depth_before, depth_after)]."""
    plan = []
    for root, dirs, files in os.walk(export_html):
        dirs.sort()
        rel_root = os.path.relpath(root, export_html)
        parts = [] if rel_root == "." else rel_root.split(os.sep)
        if parts and parts[0] == "_static":
            if len(parts) > 1 and parts[1] in DROPPED_STATIC_DIRS:
                continue
            out_parts = parts
        elif parts and parts[0] == "requirements":
            out_parts = parts[1:]
        else:
            out_parts = parts
        for name in sorted(files):
            out_name = name
            if parts and parts[0] == "requirements":
                out_name = mirrored_name(name)
            plan.append(
                (
                    os.path.join(root, name),
                    os.path.join(*(out_parts + [out_name])),
                    len(parts),
                    len(out_parts),
                )
            )
    return plan


def sources_manifest(source_dir, config_path):
    """SHA-256 of each .sdoc file and the config, sorted by path."""
    paths = [config_path]
    for root, dirs, files in os.walk(source_dir):
        dirs.sort()
        for name in sorted(files):
            if name.endswith(".sdoc"):
                paths.append(os.path.join(root, name))
    lines = []
    for path in sorted(paths):
        with open(path, "rb") as handle:
            digest = hashlib.sha256(handle.read()).hexdigest()
        lines.append("%s  %s\n" % (digest, path))
    return "".join(lines)


def main(argv):
    if len(argv) != 5:
        sys.stderr.write(
            "usage: mirror_html.py EXPORT_HTML_DIR SOURCE_DIR CONFIG OUTPUT_DIR\n"
        )
        return 2
    export_html, source_dir, config_path, output_dir = argv[1:]
    # The project configuration page prints absolute paths; record them
    # relative to the repository so the output does not depend on where
    # the checkout lives.
    repo_root = os.path.abspath(os.getcwd())
    if not os.path.isdir(os.path.join(export_html, "requirements")):
        sys.stderr.write("mirror_html: no requirements/ in %s\n" % export_html)
        return 1

    plan = collect(export_html)
    ids = {}

    def renumber(match):
        value = match.group(0)
        if value not in ids:
            ids[value] = "%032x" % (len(ids) + 1)
        return ids[value]

    if os.path.isdir(output_dir):
        shutil.rmtree(output_dir)
    for src, rel, depth_before, depth_after in plan:
        dst = os.path.join(output_dir, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if src.endswith(TEXT_SUFFIXES):
            with open(src, encoding="utf-8") as handle:
                text = handle.read()
            text = text.replace(repo_root + os.sep, "")
            text = text.replace(repo_root, ".")
            text = DROPPED_SCRIPT.sub("", text)
            text = TIMESTAMP.sub(r"\g<1>0\2", text)
            text = rewrite_links(text, depth_before, depth_after)
            if os.path.basename(src) == "static_html_search_index.js":
                text = sort_search_index(text)
            if src.endswith(".html") or os.path.basename(src) in GENERATED_STATIC:
                text = HEX_ID.sub(renumber, text)
            with open(dst, "w", encoding="utf-8", newline="") as handle:
                handle.write(text)
        else:
            shutil.copyfile(src, dst)

    with open(os.path.join(output_dir, ".sources.sha256"), "w") as handle:
        handle.write(sources_manifest(source_dir, config_path))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
