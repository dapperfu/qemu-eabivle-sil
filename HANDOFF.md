# qemu-sil handoff

Handoff notes for the next developers working on the e200 software-in-the-loop
(SIL) stack. Written 2026-12-08 after `tools/qemu-sil` was broken out of the
QEMU e200 fork into this repository.

| Piece | Location |
| --- | --- |
| This client (`qemu-sil` + crates) | `/projects/qemu-eabivle-sil` (`github.com/dapperfu/qemu-eabivle-sil`) |
| QEMU bridge, board nets, protocol doc, Python reference | `/projects/qemu` branch `e200-vle-mpc5744p` (`github.com/dapperfu/qemu`) |

---

## Design intent

**Problem.** Embedded checkout needs pins, timed stimuli, faults and
repeatable timing — not only a UART “hello”. Commercial SIL tools are
locked to paid seats. Students, contributors and small teams need a free
instrument that can later drive the same claims on the real DEVKIT.

**Intent.** Treat the emulated DEVKIT-MPC5744P like bench gear:

1. Build the **same ELF** you would flash (e200 / VLE LLVM fork, or the
   `mpc5744p-hal` Rust HAL).
2. Boot it in QEMU with the SIL bridge on a Unix socket.
3. Drive, sample, fault, capture and assert from the host in lockstep
   virtual time.
4. Reuse the same stimuli and assertions on the board (HIL) later.

**Non-negotiable boundaries.**

- The harness **never** pokes guest memory or chip registers. Stimuli go
  through board nets → SIUL2 pad mux / GPDI, the same path as a fixture.
- QMP is **lifecycle only** (status / reset / cont / quit). Pin traffic
  stays on the SIL chardev.
- There is **no second pin database** in Rust. Names come from QEMU’s
  `READY` inventory (`conns`, `nets`, `parts`, `pads`).
- UART, CAN and network stay on their existing QEMU backends (`-serial`,
  `canbusN`, SocketCAN / candump). They are not on the SIL socket.
- The **CAN encoder** (`can bridge`, `crates/qsi-can`) is the one
  exception, and a separate path from `canbusN`: it carries CAN as levels
  on a controller's TX and RX pads over the SIL socket and binds its own
  SocketCAN interface. See `docs/can-encoder.md`, including what QEMU
  must still provide before FlexCAN can use it.
- This work is **fork-only**. QEMU does not accept AI-generated
  contributions (`docs/devel/code-provenance.rst`). Do not prepare
  upstream patches from it.

Product story lives in the QEMU tree as `docs/sil.html`, `docs/sil-lab.html`
and `docs/blink6.html`. The protocol authority is
`docs/system/ppc/e200-sil.rst`.

---

## Architecture (two repos)

```
Firmware ELF
    │
    ▼
┌──────────────────────────────────────────────────────────┐
│  QEMU e200 fork  (/projects/qemu)                        │
│                                                          │
│  MCU pads (SIUL2)                                        │
│       ↕                                                  │
│  Board nets (hw/misc/e200_board.c)                       │
│    netlist from plans/devkit-*-nets.tsv                  │
│       ↕                                                  │
│  e200-sil-bridge (hw/misc/e200_sil.c)  JSON Lines v2     │
│       ↕  Unix socket chardev                             │
└──────────────────────────────────────────────────────────┘
    │
    ▼
┌──────────────────────────────────────────────────────────┐
│  qemu-eabivle-sil  (this repo)                           │
│                                                          │
│  qsi-protocol → qsi-client → qemu-sil CLI                │
│                 ↘ qsi-signal (waveforms)                 │
│                 ↘ qsi-capture (VCD/CSV/JSONL/.qsi/.sr)    │
│                 ↘ qsi-test (YAML scenarios + JUnit)      │
└──────────────────────────────────────────────────────────┘
```

Optional parallel path: `scripts/e200_sil.py` in the QEMU tree is a small
Python reference client still used by `tests/e200/sil_harness.py`. Rust
is what the landing page calls the real laboratory instrument.

---

## What this repository does

Workspace crates (edition 2021, rust-version 1.83, Meson does **not**
build them):

| Crate | Role |
| --- | --- |
| `qsi-protocol` | Wire codec only: frame parse, request builders, units. No I/O. |
| `qsi-client` | Async Unix-socket client + READY inventory resolve + thin QMP. |
| `qsi-signal` | Expand PWM / pulse / sine / triangle / saw / ramp; prefer compact `WAVE` when expansion would exceed the bridge deferred queue (4096). |
| `qsi-capture` | Record / convert: JSONL, CSV, VCD, native `.qsi`, Sigrok `.sr`; edge measurements (period, duty, frequency, jitter). |
| `qsi-test` | Load YAML scenarios (version 1, `timebase: simulation` only), run in lockstep, evaluate assertions, write JUnit. |
| `qemu-sil` | CLI binary wiring the above. |

