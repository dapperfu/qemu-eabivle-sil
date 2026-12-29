# can-heartbeats

Multiple controllers share the host's `vcan0`: SocketCAN on Linux, vcan-rs on
Windows.

## Host prep (outside the harness; requires privilege)

The harness never creates or deletes CAN interfaces. On Windows, `vcand` and
`vcan-gateway` must be running. On Linux:

```bash
# on the host, as needed:
modprobe vcan
ip link add dev vcan0 type vcan
ip link set up vcan0
```

```bash
qemu-harness validate examples/harness/can-heartbeats/harness.yaml
# requires QEMU_BIN and up vcan0:
qemu-harness up examples/harness/can-heartbeats/harness.yaml
candump vcan0
```
