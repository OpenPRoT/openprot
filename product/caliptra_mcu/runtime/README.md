# Runtime image

The OpenPRoT runtime image for the Caliptra MCU. The caliptra-mcu-sw ROM loads
it into MCU SRAM and jumps to it. The kernel is `target.rs`, and the processes
of the `services` app are listed in `system.json5.tmpl`, which the build renders
for the emulator, the FPGA and the AST1080. The rules for the processes, their
IDs and the thread codes, and for what the supervisor does when one ends, are in
[Supervision](../../../docs/src/design/caliptra-mcu/supervision.md).

## Process IDs

The process ID is the position of the process in `system.json5.tmpl`, counted
from 0. The supervisor reports it to the SoC when a process ends. A new process
goes at the end of the file, and an ID is never reused or reassigned.

| ID | Process |
|---|---|
| 0 | `supervisor` |
| 1 | `i3c_server` |
| 2 | `mctp_server` |
| 3 | `spdm_responder` |
| 4 | `mctp_control` |
| 5 | `system_info_server` |
| 6 | `partition_server` |
| 7 | `mailbox_server` |

The AST1080 has no flash layout, so its image has no `partition_server`, and
`mailbox_server` keeps ID 7 there.

## Thread codes

The code of a thread is the 32-bit FNV-1a hash of its name, `thread_code` in
`util/error/thread.rs`. The stop path writes the code of the thread that asked
for the shutdown to word 1 of `FW_EXTENDED_ERROR_INFO`. A new thread is added to
this table, and its code differs from every other code in it.

| Thread | Code |
|---|---|
| `supervisor_thread` | `0x7e92_0e18` |
| `i3c_server_thread` | `0x795a_960d` |
| `mctp_server_thread` | `0x3ceb_00ee` |
| `spdm_responder_thread` | `0x9fff_23c1` |
| `mctp_control_thread` | `0xfb3e_1154` |
| `system_info_server_thread` | `0xdfc9_a392` |
| `partition_server_thread` | `0x00b8_c68a` |
| `mailbox_server_thread` | `0x30fb_3150` |
