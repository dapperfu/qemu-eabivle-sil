# Requirements traceability

How requirements, code and tests of the e200 SIL laboratory point at each
other (development plan Phase 19).

## Documents

The requirements live in StrictDoc documents under `requirements/`, one
directory per MIL-STD-498 data item. The rendered HTML is committed under
`requirements_html/` and has the same layout.

| Data item | Source | HTML | UIDs |
| --- | --- | --- | --- |
| SSS, System/Subsystem Specification | `requirements/sss/SSS001.sdoc` | `requirements_html/sss/SSS001.html` | SSS001–SSS042 |
| SRS, Software Requirements Specification | `requirements/srs/SRS001.sdoc` | `requirements_html/srs/SRS001.html` | SRS001–SRS083 |
| STD, Software Test Description | `requirements/std/STD001.sdoc` | `requirements_html/std/STD001.html` | STD001–STD083 |

Links run from child to parent: each SRS requirement names the SSS
requirement it allocates, and each STD case names the SRS requirement it
verifies. STD*nnn* verifies SRS*nnn*. To see the whole chain, open
`requirements_html/*/…-TRACE.html` or run `make strictdoc-serve`.

The `.sdoc` files hold no other identifiers, no source paths and no
status beyond `Draft`. The mapping to the plan's identifiers, the
implementing component and the reference records are kept in this file.

## Make targets

| Target | Does |
| --- | --- |
| `make strictdoc-validate` | StrictDoc parse and link check, then `tools/strictdoc/check_taxa.py` (data-item directories, UID form, section UIDs, parent rules, orphans) |
| `make strictdoc-generate` | validate, then write `requirements_html/` |
| `make strictdoc-export` | HTML into `target/strictdoc/export` (no PDF is generated) |
| `make strictdoc-serve` | StrictDoc web UI |
| `make strictdoc-tree` | documents and their UIDs |
| `make strictdoc-init` | create the directories and install the pre-commit hook |
| `make strictdoc-help` | help |

The pre-commit hook (`tools/hooks/pre-commit`, installed by
`make strictdoc-hook`) regenerates the HTML when a `.sdoc` file is staged
or the HTML is stale, and rejects the commit if the generation fails or
leaves `requirements_html/` different from what is staged.

## Plan identifiers

The plan's Phase 19 table proposed `SIL-*` identifiers. The project uses
StrictDoc UIDs (CLAUDE.md, "Identifiers"), so each proposed identifier
became one SRS requirement. Cite the UID, never the old identifier.

| Plan ID | Plan requirement | Plan verification | UID | Test case |
| --- | --- | --- | --- | --- |
| SIL-GPIO-001 | External drive reaches configured GPIO input | End-to-end | SRS004 | STD004 |
| SIL-GPIO-002 | Released open drain permits pull-up | qtest | SRS005 | STD005 |
| SIL-I2C-001 | START decoded correctly | Protocol test | SRS010 | STD010 |
| SIL-I2C-002 | Stuck SDA affects bus | Fault test | SRS012 | STD012 |
| SIL-SPI-001 | CPOL/CPHA honored | Parameterized test | SRS016 | STD016 |
| SIL-SPI-002 | Incorrect mux prevents communication | End-to-end | SRS019 | STD019 |
| SIL-TIME-001 | Pulses use simulation time | Determinism | SRS030 | STD030 |
| SIL-CAP-001 | EDGE_BATCH preserves timestamps | Capture | SRS029 | STD029 |
| SIL-HAL-001 | Unsupported operations return explicit errors | Backend test | SRS055 | STD055 |

The plan lists no other proposed identifiers. The remaining requirements
come from Phases 3–13 and the definition of done.

### Harness plan identifiers (HRN)

The `qemu-harness` design proposed `HRN-001`…`HRN-018`. Those labels are
plan aliases only. StrictDoc UIDs are SSS025–SSS042, SRS066–SRS083 and
STD066–STD083. Cite the UID in code and commits, never `HRN-*`.

