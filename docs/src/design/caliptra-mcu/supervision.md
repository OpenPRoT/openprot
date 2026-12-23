# Supervision

This page says what the OpenPRoT runtime image for the Caliptra MCU does when
one of its processes fails, and why. The image is
[`product/caliptra_mcu/runtime/`](https://github.com/OpenPRoT/openprot/tree/main/product/caliptra_mcu/runtime),
the OpenPRoT firmware for the MCU of a Caliptra Subsystem. It provides what
the specification of
[caliptra-mcu-sw](https://github.com/chipsalliance/caliptra-mcu-sw) asks of
that firmware, as a set of `pw_kernel` processes. caliptra-mcu-sw is the
CHIPS Alliance repository that holds the MCU's specification, a reference
runtime on Tock, the MCU ROM and a software emulator; OpenPRoT replaces the
runtime and keeps the rest. The design on this page applies to every process
the image will have. The services that carry MCTP over I3C are the worked
example throughout.

In short: when a process fails, the image shall report a fatal firmware error
to the SoC through the MCI, with a code that says which process failed and why,
stop the watchdog and halt. It shall not restart the process or run on without
it. A process that stops making progress without ending is not detected, which
is a stated limit of the design ([Watchdog](#watchdog)).

The page is for the engineers who integrate the MCU into an SoC and need to
know what they will see and when, for reviewers of the firmware's security,
and for developers who add a process to the image or build a supervisor for
another OpenPRoT product.

This page applies the [supervision pattern](../supervision.md) to the runtime
image. It answers the questions that the pattern leaves to each image, and it
does not repeat what the pattern says. As there, "shall" marks a requirement
on the image or a process, and other sentences describe the behavior of the
kernel or the hardware, or give a reason.

[MCI events and errors](./mci-events.md) covers what this page leaves out:
what the image does about a hardware error and about Caliptra's request for
an MCU reset.

## Terms

The terms of the Caliptra Subsystem are in
[Terminology](../../architecture.md#terminology). The terms of supervision
(system image, process, service, supervisor, process object, wait group and
join) are in [Supervision](../supervision.md#terms). This page also uses:

- **Runtime image.** The system image that the MCU runs after its ROM.
- **Kernel thread.** A thread that runs in the kernel and not in a process.
  The bootstrap thread, which starts the processes and then restarts the
  watchdog, is one.
- **`system.json5.tmpl`.** The runtime image keeps its `system.json5` as a
  template, in which the build substitutes the addresses and interrupt numbers
  of the product.
- **Process ID.** The number by which the supervisor's code says which process
  ended: the position of the process in the image's `system.json5`, counted
  from 0. Each image publishes its table of process IDs next to the image; see
  [Process IDs](#process-ids).
- **App.** The one binary that Pigweed's system generator builds from the
  processes of an image, a `multi_process_app`. The processes share its entry
  point and its panic handler.
- **Target.** The crate of an image that the kernel calls for what is
  specific to the product: `Target::main`, which the bootstrap thread runs,
  and `Target::shutdown(code: u32) -> !`, which the kernel calls when a
  process asks for a shutdown.
- **`debug_shutdown`.** The `pw_kernel` syscall by which a process asks the
  kernel to shut the image down, with a 32-bit code. The kernel passes the
  code to the target's `shutdown` function, and the image decides what a
  shutdown means. The kernel compiles the syscall into every build; the name
  does not mark a debug-only build.
- **Transport.** A service that carries messages for other services and
  holds no keys, sessions or measurements.
- **Level.** A thread's scheduling priority, `Level0` to `Level31`, higher
  being more important. [Thread priorities](../thread-priorities.md) has the
  rules the image follows.
- **MCI.** The Manufacturer Control Interface, the register block through
  which the MCU reports errors to the SoC. `FW_ERROR_FATAL` holds one error
  code and `FW_EXTENDED_ERROR_INFO` holds eight words of details. The block
  is mapped in the kernel and in no process.
  [MCI events and errors](./mci-events.md) describes it.
- **Watchdog.** A timer in the MCI that resets the MCU through a non-maskable
  interrupt unless firmware restarts it before it expires. To restart the
  watchdog is to set its timer back to the start; the page uses the word in
  that sense for the watchdog and in the ordinary sense for a process. The
  ROM starts the watchdog before the runtime image runs.
- **Emulator and FPGA.** The two products on which the image runs: the
  software emulator of caliptra-mcu-sw, and a Caliptra Subsystem bitstream on
  a VCK190 board. [Caliptra MCU](./README.md) describes both.

## The processes of the image

caliptra-mcu-sw's specification lists what the MCU firmware provides: the
MCTP, PLDM, PLDM firmware update, OCP streaming boot and SPDM attestation
stacks, and services for image loading, attestation, firmware update,
certificate storage, life cycle, secure debug unlock, anti-rollback, key
management, cryptography and logging
([MCU SDK features](https://github.com/chipsalliance/caliptra-mcu-sw/blob/main/docs/src/mcu.md#sdk-features)).
In caliptra-mcu-sw's reference runtime
([Runtime Specification](https://github.com/chipsalliance/caliptra-mcu-sw/blob/main/docs/src/runtime.md))
the hardware is served inside the Tock kernel, and the flows run as
asynchronous tasks of one user-mode app: image loading, SPDM, the MCU
mailbox, firmware update, the certificate store, measurements and
vendor-defined messages are modules of that app.

The OpenPRoT runtime image provides the same things as processes of
`pw_kernel`, each with its own memory and only the device mappings and
channels its `system.json5` entry declares. The processes fall into classes,
and the class says what the image loses when the process fails:

| Class | What a process of the class holds | Processes |
|---|---|---|
| Hardware server | A mapping of a device, which no other process has, and the state of the device | `i3c_server`; the flash partition service, which owns both flash controllers ([Flash partition service](./flash-partition-service.md)); the server for the MCU mailbox; the client of Caliptra's mailbox, through which the image reaches Caliptra's cryptography, key management and attestation |
| Transport | Routing state: endpoint IDs, in-flight messages, the signals it uses with its hardware server | `mctp_server` |
| Protocol responder | The state of the requests it is answering | `mctp_control`; the SPDM responder; the PLDM responder; the responder for vendor-defined messages |
| Holder of security state | Sessions, keys, certificates or measurements that the trust of the platform depends on | The SPDM responder, for its sessions; the certificate store; the process that holds measurements |
| Platform flow | A sequence with side effects outside the MCU, such as a flash write, a fuse write or a reset release | The image loader, with its anti-rollback check; the firmware update, which carries PLDM firmware update; the OCP recovery agent, which carries OCP streaming boot ([OCP Recovery](../ocp-recovery-agent.md)); the orchestrator ([Orchestrator](../orchestrator/orchestrator-overview.md)); life cycle, secure debug unlock and ownership transfer |
| Telemetry and logging | A record that is only useful if it is complete | The logger |

A process can be in more than one class: the SPDM responder answers requests
and holds sessions. Which of these are processes of their own and which are
parts of another is decided as each is built; the class of a process follows
from what it holds, whatever the split.

The orchestrator supervises platform components outside the MCU: it releases
them from reset, waits for them to report ready, and recovers them. The
image's supervisor watches the processes inside the MCU, the orchestrator's
process among them. The two watch different things and do not overlap.

## Requirements

The image is the firmware of a platform root of trust, and the SoC that
contains it depends on its services. The design follows from four
requirements:

1. A failure of any process shall be visible to the SoC.
2. The image shall not run on with a process missing.
3. The SoC shall be able to tell which process failed and why.
4. The image shall not hide a failure by repairing it.

The design meets these for a process that ends. A process that hangs without
ending, a process that panics ([The panic handler](#the-panic-handler)), and a
failure of the supervisor itself are the exceptions, stated under
[Watchdog](#watchdog).

## Policy: fail-stop

When a process fails, the image shall report a fatal firmware error to the SoC
and stop. It shall start no process again, whatever its class.

A stopped image is a state that the SoC can see and act on. An image that has
started a process again looks healthy, and every class in the table above
holds something that a restart loses or leaves half done: a device in an
unknown state, routing that the peers still assume, a request half answered,
a session or a measurement, a flash write in flight, a log with a gap. An
image that runs on without the process looks healthy too and does not
answer.

A restart would also strand clients that call without a deadline, as the
clients of the image's services do
([Limits](../supervision.md#limits)). Under fail-stop that case does not
arise, because the whole image stops when a process ends.

caliptra-mcu-sw's reference runtime has the same policy at a coarser grain.
Its board, the code that starts the Tock kernel, gives the kernel Tock's
`PanicFaultPolicy`, under which a fault in any process panics the kernel,
and its user app's panic handler ends the app, with the same effect. Because that app runs
every flow as a task on one executor, a failure in any flow takes the whole
app and then the kernel. The kernel's panic handler writes to the console and
not to the MCI, and the board turns the watchdog off before the kernel loop
starts. The OpenPRoT image shall keep the policy, apply it per process, report
the failure to the SoC through the MCI, and keep the watchdog running until the
stop path stops it.

## Failure model

A process can fail in six ways. The image detects three of them with the
process, the supervisor and the stop path. It does not detect the other three
([Watchdog](#watchdog)). How each appears to a supervisor is in the
[failure model](../supervision.md#failure-model) of the pattern.

| Failure | Detected by | What follows |
|---|---|---|
| The process detects an error that it cannot handle | The process | It shall ask for a shutdown with the code of the error. |
| The process panics | Nothing | The panic handler of the app loops, so the process hangs, as in the fifth row. See [The panic handler](#the-panic-handler). |
| The process faults, for example on an access outside its memory | The supervisor | The kernel ends the process. The supervisor shall ask for a shutdown with the ID of the process. |
| The process returns from its entry or exits | The supervisor | The supervisor shall ask for a shutdown with the ID of the process. |
| The process stops making progress and does not end, because it spins or waits for ever | Nothing | The image runs on with a process that does not answer. A spin above the level of the bootstrap thread keeps that thread from restarting the watchdog, which then resets the MCU with no code. See [Watchdog](#watchdog). |
| The supervisor faults or stops making progress | Nothing | The image runs on without a supervisor, and a later failure of a process is not reported. A spin in the supervisor ends in the watchdog reset, as above. |

The supervisor is a process too, and the first row covers it: when one of
its own syscalls fails, it shall ask for a shutdown with the error of that
syscall.

In the runtime image only the supervisor holds process objects, so only it
could terminate a process, and it shall not. The supervisor shall report a
process that was terminated the same way as one that faulted.

## Mechanism

### The stop path

The [shutdown path](../supervision.md#shutdown-path) of the pattern applies.
Every detected failure shall end in the same function. A process shall ask the
kernel to shut down with the `debug_shutdown` syscall, and the kernel calls the
`shutdown` function of the image's target. In the runtime image that function
is `stop_after_shutdown`.
It shall derive the code of the thread that made the syscall, turn interrupts off,
write the details and then the code `0xf000_0002` to the MCI, stop the
watchdog and spin. With the watchdog stopped, its non-maskable interrupt
does not make the ROM start the image again and overwrite what the image
reported. The MCI is mapped in the kernel only, so the stop path is the one
place that writes these registers for a process, and no process can write or
clear them itself. `0xf000_0002` is the code that
[Fatal error codes](./mci-events.md#fatal-error-codes) lists for a shutdown
that a process asked for, next to the code for a hardware error and the codes
that the ROM writes to the same register.

A process of the image shall ask through the crate `util/shutdown`, which takes
an error code of `util/error`, so that word 0 of the details is always a
`util/error` code. Pigweed's own wrapper, `userspace::syscall::debug_shutdown`,
makes the same syscall and takes a `pw_status` code only; the processes shall
not use it.

### What ends a process

Each process shall ask for a shutdown on an error that ends it, and what counts
as such an error is the process's own decision, by its class. A hardware server
shall end on an error of its device that it cannot clear. A transport or a
responder shall end on an error of its own channels or its own state, and not
on a malformed or unexpected message from a peer, which it shall answer or
drop; see [Security considerations](#security-considerations). A platform flow
shall end on an error that leaves its sequence in a state it cannot finish or
undo. A holder of security state shall end on any error that could have touched
that state. In the worked example, the I3C and MCTP servers shall end when their
serving loop returns an error, and the MCTP control responder shall end when
its endpoint ID is refused, when it cannot get a listener, and when a receive
fails.

### The supervisor

The `supervisor` process shall wait for the others to end, as the
[pattern](../supervision.md) describes. Its entry in `system.json5` shall have a
wait group and a `process` object for each other process of the image. It shall
wait until one of the processes can be joined, join it, log its name and how it
ended to the console, and ask for a shutdown. The wait shall have a deadline,
as the pattern requires, and the supervisor shall wait again when it passes.
The loop shall be provided by the chip-independent crate
`services/supervisor/fail-stop`.

The supervisor shall keep no state, serve no channel and map no device, so that
it has little that can fail. Its thread shall be at `Level25`, above every other
process, so that it runs as soon as one ends. It shall call no process and no
process shall call it, so the rule that a server is above its clients
([Thread priorities](../thread-priorities.md)) does not bind it.

The supervisor costs the image one process, with its own memory and kernel
stack, and one process object in its entry for each process it watches.

The supervisor shall watch every other process of the image, whichever
processes `system.json5` holds. Its entry shall have a process object for each
of them and for no other name, and its table of children shall have one row for
each, with the position of the process in the file as the ID. The tests of the
image shall check this against `system.json5`, so that a process added to the
image and not to the supervisor fails the build and does not run unwatched.

### The panic handler

Pigweed generates the entry point of a `multi_process_app`, and with it one
panic handler that the processes of the app share. The generated handler is an
empty loop, and the app cannot replace it. A process that panics therefore does
not end: it spins at the level of its thread, and the image treats it as any
process that hangs ([Watchdog](#watchdog)).

The image shall rely on the rule that firmware code has no panic path
([Coding Style](../../coding-style.md)), and shall not patch Pigweed for the
handler. A handler that asks for a shutdown with a code would report a panic
as the other failures are reported. It needs a change to Pigweed's system
generator and is a
[deferred option](#options-deferred-because-they-need-a-pigweed-change).

### Adding a process

A process that joins the runtime image shall take part in the design through
these points, each stated above:

- Its entry in `system.json5.tmpl` shall give its thread a level below
  `Level25` that follows [Thread priorities](../thread-priorities.md). Its
  position in the file is its process ID; a new process shall go at the end, so
  that the IDs before it do not change.
- The supervisor's entry shall get a `process` object for it, and the
  supervisor's table of children shall get a row with that object's handle,
  the process's name and its ID. The entry and the table have this shape:

  ```json5
  {
    name: "supervisor",
    ram_size_bytes: 0x1000,
    objects: [
      { name: "wg", type: "wait_group" },
      // linked_process is the name in the #[process_entry] of the process.
      { name: "i3c_server_process", type: "process", linked_process: "i3c_server" },
      { name: "mctp_server_process", type: "process", linked_process: "mctp_server" },
      { name: "spdm_responder_process", type: "process", linked_process: "spdm_responder" },
      { name: "mctp_control_process", type: "process", linked_process: "mctp_control" },
      { name: "system_info_server_process", type: "process", linked_process: "system_info_server" },
      { name: "partition_server_process", type: "process", linked_process: "partition_server" },
      { name: "mailbox_server_process", type: "process", linked_process: "mailbox_server" },
      { type: "thread", name: "supervisor_thread", kernel_stack_size_bytes: 2048, priority: "Level25" },
    ],
  },
  ```

  ```rust
  const SERVICES: &[Child] = &[
      Child { handle: handle::I3C_SERVER_PROCESS, name: "i3c_server", id: 1 },
      Child { handle: handle::MCTP_SERVER_PROCESS, name: "mctp_server", id: 2 },
      Child { handle: handle::SPDM_RESPONDER_PROCESS, name: "spdm_responder", id: 3 },
      Child { handle: handle::MCTP_CONTROL_PROCESS, name: "mctp_control", id: 4 },
      Child { handle: handle::SYSTEM_INFO_SERVER_PROCESS, name: "system_info_server", id: 5 },
      Child { handle: handle::PARTITION_SERVER_PROCESS, name: "partition_server", id: 6 },
      Child { handle: handle::MAILBOX_SERVER_PROCESS, name: "mailbox_server", id: 7 },
  ];
  ```

- The row shall join the table of process IDs in the image's README
  ([Process IDs](#process-ids)), which is part of the contract with the SoC.
- On an error it cannot handle, the process shall call `util/shutdown` with a
  `util/error` code. A process with errors of its own shall declare a
  two-letter module for them, a `pub const ErrorModule` in the crate that owns
  the errors, as `services/mctp/control` declares `MC`. `util/error` holds the
  generic modules (`KE`, `SV` and others). There is no central list of
  modules, so a new one is checked against the existing declarations for a
  clash, and `util/error`'s README asks for ASCII letters.
- It shall have no panic path, per [Coding Style](../../coding-style.md). A
  panic is not reported ([The panic handler](#the-panic-handler)).
- It shall decide, by its class, which of its errors end it, and handle the
  rest.

Another product that wants the same behaviour needs a target whose
`shutdown` reports to its own platform as `stop_after_shutdown` does to the
MCI, and a supervisor process built as the runtime image's is, from the
crate `services/supervisor/fail-stop`.

## What the SoC sees

After a shutdown that a process asked for, the image shall leave the code
`0xf000_0002` in the `FW_ERROR_FATAL` register of the MCI and the details in
the eight words of `FW_EXTENDED_ERROR_INFO`, for the SoC to read. The registers
keep their values through a warm reset and are cleared by a power cycle. How
the MCI signals a fatal error to the SoC is in
[The error outputs to the SoC](./mci-events.md#the-error-outputs-to-the-soc).

| Word | Content |
|---|---|
| 0 | Shall hold an error code of `util/error`, which says why the image stopped. |
| 1 | Shall hold the code of the thread that asked for the shutdown, derived by the kernel from the name of the thread ([Thread codes](#thread-codes)). |
| 2 to 7 | Shall be 0. |

The kernel shall derive word 1 from the thread that made the syscall. The
name comes from the image's `system.json5` and not from the process, so a
process cannot claim to be another. Word 0 comes from the process; see
[How far the details can be trusted](#how-far-the-details-can-be-trusted).

An error code of `util/error` has a module in its upper 16 bits, which reads
as two ASCII letters, and a value of the module in its lower 16 bits.

| Word 0 | Who asked | Value |
|---|---|---|
| `0x4b45_....` (`KE`) | A process that detected an error for which it has no module of its own, or the supervisor when one of its syscalls failed | The [`pw_status`](https://pigweed.dev/pw_status/) code of the error, 1 to 16. |
| `0x4d43_....` (`MC`) | `mctp_control` | A code of `services/mctp/control`, for example a refused endpoint ID. |
| `0x5356_....` (`SV`) | The supervisor | A process that it watches ended. Bits 15 to 8: 1 if the process exited, 2 if it faulted or was terminated. Bits 7 to 0: the ID of that process. |

A process that declares a module of its own adds a row to this table.

### Process IDs

The process ID is the position of the process in the image's `system.json5`,
counted from 0. The supervisor's code carries it. The table is part of the
contract with the SoC: a new process shall go at the end of the file and take
the next ID, and an ID shall never be reused or reassigned. The rules do not
depend on which processes the image has.

The tests of the image shall check its table against `system.json5`. Each
process of the file shall be at the position that the table gives, and the
table shall list no other process. A process added before another moves the ID
of that process, so the test fails until the table follows the file, and the
change to the table shows in the diff. A change that edits the file and the
table together passes the test, so the review of the table is the check against
a reassigned ID.

The table of the runtime image is in
[its README](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/runtime/README.md#process-ids).

### Thread codes

The thread code is the 32-bit FNV-1a hash of the whole name of the thread,
taken as bytes. The hash starts at `0x811c9dc5`; for each byte it XORs the byte
into the hash and multiplies the hash by `0x01000193`, modulo 2^32. The code
does not depend on the build, so a tool or a person that decodes the registers
can look the code up in the table of the image's README after a failure. The
table is part of the
contract with those tools: a new thread shall be added to it, and its code shall
differ from the code of every other thread of the image. The tests of the image
shall check that the table lists each thread of `system.json5` once, that each
code is the hash of the name beside it, and that no two codes are equal.

The table of the runtime image is in
[its README](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/runtime/README.md#thread-codes).

These are the options for identifying the thread that were considered.

| Option | Needs a Pigweed change | How a reader looks it up | Drawback |
|---|---|---|---|
| The first 16 bytes of the thread name, in words 1 to 4 | No | Reads it as text | Two names can share their first 16 bytes. |
| `Thread::id()` | No | The ELF of the build that ran | The value is the address of the state of the thread, and its documentation says not to rely on it. It changes with the layout of each build, so the README cannot list it. |
| A code that the image author assigns to each thread in `system.json5` | Yes | The README of the image | The thread entry of the system generator and `Thread` have no field for it, and the stop path needs a way to read it. |
| The hash of the whole name (the design) | No | The README of the image | Two names could give the same hash, and the hash function becomes part of the contract with the tools that decode the registers. |

The design uses the hash because it needs no change to Pigweed, does not
depend on the build and covers the whole name. The README of the image is
therefore the lookup table. The hash function shall not change once an image ships, because the tools
that decode the registers keep copies of that table. The code of a thread reads
as an opaque number without the table, where the name would read as text.

Two examples:

| Failure | Word 0 | Word 1 |
|---|---|---|
| `mctp_server` faults | `0x5356_0202` | `0x7e92_0e18`, `supervisor_thread` |
| The serving loop of `i3c_server` ends with `Unavailable` | `0x4b45_000e` | `0x795a_960d`, `i3c_server_thread` |

The details have these limits. Two thread names could give the same code, so
the codes of an image's threads shall differ. A process that reports in the
module `KE` gives a `pw_status` code, where one value can have several causes.
The image shall log the cause in every case, for a SoC that records the
console.

### How far the details can be trusted

The stop path writes the eight words of details and then the code
`0xf000_0002`, with interrupts off, on the MCU's single core, and does not
return. Neither a second process nor the interrupt handler for a hardware
error can write the registers in the middle of the sequence. The design rests
on four assumptions. The first three are about the hardware and have not
been confirmed against it; the fourth is about the software:

- The writes reach the MCI in the order of the source, and the SoC cannot
  read the registers between two of them.
- Neither Caliptra nor the SoC writes `FW_ERROR_FATAL` or
  `FW_EXTENDED_ERROR_INFO` while the MCU is stopped.
- The watchdog does not expire between the start of the stop path and the
  point where the stop path stops it. If it did, the ROM would start the
  image again and overwrite the registers. See [Watchdog](#watchdog).
- The code in word 0 is honest. It comes from the process, and any process
  can call `debug_shutdown` with any code, so a compromised process can report
  a code that does not match its failure. Word 1 is the kernel's and
  says which thread it was. See
  [Security considerations](#security-considerations).

## Watchdog

The ROM starts the watchdog, and the kernel's bootstrap thread shall restart it
once a second
([MCI events and errors](./mci-events.md#watchdog-and-non-maskable-interrupt)).
The bootstrap thread runs `Target::main`: after it starts the processes it
loops, restarting the watchdog and sleeping for the restart interval. The
restart shall depend on no process, and the supervisor cannot see the thread:
the supervisor's wait group holds process objects, and the bootstrap thread is
a kernel thread.

This watchdog catches a failure that stops the bootstrap thread. A spin above
the bootstrap thread's level keeps it from running, so the watchdog expires,
which resets the MCU and starts the image again through the ROM, with no code
written to the MCI. It does not catch a process that waits for ever, or one
that spins below that level.

### The options

The [pattern](../supervision.md#watchdog) describes how the watchdog can
depend on the supervisor. For the runtime image there are four options:

1. **Restart the watchdog independently of the supervisor.** The bootstrap
   thread restarts the watchdog on its own timer. This is the design.
2. **The supervisor restarts the watchdog.** This is the pattern's first way.
   The supervisor maps the watchdog and restarts it from a timed wait. It puts
   the MCI block, which also holds the fatal-error registers, in a userspace
   process. When the supervisor dies the watchdog expires, its non-maskable
   interrupt makes the ROM start the image again, and no code is written, so
   the SoC sees a reset with no cause. It detects a hung process only if
   processes report progress to the supervisor.
3. **The supervisor reports, the bootstrap thread restarts.** This is the
   pattern's second way, with the bootstrap thread as the owner of the
   watchdog. The supervisor would report to the bootstrap thread at the end of
   each completed iteration of its loop, and the bootstrap thread would
   restart the watchdog only while the report is recent. It depends on a way
   for a kernel thread to receive a report from a process. The objects of
   `system.json5` connect processes with each other, and a kernel object that a
   kernel thread waits on from userspace would be new, a change to `pw_kernel`.
   The bootstrap thread would become a second stop path.
4. **A two-phase watchdog.** See [the extension](#extension-a-two-phase-watchdog).

### The decision

Option 1 is the design. It answers
[openprot#1025](https://github.com/OpenPRoT/openprot/issues/1025): the restart
of the watchdog does not depend on the services, and a service that hangs is a
limit that the image accepts. The reasons:

- The failures that end a process are the ones the image can report with a
  cause, and the supervisor and the stop path cover them without the watchdog.
- The watchdog path needs no way for a process to reach a kernel thread. With
  it, the design needs no change to Pigweed.
- The MCI stays in the kernel. No userspace process gets a mapping of the
  block that holds the watchdog and the fatal-error registers, so a
  compromised process can neither stop the watchdog nor forge a report.
- The supervisor stays a loop with no state, no channel and no device, and the
  bootstrap thread stays a loop with one job.
- Every way to detect a hang adds a mechanism to each process: a report on a
  schedule, or an answer to a probe from the supervisor. Each needs an
  interval or a deadline with margin, and a late one is a false stop of the
  root of trust.

The limits that were accepted:

- A process that hangs is not detected. One that waits for ever, or spins
  below the level of the bootstrap thread, leaves the image running and not
  answering. One that spins above that level ends in a watchdog reset with no
  code.
- A failure of the supervisor is not detected. If it faults, the kernel ends
  it and nothing joins it. If it waits for ever, nothing notices. In both
  cases the image runs on, and a later failure of a process is not reported.
- The IPC calls of the image have no deadline. The image opted not to give
  them one. Under fail-stop no client waits on a process that has ended
  ([Limits](../supervision.md#limits)), so a deadline would only serve to
  detect a server that hangs, and for the services that the
  [caliptra-mcu-sw](https://github.com/chipsalliance/caliptra-mcu-sw)
  specification asks of the image it does that poorly:
  - The time of a call differs by orders of magnitude between operations and
    depends on the data: a wait for a request has no end, a signature or the
    hash of an image in Caliptra takes as long as the algorithm and the size
    need, an erase of flash takes as long as its length needs, and a firmware
    update goes at the pace of the remote end. The specification gives no
    worst case for them.
  - The servers are shared. A call also waits behind the calls of other
    clients to the same server, so a safe value depends on what every other
    client does.
  - A deadline that is too short stops the image, for example in the middle
    of a firmware update.
  - A client that is waiting for a request is not in a call with a deadline,
    so a server that hangs in that time is not reported.

  The limit is that a server that hangs also hangs every process that calls
  it, and none of them reports it.
- A hang of the bootstrap thread itself or a fault in the kernel ends in the
  watchdog expiring and the ROM starting the image again with no code.

For the SoC, a reset of the MCU with `FW_ERROR_FATAL` clear is the signature of
a hang that reached the watchdog. A service that stops answering while the MCU
does not reset is the signature of one that did not.

Four ways could close these limits later, and none is part of the design:
option 3 above, the two-phase watchdog below, a supervisor that calls each
process with a deadline and treats a missing answer as a failure, and a
deadline on the IPC calls, with which a client reports a server that does not
answer.

### Extension: a two-phase watchdog

This is not part of the design. It is a way to cover a hang of the supervisor
and to report it with a code, if that limit needs closing. It does not cover a
hang of another process.

In cascade mode, the watchdog's timer 1 timeout raises an error event and
starts timer 2, and the timeout of timer 2 raises the non-maskable interrupt
([MCI events and errors](./mci-events.md#watchdog-and-non-maskable-interrupt)).
The timer 1 timeout would be a pre-timeout that the kernel takes as an
interrupt. Clearing the timer 1 timeout event restarts both timers, which is
how the handler would restart the watchdog.

- The supervisor would bump a counter in a word that it can write and the
  kernel can read, once per completed iteration of its loop, from the loop
  itself.
- The handler would restart the watchdog only if the counter moved since the
  last timeout. If it did not, the handler would write a fatal code and the
  details, stop the watchdog and spin, as `stop_after_shutdown` does.
- The ROM sets the period of timer 2 to 1 cycle. The image would have to set a
  period that leaves the handler time to run.
- It needs the supervisor's memory map to allow a write to that one word. That
  has not been checked.
- It would add a second stop path, with details of its own, and a timer 2
  period to validate on the FPGA.

### What the design leaves to its implementation

- How the restart interval of the bootstrap thread and the ROM's timer 1 period
  nest. The ROM sets the period from its straps or to 800 million cycles, and
  the image does not change it. The restart interval shall be shorter than the
  period. If it is too close, a late wake of the bootstrap thread lets the
  watchdog fire before the thread restarts it.
- The level of the bootstrap thread, which decides which spinning threads
  keep it from restarting the watchdog.

## What the SoC does next

The image shall not decide what follows a stop. It shall leave the MCU stopped
with the code and the details in the MCI and the watchdog off, and shall run
again only after the SoC resets or power-cycles the subsystem.

What the SoC should do with `0xf000_0002` is the SoC's design: reset the
MCU, start a recovery flow, or hold the platform. A failure that repeats on
every boot gives a loop of resets if the SoC resets without a limit, and the
image keeps no count of earlier stops that the SoC could use.

## Readiness

Failure has a mirror, readiness, which this page does not design. The MCI's
firmware flow status has a milestone bit for each service the SoC waits for:
`FIRMWARE_MAILBOX_READY`, `FIRMWARE_SPDM_MCTP_READY`,
`FIRMWARE_SPDM_DOE_READY` and `FIRMWARE_PLDM_READY`, after
`FIRMWARE_OS_INITIALIZED`. caliptra-mcu-sw's runtime sets them as each of its
services comes up. The OpenPRoT runtime image sets `FIRMWARE_OS_INITIALIZED`
when its kernel starts. A process of the image cannot set a milestone itself,
because the MCI is mapped in the kernel only, so a readiness design needs a
path from a process to the kernel, which the image does not have.

## Security considerations

Any process of the image can stop it, because `pw_kernel` offers
`debug_shutdown` to every process and the image does not restrict it. A
compromised process can therefore take the root of trust down at will, and
can do so with a code that blames another cause; the kernel-derived thread
code in word 1 says which process did it.

A failure that a peer can cause from outside the MCU, such as a packet that a
service does not handle, stops the root of trust for the whole platform. With
the fail-stop policy an error in the handling of input is a denial of
service. The bound on this is in the processes and not in the policy: a
transport or a responder treats a malformed or unexpected message as input to
answer or drop, and ends only on an error of its own state or channels.

The stop path turns interrupts off and spins. It does not clear the RAM of
the processes, so whatever keys, sessions and measurements the image held
stay in RAM until the subsystem is reset or power-cycled.

The error records survive a warm reset, allowing the next boot to read the
error code and details ([The error records](./mci-events.md#the-error-records)).
A power cycle clears the records, making the next boot appear to be a first
boot. The same happens if firmware clears the records before they are read. The
SoC or any remote checker that needs the failure information has to read it
before the records are lost.

## Options deferred because they need a Pigweed change

The design uses only what the pinned Pigweed provides. These options would
improve it and were deferred because each needs a change to `pw_kernel` or to
Pigweed's tooling. Each is a candidate for a request to Pigweed.

| Option | What it would provide | Required change | Current design |
|---|---|---|---|
| Panic handler requests shutdown | Reports a panic with an error code | Modify Pigweed's system generator template | A panic leaves the process hung; the design relies on the no-panic-paths rule ([The panic handler](#the-panic-handler)) |
| Include process ID in error details | Gives the caller a stable process identifier | Extend `pw_kernel` to expose the caller's process ID | Records the thread code, derived from the name, in detail word 1 ([What the SoC sees](#what-the-soc-sees)) |
| Supervisor reports to bootstrap thread ([option 3](#the-options)) | Detects and reports a hung supervisor | Extend `pw_kernel` so a kernel thread can wait on an object that a process signals | The bootstrap thread restarts the watchdog independently of the supervisor ([The decision](#the-decision)) |
| Restrict which processes can request shutdown | Prevents a compromised process from shutting down the image | Add caller authorization checks to `debug_shutdown` in `pw_kernel` | Any process can request shutdown; the thread code identifies the caller ([Security considerations](#security-considerations)) |
| Process-defined readiness milestones | Lets the SoC observe when individual services become ready | Add a reporting path from a process to the kernel | Not supported ([Readiness](#readiness)) |

Two other options were deferred for other reasons. The
[two-phase watchdog](#extension-a-two-phase-watchdog) depends on a word that
the supervisor writes and the kernel reads, and whether that needs a change has
not been checked. A supervisor that calls each process with a deadline needs no
change, and was deferred for what it adds to each process
([The decision](#the-decision)).

## Open items

- The options above that need a Pigweed change, and whether each can land
  upstream or stays a local patch.
- The reaction of the SoC to `0xf000_0002`, and a limit on resets.
- Detection of a process that hangs, and of a failed supervisor
  ([The decision](#the-decision)). The caliptra-mcu-sw specification expects
  it of the watchdog: an expiry indicates "a hang or prolonged stall" of the
  runtime and leads to a reset and, past a count of boots, to the recovery flow
  ([MCU Runtime and SoC Image(s) Boot Flow](https://github.com/chipsalliance/caliptra-mcu-sw/blob/main/docs/src/image_loading.md#mcu-runtime-and-soc-images-boot-flow)).
  With option 1 a process that hangs does not cause that reset. The weight of
  this limit grows with the number of processes: a hang of a server that many
  processes call, such as the one for Caliptra's mailbox or for flash, stops
  all of them, and a process that no peer waits on, such as a periodic
  self-test, hangs with nothing outside the MCU to notice. The image shall
  close this item before it carries those services. One option is for a
  server to time out its own waits on hardware where the operation has a
  known bound, so that it reports the device that did not answer. The
  server knows its own worst case and a client does not. The option has the
  cost of a deadline: a value that is too short stops the image.
- Modules of their own for the errors of `i3c_server` and `mctp_server`.
- A record of a failure that survives a power cycle.
- Whether the stop path clears the RAM of the processes before it spins.
