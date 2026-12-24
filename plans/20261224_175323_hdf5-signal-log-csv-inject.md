# HDF5 signal log, CSV export, and inject

## What exists today

The Rust CLI already captures board signals in virtual time and writes JSONL, CSV (event or wide `--interval`), VCD, `.qsi`, and Sigrok. [`replay`](crates/qemu-sil/src/replay.rs) already plays CSV, JSONL, `.qsi`, and VCD onto READY names through a mapping YAML. There is no HDF5 path.

CSV today is either one row per change ([`write_event_csv`](crates/qsi-capture/src/csv_out.rs)) or a wide grid when `--interval` is set ([`write_wide_csv`](crates/qsi-capture/src/csv_out.rs)). Replay maps `part:SW1` as digital 0/1; POT travel 0–4095 on `part:RV1` is not a mapping kind yet. Analog POT inject already works as volts on `net:ADC1_AN6` ([`examples/replay/pot_sweep_map.yaml`](examples/replay/pot_sweep_map.yaml)).

Python [`test/lib/silrun.py`](test/lib/silrun.py) records edges in memory and writes JSON under `docs/examples/data/`. It does not write HDF5 or CSV.

Harness multi-controller capture stays out of this change.

## Chosen layout (from your answers)

- Files: HDF5 `.h5` / `.hdf5`, readable with Python `h5py` and MATLAB `h5read`.
- Time: native OBSERVE timestamps by default; optional uniform grid from `--sample-rate` or `--interval`.
- Layout: one shared `/t` (seconds) and `/t_ns`, plus a copy of the time vector on every signal.
- CSV: keep both existing layouts; when a sample rate or interval is set, HDF5 and wide CSV share that grid.
- Inject: `qemu-eabivle-sil replay capture.h5 --map mapping.yaml` onto any READY name, including GPIO, analog nets, and the POT.
- POT units: mapping decides `part:RV1` raw 0–4095 or `net:ADC1_AN6` in volts.
- Library: pure-Rust HDF5 so `make` still needs only Cargo. Pin `hdf5-writer` and `hdf5-reader` at **0.12.1** (MSRV 1.81). Later 0.13 needs Rust 1.85; this workspace is 1.83. Do not use `hdf5-pure` / `rust-hdf5` (MSRV 1.89).
- Scope: Rust CLI **and** Python `silrun`. Not `qemu-harness`.

```mermaid
flowchart LR
  qemu[QEMU_SIL_OBSERVE]
  capture[qsi_capture]
  h5[run.h5]
  csv[run.csv]
  py[Python_h5py]
  mat[MATLAB_h5read]
  replay[replay_map]
  pins[READY_pins_and_POT]
  qemu --> capture
  capture --> h5
  capture --> csv
  h5 --> py
  h5 --> mat
  h5 --> replay
  csv --> replay
  replay --> pins
```

## HDF5 schema

Root attributes: `board`, `rev`, `soc`, `map_hash` (SRS041), `time_unit=s`, `time_mode` (`native` or `uniform`), `sample_rate_hz` when uniform, `quantum_ns` when known.

Datasets:

- `/t` float64 seconds, `/t_ns` int64 virtual nanoseconds (shared).
- `/signals/<sanitized_name>/t`, `/t_ns`, `/y`.
- Signal attributes: `ready_name`, `kind` (`digital` / `analog` / `raw`), `unit` (`logic`, `uV`, `V`, or `raw`).

Native mode: each signal’s time vector is its own event times; `/t` is the sorted union of those times. Uniform mode: every signal’s time vector equals `/t`, values held (zero-order hold) on the grid; report overwritten edges the same way wide CSV does (SRS043).

MATLAB group names cannot contain `:`. Store the READY name in `ready_name` and use a sanitized group (`net_LED_RED`). Replay mapping `source` accepts either the group name or the READY name.

Digital `y` is 0/1. Analog capture stores microvolts in `y` with `unit=uV`, matching the rest of the client. Inject mapping still converts with `unit: V` as today.

## Implementation

### 1. Requirements (immutable UIDs; next free numbers)

Add successor/new requirements; do not edit existing STATEMENT text.

- [requirements/sss/SSS001.sdoc](requirements/sss/SSS001.sdoc): **SSS043** (Parent SSS013) capture in HDF5 with time vectors; **SSS044** (Parent SSS021) replay HDF5 onto board signals.
- [requirements/srs/SRS001.sdoc](requirements/srs/SRS001.sdoc): **SRS086** HDF5 layout; **SRS087** native vs uniform time; **SRS088** CSV companion when a grid is requested; **SRS089** replay reads `.h5`; **SRS090** mapping `kind: raw` for `part:RV1` 0–4095; **SRS091** `silrun` writes the same HDF5/CSV layout.
- Matching **STD086–STD091** in [requirements/std/STD001.sdoc](requirements/std/STD001.sdoc).
- Run `make strictdoc-validate` and `make strictdoc-generate`; commit `.sdoc` with `requirements_html/`.
- Update [docs/traceability.html](docs/traceability.html), [docs/what-it-supports.html](docs/what-it-supports.html), [docs/capabilities.html](docs/capabilities.html), [docs/architecture.html](docs/architecture.html).

### 2. Capture writer and reader in `qsi-capture`

