# gpio-loopback

Two controllers connected by one digital net.

## Prerequisites

- `E200_SIM` pointing at an `e200-sim` binary (or `e200-sim` on `PATH`)
- Firmware ELFs (same images you would flash); set `FIRMWARE_A` / `FIRMWARE_B` or edit paths
- Pin names in the YAML must be names of the board (`qemu-eabivle-sil pin list`)

## Run

Edit firmware paths and net names in `harness.yaml`, then:

```bash
qemu-harness validate examples/harness/gpio-loopback/harness.yaml
qemu-harness up examples/harness/gpio-loopback/harness.yaml
```
