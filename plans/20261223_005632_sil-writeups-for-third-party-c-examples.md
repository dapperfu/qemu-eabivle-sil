# SIL write-ups for the third-party C examples

## Request

For every C example in `third-party/DEVKIT-MPC5744P-Examples/examples/`:

- Evaluate its `.elf` under the system `qemu-system-ppc`
  (`/opt/e200-toolchain/bin/qemu-system-ppc`, powerpc-vle-qemu 11.1.92,
  git 7dc6247bc1, dirty), `-M devkit-mpc5744p`.
- Write a professional report of the SIL test for the peripheral under test,
  with actual result data and the command lines to repeat it.
- All reports in `docs/examples/index.html`, one shared theme CSS.
- Tests in `test/`, mirroring the examples tree 1:1, for example
  `examples/basics/Hello_World` -> `test/basics/Hello_World/hello_world.sh`
  (driver) and `.py` (checks).
- Where a peripheral is not modelled, implement it in the QEMU fork
  (`/projects/qemu/qemu-powerpc-e200-eabi`, branch e200-vle-v3).
- Record every QEMU change for evaluation in `qemu_upstream.md`.

## Baseline (2026-12-23 survey, 3 s virtual, `tests/sil_survey.py`)

35 C images built (`make` in the examples root, LLVM toolchain, exit 0).

- Ran to the end of the window (23): Hello_World, Hello_World_PLL,
  Hello_World_PLL_Interrupt, Hello_World_FreeRTOS, Blink5, Heartbeat,
  HeartBeatCAN, Heartbeats-cursor, TickBench, RGB_LED_Blink, 20Square,
  LINFlexD_UART, LINFlexD_LIN_Master, LINFlexD_LIN_Slave, SPI, SPI_DMA,
  SIUL_RegisterProtection, Benchmark, Benchmark_EWL, Buttons_Pot_CAN,
  Fault_Manager, FreeRTOS_XCP, LED_Blink_XCP, Turn_Signal.
  "Ran" is not "passed": each still needs its pass criteria checked.
- Hit the 120 s wall-clock limit (11): eTimer, eTimer_Freq_Measurement,
  TSENS, SGEN_FlexPWM, ADC, FlexCAN, FCCU, FLASH_ECC_Error_Injection,
  XBIC_DMA, eDMA, LP_STOP. Cause not yet known for each; ADC and FlexCAN
  passed on 2026-12-09, so a regression or a missing `vcan0` is suspected.
- The QEMU fork already carries models for MC_ME, CGM, FCCU, MEMU, EIM,
  XBIC, SGEN, WKPU, eDMA, DMAMUX, CRC since the `SIL_BLOCKING.md` survey,
  so B1-B16 there must be re-checked, not assumed.
- The QEMU tree has uncommitted changes that are not from this session
  (`hw/net/can/mpc5744p_flexcan.c`, its header and qtest). They will not
  be touched or committed without the owner's say.

## TODO

- [x] Answer the questions below.
- [ ] Diagnose each of the 11 time-outs (QEMU log, `-d unimp`, PC symbol
      via gdbstub) and classify: harness, model gap, or firmware wait.
- [ ] Define pass criteria per example from its source and README.
- [ ] Write `test/<category>/<Example>/<example>.sh` + `.py` per example,
      one commit each.
- [ ] Implement missing QEMU behaviour, one QEMU commit per model change,
      with a qtest; add an entry to `qemu_upstream.md` per change.