| Plan ID | Plan requirement | UID | Test case |
| --- | --- | --- | --- |
| HRN-001 | Separate emulator process per controller | SRS066 | STD066 |
| HRN-002 | No harness-specific firmware changes | SRS067 | STD067 |
| HRN-003 | Pin I/O through modeled interfaces only | SRS068 | STD068 |
| HRN-004 | Arbitrary endpoints per net | SRS069 | STD069 |
| HRN-005 | Architecture-independent connections | SRS070 | STD070 |
| HRN-006 | Pin identities from emulator discovery | SRS071 | STD071 |
| HRN-007 | Conflicting digital drivers diagnosed | SRS072 | STD072 |
| HRN-008 | CAN via host SocketCAN | SRS073 | STD073 |
| HRN-009 | Coordinated events carry virtual timestamps | SRS074 | STD074 |
| HRN-010 | Deterministic fixed-step ordering | SRS075 | STD075 |
| HRN-011 | Controller failure isolation | SRS076 | STD076 |
| HRN-012 | Individual and global controller reset | SRS077 | STD077 |
| HRN-013 | Unified system capture | SRS078 | STD078 |
| HRN-014 | Machine-validatable harness configuration | SRS079 | STD079 |
| HRN-015 | Unattended CI harness smoke | SRS080 | STD080 |
| HRN-016 | Harness requirements traceability | SRS081 | STD081 |
| HRN-017 | Unsupported harness behaviour refused | SRS082 | STD082 |
| HRN-018 | No electrical circuit simulation required | SRS083 | STD083 |

Parent SSS UIDs for the same rows are SSS025–SSS042 (HRN-00*n* → SSS024+*n*).

## Software requirements

*Component* is where the behaviour lives: **client** (this repository),
**bridge** (QEMU fork, `/projects/qemu` branch `e200-vle-mpc5744p`), or
both. The *Implements* comment for a bridge requirement belongs in the
QEMU fork's C source. *Handoff* is what `HANDOFF.md` (2026-12-08) says
about the capability. It has not been checked against the source and
does not establish verification (plan Phase 0).

