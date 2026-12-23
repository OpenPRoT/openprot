# Caliptra MCU

This section covers the Caliptra MCU product class (see
[Terminology](../../architecture.md#terminology)): the products whose firmware
runs on the VeeR EL2 MCU of a Caliptra Subsystem. The code is under
[`product/caliptra_mcu/`](https://github.com/OpenPRoT/openprot/tree/main/product/caliptra_mcu).

## Products

| Product | Hardware | Test targets |
|---|---|---|
| Caliptra MCU Emulator | The emulator of [caliptra-mcu-sw](https://github.com/chipsalliance/caliptra-mcu-sw) | `<test>_emulator` |
| Caliptra MCU Test FPGA | A Caliptra Subsystem bitstream on a VCK190 board | `<test>_fpga` |

A test that boots an MCU image is defined once and has a target for each
product. [Usage](../../usage.md) says how to run tests, and
[`product/caliptra_mcu/fpga/README.md`](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/fpga/README.md)
says how the tests reach the FPGA board.

## Boot

OpenPRoT has no ROM for the MCU. The MCU boots a ROM built from
caliptra-mcu-sw, which starts the OpenPRoT runtime image from MCU SRAM. The
runtime image is
[`product/caliptra_mcu/runtime/`](https://github.com/OpenPRoT/openprot/tree/main/product/caliptra_mcu/runtime),
a system image for `pw_kernel` (see
[Pigweed Integration Overview](../pigweed-overview.md)). Before any userspace
service starts, its kernel reads the table of boot information that the ROM
hands off and sets up the interrupt of the MCI (Manufacturer Control
Interface), the block that holds the MCU's control and status registers. The
kernel then restarts the watchdog that the ROM started once a second.

The services of the runtime image carry MCTP over I3C: an I3C server, an MCTP
server and an MCTP control responder. A system info server answers requests
for the version of the ROM's handoff table, the firmware boot type and the ROM
capabilities.
[`system.json5.tmpl`](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/runtime/system.json5.tmpl)
lists them.

## Documents

- [**MCI events and errors**](./mci-events.md): the events and errors that
  the MCI reports, what causes each one, and what the runtime image does
  about it.
- [**Supervision**](./supervision.md): what the runtime image does when one
  of its processes fails, and what the SoC reads in the MCI afterwards.
- [**MCU mailbox**](./mcu-mailbox.md): how an agent of the SoC sends a
  command to the MCU, and what the mailbox driver does.
- [**MCU mailbox service**](./mcu-mailbox-service.md): the commands that the
  runtime image answers in the MCU mailboxes, how each command is assigned to
  mailboxes, and how the service waits for a command.
- [**Caliptra mailbox service**](./caliptra-mailbox-service.md): the
  process that owns the Caliptra mailbox, how other processes send commands
  to the Caliptra core through it, and which commands each may send.
- [**Flash partition service**](./flash-partition-service.md): how the
  runtime image divides the flash into partitions, limits each client to the
  partitions it needs, and lets clients read and change the A/B partition
  table.