- Add [crates/qsi-capture/src/hdf5.rs](crates/qsi-capture/src/hdf5.rs): `write_hdf5`, `read_hdf5`.
- Dispatch `.h5` and `.hdf5` from [`export_capture`](crates/qsi-capture/src/export.rs). If `--interval` or `--sample-rate` is set, resample; otherwise native timestamps.
- [`write_capture`](crates/qemu-sil/src/capture.rs) already passes those flags; HDF5 reuses them. `--sample-rate` today is Sigrok-only; for HDF5/CSV it also selects the uniform grid (`interval_ns = 1e9 / Hz`).
- Extend [`convert`](crates/qemu-sil/src/main.rs) so a JSONL/`.qsi` capture can be written as `.h5` or `.csv`.
- Unit tests: round-trip native and uniform files; per-signal `t` length equals `y`; shared `/t` is the union (native) or the grid (uniform); loss report on resample. Mark `Implements` / `Verifies` with the new UIDs.
- Workspace dependency in [Cargo.toml](Cargo.toml) and [crates/qsi-capture/Cargo.toml](crates/qsi-capture/Cargo.toml). Keep `unsafe_code = "forbid"` on `qsi-capture`; the HDF5 crates may use unsafe internally.

### 3. Replay inject, including POT raw

- [`load_trace`](crates/qsi-test/src/replay.rs) accepts `.h5` / `.hdf5`. Each `/signals/*/ ` group becomes a channel named by `ready_name` (fallback: group name), using that signal’s own `t` and `y`.
- Add `ChannelKind::Raw` and `Point::Raw(i64)`. Mapping example:

```yaml
channels:
  - source: RV1
    pin: part:RV1
    kind: raw          # 0..4095; refuse outside that range
  - source: pot_v
    pin: net:ADC1_AN6
    kind: analog
    unit: V
  - source: LED_RED
    pin: net:LED_RED
    kind: digital
```

- Digital `part:SW1` stays 0/1 `Op::Raw` as today. `kind: raw` emits `Op::Raw` with the integer sample (ZOH; linear optional on the quantum grid).
- Example files: `examples/replay/pot_from_h5_map.yaml` plus a tiny fixture `.h5` generated by the unit test, not committed as a binary unless a golden file is needed.
- Dry-run: `replay capture.h5 --map ... --dry-run` prints the schedule.

### 4. Python `silrun`

Keep `silrun` on the stdlib plus optional tools. After a run, write beside the JSON record (or under `SIL_DATA_DIR`):

- event CSV always (stdlib `csv`);
- wide CSV when `SIL_SAMPLE_HZ` or `SIL_INTERVAL_NS` is set;
- HDF5 when the built CLI exists: dump the run’s edges as JSONL and call `qemu-eabivle-sil convert ... --output run.h5` so Python and Rust share one writer. If the CLI is missing, write CSV and skip HDF5 with a named reason (do not fail the example test).

Add `silrun.load_h5_stimulus(path, mapping)` that reads `/signals` and returns `steps` of `{t_ms, drive, value}` or analog `mv` for a later `Run`. Document inject of a recorded POT sweep back onto `part:RV1` / `net:ADC1_AN6`.

Use [test/applications/Buttons_Pot_CAN_MPC5744P/buttons_pot_can_mpc5744p.py](test/applications/Buttons_Pot_CAN_MPC5744P/buttons_pot_can_mpc5744p.py) as the worked example (SW1, SW2, RV1, LEDs).

### 5. Docs and CLI help

Document:

```bash
sil capture --pins net:LED_RED,net:ADC1_AN6,part:RV1 --duration 2s \
    --output run.h5 --lockstep
sil capture --pins net:LED_RED --duration 2s --sample-rate 1kHz \
    --output run.h5 --lockstep
sil convert run.jsonl --output run.csv
sil replay run.h5 --map examples/replay/pot_from_h5_map.yaml --dry-run
```

Python:

```python
import h5py
f = h5py.File("run.h5")
t = f["signals/net_ADC1_AN6/t"][:]
y = f["signals/net_ADC1_AN6/y"][:]
```

MATLAB:

```matlab
t = h5read("run.h5", "/signals/net_ADC1_AN6/t");
y = h5read("run.h5", "/signals/net_ADC1_AN6/y");
```

CSV remains available as `capture --output run.csv` and wide CSV with `--interval`.

## Verification

- `make check` and `make check-replay`.
- Unit tests for HDF5 write/read, CSV companion grid, replay schedule from `.h5`, raw POT range refusal.
- Optional: if `python3 -c "import h5py"` works, a small test opens a written file; skip with a named reason if h5py is absent (SSS023). MATLAB is not required in CI.
- `make check-sil` only if `QEMU_BIN` is present.

## Out of scope

- `qemu-harness` system capture.
- MATLAB `.mat` files.
- Guest-memory or XCP logging (SSS001: board signals only).
- Changing firmware.

## Execution notes

After approval, save this plan as `plans/<YYYYMMDD_HHMMSS>_hdf5-signal-log-csv-inject.md` and commit that file alone before any code change. Then one atomic commit per file (or per allowed exception), with StrictDoc UIDs in commit messages. This laboratory is not safety-related software (SSS safety section).

## TODOs

- [x] Save the approved plan under plans/ and commit that file alone before implementation
- [ ] Add SSS043/SSS044, SRS086-SRS091, STD086-STD091; validate and generate StrictDoc HTML
- [ ] Implement qsi-capture HDF5 write/read, export dispatch, sample-rate grid, and unit tests
- [ ] Wire capture/convert --output .h5 and CSV companion; update CLI help
- [ ] Teach replay to read .h5 and mapping kind raw for part:RV1; add example map
- [ ] Export silrun runs to CSV/HDF5 and add HDF5 stimulus load for pin/POT inject
- [ ] Update docs/traceability and format docs; run make check and check-replay