| UID | Title | Parent | Test | Component | Plan | Handoff |
| --- | --- | --- | --- | --- | --- | --- |
| SRS001 | Lockstep quantum handshake | SSS008 | STD001 | client | 7, 8 | lockstep implemented |
| SRS002 | Names resolved against READY | SSS002 | STD002 | client | 3 | READY resolve implemented |
| SRS003 | Unknown names rejected before sending | SSS002 | STD003 | client | 3 | — |
| SRS004 | External drive reaches a GPIO input | SSS003 | STD004 | bridge, client | 3 | — |
| SRS005 | Released open drain permits the pull-up | SSS003 | STD005 | bridge | 3 | — |
| SRS006 | Pin state reported as received | SSS003 | STD006 | client | 3 | — |
| SRS007 | Edge observation in arrival order | SSS003 | STD007 | client | 3 | — |
| SRS008 | QMP restricted to lifecycle | SSS001 | STD008 | client | 2 (intent) | QMP lifecycle only |
| SRS009 | No serial or network payload on the SIL socket | SSS019 | STD009 | client | 10 | — |
| SRS010 | START decoded | SSS004 | STD010 | client | 4, 12 | absent from handoff |
| SRS011 | Address, data and acknowledge decoded | SSS004 | STD011 | client | 4, 12 | absent from handoff |
| SRS012 | Stuck SDA affects the bus | SSS006 | STD012 | bridge | 4, 6 | absent from handoff |
| SRS013 | I2C transfers on the bus nets | SSS004 | STD013 | bridge, client | 4 | absent from handoff |
| SRS014 | Programmable I2C target | SSS004 | STD014 | bridge, client | 4 | absent from handoff |
| SRS015 | Clock stretching | SSS004 | STD015 | bridge, client | 4 | absent from handoff |
| SRS016 | CPOL and CPHA honoured | SSS005 | STD016 | client | 5, 12 | absent from handoff |
| SRS017 | Frame width not fixed at eight bits | SSS005 | STD017 | client | 5 | absent from handoff |
| SRS018 | Frames attributed to chip selects | SSS005 | STD018 | client | 5 | absent from handoff |
| SRS019 | Incorrect pad routing prevents communication | SSS006 | STD019 | bridge | 5, 6 | absent from handoff |
| SRS020 | MISO fault reaches the guest | SSS006 | STD020 | bridge | 5, 6 | absent from handoff |
| SRS021 | Programmable SPI device | SSS005 | STD021 | bridge, client | 5 | absent from handoff |
| SRS022 | Bus fidelity reported as advertised | SSS006 | STD022 | client | 6 | absent from handoff |
| SRS023 | Request framing | SSS007 | STD023 | client | 7 | codec implemented |
| SRS024 | Malformed input reported, not fatal | SSS007 | STD024 | client | 7 | — |
| SRS025 | Sequence and reference numbers | SSS007 | STD025 | client | 7 | — |
| SRS026 | ERROR replies fail their request | SSS015 | STD026 | client | 7 | — |
| SRS027 | HELLO identity checks | SSS007 | STD027 | client | 7 | — |
| SRS028 | WAVE for waveforms that overflow the queue | SSS010 | STD028 | client | 7, 9 | handoff item 4: stale "no WAVE" path |
| SRS029 | EDGE_BATCH preserves timestamps | SSS013 | STD029 | client | 7, 12 | handoff item 5: classified as Other |
| SRS030 | Pulses use simulation time | SSS008 | STD030 | client | 8 | handoff item 6: host sleep |
| SRS031 | Fault activation and release in virtual time | SSS008 | STD031 | client | 8 | handoff item 7: host sleep |
| SRS032 | No host sleeps for timed behaviour | SSS008 | STD032 | client | 8 | handoff items 6, 7 |
| SRS033 | Repeated runs give identical traces | SSS009 | STD033 | bridge, client | 8 | Python `check-sil` compares two runs |
| SRS034 | Same-time requests keep scenario order | SSS008 | STD034 | client | 8 | — |
| SRS035 | PWM generation parameters | SSS010 | STD035 | client | 9 | expansion implemented |
| SRS036 | Analog waveform values | SSS010 | STD036 | client | 9 | expansion implemented |
| SRS037 | Reproducible seeded noise | SSS010 | STD037 | client | 9 | absent from handoff |
| SRS038 | Analog drive range | SSS010 | STD038 | client | 9 | — |
| SRS039 | Hardware PWM output at the pad | SSS011 | STD039 | bridge | 10 | handoff item 13: not modelled |
| SRS040 | Peripheral-owned pads shown as such | SSS011 | STD040 | client | 10 | handoff item 12 |
| SRS041 | Board identity recorded | SSS012 | STD041 | client | 11, 12 | — |
| SRS042 | Native capture round trip | SSS013 | STD042 | client | 12 | `.qsi` writer implemented |
| SRS043 | Lossy conversions reported | SSS013 | STD043 | client | 12 | — |
| SRS044 | Edge measurements in virtual time | SSS013 | STD044 | client | 12 | `measure` implemented |
| SRS045 | Captures read by external tools | SSS013 | STD045 | client | 12 | — |
| SRS046 | Version 1 scenarios still run | SSS014 | STD046 | client | 13 | v1 implemented |
| SRS047 | Missing capabilities skip, never pass | SSS015 | STD047 | client | 13 | — |
| SRS048 | Assertions evaluated in their window | SSS014 | STD048 | client | 13 | — |
| SRS049 | JUnit report matches results | SSS014 | STD049 | client | 13 | JUnit implemented |
| SRS050 | Scenario backend chosen at run time | SSS020 | STD050 | client | 13, 15 | handoff item 17: not built |
| SRS051 | Trace replay timing | SSS021 | STD051 | client | 14 | handoff item 18: not built |
| SRS052 | Closed-loop synchronisation API | SSS021 | STD052 | client | 14 | absent from handoff |
| SRS053 | Client state on harness reset | SSS022 | STD053 | client | 16 | — |
| SRS054 | Migration with the bridge refused | SSS022 | STD054 | bridge | 16 | handoff item 14: not migratable |
| SRS055 | Unsupported operations return explicit errors | SSS015 | STD055 | client | DoD | — |
| SRS056 | Regression outcomes distinguished | SSS023 | STD056 | client | 18 | handoff item 9: no CI |
| SRS057 | Client builds without QEMU | SSS017 | STD057 | client | 1 | — |
| SRS058 | No firmware cooperation | SSS016 | STD058 | bridge, client | 2 (intent) | — |
| SRS059 | Reference comments on hardware-dependent code | SSS018 | STD059 | bridge | 2, 19 | — |
| SRS060 | CAN frame coding | SSS024 | STD060 | client | CAN | — |
| SRS061 | CAN frames cross between SocketCAN and the pads | SSS024 | STD061 | client | CAN | — |
| SRS062 | CAN arbitration and error signalling | SSS024 | STD062 | client | CAN | — |
| SRS063 | CAN encoder timing limits | SSS024 | STD063 | client | CAN | — |
| SRS064 | CAN frames decoded from a recorded pad | SSS024, SSS013 | STD064 | client | CAN | — |
| SRS065 | Bridged CAN frames logged | SSS024, SSS013 | STD065 | client | CAN | — |
| SRS066 | Separate emulator process per controller | SSS025 | STD066 | harness | HRN-001 | — |
| SRS067 | No harness-specific firmware changes | SSS026 | STD067 | harness | HRN-002 | — |
| SRS068 | Pin I/O through modeled interfaces only | SSS027 | STD068 | harness | HRN-003 | — |
| SRS069 | Arbitrary endpoints per net | SSS028 | STD069 | harness | HRN-004 | — |
| SRS070 | Architecture-independent connections | SSS029 | STD070 | harness | HRN-005 | — |
| SRS071 | Pin identities from emulator discovery | SSS030 | STD071 | harness | HRN-006 | — |
| SRS072 | Conflicting digital drivers diagnosed | SSS031 | STD072 | harness | HRN-007 | — |
| SRS073 | CAN via host SocketCAN | SSS032 | STD073 | harness | HRN-008 | — |
| SRS074 | Coordinated events carry virtual timestamps | SSS033 | STD074 | harness | HRN-009 | — |
| SRS075 | Deterministic fixed-step ordering | SSS034 | STD075 | harness | HRN-010 | — |
| SRS076 | Controller failure isolation | SSS035 | STD076 | harness | HRN-011 | — |
| SRS077 | Individual and global controller reset | SSS036 | STD077 | harness | HRN-012 | — |
| SRS078 | Unified system capture | SSS037 | STD078 | harness | HRN-013 | — |
| SRS079 | Machine-validatable harness configuration | SSS038 | STD079 | harness | HRN-014 | — |
| SRS080 | Unattended CI harness smoke | SSS039 | STD080 | harness | HRN-015 | — |
| SRS081 | Harness requirements traceability | SSS040 | STD081 | harness | HRN-016 | — |
| SRS082 | Unsupported harness behaviour refused | SSS041 | STD082 | harness | HRN-017 | — |
| SRS083 | No electrical circuit simulation required | SSS042 | STD083 | harness | HRN-018 | — |

