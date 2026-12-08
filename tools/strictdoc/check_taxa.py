#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check requirements/ against the CLAUDE.md MIL-STD-498 StrictDoc rules.

StrictDoc itself checks the grammar and that every relation resolves.
This script checks what StrictDoc does not know about:

- each .sdoc sits in a MIL-STD-498 directory and is named
  ``<ACRONYM><number>.sdoc`` after it;
- each document carries TITLE, VERSION and DATE;
- every UID is the document acronym and three or more digits, with no
  hyphen, unique in the project;
- sections carry no UID;
- parent links follow the engineering order (SRS -> SSS, IRS -> SSS or
  SRS, SDD -> SRS, IDD -> IRS, STD -> SRS or IRS, SSDD -> SSS); a parent
  in the same series is the requirement this one replaces;
- a requirement is replaced at most once (no second succession chain);
- every SRS requirement names an SSS parent, every STD case names the
  SRS or IRS requirement it verifies;
- orphans: an SSS requirement with no SRS or IRS child, or an SRS/IRS
  requirement no STD case verifies. An orphan is reported once the
  document type that should hold the child exists, so the SSS, SRS and
  STD can each be added in a commit of its own.

Usage: check_taxa.py REQUIREMENTS_DIR
Exit status 0 when every check passes, 1 otherwise.
"""

import os
import re
import sys

ACRONYMS = (
    "OCD SSS SSDD SRS IRS SDD IDD DBDD STP STD STR SDP SIP STRP SPS SVD "
    "SUM SCOM SIOM COM CPM FSM"
).split()

# Child series -> series it may name as a cross-document parent.
ALLOWED_PARENTS = {
    "SSDD": {"SSS"},
    "SRS": {"SSS"},
    "IRS": {"SSS", "SRS"},
    "SDD": {"SRS"},
    "IDD": {"IRS"},
    "DBDD": {"SRS"},
    "STD": {"SRS", "IRS"},
}
REQUIRED_PARENT = {"SRS": {"SSS"}, "STD": {"SRS", "IRS"}}

UID_RE = re.compile(r"^([A-Z]+)(\d{3,})$")
NODE_RE = re.compile(r"^\[(\[?/?)([A-Z_]+)\]?\]$")


def parse(path):
    """Return (document_fields, nodes) for one .sdoc file.

    nodes is a list of dicts: kind, uid, parents (line numbers kept for
    messages). Only the fields these checks need are read.
    """
    doc = {}
    nodes = []
    current = None
    in_multiline = False
    in_relations = False
    pending_type = None
    with open(path, encoding="utf-8") as handle:
        for lineno, raw in enumerate(handle, 1):
            line = raw.rstrip("\n")
            if in_multiline:
                if line == "<<<":
                    in_multiline = False
                continue
            match = NODE_RE.match(line)
            if match:
                in_relations = False
                if match.group(1).endswith("/") or match.group(2) == "DOCUMENT":
                    current = None  # document fields follow [DOCUMENT]
                    continue
                current = {
                    "kind": match.group(2),
                    "line": lineno,
                    "uid": None,
                    "parents": [],
                }
                nodes.append(current)
                continue
            if line.endswith(": >>>"):
                in_multiline = True
                continue
            if line.startswith("RELATIONS:"):
                in_relations = True
                continue
            if in_relations:
                type_match = re.match(r"^- TYPE: (\w+)$", line)
                value_match = re.match(r"^  VALUE: (\S+)$", line)
                if type_match:
                    pending_type = type_match.group(1)
                    continue
                if value_match and current is not None:
                    if pending_type == "Parent":
                        current["parents"].append(value_match.group(1))
                    continue
                if line.startswith("  "):
                    continue
                in_relations = False
            field = re.match(r"^([A-Z_]+): ?(.*)$", line)
            if not field:
                continue
            key, value = field.group(1), field.group(2)
            if current is None:
                doc[key] = value
            elif key == "UID":
                current["uid"] = value
    return doc, nodes


def main(argv):
    if len(argv) != 2:
        sys.stderr.write("usage: check_taxa.py REQUIREMENTS_DIR\n")
        return 2
    root = argv[1]
    errors = []
    requirements = {}  # uid -> (series, path, parents)

    for dirpath, dirs, files in os.walk(root):
        dirs.sort()
        for name in sorted(files):
            if not name.endswith(".sdoc"):
                continue
            path = os.path.join(dirpath, name)
            rel = os.path.relpath(path, root)
            parts = rel.split(os.sep)
            if len(parts) != 2:
                errors.append("%s: not in requirements/<acronym>/" % rel)
                continue
            series = parts[0].upper()
            if series not in ACRONYMS:
                errors.append(
                    "%s: %s is not a MIL-STD-498 data item" % (rel, parts[0])
                )
                continue
            if parts[0] != series.lower():
                errors.append("%s: directory must be lower case" % rel)
            if not re.match(r"^%s\d{3,}\.sdoc$" % series, name):
                errors.append("%s: file must be %s<number>.sdoc" % (rel, series))
            doc, nodes = parse(path)
            for key in ("TITLE", "VERSION", "DATE"):
                if not doc.get(key):
                    errors.append("%s: document has no %s" % (rel, key))
            if doc.get("DATE") and not re.match(
                r"^\d{4}-\d{2}-\d{2}$", doc["DATE"]
            ):
                errors.append("%s: DATE must be YYYY-MM-DD" % rel)
            for node in nodes:
                where = "%s:%d" % (rel, node["line"])
                if node["kind"] == "SECTION":
                    if node["uid"]:
                        errors.append("%s: a section carries no UID" % where)
                    continue
                if node["kind"] != "REQUIREMENT":
                    continue
                uid = node["uid"]
                if not uid:
                    errors.append("%s: requirement has no UID" % where)
                    continue
                match = UID_RE.match(uid)
                if not match or match.group(1) != series:
                    errors.append(
                        "%s: UID %s must be %s followed by digits" % (where, uid, series)
                    )
                    continue
                if uid in requirements:
                    errors.append("%s: UID %s is not unique" % (where, uid))
                    continue
                requirements[uid] = (series, where, node["parents"])

    present = {series for series, _where, _parents in requirements.values()}
    replaced_by = {}
    children = {}
    for uid, (series, where, parents) in sorted(requirements.items()):
        cross = set()
        for parent in parents:
            if parent not in requirements:
                errors.append("%s: parent %s does not exist" % (where, parent))
                continue
            parent_series = requirements[parent][0]
            if parent_series == series:
                if parent in replaced_by:
                    errors.append(
                        "%s: %s already replaced by %s; extend the chain "
                        "from the latest UID"
                        % (where, parent, replaced_by[parent])
                    )
                replaced_by[parent] = uid
                if int(UID_RE.match(parent).group(2)) >= int(
                    UID_RE.match(uid).group(2)
                ):
                    errors.append(
                        "%s: successor %s must be numbered after %s"
                        % (where, uid, parent)
                    )
                continue
            if parent_series not in ALLOWED_PARENTS.get(series, set()):
                errors.append(
                    "%s: %s may not name a %s parent" % (where, series, parent_series)
                )
                continue
            cross.add(parent_series)
            children.setdefault(parent, []).append(uid)
        required = REQUIRED_PARENT.get(series)
        if required and not (cross & required):
            errors.append(
                "%s: %s must name a %s parent"
                % (where, uid, " or ".join(sorted(required)))
            )

    def latest(uid):
        while uid in replaced_by:
            uid = replaced_by[uid]
        return uid

    for uid, (series, where, _parents) in sorted(requirements.items()):
        if latest(uid) != uid:
            continue  # replaced; its successor carries the links
        kids = [requirements[k][0] for k in children.get(uid, [])]
        if (series == "SSS" and {"SRS", "IRS"} & present
                and not {"SRS", "IRS"} & set(kids)):
            errors.append("%s: orphan: no SRS or IRS requirement allocates %s"
                          % (where, uid))
        if series in ("SRS", "IRS") and "STD" in present and "STD" not in kids:
            errors.append("%s: orphan: no STD case verifies %s" % (where, uid))

    for message in errors:
        sys.stderr.write("check_taxa: %s\n" % message)
    count = len(requirements)
    if errors:
        sys.stderr.write("check_taxa: %d error(s) in %d requirement(s)\n"
                         % (len(errors), count))
        return 1
    sys.stdout.write("check_taxa: %d requirement(s) follow the MIL-STD-498 "
                     "taxa\n" % count)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
