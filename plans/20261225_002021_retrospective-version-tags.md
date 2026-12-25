# Retrospective tags from v0.0.1 to v0.5.2

The repository has 408 commits, no tags, and every crate still says `0.1.0`. [CHANGELOG.md](../CHANGELOG.md) still says nothing has been released. Current `HEAD` is `e8824e5`. You confirmed this line is **v0.5.2**.

Confirmed choices:
- Annotated tags named `v0.0.1` … `v0.5.2`, pushed to `origin`
- Tag current work as v0.5.2 after the version/CHANGELOG commit
- Rewrite [CHANGELOG.md](../CHANGELOG.md) and bump workspace crate versions to `0.5.2`
- Push tags only; no GitHub Releases

Historical tags will point at the commits as they were. Those trees keep crate version `0.1.0`. Only the new tip commit becomes `0.5.2`.

## First working build

- `d3d4cf4` (2026-12-08) is LICENSE only.
- `82bd0db` (2026-12-08 16:20) is the first working build: workspace imported from the QEMU fork, CLI, protocol v2, pin/analog/fault/capture, YAML v1 scenarios, JUnit.

## Proposed tag map

Biggest usable feature on `main` at each step:

- **v0.0.1** `82bd0db` — first working SIL client, split out of the QEMU fork
- **v0.1.0** `293bbd8` — same-day laboratory complete: virtual-time generate/faults, YAML v2, decode/measure/trigger, CAN, HAL, I2C/SPI CLI, CI, docs
- **v0.2.0** `6013f4f` — multi-instance `qemu-harness`, demo YAML, harness docs
- **v0.3.0** `38f8b5d` — scenario I2C/SPI, FlexPWM duty example, HTML docs, `--map-hash` / strict determinism
- **v0.4.0** `f67b6d2` — peripheral pages, FCCU fault targets, `periph_selftest` for eTimer/STM/FCCU/CRC/DMA
- **v0.5.0** `cc4a206` — HDF5 capture, convert, replay, and docs
- **v0.5.1** `d814414` — `--hold`, `serve` JSON-RPC, `--via`, Python `qemu_sil` client, tests in `make check`
- **v0.5.2** new commit after version bump — CSV `uv` column follow-up, logos, and the recorded 0.5.2 version

```mermaid
flowchart LR
  v001["v0.0.1 first client"] --> v010["v0.1.0 lab complete"]
  v010 --> v020["v0.2.0 harness"]
  v020 --> v030["v0.3.0 strict SIL"]
  v030 --> v040["v0.4.0 peripherals"]
  v040 --> v050["v0.5.0 HDF5"]
  v050 --> v051["v0.5.1 serve and Python"]
  v051 --> v052["v0.5.2 versioned tip"]
```

## Work after approval

1. Save this plan under `plans/` and commit only that file.
2. Create annotated tags `v0.0.1` through `v0.5.1` on the commits above, each with a one-line feature message, then push those tags.
3. Rewrite [CHANGELOG.md](../CHANGELOG.md) in Keep a Changelog form, one section per tag, replacing the stale Unreleased/0.1.0 text.
4. Bump every workspace crate from `0.1.0` to `0.5.2` in the 13 [`crates/*/Cargo.toml`](../crates/qemu-sil/Cargo.toml) files, refresh [Cargo.lock](../Cargo.lock), and commit according to the repo atomicity rules.
5. Tag that tip commit `v0.5.2` and push the tag.
6. Leave untracked `test/` example trees, `docs/examples/`, and the dirty submodule out of the release commits.

Debian packaging already reads the CLI crate version, so `make deb` will pick up `0.5.2` after the bump. Packaging filename rules that key off an exact tag will start seeing `v0.5.2` on that commit.

## Open questions

These still affect the map or the tag procedure. Defaults below are what the plan will use unless you change them.

1. Should `v0.0.1` stay on the raw import `82bd0db`, or move to the clippy/fmt-clean snapshot `7d980fb` 30 minutes later?
2. Should `v0.1.0` stay on the end-of-day lab snapshot `293bbd8`, or on the earlier CI/docs merge `2a5ef1f`?
3. Should `v0.4.0` stay on the 2026-12-20 peripheral self-test, or move to the 2026-12-23 example runner `964e276`?
4. Should `v0.2.0` wait for harness docs `6013f4f`, or tag the harness code+examples at `e517b29`?
5. Should annotated tags be signed, or unsigned annotated tags?
6. Should [Cargo.lock](../Cargo.lock) be updated in the same version-bump change as the crate manifests?
7. Should [README.md](../README.md) and [docs/status.html](../docs/status.html) name v0.5.2, or should only CHANGELOG and crate versions change?
8. Should each historical tag be checked out and built, or is tagging from `git log` enough?
9. If a tag is later judged wrong, may it be deleted and moved, including on `origin`?
10. Should patch tags such as `v0.1.1` be added for smaller fixes, or only the eight tags above?
11. Should the untracked example tests under `test/` be committed before `v0.5.2`, or stay out of this release?
12. After `v0.5.2`, should the next development version become `0.5.3` / `0.6.0`, or stay at `0.5.2` until the next release?

## TODOs

- [ ] Save the approved plan to plans/ and commit only that file
- [ ] Create and push annotated tags v0.0.1 through v0.5.1 on the mapped commits
- [ ] Rewrite CHANGELOG.md with one section per retrospective release
- [ ] Bump workspace crate versions and Cargo.lock to 0.5.2
- [ ] Create and push annotated tag v0.5.2 on the versioned tip commit