- [ ] Rebuild QEMU and install it as the system `qemu-system-ppc`
      (needs the user's go-ahead: it replaces a system binary).
- [ ] Run every test, capture result data under `docs/examples/data/`.
- [ ] Write `docs/examples/index.html` and `docs/examples/examples.css`.
- [ ] Link the report from `docs/index.html` and `mkdocs.yml` if used.

## Questions

1. QEMU changes: commit them to the fork (`e200-vle-v3`) and push, or only
   describe them in `qemu_upstream.md` as patches for you to apply? The
   README says this fork is not for upstream QEMU; should
   `qemu_upstream.md` mean "upstream of this repo (the fork)" or real
   upstream QEMU?
2. "Use the system installed qemu-system-ppc" vs. "implement missing
   peripherals": after a model change, may I rebuild and reinstall
   `/opt/e200-toolchain/bin/qemu-system-ppc`, or should tests take a
   `QEMU=` override and the report state which binary produced the data?
3. The uncommitted FlexCAN changes in the QEMU tree: yours, in progress?
   Build on top of them, stash, or leave the tree alone?
4. Scope: all 35 C images, including the duplicates (Heartbeats-cursor,
   Benchmark_EWL) and RGB_LED_Blink (under `basics/` but not in the
   category listing)? Rust and `llvm-ir` excluded?
5. Test layout: `test/` mirrors `examples/` without the `examples/` prefix
   (`test/basics/Hello_World/`), file stem in snake_case
   (`hello_world.sh`, `hello_world.py`)? The repo already has Python
   tests under `crates/`; should these be pytest-collectable?
6. Test driver: reuse `tests/sil_survey.py` from the examples submodule,
   or the `qemu-sil` scenario runner of this repo (YAML scenarios,
   JUnit)? The latter matches this repo; the former already handles
   serial1 and CAN.
7. CAN examples need a SocketCAN `vcan0`. Creating it needs root
   (`ip link add vcan0 type vcan`). Will CI and your machine have it, or
   should CAN tests skip with a reason when it is absent?
8. SPI and SPI_DMA need header-pin jumper wires between DSPI_1 and DSPI_2
   (B14). Acceptable to add a board-level "wires=" property to the
   machine, or report them as not testable?
9. Several examples cannot be judged on QEMU at all (FLASH_ECC over-
   programming, LP_STOP power numbers, TSENS absolute temperature,
   Benchmark timing). Report as "behaviour verified, value not
   representative", or attempt a fuller model?
10. Pass/fail authority: may a report say PASS from SIL alone, or must it
    say "SIL result, to be correlated on hardware" (as
    `docs/fidelity.html` suggests)?
11. Safety framing: the safety examples (FCCU, ECC, XBIC, register
    protection) touch IEC 61508/ISO 26262 topics. No regulation is named
    for this repo; confirm none applies, so the reports stay descriptive.
12. Commit rules: `CLAUDE.md` and `.claude/rules/` disagree (user.name
    "Cursor.sh" vs "Claude Code"; bullet format vs three-sentence tilde
    format; requirements committed with code vs before it). I will follow
    `.claude/rules/` as the more specific set unless you say otherwise.
13. StrictDoc: this repo has `requirements/`. Add SRS/STD entries for
    these example tests, or keep them out of the requirements tree?
14. Report style: one long `index.html` with a section per example, or an
    index plus one page per example under `docs/examples/`? Reuse
    `docs/style.css` as the theme or a new `docs/examples/examples.css`?

## Answers (2026-12-23)

1. QEMU changes are committed to the fork's `e200-vle-v3` branch;
   `qemu_upstream.md` lists them for evaluation.
2. I rebuild QEMU in the fork's build tree; the user installs it as the
   system `qemu-system-ppc`. Tests default to the system binary and take
   `QEMU=` to point at the fresh build until it is installed.
3. Build on top of the uncommitted FlexCAN changes.

Defaults taken for 4-14 (no answer given): all 35 C images, no Rust or
llvm-ir; `test/<category>/<Example>/<snake>.sh` + `.py`; shared Python
runner in `test/lib/`; CAN tests skip when `vcan0` is absent; SIL results
are labelled "SIL, to be correlated on hardware"; no regulation applies;
`.claude/rules/` governs commits; no StrictDoc entries; one
`docs/examples/index.html` with `docs/examples/examples.css`.
