# Design

This section contains design documents that provide a detailed overview of the
design and implementation of the OpenPRoT project. These documents are intended
to provide guidance to developers and anyone interested in the internal workings
of the project.

## Documents

-   [**Pigweed Integration Overview**](./pigweed-overview.md): What openprot
    consumes from Pigweed (`pw_kernel`, `pw_log`, `pw_status`, toolchains,
    crate universe, the `./pw` launcher) and where each piece is pinned.
-   [**pw_kernel IPC**](./pw-kernel-ipc.md): How to declare and use channel
    objects to communicate between two `pw_kernel` userspace processes.
    Worked example lives at
    [`product/caliptra_mcu/ipc/`](https://github.com/OpenPRoT/openprot/tree/main/product/caliptra_mcu/ipc).
-   [**Thread priorities**](./thread-priorities.md): How `pw_kernel` schedules
    threads (strict priority, no inheritance) and the scheme servers and
    clients follow, so that a server never ranks below its clients.
-   [**Supervision**](./supervision.md): How a system image notices that one
    of its `pw_kernel` processes has ended and responds: the supervisor
    process, the policies an image can choose, how the watchdog depends on the
    supervisor, and what supervision does not detect.
-   [**MMIO Policy**](./mmio.md): Where raw register access is allowed, the
    ownership and safety invariants at that boundary, prohibited patterns, and
    how they are enforced. Targets add their own rules in
    `target/<name>/MMIO.md`, or `product/caliptra_mcu/MMIO.md` for Caliptra MCU.
-   [**OCP Recovery: the eRoT as Device**](./ocp-recovery-device.md):
    The eRoT as the Device of the OCP Recovery interface, which a
    Recovery Agent on the platform drives. Covers the streaming sequence,
    where the pushed bytes land, who verifies and boots the image, and
    which image serves the registers.
-   [**OCP Recovery: the eRoT as Recovery Agent**](./ocp-recovery-agent.md):
    The eRoT as Recovery Agent for a downstream device that serves the
    OCP Recovery interface. Covers when the role runs and the Recovery
    Agent sequence.
-   [**Orchestrator**](./orchestrator/orchestrator-overview.md): The eRoT boot-sequence state
    machine (`services/orchestrator/sm`). Covers the two-tier firmware
    verification model (`ComponentAttrs`, eRoT gate, iRoT gate), the
    verification boundary, and the full state/transition table.
-   [**Caliptra MCU**](./caliptra-mcu/README.md): The products that run on the
    MCU of a Caliptra Subsystem (`product/caliptra_mcu/`), with the events and errors
    that the MCI block reports and what the runtime image does about them.