## Hardware-dependent requirements

Phase 19 asks each hardware-dependent requirement to record its
reference document, revision, section and table, its source, its tests,
its verification status and its fidelity limits. Citations below are
taken from the QEMU fork's `Reference:` comments (SRS059); they are not
fabricated here. Schematics remain as named in the DEVKIT plans until a
revision-stamped PDF is listed under `reference/`.

| UID | Reference (document, revision, section, table) | Source (function or block) | Tests | Verification | Known fidelity limits |
| --- | --- | --- | --- | --- | --- |
| SRS004 | MPC5744PRM Rev. 6 ch. 16 (SIUL2); pin mux Table 4-7 (cited in `mpc57xx_siul2.c`) | `hw/misc/e200_board.c`; `hw/gpio/mpc57xx_siul2.c` | STD004; qtest SIUL2 | unit/qtest | ideal drivers, no rise time; digital threshold about 35 % / 65 % of I/O supply |
| SRS005 | DEVKIT-MPC5744P netlist / schematic pulls (board plans) | `hw/misc/e200_board.c` driver classes | STD005 | partial | ideal pulls, no impedance |
| SRS010–SRS015 | Host bit-bang + optional `e200-lab-i2c` (no on-SoC I2C module on 5744P SIL path) | `qsi-backend-sil` `SilI2c`; `hw/misc/e200_lab_i2c.c` | STD010–STD015; backend i2c tests | unit | edge timing as modelled; host register devices at transaction fidelity |
| SRS016–SRS021 | MPC5744PRM DSPI + SIUL2 MSCR/IMCR (cited with DSPI/SIUL2 models) | `hw/ssi/mpc57xx_dspi.c`; `SilSpi` | STD016–STD021; dspi/bus qtests | unit/qtest | bit-bang and DSPI pad routing as modelled |
| SRS039 | MPC5744PRM FlexPWM (`reference/MPC5744PRM.pdf`, cited in `mpc5744p_flexpwm.c`) | `hw/timer/mpc5744p_flexpwm.c` pad outs | STD039; `mpc5744p-flexpwm-test` | qtest | harness `PWM_CONFIG` opcode still unsupported; firmware FlexPWM at pads |
| SRS054 | QEMU migration (not silicon) | `hw/misc/e200_sil.c` | STD054; sil-test | qtest | bridge/board-net migration refused or handled per bridge merge |

