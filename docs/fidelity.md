# Fidelity limits

Every result from `qemu-sil` inherits the limits of the QEMU models
behind the SIL bridge. These limits are in QEMU, not in this client. This
repository cannot resolve them. It must not paper over them: when a
measurement depends on one of them, the report has to say so.

The source is
[HANDOFF.md](https://github.com/dapperfu/qemu-eabivle-sil/blob/main/HANDOFF.md)
("Fidelity limits" and
items 11-16), which summarises the
[protocol authority](https://github.com/dapperfu/qemu/blob/9dea69cf2b6a79e272747a6e078de7c7adc479b9/docs/system/ppc/e200-sil.rst)
and `plans/qemu-mpc5744p.md` in the QEMU fork. Status is as of QEMU
`9dea69cf2b`. "Unresolved" means that this repository has no evidence the
limit has been lifted. It has not re-audited the QEMU source for each item.

## Electrical model

| Limit | Status |
| --- | --- |
| Drivers are ideal within a driver class (rails / faults, strong drivers, pot, pulls). There is no impedance and no rise or fall time. | Unresolved |
| Analog-to-digital thresholds are approximate: about 35 % / 65 % of the I/O supply. | Unresolved |
| LEDs are loads only. | Unresolved |
| Level translators are ideal and bidirectional. | Unresolved |
| The ADC is an ideal converter. | Unresolved |
| Transceivers, the SBC and OpenSDA model routing and idle levels only. | Unresolved |

Do not report electrical rise or fall time, impedance or analog accuracy
from SIL captures. Deterministic virtual time does not mean
cycle-accurate physical timing.

## Pins and peripherals

| Limit | Handoff item | Status |
| --- | --- | --- |
| Pads owned by a peripheral read as `periph`. UART and CAN data do not appear as pin edges. | 12 | Unresolved |
| Pin muxing is not enforced for LINFlexD and FlexCAN. Firmware that skips MSCR / IMCR works in QEMU and fails on hardware. | 11 | Unresolved |
| Timer PWM output at the pins (FlexPWM, eTimer, eMIOS) is not modelled. `PWM_CONFIG` is refused as `unsupported`. Firmware GPIO PWM does appear as `OBSERVE` edges. | 13 | Unresolved |
| Broader SoC gaps: clocks (XOSC, PLLDIG, MC_CGM, MC_ME), the remaining ADCs, CTU. | 16 | Unresolved |

## State and verification

| Limit | Handoff item | Status |
| --- | --- | --- |
| Bridge and board-net state is not migratable. A machine with the bridge cannot be saved or migrated (stated in `e200-sil.rst` at `9dea69cf2b`). | 14 | Unresolved |
| `check-sil` has not run on a VLE image on e200z4251n3, and `devkit_crt0.S` has no pad-interrupt path. | 15 | Unresolved |

## Client-side timing limits

These limits are in this repository. They are tracked in
[capabilities.md](capabilities.md#known-issues): `generate pulse` and
`fault inject --duration` use host sleeps (items 6 and 7), and
`EDGE_BATCH` is not expanded (item 5). Do not use their results where
timing matters until they are fixed.