### CLI surface

Global: `--socket` (default `/tmp/sil.sock`), optional `--qmp`.

| Command | Purpose |
| --- | --- |
| `info` | HELLO → print READY summary |
| `pin list\|get\|set\|release\|set-many\|watch` | Digital lab on pads / connectors / nets / parts / LEDs |
| `analog set\|get` | Voltage drive / sample for ADC-side nets |
| `fault inject` | stuck high/low, short gnd/supply, open, contention, analog_out_of_range |
| `capture` | Collect OBSERVEs for a duration; free or `--lockstep`; write by extension |
| `generate pwm\|pulse\|sine\|ramp` | Timed stimuli (`WAVE` or expanded DRIVEs) |
| `convert` | JSONL / `.qsi` → other capture formats |
| `test run` | YAML scenario(s); exit non-zero on fail; optional JUnit |
| `qmp status\|reset\|cont\|quit` | Machine lifecycle on a separate QMP socket |

Example only scenario: `examples/analog_control.yaml` (drives
`net:ADC1_AN6`, asserts an early analog window; does not yet assert the
named PWM output).

---

## What the QEMU side does (still in `/projects/qemu`)

### Layers

1. **MCU pads** — `hw/gpio/mpc57xx_siul2.c` (and MPC5744P wiring): MSCR /
   IMCR, GPDO/GPDI, pad drive / sense.
2. **Board nets** — `hw/misc/e200_board.c`: netlist from
   `plans/devkit-*-nets.tsv` (connectors, LEDs, buttons, pots,
   transceivers, jumpers, level translators). Resolves each node by
   driver class (rails/faults → strong drivers → pot → pulls).
3. **Harness bridge** — `hw/misc/e200_sil.c` (`TYPE_E200_SIL` /
   `e200-sil-bridge`): JSON Lines protocol v2 on the chardev named by
   `-M …,sil=<id>`.

Machines: `devkit-mpc5744p` (primary). Board / SIL types are also the
intended path for later DEVKIT-MPC5748G work (`plans/qemu-mpc5xxx-spc5.md`).

### Protocol (v2) — summary

Authority: `docs/system/ppc/e200-sil.rst`.

- Framing: one JSON object per line, UTF-8, ≤ 65536 bytes; fields `v`,
  `type`, `seq`; QEMU stamps virtual time `t` (ns); replies carry `ref`.
- Harness → QEMU: `HELLO`, `RESET`, `DRIVE`, `SAMPLE`, `FAULT`,
  `CONTINUE`, `WAVE`.
- QEMU → harness: `READY`, `RESET_DONE`, `OBSERVE`, `EDGE_BATCH`, `SYNC`,
  `SAMPLE_RESULT`, `DIAG`, `ACK`, `ERROR`.
- Modes: `free` or `lockstep` (+ `quantum_ns`, optional `observe=batch`).
- `sil-strict=on`: machine waits for HELLO with matching `map_hash` and
  first CONTINUE; stops if the harness disconnects.
- Features advertised include `drive`, `sample`, `fault`, `reset`,
  `lockstep`, `free`, `edge_batch`, `diag`, `wave`, `on_disconnect`,
  `pads`. `PWM_CONFIG` is listed under `unsupported` (no FlexPWM /
  eTimer / eMIOS pin output model yet; firmware GPIO PWM shows as
  OBSERVE edges; harness PWM uses `WAVE` square).

**Important:** QEMU **already implements `WAVE`** (square / sine /
triangle / sawtooth / ramp) as of commit
`76697269af` (`hw/misc: Add SIL WAVE, pad map and on_disconnect hold`).
This client’s comments and error string that say “QEMU has no WAVE yet”
are **stale** and should be cleaned up.

### Fidelity limits (do not paper over)

Ideal drivers within a class; no impedance / rise time; analog digital
threshold ~35 % / 65 % of I/O supply; LEDs are loads only; level
translators are ideal bidirectional; peripheral-owned pads read as
`periph` (UART/CAN data do not appear as pin edges); ADC is an ideal
converter; transceiver / SBC / OpenSDA are routing + idle levels only.
Bridge + board net state is **not migratable**.

### Tests on the QEMU side

- qtest: `tests/qtest/devkit-mpc5744p-sil-test.c`
- End-to-end: `make -C tests/e200 check-sil` (`devkit_sil.c` +
  `sil_harness.py`), strict lockstep under `-icount`, run twice and
  compare logs
