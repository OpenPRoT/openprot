# Summary

[Introduction](./introduction.md)

# User Guide

* [Getting Started](./getting-started.md)
* [Usage](./usage.md)
* [Using a Release](./integrating.md)

# Specification

* [Introduction](./specification/README.md)
* [Use Cases](./specification/use_cases/README.md)
* [Threat Model](./specification/threat_model.md)
* [Firmware Resiliency](./specification/firmware_resiliency.md)
* [Middleware](./specification/middleware/README.md)
  * [MCTP](./specification/middleware/mctp.md)
  * [SPDM](./specification/middleware/spdm.md)
  * [PLDM](./specification/middleware/pldm.md)
* [Services](./specification/services/README.md)
  * [Attestation](./specification/services/attestation.md)
  * [Firmware Update](./specification/services/fwupdate.md)
* [Device Abstraction](./specification/device_abstraction/README.md)
* [Terminology](./specification/terminology.md)

# Developer Guide

* [Architecture](./architecture.md)
* [Coding Style](./coding-style.md)
* [API Contract Review](./api-contract-review.md)
* [Contributing](./contributing.md)
* [Development Process](./development-process.md)
* [Pull Request Workflow](./pr-workflow.md)
* [Supply Chain Security (SLSA)](./supply-chain.md)
* [Design](./design/README.md)
  * [Pigweed Integration Overview](./design/pigweed-overview.md)
  * [pw_kernel IPC](./design/pw-kernel-ipc.md)
  * [Thread Priorities](./design/thread-priorities.md)
  * [Supervision](./design/supervision.md)
  * [MMIO Policy](./design/mmio.md)
  * [OCP Recovery: the eRoT as Device](./design/ocp-recovery-device.md)
  * [OCP Recovery: the eRoT as Recovery Agent](./design/ocp-recovery-agent.md)
  * [Orchestrator](./design/orchestrator/orchestrator-overview.md)
    * [Verification Model](./design/orchestrator/orchestrator-model.md)
    * [State Machine](./design/orchestrator/orchestrator-machine.md)
    * [Platform Architecture](./design/orchestrator/orchestrator-platform.md)
    * [Platform Driver and Product](./design/orchestrator/platform-driver.md)
  * [Caliptra MCU](./design/caliptra-mcu/README.md)
    * [MCI Events and Errors](./design/caliptra-mcu/mci-events.md)
    * [Supervision](./design/caliptra-mcu/supervision.md)
    * [MCU Mailbox](./design/caliptra-mcu/mcu-mailbox.md)
    * [MCU Mailbox Service](./design/caliptra-mcu/mcu-mailbox-service.md)
    * [Caliptra Mailbox Service](./design/caliptra-mcu/caliptra-mailbox-service.md)
    * [Flash Partition Service](./design/caliptra-mcu/flash-partition-service.md)