## Citing UIDs in code

The requirement text stays in the `.sdoc` file; code carries only the
UID. Cite the latest UID of a succession chain (the one no newer
requirement in the series names as its Parent). Copy the UID exactly:
`SRS004`, never `SRS-004` or `srs004`.

Production code uses `Implements`; tests use `Verifies`. A test that is
a specific STD case also cites the STD UID. Fixtures and helpers get
neither.

### Rust

CLAUDE.md's rule for other languages: the comment line contains exactly
`Implements: <UID>` or `Verifies: <UID>`. Use a plain `//` line comment,
one UID per line, directly above the `fn` line: after the `///` doc
comment and after any attributes. Function names below are
illustrative.

```rust
/// Expand an EDGE_BATCH into its OBSERVE events.
// Implements: SRS029
pub fn expand_edge_batch(batch: &EdgeBatch) -> Vec<Observe> {
```

```rust
#[test]
// Verifies: SRS029
// Verifies: STD029
fn edge_batch_keeps_timestamps_and_order() {
```

A function that satisfies several requirements carries one line per UID.
A requirement about a whole module gets one `// Implements: SRSnnn` line
in the file's header comment, not one per function.

### C (QEMU fork)

```c
/* Implements: SRS005 */
static void board_net_example(void)
```

The comment goes after any Doxygen block, immediately before the
definition.

### Finding the links

```bash
git grep -n "Implements: SRS029"
```

```bash
git grep -n "Verifies: SRS029"
```

```bash
git grep -nE "(Implements|Verifies): SRS[0-9]+"
```

```bash
git log --grep=SRS029
```

## Commit messages

Every commit names the requirements it completes in a `Requirements:`
section before the `-----` separator, one line each:
`- <Specifies|Implements|Verifies> <UID>: <one-line statement>`, or
`- None`. Code that implements a requirement and its `Implements`
comment land in the same commit.

## Changing a requirement

A numbered requirement is never edited, renumbered or deleted. A change
is a new requirement with the next free number in its series and a
Parent link to the one it replaces; a later change extends the chain
from the latest UID. Code comments then move to the new UID in the same
commit as the behaviour change. Run `make strictdoc-generate` and commit
the `.sdoc` with `requirements_html/`.

## Not captured as software requirements

- Definition of done "License and repository documentation are
  consistent": a documentation and provenance task (handoff item 10), not
  behaviour of the software.
- Definition of done "DEVKIT-MPC5748G functionality is verified": covered
  by SSS012 at system level; its software requirements wait for the
  MPC5748G board model (handoff item 19).
- Plan Phases 15 to 18 and 20 beyond what SRS050, SRS054 and SRS056
  cover: outside the Phase 3–13 scope of this version.
