# gpio-loopback

Two controllers connected by one digital net.

## Prerequisites

- `QEMU_BIN` pointing at the e200 `qemu-system-e200`
- Firmware ELFs (same images you would flash); set `FIRMWARE_A` / `FIRMWARE_B` or edit paths
- Pin names in the YAML must match each instance's READY inventory

## Run

Edit firmware paths and READY net names in `harness.yaml`, then:

```bash
qemu-harness validate examples/harness/gpio-loopback/harness.yaml
qemu-harness up examples/harness/gpio-loopback/harness.yaml
```
