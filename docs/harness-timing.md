# Harness timing

Synchronization is the hard part of multi-instance SIL. This document states
what M01–M04 implement and what they do **not** claim.

## Modes

| Mode | Behaviour | Use |
| --- | --- | --- |
| Free-running | Controllers run independently; observations forwarded when drained | Interactive bring-up |
| Fixed-step (`lockstep`) | All live controllers CONTINUE to a shared quantum boundary; then nets resolve and inputs apply | Automated functional tests |

`mode: event` (event-synchronized / stop-on-edge across machines) is **not**
implemented and is rejected at validate time.

## Fixed-step loop

```
boundary = 0
loop:
  for each live controller:
    Client::step(until = boundary + quantum_ns)
    drain OBSERVE / EDGE_BATCH (tag with controller id)
  resolve digital/analog nets
  apply DRIVEs with t >= boundary + quantum  # never inject into the past
  boundary += quantum_ns
  append namespaced samples to system capture
```

Delivery delay for a boundary-delivery implementation is up to one quantum.

## Capture

Channels are namespaced as `controller.net` (for example `ecu_a.ENABLE`).
One VCD/JSONL file covers the system so cross-controller latency can be
measured without manually aligning captures.

## CAN and time

Native `vcan` delivery follows host scheduling, not the shared QEMU virtual
clock. Functional CAN integration is supported; deterministic arbitration
timing and accurate bus utilization are **not** claimed. A future deterministic
CAN backend may coordinate frame delivery with simulation time while keeping
`vcan` as the external-tool interface.

## Pause / step / resume

The foreground `qemu-harness up` process owns the scheduler. `pause`,
`step <duration>` and `resume` as separate CLI processes against a daemonized
session are deferred; while `up` runs, the scheduler advances quanta until
Ctrl-C.
