# MCU mailbox service

The MCU mailbox service answers the commands that agents of the SoC send to
the MCU through the [MCU mailboxes](./mcu-mailbox.md). It serves either
mailbox or both, and each command is assigned to mailbox 0, mailbox 1 or
both.

This page describes the service as designed in
[openprot#823](https://github.com/OpenPRoT/openprot/issues/823). Of the parts
below, the process of the runtime image is not in OpenPRoT yet.

The commands and their format are those of the MCU mailbox service of
[caliptra-mcu-sw](https://github.com/chipsalliance/caliptra-mcu-sw), so a
requester that works with caliptra-mcu-sw's runtime works with the OpenPRoT
runtime image for the commands on this page. Where this page says what
caliptra-mcu-sw does, it refers to revision
`47d6c1bda2389583ff514eb5990233b3c89b6812`, the one that OpenPRoT builds, and
to its [`docs/src/external_mailbox_cmds.md`][cms-cmds].

## Parts

The command codes, the request and response structures and the checksum
come from caliptra-mcu-sw's `caliptra-mcu-mbox-common` crate
(`common/mcu-mbox`), and the bits of the MCU runtime capabilities from its
`caliptra-mcu-config` crate. The OpenPRoT crates add the rest:

| Part | Crate | What it does |
|---|---|---|
| [`product/caliptra_mcu/mcu_mbox_service/api`](https://github.com/OpenPRoT/openprot/tree/main/product/caliptra_mcu/mcu_mbox_service/api) | `openprot_mcu_mbox_api` | The version text and the 64 bytes of capabilities, which caliptra-mcu-sw builds in its runtime and not in a shared crate. |
| [`product/caliptra_mcu/mcu_mbox_service/server`](https://github.com/OpenPRoT/openprot/tree/main/product/caliptra_mcu/mcu_mbox_service/server) | `openprot_mcu_mbox_server` | Reads a request, checks its checksum and its route, calls the handler of the command and writes the checksum of the response. |
| [`product/caliptra_mcu/mcu_mbox_service`](https://github.com/OpenPRoT/openprot/tree/main/product/caliptra_mcu/mcu_mbox_service) | `veer_mcu_mbox_service` | The commands of the Caliptra MCU, and the adapter from the `veer_mcu_mbox` driver to the server. |
| `product/caliptra_mcu/runtime/mcu_mbox.rs` | | The process of the runtime image: its routes, and the loop that waits for commands. |

The `api` and `server` crates do not depend on the mailbox hardware or on
the kernel. A product with another mailbox implements the server's
`Request` trait for it.

## Format

The command register of the mailbox holds the command code. Words are
little-endian.

- A request is a checksum word followed by the request payload.
- A response is a checksum word, a FIPS status word and the response
  payload. The FIPS status is 0, which means approved.
- The checksum is the two's complement of the sum of the bytes of the
  command code and of the bytes after the checksum word, which in a response
  include the FIPS status. A response uses 0 as its command code. This is
  `calc_checksum` of [caliptra-sw](https://github.com/chipsalliance/caliptra-sw),
  which `caliptra-mcu-mbox-common` re-exports.

A command that succeeds ends with `CMD_COMPLETE` and the length of the
response. A command that fails ends with `CMD_FAILURE` and a length of 0,
whatever the error is. caliptra-mcu-sw does the same.

## Routes

A route assigns a command to a set of mailboxes and to a set of requesters,
which are AXI users (see [MCU mailbox](./mcu-mailbox.md)). A route is a
`Route` of `openprot_mcu_mbox_server`, and the process of an image passes its
list of routes to the server. The server takes the first route of the command that
includes the mailbox. A command fails if it has no such route, or if the
route does not allow the AXI user of the requester. Each image lists its
routes in its process.

The runtime image answers both of its commands in mailbox 0, for any
requester. caliptra-mcu-sw's runtime serves only mailbox 0, and it keeps
mailbox 1 locked as staging memory for firmware updates.

## Commands

| Command | Code | Request payload | Response payload |
|---|---|---|---|
| `MC_FIRMWARE_VERSION` | `0x4D46_5756` ("MFWV") | `index: u32` | `len: u32`, then `len` bytes of version text |
| `MC_DEVICE_CAPABILITIES` | `0x4D43_4150` ("MCAP") | None | 64 bytes |

The structures in `caliptra_mcu_mbox_common::messages` are
`FirmwareVersionReq` and `FirmwareVersionResp`, and `DeviceCapsReq` and
`DeviceCapsResp`. They include the headers. A request payload of another
length fails the command.

`MC_FIRMWARE_VERSION` returns the version of one firmware as text, for
example `0.0.1`:

| Index | Firmware | Source |
|---|---|---|
| 0 | Caliptra runtime | The third revision word of Caliptra's `VERSION` command |
| 1 | MCU runtime | `RUNTIME_VERSION` in the image's process |
| 2 | SoC firmware | Not supported: the command fails |

Any other index fails the command. A version is packed as major in bits 31
to 24, minor in bits 23 to 16 and patch in bits 15 to 0.

`MC_DEVICE_CAPABILITIES` returns these fields, in order. Unlike the rest of
the format, the words of this payload are big-endian, as in caliptra-mcu-sw.

| Field | Bytes | Value |
|---|---|---|
| `caliptra_rt`, `fmc`, `rom` | 8, 4, 4 | The response payload of Caliptra's `CAPABILITIES` command |
| `mcu_rom` | 4 | The ROM capabilities in the ROM's handoff table, or 0 if the table has none |
| `mcu_rt` | 4 | `MCI_MAILBOX_SERVICE` (bit 6) |
| `external_commands` | 4 | 0 |
| `authorized_subcommands` | 4 | 0 |
| `reserved`, `vendor` | 32 | 0 |

caliptra-mcu-sw sets bits of `external_commands` only when it has a
responder for MCTP vendor-defined messages, which the runtime image does not
have.

The service sends `VERSION` and `CAPABILITIES` to Caliptra through the
Caliptra mailbox, which is the mailbox in which the MCU is the requester and
Caliptra answers. It uses the `veer_caliptra_mailbox` driver, which polls for the
response. The SPDM responder of the runtime image also maps the Caliptra
mailbox and uses it directly, and nothing coordinates the two. Until a
Caliptra mailbox service owns the mailbox
([openprot#803](https://github.com/OpenPRoT/openprot/issues/803)), no image
runs both, and the runtime image does not run the MCU mailbox service.

## Waiting for a command

When a requester starts a command, the MCI raises the notification
`MBOX0_COMMAND_AVAILABLE` or `MBOX1_COMMAND_AVAILABLE` on its interrupt (see
[MCI events and errors](./mci-events.md#notifications)). The kernel handles
that interrupt, so the service cannot wait on it: a `pw_kernel` interrupt
object needs an interrupt of its own. The kernel's handler acknowledges the
notification and raises another interrupt of the VeeR PIC, on a line that no
hardware drives, and the service waits on that line.

`veer_soft_irq` raises the line. The PIC's gateway for a line latches a
pending interrupt when its input, XORed with the gateway's polarity, is 1.
The driver sets the gateway to edge mode with active-low polarity, which
latches the pending bit while the input is 0, and then sets the polarity back
to active-high. The pending bit stays latched until the kernel claims the
interrupt. The emulator models the gateway in the same way.

Each product's crate, for example `product/caliptra_mcu/emulator/product.rs`,
gives the line as `MCU_MBOX_IRQ`. It is line 31 on all three products. On the
VCK190 the subsystem wrapper drives lines 1 to 5 and ties the others to 0.
The emulator drives lines 1, 2, 16, 17 and 19 to 26.

The service answers every command that is waiting in its mailboxes, then
waits for the line, then acknowledges the line's interrupt so that the kernel
enables it again. A command that arrives
while the service answers others raises the line again, so the wait returns
at once.

The host tests drive the mailboxes through the hardware model of
caliptra-mcu-sw (`caliptra_mcu_hw_model`). The model uses the AXI user of the
MCU, so the MCI does not raise the notification for its commands. The tests
raise it through the MCI's trigger register `notif0_intr_trig_r`.

## Start

The service releases the lock that the MCU holds on each of its mailboxes
after a reset (see [A command](./mcu-mailbox.md#a-command)). It then records
the `FIRMWARE_MAILBOX_READY` milestone in the MCI's `FW_FLOW_STATUS`, as
caliptra-mcu-sw's runtime does when it starts to listen, and logs
`MCU mailbox service ready`. The MCI can still be clearing the SRAM at that
point, so a requester waits for the lock as for any command.

The service process maps the SRAM and the registers of each mailbox it
serves, the Caliptra mailbox and SoC interface registers, the first 64 bytes
of the handoff region, and the `FW_FLOW_STATUS` register of the MCI. Its
thread runs at `Level10`, below the I3C and MCTP servers, because it polls
the Caliptra mailbox (see [Thread priorities](../thread-priorities.md)).

[cms-cmds]: https://github.com/chipsalliance/caliptra-mcu-sw/blob/47d6c1bda2389583ff514eb5990233b3c89b6812/docs/src/external_mailbox_cmds.md
