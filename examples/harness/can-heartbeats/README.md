# can-heartbeats

Multiple controllers share host `vcan0` via QEMU SocketCAN backends.

## Host prep (outside the harness; requires privilege)

The harness never creates or deletes SocketCAN interfaces.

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
