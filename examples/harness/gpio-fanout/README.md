# gpio-fanout

One controller drives four listeners on a shared digital net (arbitrary endpoints per net).

```bash
qemu-harness validate examples/harness/gpio-fanout/harness.yaml
```

Replace firmware paths and READY net names for your board before `up`.