- FreeRTOS LED example harness: `tests/e200/freertos_leds.py`

---

## Status: done

- Protocol v2 bridge on `devkit-mpc5744p` with board netlist resolution
- Strict lockstep + free modes, deferred timed DRIVE/FAULT/SAMPLE,
  WAVE schedules, pad inventory in READY, `on_disconnect` release/hold
- Python reference client and `check-sil` determinism test
- Rust workspace broken out: codec, client, capture exporters, signal
  expansion, YAML scenario runner, full CLI tree
- Landing / lab / blink6 HTML docs in the QEMU tree
- Top-level QEMU Makefile still has `qemu-sil` / `check-qemu-sil` /
  `qemu-sil-clippy` / `qemu-sil-clean` help text and an
  `include …/tools/qemu-sil/Makefile.include` (see below — currently
  broken)

## Status: still needs doing

### Integration after the split (blocking)

1. **Wire this repo back to the QEMU tree** — choose one and document it:
   - git submodule at `tools/qemu-sil`, or
   - symlink / `SIL_SRC` override, or
   - drop the QEMU Makefile include and point docs at this repo only.
2. **Fix QEMU docs and Makefile** that still assume in-tree
   `tools/qemu-sil`:
   - `Makefile` line including `tools/qemu-sil/Makefile.include`
   - `docs/system/ppc/e200-sil.rst`
   - `docs/sil.html` (build paths, GitHub link)
3. **Rewrite this repo’s docs for standalone life** — root `README.md`
   (missing), `docs/protocol.md` (broken relative link to
   `e200-sil.rst`), `Makefile` / `Makefile.include` comments that still
   say `tools/qemu-sil`.

### Client correctness / completeness

4. **Drop stale “no WAVE yet” path** — QEMU accepts `WAVE`; update
   `qsi-signal` docs and `qemu-sil` `schedule_wave` error handling to
   treat compact WAVE as the normal overflow path, not a missing feature.
5. **Expand `EDGE_BATCH`** — `qsi-client` currently classifies it as
   `Other` (“Expand later…”); batch lockstep captures need the edges.
6. **`generate pulse`** — currently host-sleep high→low; should use
   timed DRIVE / WAVE with virtual time (and honour delay).
7. **`fault --at` / `--duration`** — simulation-time scheduling is
   incomplete; duration uses host sleep, not virtual time.
8. **Scenario runner** — only `timebase: simulation`, version 1; no
   wall-clock / HIL timebase; expand examples (the analog scenario never
   asserts PWM_OUTPUT).
9. **More scenarios and CI** — no CI config in this repo; add at least
   `cargo test` / clippy / fmt and one smoke against a running QEMU when
   available.

### License

10. **Resolve MIT vs GPL** — root `LICENSE` is MIT; workspace
    `Cargo.toml` says `GPL-2.0-or-later` (matching the QEMU-side SIL
    files). Pick one and make LICENSE, crate licenses and headers agree.
    If this stays a derivative of the QEMU fork’s SIL work, GPL-2.0-or-later
    is the conservative match.

### QEMU bridge / board fidelity (affects what SIL can claim)

From `docs/system/ppc/e200-sil.rst` and `plans/qemu-mpc5744p.md`:

11. Pin muxing still not enforced for LINFlexD / FlexCAN (firmware that
    skips MSCR/IMCR works in QEMU and fails on hardware).
12. Peripheral pin edges: modules that own a pad show as `periph`; UART /
    CAN traffic is not visible as OBSERVE edges.
13. `PWM_CONFIG` / timer PWM *output* at the pins (FlexPWM, eTimer,
    eMIOS) not modelled.
14. Bridge state not migrated.
15. `check-sil` not yet on a VLE image on e200z4251n3; no pad-interrupt
    path in `devkit_crt0.S`.
16. Broader SoC gaps that SIL users will hit: clocks (XOSC/PLLDIG/MC_CGM/
    MC_ME), remaining ADCs, CTU, etc. — see plan open items, not SIL-only.

### Product / HIL follow-through

17. Same YAML / assertions driving the real DEVKIT (OpenSDA / adapters) —
    designed for, not built.
18. Trace replay from a captured file as a plant — called out as not done
    in the plan’s SIL section.
19. MPC5748G board nets + SIL on `devkit-mpc5748g` when that machine
    matures.

---

## How to build and run today

### This repo

```bash
cd /projects/qemu-eabivle-sil
make                 # release binary → target/release/qemu-sil
make check           # cargo test --workspace
make clippy
make fmt             # fmt --check
```

