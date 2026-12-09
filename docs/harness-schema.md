# Harness YAML schema (version 1)

Canonical **machine** netlist for `qemu-harness`. Connectivity only — not
firmware behaviour.

Human description prefers the signal vocabulary (`boards`, `signals` /
`join`, `media`) in [harness-signals.md](harness-signals.md). Version 1 of
the parser still uses the field names below (`controllers`, `nets`,
`buses`). Schema v2 is not parsed yet; translate with the mapping table on
that page.

## Top level

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `version` | int | yes | Must be `1` |
| `name` | string | yes | Runtime dir under `/tmp/qemu-harness/<name>/` |
| `simulation` | object | no | Defaults to free-running, 1000 ns quantum |
| `controllers` | map | yes | At least one |
| `nets` | map | no | Digital / analog nets |
| `buses` | map | no | SocketCAN only in M01–M04 |
| `capture` | object | no | System-wide export hints |

## `simulation`

| Field | Values | Notes |
| --- | --- | --- |
| `mode` | `free`, `lockstep` (alias fixed-step) | `event` is **refused** |
| `quantum_ns` | positive int | Lockstep barrier size |
| `duration` | string | Optional wall / scenario hint |
| `on_contention` | `error`, `warn`, `continue` | Digital X handling |
| `on_disconnect` | `halt`, `release`, `ignore` | Passed through HELLO |

## `controllers.<id>`

| Field | Notes |
| --- | --- |
| `machine` | QEMU `-M` name (for example `devkit-mpc5744p`) |
| `firmware` | ELF path for owned mode (`-kernel`) |
| `socket` | Optional: attach to existing SIL Unix socket |
| `qmp` | Optional QMP socket when attaching |

## `nets.<id>`

| Field | Notes |
| --- | --- |
| `type` | `digital` or `analog` |
| `endpoints` | List of `controller:net:NAME` (READY names) |

Fan-out: any number of endpoints. Digital resolution uses 0 / 1 / Z / X.

## `buses.<id>`

| Field | Notes |
| --- | --- |
| `type` | Only `socketcan` is implemented; `lin` and others fail validate |
| `interface` | Host iface (for example `vcan0`); must already be up |
| `endpoints` | `controller:canN` |

## `capture`

| Field | Notes |
| --- | --- |
| `format` | Prefer `vcd` |
| `output` | Path written on harness shutdown |
| `nets` | `all` or a subset hint |

## Endpoints

- `ecu_a:net:ENABLE_OUT` — board net / pad from that controller's READY
- `ecu_a:can0` — SocketCAN attachment index for spawn argv

Unknown READY names are rejected when inventories are available at resolve time.
Structural validate checks controller ids and endpoint spelling without QEMU.
