# **QEMU Harness: Virtual System Integration Laboratory**

**Proposed executable:** `qemu-harness`\
**Parent project:** [qemu-eabivle-sil](https://github.com/dapperfu/qemu-eabivle-sil?utm_source=chatgpt.com)\
**Implementation language:** Rust\
**Domain:** Distributed embedded system software-in-the-loop (SIL) simulation

## **1. Design intent**

Where `qemu-sil` provides a virtual electronics laboratory for an individual embedded controller, `qemu-harness` provides the virtual breadboard, wiring harness and communications infrastructure that connects multiple controllers into a functioning system.

Each controller executes its own independently compiled firmware in its own QEMU instance. The controllers do not need to know that they are running in an emulated environment or that the other controllers are virtual.

The guiding principle is:

> If two physical development boards can be connected together with a jumper wire, their emulated equivalents should be connectable through a harness configuration file.

The existing `qemu-eabivle-sil` project is particularly well suited to this extension. It already uses a versioned JSON Lines protocol over Unix sockets, discovers pins through the QEMU `READY` inventory, and interacts with board nets and MCU pads rather than manipulating guest registers or memory.&#x20;

[image](https://www.google.com/s2/favicons?domain=https://github.com\&sz=32)

GitHub



`qemu-harness` should build upon that infrastructure rather than introduce a competing interface.

## **2. System architecture**

SIL IPC

SocketCAN

Virtual peripherals

| Component              | Physical equivalent                      |
| ---------------------- | ---------------------------------------- |
| QEMU instance          | Embedded controller or development board |
| Firmware ELF           | Flashed application                      |
| SIL bridge             | Development board connectors             |
| `qemu-harness`         | Wiring harness or breadboard             |
| Virtual net            | Jumper wire                              |
| `vcan0`, `vcan1`, etc. | Separate CAN networks                    |
| Virtual peripheral     | Sensor, actuator or external IC          |
| `qemu-sil`             | Laboratory test equipment                |
| VCD capture            | Logic analyzer                           |
| Time coordinator       | Shared simulation timebase               |

Each QEMU instance shall retain its own CPU architecture, memory map, interrupt controller, peripheral implementations and firmware.

There shall be no requirement to combine firmware ELFs or modify the firmware to accommodate the harness.

## **3. Harness configuration**

The primary interface shall be a declarative YAML file. This file is effectively the virtual wiring diagram and bill of materials for an embedded system.

```
version: 1
name: distributed-control-system

simulation:
  mode: lockstep
  quantum_ns: 1000
  duration: 10s
  on_contention: error
  on_disconnect: halt

controllers:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: firmware/controller_a.elf

  ecu_b:
    machine: devkit-mpc5744p
    firmware: firmware/controller_b.elf

  ecu_c:
    machine: devkit-mpc5748g
    firmware: firmware/controller_c.elf

nets:
  enable:
    type: digital
    endpoints:
      - ecu_a:net:ENABLE_OUT
      - ecu_b:net:ENABLE_IN
      - ecu_c:net:ENABLE_IN

  acknowledgement:
    type: digital
    endpoints:
      - ecu_b:net:ACK_OUT
      - ecu_a:net:ACK_IN

  throttle:
    type: analog
    endpoints:
      - ecu_a:net:ANALOG_OUT
      - ecu_b:net:ADC_IN

buses:
  powertrain:
    type: socketcan
    interface: vcan0
    endpoints:
      - ecu_a:can0
      - ecu_b:can0
      - ecu_c:can0

  diagnostic:
    type: socketcan
    interface: vcan1
    endpoints:
      - ecu_a:can1
      - ecu_c:can1

capture:
  format: vcd
  output: system.vcd
  nets: all
```

The pin names above are illustrative. Actual names shall be resolved against the inventory advertised by each QEMU instance. No independent pin database shall be maintained by `qemu-harness`.

The configuration shall describe **connectivity, not firmware behavior**. The firmware remains responsible for configuring GPIO direction, peripheral multiplexing and interrupt behavior.

## **4. Virtual wiring engine**

The harness should internally represent the system as a graph of endpoints and nets, rather than a collection of point-to-point message forwarding rules.

This allows a single output to drive any number of inputs, just as on a breadboard.

### **Interactive virtual breadboard**

Logic LOW

Drive GPO HIGH

A.GPO

# **0**

B.GPI

# **0**

C.GPI

# **0**

Illustration of logical signal propagation, not a live QEMU instance.

### **4.1 Supported connections**

| Connection          | Implementation                   | Priority |
| ------------------- | -------------------------------- | -------- |
| GPO → GPI           | Digital net                      | P0       |
| GPO → multiple GPI  | Shared digital net               | P0       |
| Bidirectional GPIO  | Resolved digital net             | P0       |
| PWM → digital input | Timestamped digital edges        | P0       |
| Analog output → ADC | Ideal voltage value              | P0       |
| CAN / CAN FD        | SocketCAN `vcan#`                | P0       |
| UART                | QEMU serial backend              | P1       |
| SPI                 | Clock, data and chip-select nets | P1       |
| I²C                 | Bidirectional open-drain nets    | P1       |
| Encoder             | Timestamped quadrature signals   | P1       |
| LIN                 | Dedicated logical bus adapter    | P2       |
| Ethernet            | Virtual network backend          | P2       |

Peripheral support is conditional on the corresponding QEMU peripheral model exposing the required behavior.

### **4.2 Digital net resolution**

Internally, digital signals should have four possible states.

| State | Meaning                          |
| ----- | -------------------------------- |
| `0`   | Logic LOW                        |
| `1`   | Logic HIGH                       |
| `Z`   | High impedance or undriven       |
| `X`   | Undefined or conflicting outputs |

The resolution engine shall support push-pull drivers, open-drain drivers, logical pull-ups, logical pull-downs and dynamically changing pin directions.

Connecting two outputs that attempt to drive opposite values shall generate a contention diagnostic. It shall not silently select the last value received.

Electrical damage, current draw, resistance, capacitance, inductance and voltage transients are explicitly out of scope.

## **5. CAN networking**

CAN should bypass the GPIO routing engine and use native Linux SocketCAN.

QEMU already provides a SocketCAN backend capable of connecting emulated CAN controllers to host CAN interfaces.&#x20;

[image](https://www.google.com/s2/favicons?domain=https://www.qemu.org\&sz=32)

QEMU documentation



The harness can provision or validate the required virtual CAN interfaces.

```
sudo modprobe vcan

sudo ip link add dev vcan0 type vcan
sudo ip link set up vcan0

sudo ip link add dev vcan1 type vcan
sudo ip link set up vcan1
```

Each applicable QEMU process would receive backend arguments equivalent to:

```
-object can-bus,id=powertrain \
-object can-host-socketcan,id=hostcan0,if=vcan0,canbus=powertrain
```

The machine-specific CAN peripheral must also be attached to that QEMU CAN bus.

Existing Linux tools remain usable without modification:

```
candump vcan0
cansend vcan0 123#DEADBEEF
cangen vcan0
```

This also permits Python, SavvyCAN, CAN gateways and external test applications to participate in the system.

The harness shall never automatically remove an existing SocketCAN interface that it does not own.

## **6. Simulation time**

**Synchronization is the most important engineering problem in this extension.**

Launching multiple QEMU instances and forwarding their GPIO events is relatively straightforward. Ensuring that those events arrive at the correct virtual time is considerably more difficult.

The existing SIL protocol already provides free-running and lockstep modes, timestamped observations, a `CONTINUE` command and synchronization notifications.&#x20;

[image](https://www.google.com/s2/favicons?domain=https://github.com\&sz=32)

GitHub



I would extend this into three system-level execution modes.

| Mode               | Behavior                                                  | Application                  |
| ------------------ | --------------------------------------------------------- | ---------------------------- |
| Free-running       | Emulators run independently; events forwarded immediately | Interactive development      |
| Fixed-step         | All emulators synchronize at configurable time boundaries | Automated functional testing |
| Event-synchronized | Emulators synchronize at cross-controller signal events   | Timing-sensitive SIL         |

### **6.1 Fixed-step execution**

For each simulation quantum, the coordinator shall advance the controllers to a common boundary, collect their observations, resolve the affected nets and apply the resulting inputs before advancing again.

A 1 µs quantum can introduce up to approximately 1 µs of logical delivery delay in a boundary-delivery implementation. It cannot reproduce every sub-quantum interaction correctly.

### **6.2 Event-synchronized execution**

For higher fidelity, the QEMU SIL bridge should eventually support stopping at externally observable pin transitions and coordinating those events across machines.

This requires a conservative synchronization algorithm, bounded lookahead or rollback support. Simply stopping a controller when an edge occurs does not prevent another controller from already advancing past that event.

The harness must never silently inject an event into a controller's virtual past.

### **6.3 CAN determinism**

Native `vcan` is appropriate for functional CAN integration. However, its delivery is governed by host scheduling rather than the common QEMU virtual clock.

A future deterministic CAN backend could coordinate frame delivery with simulation time while retaining `vcan` as the interface to external tools.

Native `vcan` alone shall not be advertised as providing deterministic arbitration timing or accurate bus utilization simulation.

## **7. Virtual external peripherals**

The architecture becomes considerably more useful if endpoints are not limited to QEMU instances.

A virtual potentiometer, switch or encoder should be connectable to exactly the same net graph as an emulated controller.

| Virtual device     | Function                                   |
| ------------------ | ------------------------------------------ |
| Switch             | Momentary or maintained digital input      |
| Potentiometer      | Configurable analog voltage                |
| Function generator | Sine, square, ramp and arbitrary waveforms |
| Rotary encoder     | A/B/Z quadrature signals                   |
| Hall-effect sensor | Speed-dependent pulse train                |
| LED                | Digital state indicator                    |
| Relay              | Logical switching of connections           |
| Multiplexer        | Selectable signal routing                  |
| Motor model        | Speed and position feedback                |
| Hydraulic actuator | Position and pressure feedback             |
| CAN sensor         | Periodic sensor messages                   |
| CAN actuator       | Message-driven actuator behavior           |
| Watchdog           | Detect missing heartbeat signals           |
| Logic analyzer     | Timestamped signal capture                 |
| Fault injector     | Stuck, interrupted or overridden signals   |

For example:

```
devices:
  throttle_sensor:
    type: potentiometer
    minimum_v: 0.0
    maximum_v: 5.0
    initial_v: 1.0

  ignition_switch:
    type: switch
    initial: false

  shaft_encoder:
    type: quadrature_encoder
    pulses_per_revolution: 1024
    rpm: 120

nets:
  throttle:
    type: analog
    endpoints:
      - throttle_sensor:output
      - ecu_a:net:ADC_IN

  ignition:
    type: digital
    endpoints:
      - ignition_switch:output
      - ecu_a:net:IGNITION
      - ecu_b:net:IGNITION
```

Analog signals should initially be modeled as ideal scalar voltage values, not electrical circuits.

This creates a natural extension point for plant models written in Rust, Python or eventually exported as FMUs using the Functional Mock-up Interface.

## **8. Proposed Rust workspace**

The existing repository already separates the protocol, client, capture, signal generation, CAN, HAL and test functionality into individual crates.&#x20;

[image](https://www.google.com/s2/favicons?domain=https://github.com\&sz=32)

GitHub



I would retain that architecture and add the following:

```
qemu-eabivle-sil/
├── crates/
│   ├── qsi-protocol/          # Existing
│   ├── qsi-client/            # Existing
│   ├── qsi-capture/           # Existing
│   ├── qsi-signal/            # Existing
│   ├── qsi-can/               # Existing
│   ├── qsi-test/              # Existing
│   ├── qsi-hal/               # Existing
│   ├── qsi-backend-sil/       # Existing
│   ├── qemu-sil/              # Existing
│   │
│   ├── qsi-harness/          # NEW: Net graph and routing
│   ├── qsi-scheduler/        # NEW: Shared virtual time
│   ├── qsi-orchestrator/     # NEW: Process management
│   ├── qsi-peripheral/       # NEW: Virtual devices
│   └── qemu-harness/         # NEW: CLI
│
├── examples/
│   └── harness/
│       ├── gpio-loopback/
│       ├── gpio-fanout/
│       ├── can-heartbeats/
│       ├── redundant-controllers/
│       └── closed-loop-motor/
│
├── requirements/
│   └── harness/
│
└── docs/
    ├── harness.md
    ├── harness-schema.md
    └── harness-timing.md
```

| New crate          | Responsibility                                                         |
| ------------------ | ---------------------------------------------------------------------- |
| `qsi-harness`      | Netlist parsing, endpoint resolution, contention detection and routing |
| `qsi-scheduler`    | Global virtual time, barriers and event ordering                       |
| `qsi-orchestrator` | QEMU process lifecycle, sockets, startup and shutdown                  |
| `qsi-peripheral`   | Virtual sensor and actuator implementations                            |
| `qemu-harness`     | CLI, configuration, diagnostics and user interaction                   |

The existing `qsi-client` shall remain the authority for communicating with an individual SIL bridge.

## **9. Command-line interface**

The interface should feel similar to Docker Compose, but for embedded systems.

```
# Validate the wiring diagram
qemu-harness validate harness.yaml

# Launch the complete system
qemu-harness up harness.yaml

# Show all controllers and their status
qemu-harness ps

# List the virtual wiring
qemu-harness net list

# Inspect a specific net
qemu-harness net inspect throttle

# Monitor a net
qemu-harness net watch enable

# Drive a virtual switch
qemu-harness device set ignition_switch true

# Set a virtual analog sensor to 2.5 V
qemu-harness device set throttle_sensor 2.5

# Pause all controllers
qemu-harness pause

# Advance the complete system
qemu-harness step 100us

# Resume execution
qemu-harness resume

# Reset one controller
qemu-harness reset ecu_b

# Capture the complete system
qemu-harness capture --all --output system.vcd

# Execute a system-level test
qemu-harness test run scenario.yaml

# Generate a wiring diagram
qemu-harness graph --format svg

# Terminate the system
qemu-harness down
```

An attach mode should also allow the harness to connect to externally launched QEMU instances instead of owning their lifecycle.

## **10. System-level logic analyzer**

The existing capture functionality should be extended into a single system-wide waveform capture. Signals shall be namespaced by controller and net.

### **Example distributed GPIO handshake**

Illustrative handshake: enable at 10 µs, acknowledgement at 20 µs, actuator response at 30 µs. Not measured emulator performance.

Supported export formats should include VCD, CSV, JSON Lines, Sigrok and SocketCAN-compatible logs.

VCD files should open directly in GTKWave or PulseView where supported.

The engineer should be able to measure cross-controller latency without manually aligning independent captures.

## **11. System-level fault injection**

The harness provides a particularly valuable place to inject wiring and communication faults without changing the firmware.

| Fault                   | Simulated behavior                                        |
| ----------------------- | --------------------------------------------------------- |
| Open wire               | Disconnect endpoints                                      |
| Stuck LOW               | Force logical zero                                        |
| Stuck HIGH              | Force logical one                                         |
| Short between signals   | Merge logical nets                                        |
| Intermittent connection | Periodically disconnect a wire                            |
| Signal delay            | Introduce configurable propagation delay                  |
| Noise                   | Inject additional digital transitions or analog variation |
| Controller failure      | Stop or reset one QEMU instance                           |
| Sensor failure          | Freeze or override a sensor                               |
| CAN disconnection       | Isolate a controller from a CAN bus                       |
| CAN message loss        | Drop selected frames through a controlled adapter         |

For example:

```
faults:
  - at: 2s
    target: net:enable
    action: disconnect
    duration: 500ms

  - at: 4s
    target: net:throttle
    action: force
    value: 5.0

  - at: 6s
    target: controller:ecu_b
    action: reset
```

Selective CAN message filtering would require an intermediary or isolated interfaces. A passive listener on a common `vcan0` interface cannot prevent other attached controllers from receiving frames.

This functionality would make the harness particularly useful for validating redundant controllers, diagnostic coverage, plausibility checks, watchdog strategies and fault recovery state machines.

## **12. Proposed demonstration projects**

| Demo                    | Description                                             | Verification objective               |
| ----------------------- | ------------------------------------------------------- | ------------------------------------ |
| `gpio-loopback`         | Two controllers connected by one wire                   | Basic signal propagation             |
| `gpio-handshake`        | Bidirectional request and acknowledgement               | Interrupt and response timing        |
| `gpio-fanout`           | One controller drives four others                       | Multi-endpoint routing               |
| `can-heartbeats`        | Multiple controllers transmit independent counters      | Distributed CAN communication        |
| `analog-loopback`       | Virtual analog source drives another controller's ADC   | Analog signal transfer               |
| `spi-peripheral`        | One controller acts as SPI master, another as slave     | Synchronous peripheral communication |
| `redundant-controllers` | Primary and secondary controllers with shared sensors   | Failover and arbitration             |
| `distributed-watchdog`  | Controllers supervise each other's heartbeat            | Fault detection                      |
| `closed-loop-motor`     | Controller drives a virtual motor with encoder feedback | Closed-loop controls                 |
| `vehicle-network`       | Powertrain, body and instrument controllers             | Full-system integration              |

The CAN Heartbeats demonstration would be a natural first application, with multiple independent firmware instances transmitting and monitoring counters at different frequencies.

## **13. Development milestones**

### **01**

**Multi-instance orchestration**

Launch independent QEMU processes, discover their endpoints and manage their lifecycle.

### **02**

**Digital virtual breadboard**

Implement the net graph, GPIO propagation, fanout, bidirectional signals and contention detection.

### **03**

**CAN networking**

Attach independent controllers to shared vcan interfaces and verify communication.

### **04**

**Time coordination**

Implement fixed-step synchronization, timestamped events and system-wide capture.

### **05**

**Virtual peripherals**

Implement analog sources, switches, encoders, waveform generators and logical actuators.

### **06**

**Qualification infrastructure**

Implement repeatable scenarios, fault injection, requirements traceability and JUnit reporting.

### **07**

**Event-synchronized execution**

Extend QEMU where necessary for causally correct, higher-fidelity distributed simulation.

### **08**

**Graphical breadboard**

Provide a visual wiring editor that imports and exports the canonical YAML netlist.

## **14. Architectural requirements**

| Requirement ID | Requirement                                                                  |
| -------------- | ---------------------------------------------------------------------------- |
| HRN-001        | Each controller shall execute in a separate emulator process.                |
| HRN-002        | Firmware shall not require harness-specific instrumentation.                 |
| HRN-003        | All pin interactions shall occur through modeled hardware interfaces.        |
| HRN-004        | The harness shall support arbitrary numbers of endpoints per net.            |
| HRN-005        | Connections shall be independent of MCU architecture.                        |
| HRN-006        | Pin identities shall originate from emulator discovery.                      |
| HRN-007        | Conflicting digital drivers shall produce diagnostics.                       |
| HRN-008        | CAN networks shall support native SocketCAN interfaces.                      |
| HRN-009        | All coordinated simulation events shall have virtual timestamps.             |
| HRN-010        | Deterministic execution modes shall produce reproducible event ordering.     |
| HRN-011        | Controller failure shall not crash the harness process.                      |
| HRN-012        | The harness shall support individual and global controller reset.            |
| HRN-013        | The complete system shall be observable through a unified capture interface. |
| HRN-014        | Every harness configuration shall be machine-validatable.                    |
| HRN-015        | System-level tests shall support unattended CI execution.                    |
| HRN-016        | Requirements shall be traceable to implementation and verification evidence. |
| HRN-017        | No unsupported peripheral or timing behavior shall be silently approximated. |
| HRN-018        | No electrical circuit simulation shall be required.                          |

## **15. Long-term product architecture**

The project ultimately becomes a collection of complementary engineering instruments.

**QEMU**

The virtual microcontroller

**qemu-sil**

The virtual electronics laboratory

**qemu-harness**

The virtual wiring harness and breadboard

**qemu-plant (future)**

The virtual mechanical and physical system

**qemu-hil (future)**

The interface to physical hardware

The separation allows the same test infrastructure to eventually operate across fully virtual, mixed virtual and physical, and fully physical systems.

## **16. Existing limitations and design decisions**

Based on the current repository, the primary implementation blockers are multi-instance time coordination, expansion and routing of batched edge observations, peripheral-model coverage, and exposing the pin-driver state necessary for bidirectional net resolution. These should be addressed explicitly rather than assuming the existing SIL protocol already supports everything proposed.

I have chosen YAML as the canonical netlist, Rust as the implementation language, Linux Unix sockets for IPC, and separate crates within the existing Cargo workspace. These are proposed architectural decisions, not changes that have been made to the repository.

The key is to keep `qemu-harness` architecture-independent. There is no fundamental reason why an emulated e200 controller could not eventually be connected to an ARM Cortex-M controller, a RISC-V controller, or even a physical development board.

**QEMU emulates the controllers. The harness emulates what connects them. The plant emulates what they control.**
