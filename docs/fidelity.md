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
and `plans/qemu-mpc5744p.md` in the QEMU fork. Status was re-checked
against `origin/e200-vle-mpc5744p` at `d2c053f26d` (2026-12-19).
"Unresolved" means that this repository has no evidence the limit has
been lifted; "Resolved" names the QEMU commit that lifted it.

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
| Pads owned by a peripheral read as `periph`. UART and CAN data do not appear as pin edges. | 12 | Partly resolved: FlexCAN puts frames on CAN TX/RX (`d2c053f26d`); LINFlexD data still `periph` |
| Pin muxing is not enforced for LINFlexD and FlexCAN. | 11 | Resolved (`34d19916ed`, `3cfe25c883`) |
| FlexPWM output at the pins. | 13 | Resolved (`e8eddc3b0b`); `PWM_CONFIG` still refused, with an updated reason (`901890c203`) |
| eTimer and eMIOS PWM at the pins. | 13 | Unresolved |
| Broader SoC gaps: MC_ME, MC_RGM, PLLDIG/XOSC, ADC_0/2/3, CTU, eTimer, eDMA, FCCU and the other safety modules, ENET, FlexRay, SENT, Zipwire. MC_CGM registers are modelled. | 16 | Unresolved |

## State and verification

| Limit | Handoff item | Status |
| --- | --- | --- |
| Bridge and board-net state is not migratable. | 14 | Resolved (`a3fceef60f`): the bridge migrates; a *connected* harness still blocks migration and `savevm` |
| `check-sil` on a VLE image and a pad-interrupt path in `devkit_crt0.S`. | 15 | Resolved (`fb1cd2b0b3`, `ca29ebd299`) |

## Client-side timing limits

Items 5–7 (`EDGE_BATCH` expansion, `generate pulse` and
`fault inject --duration` in virtual time) are fixed in this repository
([HANDOFF.md](https://github.com/dapperfu/qemu-eabivle-sil/blob/main/HANDOFF.md)).
CAN bridged through host `vcan` is still scheduled by the host, not the
virtual clock ([gaps.md](gaps.md)).
