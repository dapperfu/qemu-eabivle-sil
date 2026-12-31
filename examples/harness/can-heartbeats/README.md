# can-heartbeats

Multiple controllers share host `vcan0` through the host CAN bridge of `e200-sim`:
SocketCAN on Linux, the vcan-gui broker on Windows.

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
# requires E200_SIM and up vcan0:
qemu-harness up examples/harness/can-heartbeats/harness.yaml
candump vcan0
```
