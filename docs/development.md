# Development

## Rules

Read these before changing anything:

- [`CLAUDE.md`](https://github.com/dapperfu/qemu-eabivle-sil/blob/main/CLAUDE.md):
  commit and git rules. These include one commit per created or changed
  file (with listed exceptions), a fixed commit message format with a
  technical attribution section, and a push after each commit.
- [`HANDOFF.md`](https://github.com/dapperfu/qemu-eabivle-sil/blob/main/HANDOFF.md):
  open items 1-19.
- [`plans/qemu-sil-development-plan.html`](https://github.com/dapperfu/qemu-eabivle-sil/blob/main/plans/qemu-sil-development-plan.html):
  the development plan, Phases 0-20.
- [`.cursor/rules/rust/`](https://github.com/dapperfu/qemu-eabivle-sil/tree/main/.cursor/rules):
  Rust style, errors, logging and testing (submodule).

Principles that bind every change:

- The host never touches guest memory or registers.
- QEMU's `READY` is the only pin inventory.
- QMP is lifecycle only.
- Nothing timed uses host sleeps. Use virtual time.
- An unsupported operation returns an explicit error, never a silent
  success.
- Do not fabricate references.
- Mocks are allowed only as test peers, never in place of an
  implementation.

This is fork-only software. QEMU does not accept AI-generated
contributions (`docs/devel/code-provenance.rst` in QEMU), so nothing here
is prepared for upstream.

## Before each commit

```bash
make fmt
make clippy
make check
```

When the change touches protocol behaviour, also run this against a
QEMU build (see [building.md](building.md)):

```bash
make check-sil QEMU_BIN=/path/to/qemu-system-ppc
```

Keep MSRV 1.83: do not use newer std APIs. The CI MSRV job builds with
1.83 against an MSRV-resolved lockfile.

## CI

`.github/workflows/ci.yml` runs on every push and pull request.

| Job | What it does |
| --- | --- |
| `Rust 1.83.0`, `Rust stable` | `make fmt`, `make clippy`, `make check`, `make release`; each gate reports even if an earlier one failed. The stable job also produces JUnit with cargo-nextest (`.github/nextest.toml`). Artifacts: `logs/`, JUnit, the `Cargo.lock` used |
| `QEMU smoke (check-sil)` | `make check-sil` with a provided QEMU binary. It runs only when the repository variable `QEMU_BIN` is set (with `QEMU_SMOKE_RUNNER` naming a runner that has that binary, usually self-hosted), or when a manual run gives the `qemu_bin` input. Artifacts: `target/check-sil/` |
| `QEMU smoke (skipped, no QEMU binary)` | Runs instead when no binary is provided. It writes the skip to the run summary, so a skipped smoke test never reads as a pass |

## Adding check targets

Plan Phase 18 lists `check-protocol`, `check-gpio`, `check-i2c`,
`check-spi`, `check-pwm`, `check-analog`, `check-faults`,
`check-determinism`, `check-replay` and `check-hil`. Add each target only
together with the real tests it runs. Keep its exit status meaningful:
0 for a pass, 1 for a failure, and 77 for a missing dependency (tool,
binary, fixture). Make skips explicit, and write JUnit when the test is
not a plain `cargo test`.

## Requirements traceability

StrictDoc requirements (plan Phase 19) are being added in separate work.
That work adds `strictdoc.mk` and one `include strictdoc.mk` line to the
`Makefile`. Once any `.sdoc` file exists, `CLAUDE.md` requires a
`Requirements:` section in every commit message.

## License

The workspace is licensed GPL-2.0-or-later. That license is declared in
`LICENSE` (the verbatim GNU GPL version 2 text), in the workspace
`Cargo.toml` (`license = "GPL-2.0-or-later"`, which every crate inherits),
and in an SPDX line at the top of each Rust source file and Makefile.

### Decision and evidence (handoff item 10)

The root `LICENSE` was MIT, while `Cargo.toml` said GPL-2.0-or-later.
That conflict was resolved in favour of GPL-2.0-or-later, for these
reasons:

1. The code was written and first published in the GPL-2.0-or-later QEMU
   fork. In dapperfu/qemu, commit `d22d5028f6`
   (`tools: Add the qemu-sil Rust laboratory client`, 2026-12-08) added
   the entire workspace under `tools/qemu-sil`. It already declared
   `license = "GPL-2.0-or-later"` in `Cargo.toml` and
   `SPDX-License-Identifier: GPL-2.0-or-later` in `Makefile` and
   `Makefile.include`. The SIL bridge it talks to (`hw/misc/e200_sil.c`)
   is GPL-2.0-or-later too.
2. That commit's only author is `jed <jed@5700G.local>`, AI-assisted
   (`Assisted-by: Claude (Anthropic)`; `Co-authored-by: Cursor`). Every
   commit on `tools/qemu-sil` and `hw/misc/e200_sil.c` in the fork has
   the same author.
3. This repository's history is: `d3d4cf4` (dapperfu, "Initial commit",
   only the MIT `LICENSE`, the GitHub repository-creation template);
   two minutes later `82bd0db` ("Initial commit from work in tree on qemu
   fork. Broken out as a separate project"), which imported the fork's
   files unchanged; then commits from the same local user
   (`jed | Cursor.sh | …`). The MIT file never covered code that was
   released under MIT.
4. Both GitHub repositories belong to the `dapperfu` account, and commits
   from the local user `jed` are pushed to both. All authorship therefore
   traces to one owner, with AI assistance.

Keeping GPL-2.0-or-later keeps the license under which the code was
first released. It requires no relicensing from MIT. The copyright notice
from the MIT file, "Copyright (c) 2026 dapperfu (+++ATH0)", is preserved
here: the code is Copyright (c) 2026 dapperfu (+++ATH0).

What this record cannot prove: that the local identity `jed` and the
GitHub account `dapperfu` are the same person. That is inferred from the
shared machine, paths and push access. If they are different people, the
owner of the `jed` commits has to confirm GPL-2.0-or-later. The copyright
status of AI-generated portions is not settled law; the license is
applied to the extent that copyright subsists.
