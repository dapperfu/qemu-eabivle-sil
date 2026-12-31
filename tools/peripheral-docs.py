#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Update docs/peripherals/ from the capability list of e200-sim.

The simulator states for each block what it models and what it does not.
This script puts that list into the page of each module and the status
into the index. Titles, base addresses, manual chapters and links of the
pages stay as they are.

Usage: peripheral-docs.py E200_SIM REVISION DATE [DOCS_DIR]
  REVISION  commit of e200-rs that E200_SIM was built from
  DATE      date of the statement, YYYY-MM-DD

Reference: plans/20261231_135615_e200-rs-backend.md, T11
"""

import html
import json
import re
import subprocess
import sys
from pathlib import Path

DEVICE = "MPC5744P"
SOURCE = "https://github.com/dapperfu/e200-rs"

# Page name to the blocks it describes, as patterns of the simulator's names.
PAGES = {
    "adc": r"ADC_\d", "cmu": r"CMU_\d", "crc": r"CRC_\d", "ctu": r"CTU_\d",
    "dspi": r"DSPI_\d", "edma": r"DMA_\d|DMAMUX_\d", "eim": r"EIM",
    "enet": r"ENET_\d", "etimer": r"ETIMER_\d", "fccu": r"FCCU",
    "flexcan": r"CAN_\d", "flexpwm": r"FLEXPWM_\d", "flexray": r"FLEXRAY_\d",
    "intc": r"INTC_\d", "linflexd": r"LINFLEXD_\d",
    "mc-cgm": r"MC_CGM|XOSC|IRCOSC|PLLDIG", "mc-me": r"MC_ME",
    "mc-rgm": r"MC_RGM", "memu": r"MEMU", "pcu": r"MC_PCU|PMC",
    "pit": r"PIT_\d", "sent": r"SENT_\d", "sgen": r"SGEN_\d",
    "siul2": r"SIUL2", "smpu": r"SMPU_\d", "sscm": r"SSCM",
    "stcu2": r"STCU2", "stm": r"STM_\d", "swt": r"SWT_\d", "wkpu": r"WKPU",
    "xbic": r"XBIC_\d", "zipwire": r"SIPI_\d|LFAST_\d",
}
MODELLED = ("supported", "unverified", "partial")
NO_MODEL = "no model exists for this block"


def capabilities(simulator):
    """List of (block, feature, status, note) of the device."""
    out = subprocess.run(
        [simulator, "capabilities", "--device", DEVICE, "--json"],
        check=True, capture_output=True, text=True).stdout
    rows = []
    for item in json.loads(out)["capabilities"]:
        block, colon, feature = item["feature"].partition(": ")
        if not colon:
            block, feature = item["feature"], ""
        rows.append((block, feature, item["status"], item["note"]))
    return rows


def merged(rows, pattern):
    """The rows of a page, with equal statements about several blocks joined."""
    joined = {}
    for block, *statement in rows:
        if re.fullmatch(pattern, block):
            joined.setdefault(tuple(statement), []).append(block)
    return [(blocks, *statement) for statement, blocks in joined.items()]


def badge(rows):
    """Class and text of the status of a page."""
    states = {status for _, _, status, _ in rows}
    if states & {"supported", "unverified"}:
        return "ok", "Modelled"
    if "partial" in states:
        return "warn", "Partial"
    return "warn", "Not modelled"


def bullets(rows, statuses):
    lines = []
    for blocks, feature, status, note in rows:
        if status not in statuses:
            continue
        text = feature or note
        rest = note if feature else ""
        if feature == "" and note == "":
            text = NO_MODEL
        line = f"<code>{', '.join(blocks)}</code>: {html.escape(text)}"
        if rest:
            line += f" ({html.escape(rest.rstrip('.'))})"
        if status in ("partial", "not applicable"):
            line += f" — {status}"
        lines.append(f"<li>{line}</li>")
    return "\n".join(lines) or "<li>Nothing</li>"


def page(text, rows, revision, date):
    """`text` with the status and both lists replaced."""
    kind, word = badge(rows)
    status = (
        f'<p><span class="badge {kind}">{word}</span> As of <strong>{date}'
        f'</strong>, <a href="{SOURCE}"><code>e200-sim</code></a> built from '
        f"<code>{revision[:10]}</code>.\nFrom <code>e200-sim capabilities "
        f"--device {DEVICE}</code>. Not compared with a board.</p>")
    text = re.sub(r'<p><span class="badge.*?</p>', lambda _: status, text,
                  count=1, flags=re.S)
    text = re.sub(r"<tr><th>(QOM path|Model source|qtest)</th>.*?</tr>\n", "",
                  text, flags=re.S)
    lists = (
        f'<h2 id="modelled">Modelled</h2>\n<ul>\n{bullets(rows, MODELLED)}\n'
        '</ul>\n<h2 id="not-modelled">Not modelled</h2>\n<ul>\n'
        f'{bullets(rows, ("unsupported", "not applicable"))}\n</ul>\n'
        "<p>In a strict run, which is the default, the use of something that "
        "is not modelled\nstops the simulation and names it.</p>\n")
    text, count = re.subn(r'<h2 id="modelled">.*?(?=<p class="pager">)',
                          lambda _: lists, text, count=1, flags=re.S)
    if count != 1:
        raise ValueError("the page has no list of what is modelled")
    return text


def index(text, status):
    """The index with the status of each page and without the qtest column."""
    text = text.replace("<th>qtest</th>", "")
    for name, (kind, word) in status.items():
        text, count = re.subn(
            rf'(<tr><td><a href="{name}\.html">.*?</td><td>)<span.*?</span>'
            r"(</td>.*?</td><td>[^<]*</td>)(?:<td>[^<]*</td>)?</tr>",
            rf'\g<1><span class="badge {kind}">{word}</span>\g<2></tr>', text)
        if count != 1:
            raise ValueError(f"the index has no row for {name}")
    return text


def main(argv):
    if len(argv) not in (4, 5):
        print(__doc__, file=sys.stderr)
        return 2
    simulator, revision, date = argv[1:4]
    docs = Path(argv[4] if len(argv) == 5 else "docs") / "peripherals"
    rows = capabilities(simulator)
    status = {}
    for name, pattern in PAGES.items():
        own = merged(rows, pattern)
        if not own:
            raise ValueError(f"the simulator lists nothing for {name}")
        status[name] = badge(own)
        path = docs / f"{name}.html"
        path.write_text(page(path.read_text(), own, revision, date))
    path = docs / "index.html"
    path.write_text(index(path.read_text(), status))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
