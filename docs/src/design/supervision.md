# Supervision

This page describes how an OpenPRoT system image detects when a process ends and
decides what to do next. The same mechanism works across chips, but each image
determines how failures are handled and reported.

The page uses "shall" for a requirement on an image, a supervisor or a process.
Other sentences describe how the kernel behaves, or give a reason.

## Summary

A system image runs its services as separate processes. If a process faults, the
kernel terminates it while the remaining processes continue running. However,
other processes are not notified when a service exits, and a service that stops
making progress may go undetected. As a result, the image can appear healthy
even when a service has failed or become unresponsive. Neither the remaining
services nor the platform relying on the image can reliably determine whether
the system is functioning as expected.

Supervision closes that gap. A supervisor shall be an unprivileged process that
holds a process object for each process it monitors. It shall wait for process
termination events, determine why each process ended, and apply the image's
supervision policy.

The supervision mechanism is the same across platforms, but the policy is
image-specific. Each image shall decide whether a process failure terminates the
image, restarts the failed process, or leaves it stopped, and what failure
information it reports.

Supervision detects termination only. A service that stops making progress
without terminating is outside its scope (see [Limits](#limits)).

## Terms

- **System image.** The firmware running on a chip using `pw_kernel`. It
  consists of a kernel and a set of userspace processes built together from one
  `system.json5`.
- **Process and service.** A process has its own memory and one or more
  threads. A service is a process that handles requests from other processes or
  from outside the chip. This document uses "process" for the general case.
- **Client and server.** A server is a process that answers requests on a
  channel. A client is a process that sends requests to it and waits for the
  reply. A call is in flight from the moment the client sends the request until
  it receives the reply.
- **`system.json5`.** The file that defines the processes in an image, including
  their memory, threads, and kernel objects.
- **Process object.** A kernel object representing another process. A holder can
  wait for that process to terminate, join it to obtain its termination status,
  start it again after it has been joined, or terminate it. These operations
  require possession of the corresponding process object. When the process
  ends, the kernel raises the `JOINABLE` signal on the object, which wakes a
  thread waiting on it, directly or through a wait group. Joining the process
  returns its exit status and clears the signal.
- **Wait group.** A kernel object that allows a thread to wait for events on
  multiple objects at once.
- **Supervisor.** An unprivileged process that holds process objects for the
  processes it monitors, detects their termination, and applies the image's
  supervision policy.
- **Supervision.** Detecting process termination and responding according to a
  policy, such as restarting the process, leaving it stopped, or terminating the
  image.

## Goals and non-goals

Supervision shall:

- Make the failure of a process visible. It cannot go unnoticed.
- Make the response one the image chose, not whatever the kernel does by default.
- Record which process failed and how.

It does not:

- Recover a process's state. A restarted process starts from nothing.
- Detect a process that keeps running but has stopped making progress, or one
  that misbehaves. It detects termination only.
- Replace the watchdog. The watchdog covers a kernel or supervisor that stops
  running.

## Failure model

A supervisor sees how a process ended, and not why. It joins the ended process
and reads its exit status:

| Exit status | Meaning |
|---|---|
| `Success(code)` | The process returned from its entry or called `process_exit` with `code`. The kernel reports any code, including a nonzero one, as `Success`, so the image decides what each code means. |
| `UnhandledException` | The kernel ended the process after an exception it did not handle, such as a fault. |
| `TerminatedBySyscall` | Another holder of the process object ended it. |
| `TerminatedByKernel` | The kernel ended it directly. |

The status type is non-exhaustive, so the supervisor shall handle statuses it
does not know with a wildcard. A fifth status, `ProcessTerminated`, applies to
threads only.

Causes of failure map onto these statuses as follows:

| Cause | What the supervisor sees | Detected |
|---|---|---|
| A fault, such as an access outside the process's memory | `UnhandledException` | Yes |
| The process returns from its entry | `Success(0)`, or `Success(code)` | Yes |
| The process ends on an error it cannot handle | `Success(code)` with the code it passed | Yes |
| The process is terminated | `TerminatedBySyscall` or `TerminatedByKernel` | Yes |
| A panic | Depends on the panic handler, see below | Sometimes |
| The process spins, or waits for ever | Nothing | No |
| The process asks the kernel to shut down the image | The image stops | Not by the supervisor |
| The kernel faults | Nothing | No |

A panic ends the process only if its panic handler makes it end. The handler
that the system generator emits for a `multi_process_app` is an empty loop, so
a panic there looks like a spin and goes undetected. Handlers in Pigweed's
examples call `process_exit(Error::Internal)`, which the supervisor sees as
`Success(Internal)`. A handler can also ask the kernel for a shutdown, which
stops the image. An image that requires a panic to be detected shall set a
handler that ends the process or asks for a shutdown.

A supervised process shall have no panic paths, as required by the repository's
[Coding Style](../coding-style.md). The panic handler is a backstop for
unexpected panics, not a normal error-handling mechanism. Because it provides
less diagnostic information than a process-specific error code, a process shall
report its own failures with an error code rather than by panicking. How it
ends with that code is the image's choice: it exits, and the supervisor applies
the policy, or it asks for a shutdown, as an image with the fail-stop policy
requires ([Shutdown path](#shutdown-path)).

An image shall choose its response per process and per status. A clean exit of a
service that is meant to run for ever is a failure in most images. A clean exit
of a process that finishes its job is not, and Pigweed's reference supervisor
treats the exit of its game process that way: it shuts the system down.

## Common Mechanism and Image-Specific Policy

For every image, the supervisor shall:

- Hold only the handles that `system.json5` grants it. By default that means no
  channel, interrupt or device mapping. An image that gives it one, for example
  to reach the watchdog, shall record the exception and its reason.
- Have one wait group and one blocking loop. The wait shall be its only blocking
  call, and it shall have a deadline. Pigweed's reference supervisor
  (`pw_kernel/examples/adventure/apps/supervisor/main.rs`) waits 15 seconds and
  starts the wait again when the deadline passes, which leaves room for
  periodic work such as a restart delay or a watchdog restart.
- Join each joinable process, once per wake-up, and classify how it ended
  exhaustively, with a wildcard for statuses it does not know.
- Follow the repository's coding rules: no panic paths, no unchecked indexing or
  arithmetic, no `unsafe`. Pigweed's reference supervisor breaks several of
  these.
- Keep its decision separate from its syscalls, so the decision can be tested on
  the host.

Each image shall specify:

- **The policy.** Stop the image (fail-stop), restart the failed process with
  backoff (restart), or leave it stopped while the others continue running. An
  image shall restart a process only when losing the process's state does not
  violate its correctness guarantees. A cache that can be discarded and rebuilt
  is fine; losing a session, measurement, or in-flight write may not be. Clients
  of a restarted process shall use deadlines, handle interrupted requests, and
  account for uncertain outcomes. An image that restarts a process shall specify
  the limit on restart attempts, the backoff between them, what happens when a
  restart itself fails, and the outcome when the limit is reached: fail-stop or
  leave stopped. Without these, a failing process restarts for ever.
- **What a stop reports,** and to whom. See [Shutdown path](#shutdown-path).
- **Who restarts the watchdog,** and whether a hung process is detected. See
  [Watchdog](#watchdog).
- **The supervisor's priority** relative to the processes it watches.

How a stop is reported, who owns the watchdog and the reset path, and how the
image is built and tested are chip specific. They belong to the page that binds
this pattern to a chip.

## Shutdown path

When policy is fail-stop, a process that cannot go on and a supervisor that sees
another process end stop the image through one path. Part of the path is the
same on every chip, and part is the image's own.

The same on every chip:

- A process shall ask for the shutdown with the `debug_shutdown` syscall and a
  32-bit code. The kernel calls the `shutdown` function of the image's target
  with that code, on the calling thread, and the function does not return.
- A process shall make the request through the crate `util/shutdown`, with a
  `util/error` code, so that every request has a module and a value that say
  why. No process shall call the syscall directly.
- A supervisor under fail-stop shall ask with a code that says that a child
  ended, how it ended, and which child it was.
- An image that sets the panic handler of its processes shall make the handler
  ask with a code that says that the process panicked.
- An image that uses fail-stop shall define the `shutdown` function of its
  target. The kernel's default panics, which halts the image with the code in
  its console and nothing for the platform.

The image's own: the `shutdown` function of the target shall

1. identify the process that made the request, if the platform needs to know;
2. make the failure visible to the platform through the channel the chip
   provides, before anything can overwrite it;
3. stop whatever would start the image again or overwrite the report, such as
   the watchdog; and
4. not return, leaving the image stopped until the platform resets it.

Two properties of the kernel bound this. The code is the caller's own, and the
kernel's handler does not check which process calls the syscall, so any process
can stop the image with any code. The syscall is named `debug_shutdown`, and
the kernel's source marks it as a candidate to move to a power-management
object. Routing every request through `util/shutdown` means that a move changes
one crate.

## Watchdog

A watchdog detects the absence of timely servicing. It expires when whatever
services it stops doing so, which makes it a check on that component and on
failures that process supervision cannot see, such as a supervisor that stops
running. An image that relies on the watchdog to detect a failed supervisor
shall make servicing the watchdog depend on the supervisor remaining responsive.
A watchdog serviced independently by a timer does not establish that the
supervisor is healthy.

An image shall establish this dependency in one of two ways:

- **The supervisor services the watchdog.** The supervisor shall wait with a
  deadline and service the watchdog once per loop iteration, under the condition
  below. If the supervisor stops making progress, servicing stops and the
  watchdog eventually expires. This requires mapping the watchdog registers into
  the supervisor, an exception to its default permissions. If the watchdog
  shares a register block with other controls, such as the Caliptra MCU's
  fatal-error registers, the supervisor also gains access to those controls.
  Expiry often causes a hardware reset without reporting the failure.
- **The supervisor signals the watchdog owner.** A separate component shall own
  the watchdog registers and shall service the watchdog only while it receives
  timely signals from the supervisor. If a signal is late, the owner may report
  the failure before allowing the watchdog to expire. This keeps the watchdog
  registers out of the supervisor but requires a communication path. If the
  owner is a kernel thread, whether a process can signal it has not been
  verified. If the owner is another process, the supervisor needs a channel or
  signal object, an exception to its default permissions.

The second way is preferred because it preserves the supervisor's
least-privilege design and allows failures to be reported before reset.

**What authorizes a signal.** The supervisor shall send a signal, or service the
watchdog, only at the end of a completed loop iteration. An iteration is
complete when the wait has returned, either with an event or on its deadline,
every process that was joinable has been joined, and the image's policy has been
applied to each. The signal shall come from the loop itself and never from a
separate thread or timer, so that a loop that is stuck, or that has stopped
processing termination events, stops signaling. A burst of termination events
does not starve the watchdog, because each iteration signals when it completes.
Each image shall state the interval at which an idle loop signals, which is the
deadline of its wait, and shall keep it shorter than the watchdog's timeout.

In both cases a serviced watchdog shows only that the supervisor is running. A
process that spins never terminates, so the supervisor does not see it and keeps
servicing the watchdog. Detecting such a process needs the supervisor to probe
it, or progress reports from the process (see [Limits](#limits)).

An image that cannot provide the signaling path shall either use the first way
or service the watchdog independently, accepting that the latter cannot detect
supervisor failure. Each image shall document its choice.

## Limits

- The supervisor detects process termination, not hangs. A process stuck in an
  infinite loop or waiting indefinitely requires additional monitoring, such as
  the supervisor probing each process with a deadline, or progress reports.
- A client with a call in flight to a server that ends is woken, with an error,
  only when the supervisor joins the server's process. Until then it keeps
  waiting.
- A client that calls a server after the server's process has ended and been
  joined is not answered. It waits until its own deadline, and a client with no
  deadline waits for ever.
- So an image that runs on after a process ends, because it restarts the process
  or leaves it stopped, shall give its IPC calls a deadline. Its supervisor
  shall join an ended server promptly, and before it starts the server again.
  This bounds when a restart is safe. An image with the fail-stop policy stops
  when a process ends, so no client is left waiting, and it may call without a
  deadline.
- A deadline also turns a server that hangs into an error in its client, which
  the client can report. Without one, the client waits with the server and the
  hang spreads to every process that calls it. The deadline has a cost. Each
  call needs a value with margin for a loaded system and for the longest
  operation of the server, and a deadline that is too short reports a failure
  that did not happen, which under fail-stop stops the image. Each image shall
  state whether its IPC calls have deadlines.
- A supervised process shall end in a way that is visible. A fatal error that
  ends in `loop {}` is invisible. One that ends in an exit is visible to the
  supervisor, and one that ends in `debug_shutdown` stops the whole image, not
  just that process.
- Nothing watches the supervisor unless the watchdog is made to depend on it
  (see [Watchdog](#watchdog)). Even then, the watchdog shows that the supervisor
  runs. It says nothing about the health of the processes it watches.
- `pw_kernel` is experimental. This page describes the pinned Pigweed, and has to
  be checked again when the pin moves.