### QEMU (bridge)

```bash
cd /projects/qemu
mkdir -p build-e200 && cd build-e200
../configure --target-list=ppc-softmmu
make -j$(nproc)

./qemu-system-ppc \
  -M devkit-mpc5744p,sil=sil,sil-strict=on \
  -chardev socket,id=sil,path=/tmp/sil.sock,server=on,wait=off \
  -icount shift=4,sleep=off \
  -display none -kernel firmware.elf
```

### Client against a running machine

```bash
/projects/qemu-eabivle-sil/target/release/qemu-sil --socket /tmp/sil.sock info
/projects/qemu-eabivle-sil/target/release/qemu-sil --socket /tmp/sil.sock pin list
/projects/qemu-eabivle-sil/target/release/qemu-sil --socket /tmp/sil.sock pin set part:SW1 high
/projects/qemu-eabivle-sil/target/release/qemu-sil --socket /tmp/sil.sock \
    capture --pins led-red,led-green --duration 2s --output run.vcd --lockstep
/projects/qemu-eabivle-sil/target/release/qemu-sil --socket /tmp/sil.sock \
    test run examples/analog_control.yaml --junit results.xml
```

Python reference (still in QEMU tree):

```bash
scripts/e200_sil.py --socket /tmp/sil.sock --nets plans/devkit-mpc5744p-nets.tsv info
make -C tests/e200 check-sil
```

---

## Key paths

### This repo

| Path | Notes |
| --- | --- |
| `Cargo.toml` | Workspace members + shared deps |
| `Makefile` | Standalone Cargo targets |
| `Makefile.include` | Meant for QEMU top-level include; hardcodes `tools/qemu-sil` |
| `docs/protocol.md` | Short client note; link to `e200-sil.rst` is stale |
| `examples/analog_control.yaml` | Only declarative scenario |
| `crates/qemu-sil/src/{cli,main}.rs` | CLI tree and command implementations |
| `crates/qsi-protocol/src/{frame,request,units}.rs` | Codec |
| `crates/qsi-client/src/{client,inventory,qmp}.rs` | Socket client |
| `crates/qsi-signal/src/lib.rs` | Waveform expansion |
| `crates/qsi-capture/src/` | Writers + `measure` |
| `crates/qsi-test/src/{scenario,assert,junit}.rs` | Scenario runner |

### QEMU fork

| Path | Notes |
| --- | --- |
| `docs/system/ppc/e200-sil.rst` | Protocol authority |
| `docs/sil.html` | Product landing page |
| `docs/sil-lab.html` / `docs/blink6.html` | Worked labs |
| `hw/misc/e200_sil.c` / `include/hw/misc/e200_sil.h` | Bridge |
| `hw/misc/e200_board.c` / `include/hw/misc/e200_board.h` | Net resolution |
| `hw/ppc/devkit_mpc5744p.c` | Machine wiring (`sil`, `sil-strict`, …) |
| `plans/devkit-mpc5744p-nets.tsv` | Netlist source |
| `plans/tools/devkit_nets.py` | Netlist → hash / generated tables |
| `scripts/e200_sil.py` | Python client / stimulus runner |
| `tests/e200/sil_harness.py` / `devkit_sil.c` | Lockstep e2e |
| `tests/qtest/devkit-mpc5744p-sil-test.c` | qtest |
| `plans/qemu-mpc5744p.md` | Broader plan; SIL subsection + open items |

---

## Suggested first work for the next owner

1. Add a root `README.md` that points at this handoff and the QEMU
   protocol doc (absolute GitHub URLs, not `../../../docs/...`).
2. Decide submodule vs docs-only split; repair the QEMU `Makefile`
   include so `make` in a QEMU build tree does not break.
3. Re-test `generate` / compact `WAVE` against current QEMU and remove
   the stale “no WAVE yet” branch.
4. Implement `EDGE_BATCH` expansion in `qsi-client`.
5. Fix pulse and fault timing to virtual time.
6. Align LICENSE with `Cargo.toml`.
7. Grow `examples/` and wire CI.

---

## Policy reminders

- Commits in the QEMU fork follow `CLAUDE.md` / `docs/devel/submitting-a-patch.rst`
  style for this fork: no `Signed-off-by`, `Assisted-by: Claude (Anthropic)`,
  never touch `human.md`.
- This SIL client repo was created with commit message
  “Broken out as a separate project”; treat it as fork-adjacent
  laboratory software, not upstream QEMU.
- Where the DEVKIT board and a manual disagree, the emulator follows the
  board — say so in commit messages and cite
  `Reference: reference/...` on QEMU-side changes.
