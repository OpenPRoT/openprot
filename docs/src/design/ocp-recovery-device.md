# OCP Recovery: the eRoT as Device

The eRoT serves the OCP Recovery interface as the Device, and a
Recovery Agent on the platform drives it. The Recovery Agent pushes the
bytes and requests the activation, and the Device verifies the image and
boots or refuses it.
[OCP Recovery: the eRoT as Recovery Agent](./ocp-recovery-agent.md)
describes the second role, where the eRoT is the Recovery Agent for a
downstream device.

The boot selector in the eRoT walks a ladder of boot sources: the active
slot with its retries, the other slots, a golden copy where the board
declares one, then the OCP recovery firmware. The last rung lets the
eRoT enter streaming boot without intervention by a person. The OCP
recovery firmware is a separate signed image that serves the OCP
Recovery interface and verifies the image the Recovery Agent streams. Which rungs exist, and
their order, is board configuration. A technician with physical access
to the board can still set the hardware strap, which the chip samples
at power-on, before the boot selector runs. The strap is a service path
outside this design. The `Recovery` capability is a separate mechanism:
the orchestrator drives the `Recovery` capability to recover managed
devices, and the eRoT is not a managed device.

The Recovery Agent for the eRoT has to run without depending on the
eRoT. The eRoT releases the BMC from reset, so a BMC waits for the eRoT
and cannot push an image to an eRoT in recovery mode. A component that
boots independently of the eRoT takes the Recovery Agent role, for
example a rack manager.

This design covers the Device layer below any transport. The serving
function `dispatch` in `services/ocp-recovery/server` takes a command
byte and a payload and leaves the framing to the transport server, so
any transport whose server feeds `dispatch` works: I3C, SMBus, USB, I2C
or another bus. Whether a `dispatch` in firmware answers a read in time
depends on the transport, and the read timing on I3C is an open
question. The transport server applies the rules of the bus around
`dispatch`: the integrity check of each transfer, and the answer to a
transfer that the Device cannot take yet. On I3C, for example, the
transport server checks the PEC of each write, drops a write whose PEC
does not match, and latches protocol error `CrcError` (0x4) in
`DEVICE_STATUS`. On a bus where a NACK refuses every command, the
transport server answers with a NACK only while the FIFO Space Remaining
is 0.

## The wire layer

`services/ocp-recovery/api` holds the wire layer: the command byte
values `0x22` through `0x2f`, the access rule, the accepted length and
the scope for each one, and a packed layout per register.
`apply_agent_write` validates every byte of a write before storing any,
so when `apply_agent_write` refuses a write, the target register keeps
the bytes it held. A Recovery Agent that gets a refusal can send the
whole write again, because no field of the write took effect. The
Device advertises `OCP RECV` as the `PROT_CAP` magic, with major version
0x1 in byte 8 and minor version 0x1 in byte 9, the values that OCP
Secure Firmware Recovery 1.2 states for both bytes. Every value in this
document follows OCP Secure Firmware Recovery 1.2. This design is
compatible with the spec and not compliant, because the design departs
from the requirements that [Deviations from the
spec](#deviations-from-the-spec) lists.

`services/ocp-recovery/server` holds the registers and the dispatch
function. `RecoveryInterface` holds the single copy of the register
state, `dispatch` serves one Recovery Agent read or write against it,
and `FifoSink` is the seam the streamed bytes leave through. A
`FifoSink` that also implements `ByteSource` lets the verifier read the
image back.

## The staging region

The board configuration names the staging region, the storage the
`FifoSink` writes the streamed image to. The board builds the `FifoSink`
over that region and derives the staging capacity and the `PROT_CAP`
capability bits from the same entry. The storage has to keep the image
across the reset before the boot, only the eRoT may write the storage,
and the storage has to hold the largest image the board accepts.

The staging capacity bounds the image. The FIFO size in bytes 12 to 15
of `INDIRECT_FIFO_STATUS` is a separate value of the board
configuration. The FIFO size bounds a chunk, and both indices wrap at
the FIFO size.

## The streaming-boot sequence

The Recovery Agent starts every transfer, so the Recovery Agent finds
out by polling that the eRoT entered recovery mode: `DEVICE_STATUS`
answers `RecoveryMode` with the reason. The Device increments the
heartbeat field in `DEVICE_STATUS` while it runs. When `DEVICE_STATUS`
reads `RecoveryMode` on every poll, a heartbeat that changes between 2
polls tells the Recovery Agent that the Device waits for bytes, and a
heartbeat that stays the same tells the Recovery Agent that the Device
has stopped. A board that serves the interface declares its heartbeat
period in `PROT_CAP` byte 14, and the value has to be non-zero, because
a period of 0 states that the Device sends no heartbeat. When the
Recovery Agent starts polling, how often it polls and how many times it
streams again are Recovery Agent policy, outside this design.

The reason code in `DEVICE_STATUS` says why the eRoT entered recovery.
When the OCP recovery firmware is the first rung of the boot ladder, or
the board holds no local image, the eRoT reports
`FlashlessStreamingBoot` (0x12). When the boot selector starts the OCP
recovery firmware after a failed local boot, the eRoT reports the reason
code of the failed local boot from Table 3 of the spec: 0xb for a
missing or corrupt image,
`AuthenticationFailureMainFirmware` (0xc) for an image the boot
selector rejects on the signature, and 0xd for an anti-rollback
failure. The sequence diagram starts after the boot selector rejected
the signature of the operational image. After the verify refuses a
streamed image, the reason code names the failure of the refused image
and replaces the error of the previous boot.

Table 3 has no code for a mix of causes and no code for used-up boot
retries, so the board configuration sets both codes ([Board
parameters](#board-parameters)). When the boot selector rejects 1 local
image as corrupt and another on the signature, the eRoT reports 0xb
unless the board configuration sets 0xc. The signature verification also
returns an error for an image whose signature bytes are damaged, so a
0xc result can come from a corrupt image. The eRoT reports 0xc when the
boot selector rejects every local image on the signature. When the
active slot uses up the retries, the eRoT reports a vendor-defined code
from the range 0x80 to 0xff. After a streamed image failed to boot, the
OCP recovery firmware reports the same vendor-defined code in place of
`FlashlessStreamingBoot` (0x12) or the reason code of the failed local
boot.

An image that the eRoT activated runs unconfirmed until a successful
boot confirms the image. `TrialBoot` keeps the trial record of an
unconfirmed image, and the trial record survives a reset. A trial record
is open while no boot has confirmed the image. The boot side hands the
reason for the recovery and an open trial record to the OCP recovery
firmware. How the boot side stores both is a board decision.

The serving loop and the recovery flow of the OCP recovery firmware run
as separate execution contexts. The recovery flow blocks on
`take_activation` while the serving loop keeps answering the Recovery
Agent.

```mermaid
sequenceDiagram
    participant RA as Recovery Agent
    box Serving loop
    participant RF as eRoT recovery interface
    participant Staging as FifoSink
    end
    box Recovery flow
    participant Flow as eRoT recovery flow
    end

    Flow->>RF: set_device_state(RecoveryMode, AuthenticationFailureMainFirmware)
    Flow->>RF: set_recovery_status(AwaitingRecoveryImage, image 0)

    RA->>RF: read PROT_CAP (0x22)
    RF-->>RA: magic, version, capability bits
    RA->>RF: read DEVICE_ID (0x23)
    RF-->>RA: vendor and device identifiers
    RA->>RF: read DEVICE_STATUS (0x24)
    RF-->>RA: Device state RecoveryMode (0x3), reason 0xc

    RA->>RF: write INDIRECT_FIFO_CTRL (0x2d): CMS, reset, image size
    RF->>Staging: begin_image(size_bytes)
    RA->>RF: read INDIRECT_FIFO_CTRL (0x2d)
    RF-->>RA: reset field zeroed, reset done
    RA->>RF: read INDIRECT_FIFO_STATUS (0x2e)
    RF-->>RA: FIFO size, max transfer size, EMPTY

    loop one chunk per write, sized by INDIRECT_FIFO_STATUS
        RA->>RF: write INDIRECT_FIFO_DATA (0x2f)
        RF->>Staging: append(bytes)
        RA->>RF: read INDIRECT_FIFO_STATUS (0x2e)
        RF-->>RA: write index, read index, EMPTY
    end

    Flow->>RF: set_device_state(RecoveryPending, AuthenticationFailureMainFirmware)

    RA->>RF: write RECOVERY_CTRL (0x26): CMS, UseRecoveryImageFromCms (0x1), ActivateRecoveryImage (0xf)
    Flow->>RF: take_activation()
    Flow->>RF: set_recovery_status(BootingRecoveryImage, image 0)
    Flow->>Staging: verify the image through IncrementalVerifier
    RA->>RF: read RECOVERY_STATUS (0x27)
    RF-->>RA: state BootingRecoveryImage (0x2), image 0

    Note over RF,Flow: the verify passes, and the flow resets the eRoT through SelfReset
    Note over RA,Flow: Recovery Agent reads fail during the reset
    Note over Staging,Flow: the boot path verifies the image again and boots the image

    Flow->>RF: set_recovery_status(RecoverySuccessful, image 0)
    Flow->>RF: set_device_state(DeviceHealthy, NoBootFailureDetected)
    RA->>RF: read RECOVERY_STATUS (0x27)
    RF-->>RA: state RecoverySuccessful (0x3), image 0
    RA->>RF: read DEVICE_STATUS (0x24)
    RF-->>RA: Device state DeviceHealthy (0x1)

    Note over RF,Flow: the image runs unconfirmed until a successful boot confirms the image
```

After the reset, the "eRoT recovery flow" and "eRoT recovery interface"
lifelines stand for the image that runs after the reset.

In 1.2 the FIFO keeps 1 entry free, so the FIFO holds at most its size
minus 1 entry, and a Recovery Agent that paces by polling writes a
chunk while the FULL bit of `INDIRECT_FIFO_STATUS` is clear. How the
FIFO reads after a push depends on the `FifoSink`. A `FifoSink` that
takes each chunk inside `append`, while `dispatch` handles the
`INDIRECT_FIFO_DATA` write that carried the chunk, leaves the FIFO
empty with both indices equal after every push. A `FifoSink` that takes
chunks later leaves the chunk in the FIFO, and the Device sets FULL
while the FIFO Space Remaining is 0, which means that 1 more entry would
advance the write index to the read index.

`INDIRECT_FIFO_CTRL` and `INDIRECT_FIFO_STATUS` count 4-byte units, so
the image size, the FIFO size, the max transfer size and both indices
are 4-byte counts on the wire and the server converts them to bytes.

The announced size bounds the push. `begin_image` refuses an image size
above the staging capacity, and `dispatch` refuses the whole of an
`INDIRECT_FIFO_DATA` write that would carry the received bytes past the
announced size. The `FifoSink` then keeps the bytes it holds and the
indices do not move. For each refusal, `dispatch` latches a protocol
error the next `DEVICE_STATUS` read returns. [The scope rule and the
protocol-error latch](#the-scope-rule-and-the-protocol-error-latch)
lists the protocol error values, and the value for a write past the
announced size is an open question.

A second `INDIRECT_FIFO_CTRL` write in `ReceivingImage` or
`AwaitingActivation` starts a new image: the eRoT empties the
`FifoSink`, drops a verifier session and calls `begin_image` with the
new size. When the `FifoSink` cannot restart, `dispatch` refuses the
write.

The FIFO Space Remaining bounds each write. `dispatch` refuses the whole
of an `INDIRECT_FIFO_DATA` write that is larger than the FIFO Space
Remaining, because the write would advance the write index to the read
index or past the read index. The FIFO keeps the entries it holds, and
the indices do not move. FULL stays clear while the FIFO Space Remaining
is above 0, so a Recovery Agent that paces by polling can send an
`INDIRECT_FIFO_DATA` write larger than the FIFO Space Remaining.

Section 8.2.5 of the spec requires a NACK for any transfer that would
cause the write index to advance to equal the read index. On I3C, the
Block Write figure of section 8.4 shows the only ACK of the Device after
the address, before the command code and the length. The transport
server decides at the address and knows neither the command nor the
length of the write, so a NACK refuses every command, also the write
that starts a read of `DEVICE_STATUS` or `INDIRECT_FIFO_STATUS`. On a
bus where a NACK refuses every command, the transport server reads the
FIFO Space Remaining from `RecoveryInterface` and answers with a NACK
only while the FIFO Space Remaining is 0, and `dispatch` refuses a
larger write after the data arrived, without the NACK that section 8.2.5
requires. On such a bus the Device reports a max transfer size in
`INDIRECT_FIFO_STATUS` of at most the FIFO size minus 2 entries. A write
of the max transfer size into an empty FIFO then leaves a FIFO Space
Remaining of 1 entry, and the Device answers the status read that
follows. On every other bus the max transfer size is at most the FIFO
size minus 1 entry, so an empty FIFO takes a write of the max transfer
size.

## Verifying the streamed image

The Device treats the transport as unauthenticated, so the Device cannot
tell whether the bytes it received came from the Recovery Agent. The
Device verifies the image after the push, executes only bytes that a
verify covered, and keeps unverified bytes out of executable memory.

The verify step runs through `IncrementalVerifier`. The flow starts a
session and polls it over the image as a `ByteSource`, and an
`Authenticated` outcome carries the `AuthenticatedImage` that reports
the SVN. The flow compares that SVN against the SVN floor of the eRoT.

The flow verifies the image, resets the eRoT through `SelfReset`, and
the boot path verifies the image again before booting the image. The
staging region can change after the verify before the reset, by an
attack or by accident, so the verify at boot covers the bytes the boot
runs.

After the activation, the streamed image runs unconfirmed, like an image
from any other transport. Section 7.7 states that the activated image
"executes as an operational image", and section 7.8 requires
`DeviceHealthy` from a Device that runs operational firmware, so by
default `DEVICE_STATUS` reads `DeviceHealthy` (0x1) while the streamed
image runs unconfirmed. The spec has no requirement for 0x5, and the
board configuration can set `RunningRecoveryImage` (0x5) for the
unconfirmed streamed image. `DEVICE_STATUS` then reads 0x5 until a
successful boot confirms the image, and the eRoT writes `DeviceHealthy`
at the confirm. The trial record stores the interface that received the
image, so on such a board the eRoT reports 0x5 only for an image from
the Recovery Agent, and `DeviceHealthy` for an unconfirmed image from
another transport. By default, `dispatch` refuses a `DEVICE_RESET` write
with a supported reset value while `DEVICE_STATUS` reads `DeviceHealthy`
or `RunningRecoveryImage`, so the refusal covers the whole time the
streamed image runs unconfirmed, with either `DEVICE_STATUS` setting.

When the eRoT resets before the confirm, the image that boots next reads
the open trial record, and the eRoT reports that the image from the
Recovery Agent failed to boot: `RecoveryFailed` (0xc) in
`RECOVERY_STATUS`. When the OCP recovery firmware serves the interface
after the reset, `DEVICE_STATUS` reads `BootFailure` (0xe) with the
vendor-defined reason code that the eRoT reports for used-up boot
retries. After the hold time for the failure row ([Board
parameters](#board-parameters)), the OCP recovery firmware writes
`RecoveryMode` with the same reason code and `AwaitingRecoveryImage`, as
after a refused image. The spec populates the reason code only for
`RecoveryMode`, `RecoveryPending` and `BootFailure`, so the
`DEVICE_STATUS` value of a local image that boots next is an open
question. Section 7.6 of the spec requires 0xc when a recovery image
stage fails to activate, and this design reads the requirement as
covering an image that activated and then failed to boot.

Proposed mapping from the outcome to `RECOVERY_STATUS` and
`DEVICE_STATUS`:

| Outcome | RECOVERY_STATUS state | DEVICE_STATUS state and reason |
| --- | --- | --- |
| Image passes the verify before the reset and the verify at boot, and boots | `RecoverySuccessful` (0x3) | `DeviceHealthy` (0x1), or `RunningRecoveryImage` (0x5) until the confirm on a board that sets 0x5, no reason code |
| The streamed image resets before the confirm | `RecoveryFailed` (0xc) | `BootFailure` (0xe) and the vendor-defined reason code when the OCP recovery firmware serves the interface after the reset, an open question for a local image that boots next |
| Signature does not verify | `RecoveryImageAuthenticationError` (0xd) | `BootFailure` (0xe), `AuthenticationFailureRecoveryFirmware` (0xf) |
| The verify at boot refuses the image | `RecoveryImageAuthenticationError` (0xd) | `BootFailure` (0xe), `AuthenticationFailureRecoveryFirmware` (0xf) |
| Image SVN below the SVN floor | `RecoveryFailed` (0xc) | `BootFailure` (0xe), `AntiRollbackFailureRecoveryFirmware` (0x10) |
| Image malformed or short | `RecoveryFailed` (0xc) | `BootFailure` (0xe), `MissingOrCorruptRecoveryFirmware` (0xe) |
| Device cannot enter recovery | `ErrorEnteringRecoveryMode` (0xe) | `BootFailure` (0xe), `GenericHardwareError` (0x1) |

A Device that cannot enter recovery reports `BootFailure` rather than
`FatalError`. The Recovery Agent that [OCP Recovery: the eRoT as
Recovery Agent](./ocp-recovery-agent.md) describes ends the sequence on
both values, and reports `FailedRetriable` for `BootFailure` and
`FailedFatal` for `FatalError`.

The streamed image writes the values of the `RecoverySuccessful` row.
The image that serves the interface after the reset writes the row for
the verify at boot and the row for a streamed image that resets before
the confirm.

After the verify refuses a streamed image, the eRoT writes the failure
row and then returns to recovery mode without a `DEVICE_RESET` write
from the Recovery Agent. The eRoT returns to recovery mode after each of
these outcomes: the signature does not verify, the verify at boot
refuses the image, the image SVN is below the SVN floor, and the image
is malformed or short. The eRoT also returns to recovery mode after a
streamed image resets before the confirm, when the OCP recovery firmware
serves the interface after the reset. After the verify before the reset
refuses the image, the recovery flow empties the `FifoSink`, drops the
verifier session, writes `RecoveryMode` to `DEVICE_STATUS` with the
recovery reason code of the failure, and writes `AwaitingRecoveryImage`
to `RECOVERY_STATUS`. The Recovery Agent then announces and pushes a new
image. OCP Secure Firmware Recovery 1.2 marks `DEVICE_RESET` as not
required for a Device, so a Recovery Agent does not have to implement
the `DEVICE_RESET` write. If the eRoT kept `BootFailure`, a Recovery
Agent without the `DEVICE_RESET` write could not start a second push.

Section 7.6 of the spec gives no duration for the failure row, so the
board configuration sets how long the eRoT holds the failure row before
the return to recovery mode ([Board parameters](#board-parameters)).
With a hold time of 0, the eRoT writes `RecoveryMode` and
`AwaitingRecoveryImage` right after the failure row. The other settings
are a hold time above 0, and a hold until a Recovery Agent has read
`RECOVERY_STATUS` once. During the hold, `DEVICE_STATUS` reads
`BootFailure`, so `dispatch` refuses the FIFO commands. The hold covers
every failure row that precedes a return to recovery mode, including the
row for a streamed image that resets before the confirm when the OCP
recovery firmware serves the interface after the reset.

The verify at boot runs after the eRoT has reset through `SelfReset`.
The image that serves the interface after the reset starts with an empty
`FifoSink` and no verifier session, writes the failure row for the
verify at boot, then writes `RecoveryMode` to `DEVICE_STATUS` with the
recovery reason code of the failure and `AwaitingRecoveryImage` to
`RECOVERY_STATUS`. The row for a Device that cannot enter recovery keeps
`BootFailure`, because a Device that cannot enter recovery cannot take a
push, and `RecoveryMode` would request a push from the Recovery Agent.

A Recovery Agent can read the failure state in `RECOVERY_STATUS`,
`RecoveryFailed` (0xc) or `RecoveryImageAuthenticationError` (0xd), only
until the eRoT writes `AwaitingRecoveryImage`. After the return to
recovery mode, a poll reads the failure only in the recovery reason code
of `DEVICE_STATUS`. The reason code of the refused image replaces the
error of the previous boot, so a Recovery Agent that polls after the
return to recovery mode cannot read the error of the previous boot in
`DEVICE_STATUS`. The eRoT accepts a new push after every refused image,
so a Recovery Agent that pushes the same refused image again repeats the
sequence, and the eRoT sets no limit on the pushes. The eRoT as Recovery
Agent, which [OCP Recovery: the eRoT as Recovery
Agent](./ocp-recovery-agent.md) describes, stops at `MaxImages` or when
the orchestrator ends the recovery after the checkpoint timeout.

## The execution model

The OCP recovery firmware runs the recovery sequence as its main flow.
The flow runs straight through to the verify before the reset and blocks
on `take_activation` and `take_reset_request`, while the serving loop
keeps calling `dispatch`. After the reset, the boot path runs the verify
at boot and boots the image, and the image that runs after the reset
writes the status registers.

```mermaid
stateDiagram-v2
    [*] --> AwaitingRecoveryImage: enter recovery mode,<br/>error of the previous boot
    AwaitingRecoveryImage --> ReceivingImage: INDIRECT_FIFO_CTRL announces a size
    ReceivingImage --> ReceivingImage: each INDIRECT_FIFO_DATA write appends
    ReceivingImage --> ReceivingImage: a second INDIRECT_FIFO_CTRL write<br/>starts a new image
    AwaitingActivation --> ReceivingImage: a second INDIRECT_FIFO_CTRL write<br/>starts a new image
    ReceivingImage --> AwaitingActivation: every announced byte received,<br/>DEVICE_STATUS reports RecoveryPending
    ReceivingImage --> Verifying: take_activation() returns a request,<br/>image short
    AwaitingActivation --> Verifying: take_activation() returns a request
    Verifying --> Resetting: signature and SVN accepted
    Verifying --> ImageRefused: the verify refuses the signature or the SVN,<br/>or the image is short
    Resetting --> VerifyingAtBoot: SelfReset, the boot path starts
    VerifyingAtBoot --> Booting: the image verifies again
    VerifyingAtBoot --> ImageRefused: the image changed since the first verify
    ImageRefused --> AwaitingRecoveryImage: the eRoT writes the failure row,<br/>then RecoveryMode and AwaitingRecoveryImage
    Booting --> RunningUnconfirmed: the image starts,<br/>RecoverySuccessful, and DeviceHealthy<br/>or RunningRecoveryImage
    RunningUnconfirmed --> [*]: a successful boot confirms the image
    Booting --> FailedToBoot: the image does not start,<br/>and the eRoT resets
    RunningUnconfirmed --> FailedToBoot: the eRoT resets before the confirm
    FailedToBoot --> AwaitingRecoveryImage: the OCP recovery firmware boots next,<br/>writes the failure row, then RecoveryMode and AwaitingRecoveryImage
    FailedToBoot --> [*]: a local image boots next<br/>and writes RecoveryFailed (0xc)
```

`RECOVERY_STATUS` names none of `Verifying`, `Resetting`,
`VerifyingAtBoot` and `Booting`. The recovery flow runs `Verifying` and
`Resetting`, and the boot path runs `VerifyingAtBoot` and `Booting`. The
flow writes `BootingRecoveryImage` (0x2) when `take_activation` returns
the request, so a Recovery Agent that polls during the verify before the
reset reads `BootingRecoveryImage`. Recovery Agent reads fail during the
reset, and the image that runs after the reset writes
`RecoverySuccessful` or the failure. From `ImageRefused`, the eRoT
returns to `AwaitingRecoveryImage` without a `DEVICE_RESET` write, with
the reason code of the refused image in `DEVICE_STATUS`. When the verify
in `Verifying` refuses the image, the recovery flow empties the
`FifoSink` and drops the verifier session before the return to recovery
mode. When the verify in `VerifyingAtBoot` refuses the image, the eRoT
has reset through `SelfReset`, and the image that serves the interface
after the reset starts with an empty `FifoSink` and no verifier session.
In `RunningUnconfirmed`, `DEVICE_STATUS` reads `DeviceHealthy` by
default. On a board that sets `RunningRecoveryImage` for the unconfirmed
streamed image, `DEVICE_STATUS` reads `RunningRecoveryImage` until the
eRoT writes `DeviceHealthy` at the confirm. In `FailedToBoot`, the image
that boots next reads the open trial record and writes `RecoveryFailed`
(0xc) to `RECOVERY_STATUS`. When the OCP recovery firmware boots next,
the OCP recovery firmware then writes `RecoveryMode` and
`AwaitingRecoveryImage`, the same writes as after `ImageRefused`.

The serving loop and the recovery flow are split, so the recovery flow
can block without stalling the Recovery Agent:

```mermaid
flowchart LR
    subgraph wire["Serving loop, answers the Recovery Agent at once"]
        transport["Transport server"]
        dispatch["dispatch"]
        file["RecoveryInterface"]
    end
    subgraph policy["Recovery flow, blocks on events"]
        takes["take_activation<br/>take_reset_request"]
        verify["Verify the image"]
        reset["Reset through SelfReset"]
    end
    subgraph after["After the reset"]
        reverify["Boot path: verify at boot"]
        boot["Boot the image"]
        report["Image that runs after the reset"]
    end

    transport --> dispatch --> file
    file -.->|"take_activation and take_reset_request consume<br/>the pending writes"| takes
    takes --> verify --> reset --> reverify --> boot --> report
    verify -.->|"set_recovery_status"| file
    report -.->|"set_device_state, set_recovery_status"| file
```

The Recovery Agent polls `DEVICE_STATUS` and `INDIRECT_FIFO_STATUS` and
watches the heartbeat for as long as the flow runs, so the serving loop
must not block on the recovery flow, and `tick_heartbeat` shows the
Recovery Agent that the Device is alive.

Until a streamed image verifies and boots, every downstream device
stays in reset, and the OCP recovery firmware serves only the
interface.

## How this design relates to the HAL

`hal/blocking/ocp_recovery` is the HAL for firmware on a Device whose
recovery block answers the Recovery Agent in hardware, as on a Caliptra
subsystem. Through `RecoveryDriver`, that firmware sets the status
values and reads the image size, the FIFO and the activation request,
and `RecoveryDevice` runs the sequence for each image on top.

This page covers an eRoT without a recovery block. `RecoveryInterface`
and `dispatch` take the place of the recovery block, and the recovery
flow covers the steps of `RecoveryDevice`: the recovery flow reports
recovery mode and the awaited image, takes the image and waits for the
activation. The names of the `DEVICE_STATUS` and `RECOVERY_STATUS`
states on this page follow `DeviceStatus` and `RecoveryStatus` in the
HAL. The recovery flow differs from `RecoveryDevice` in these points:

- `RecoveryDevice` pulls the image out of the FIFO in words through
  `read_fifo`, and `dispatch` pushes each chunk into the `FifoSink`.
- The recovery flow resets the eRoT between the verify and the boot, and
  `RecoveryDevice` has no step for a reset.
- `RecoveryDriver` has no call for `DEVICE_RESET`, the heartbeat or the
  protocol error.

## Which image serves the interface

Up to the reset before the boot, the OCP recovery firmware serves the
interface. The boot selector starts the OCP recovery firmware at the
rung that the board configuration gives, after every local image failed
or as the first rung, before the Recovery Agent sends any bytes. How the
eRoT starts the OCP recovery firmware, what the OCP recovery firmware
contains and who may rewrite it are open questions on the boot side.

Whether a board serves OCP streaming at all is board configuration, and
a board that declares nothing builds no serving flow.

## The scope rule and the protocol-error latch

Each command belongs to a group, and the group sets the states in which
`dispatch` serves the command. Commands `0x22` through `0x27`, which are
`PROT_CAP`, `DEVICE_ID`, `DEVICE_STATUS`, `DEVICE_RESET`,
`RECOVERY_CTRL` and `RECOVERY_STATUS`, are always available. `HW_STATUS`
(`0x28`) has scope R in the command summary of the spec. Scope R
requires an active recovery interface, and a non-zero `DEVICE_STATUS`
indicates an active recovery interface. On a board that advertises
`PROT_CAP` bit 9, `dispatch` serves `HW_STATUS` while `DEVICE_STATUS`
byte 0 is non-zero. `DeviceHealthy` (0x1) is non-zero, so a Recovery
Agent can read `HW_STATUS` while the eRoT runs normally. The indirect
memory window (`0x29` to `0x2b`) and the vendor command (`0x2c`) are
unsupported in every state, and `dispatch` answers them with the
unsupported-command error.

The FIFO group (`0x2d` to `0x2f`) has scope R as well, and this design
serves the FIFO group in fewer states than scope R requires. The FIFO
group is available while `DEVICE_STATUS` byte 0 reads `RecoveryMode`
(0x3) or `RecoveryPending` (0x4), and only when `PROT_CAP` bit 12, FIFO
CMS support, is set. `dispatch` refuses the FIFO group in every other
state, `DeviceHealthy` (0x1) and `RunningRecoveryImage` (0x5) included:
the first means the Device runs outside recovery mode, and the second
means the streamed image already runs and the FIFO holds nothing the
Recovery Agent can use.

For each FIFO command that `dispatch` refuses because of the Device
state, `dispatch` latches protocol error `GeneralProtocolError` (0xff).

`BootFailure` (0xe) is neither `RecoveryMode` nor `RecoveryPending`, so
`dispatch` refuses the FIFO commands while `DEVICE_STATUS` reads the
failure row of a refused image. After the eRoT has emptied the
`FifoSink` and written `RecoveryMode`, `dispatch` serves the FIFO
commands again, and the Recovery Agent announces the size of the next
image without a `DEVICE_RESET` write.

A refusal changes no register except the error byte it latches.
`dispatch` validates access, length and every byte of the payload before
storing anything, latches a protocol error into `DEVICE_STATUS` byte 1,
and answers zero bytes. The latch clears when the Recovery Agent reads
`DEVICE_STATUS`, and the read returns the error that was latched before
the clear.

`dispatch` checks the values of a `DEVICE_RESET` write before the state
of the Device. First, in every state, `dispatch` latches protocol error
`UnsupportedParameter` (0x2) for a value the Device does not support:
`EnterRecoveryMode` (0xf) in byte 1, forced recovery, because the Device
reports `PROT_CAP` bit 1 as 0, and a reset value in byte 0 whose
`PROT_CAP` bit reads 0 (bit 3 for `ResetDevice` (0x1) and bit 2 for
`ResetManagement` (0x2)). Second, while `DEVICE_STATUS` reads
`DeviceHealthy` or `RunningRecoveryImage`, `dispatch` refuses a write
whose byte 0 holds a reset value the Device supports, because the Device
treats the transport as unauthenticated. The eRoT stores no reset
request and no other byte of the write, and `dispatch` latches protocol
error `GeneralProtocolError` (0xff). The board configuration can set a
refusal without a protocol error, or let the eRoT honor the reset in
both states ([Board parameters](#board-parameters)). In every other
state, `dispatch` stores the reset request, and the image that serves
the interface takes the reset request with `take_reset_request` and
resets the eRoT through `SelfReset`.

Byte 1 of `RECOVERY_CTRL` selects the recovery image. For an activate
write, the eRoT verifies the image in the `FifoSink` when byte 1 holds
`UseRecoveryImageFromCms` (0x1), the image from the CMS that byte 0
selects. The eRoT also verifies the image in the `FifoSink` for
`NoOperation` (0x0). The spec does not say whether an activation without
an image selection is valid, so the board configuration can refuse
`NoOperation`. For `UseRecoveryImageStoredOnDevice` (0x2), `dispatch`
latches protocol error `UnsupportedParameter` (0x2), as section 9.1 of
the spec requires for an image selection the Device does not support.

Protocol error values by refusal:

| Protocol error | Refusal |
| --- | --- |
| `UnsupportedCommand` (0x1) | a command the Device does not serve (`0x29` to `0x2c`), a write to a read-only command |
| `UnsupportedParameter` (0x2) | a byte value the field does not define or the Device does not support: forced recovery, a reset the Device does not support, `UseRecoveryImageStoredOnDevice` (0x2), an image size above the staging capacity |
| `LengthWriteError` (0x3) | a write whose length differs from the length of the command |
| `CrcError` (0x4) | a write whose integrity check fails, latched by the transport server |
| `GeneralProtocolError` (0xff) | a FIFO command in a state outside `RecoveryMode` and `RecoveryPending`, a `DEVICE_RESET` write refused in `DeviceHealthy` or `RunningRecoveryImage`, an `INDIRECT_FIFO_DATA` write larger than the FIFO Space Remaining, a second `INDIRECT_FIFO_CTRL` write when the `FifoSink` cannot restart |

## Board parameters

Where OCP Secure Firmware Recovery 1.2 leaves a behaviour to the
implementer, the board configuration sets the behaviour, and each
parameter has a default.

| Parameter | Default | Other settings |
| --- | --- | --- |
| Reason code when the boot selector rejects 1 local image as corrupt and another on the signature | 0xb | 0xc |
| Reason code for used-up boot retries, and for a streamed image that resets before the confirm | 0x80 | a value from 0x81 to 0xff |
| `DEVICE_STATUS` state while the streamed image runs unconfirmed | `DeviceHealthy` (0x1) | `RunningRecoveryImage` (0x5) |
| Hold of the failure row before the return to recovery mode | hold time 0 | a hold time above 0, or a hold until a Recovery Agent has read `RECOVERY_STATUS` once |
| `DEVICE_RESET` write with a supported reset value while `DEVICE_STATUS` reads `DeviceHealthy` or `RunningRecoveryImage` | refuse with protocol error `GeneralProtocolError` (0xff) | refuse without a protocol error, or honor the reset |
| Activate write with `NoOperation` (0x0) in `RECOVERY_CTRL` byte 1 | verify the image in the `FifoSink` | refuse with protocol error `UnsupportedParameter` (0x2) |

## Deviations from the spec

This design, or the board setting that a point names, departs from OCP
Secure Firmware Recovery 1.2 in these points:

- The OCP recovery firmware is a signed image. Section 5.2 states that
  "Immutable hardware SHALL serve as the Device root-of-trust for
  recovery purposes", and for the SMBus interface the spec states that
  the recovery protocol "MUST be embedded into ROM or dedicated
  hardware".
- `dispatch` serves the FIFO group only in `RecoveryMode` and
  `RecoveryPending`. Scope R covers every non-zero `DEVICE_STATUS`.
- On a bus where a NACK refuses every command, `dispatch` refuses an
  `INDIRECT_FIFO_DATA` write larger than the FIFO Space Remaining
  without the NACK that section 8.2.5 requires.
- `dispatch` refuses a `DEVICE_RESET` write with a supported reset value
  while `DEVICE_STATUS` reads `DeviceHealthy` or `RunningRecoveryImage`,
  unless the board configuration sets otherwise. The command summary of
  the spec gives `DEVICE_RESET` scope A, always available.
- The board configuration can set `RunningRecoveryImage` (0x5) for the
  time a streamed image runs unconfirmed, so that a Recovery Agent reads
  from `DEVICE_STATUS` that the image still runs unconfirmed. Section
  7.7 states that the activated image "executes as an operational
  image", and section 7.8 requires `DeviceHealthy` from a Device that
  runs operational firmware. The spec names 0x5 only in the
  `DEVICE_STATUS` table.

## Out of scope

- Forced recovery. The Device reports `PROT_CAP` bit 1 as 0 and latches
  protocol error `UnsupportedParameter` (0x2) for a `DEVICE_RESET` write
  that requests forced recovery.
- Multi-stage activation
- The indirect memory window and the vendor command
- The transport binding
- Downstream devices, which
  [OCP Recovery: the eRoT as Recovery Agent](./ocp-recovery-agent.md)
  covers

## Open questions

- Which image serves the interface after the reset? That image reports
  the outcome to the Recovery Agent. After the verify at boot refuses
  the streamed image, or the streamed image resets before the confirm,
  the streamed image can neither write the failure row nor take the next
  push. When a confirmed operational image boots next, how long does
  that image report `RecoveryFailed` (0xc), and which `DEVICE_STATUS`
  state does that image report? The spec populates the reason code only
  for `RecoveryMode`, `RecoveryPending` and `BootFailure`, so an image
  that reports `DeviceHealthy` has no reason code for the streamed image
  that failed to boot.
- What resets the eRoT when an unconfirmed streamed image hangs? A
  streamed image that hangs serves no `DEVICE_RESET` write, so the reset
  has to come from a watchdog, and the boot path has to tell a watchdog
  reset of the unconfirmed image from any other reset.
- Who owns the staged image after the reset? How does the boot path
  learn that a staged image waits, when does the eRoT invalidate the
  staged image, and does the streamed image repair the local slots or
  advance the SVN floor? Does the verify at boot compare the SVN, and
  which mechanism keeps unverified bytes out of executable memory?
- What does `dispatch` do with a write during `Verifying` and
  `Resetting`? `DEVICE_STATUS` still reads `RecoveryPending`, so
  `dispatch` serves the FIFO commands while the verifier reads the
  `FifoSink`, and a second `INDIRECT_FIFO_CTRL` write would empty the
  `FifoSink` under the verifier. How long does a pending activation or a
  pending reset request stay valid?
- Who writes `RecoveryPending`? The sequence diagram has the recovery
  flow write `RecoveryPending` after the last chunk. An activation in
  `ReceivingImage` starts the verify of a short image, so
  `DEVICE_STATUS` goes from `RecoveryMode` to the failure row without
  `RecoveryPending` in between. After a second `INDIRECT_FIFO_CTRL`
  write in `AwaitingActivation`, does the recovery flow write
  `RecoveryMode` again, or does `DEVICE_STATUS` keep `RecoveryPending`
  for an image that the eRoT holds only in part?
- Which protocol error does `dispatch` latch for an `INDIRECT_FIFO_DATA`
  write that would carry the received bytes past the announced size?
  Section 9.1 of the spec defines the length write error,
  `LengthWriteError` (0x3), for a command with an incorrect number of
  bytes, and `GeneralProtocolError` (0xff) is the other candidate.
- Which protocol error does the latch keep when `dispatch` refuses 2
  writes between 2 `DEVICE_STATUS` reads: the first or the second?
- Which of `PROT_CAP` bit 2 (management reset), bit 3 (Device reset) and
  bit 11 (flashless boot) does the eRoT set, and what does the eRoT do
  with byte 2 of `DEVICE_RESET`, the interface control?
- Does the eRoT limit the pushes? The transport is unauthenticated, the
  eRoT accepts a new push after every refused image, and each push
  writes the staging region.
- What does the eRoT do when 2 transport servers feed 1
  `RecoveryInterface`? Section 8.4 of the spec has the Recovery Agent
  select and use only 1 bus protocol per recovery session.
- Which I3C dynamic address does the eRoT answer on after the reset
  before the boot? The Recovery Agent reads the outcome after the reset,
  and a reset of the I3C target drops the dynamic address.
- Can firmware command the I3C hardware to refuse a single write? A NACK
  at the address refuses every command, so this design answers with a
  NACK only while the FIFO Space Remaining is 0.
- Can the recovery flow run on `RecoveryDevice`, over a `RecoveryDriver`
  that `RecoveryInterface` implements? The eRoT and a Device with a
  recovery block would then share one sequence, and the differences
  under "How this design relates to the HAL" need an answer first.
- Who may rewrite the OCP recovery firmware? The OCP recovery firmware
  is a signed image and not ROM, so an update can replace the code that
  serves the interface.
- May firmware that the ROM verifies run the recovery protocol? The spec
  requires the recovery protocol in ROM or dedicated hardware for SMBus
  and does not repeat the rule for I3C or USB. The list of deviations
  holds the placement of the OCP recovery firmware until the question
  has an answer.
- Does a `dispatch` in firmware answer a read on I3C in time? The time
  the interrupt handler takes decides the answer: probably yes on
  silicon, and on an FPGA only with a careful interrupt handler.

Further questions concern the boot side and platform policy: the OCP
recovery firmware, the boot order, the reset wiring, `LockdownLatch`,
the push mechanism, timing, and a small first image that loads the rest
over PLDM firmware update.

## Gaps

- This design names code that `main` does not hold yet: the crates
  under `services/ocp-recovery`. `IncrementalVerifier`, `SelfReset`,
  `ErotUpdate` and `AuthenticatedImage` exist on the
  `ocp-global-demo-wip` branch.
- `FifoSink` in the draft of the `services/ocp-recovery` crates has no
  way to report that the FIFO is full, so a `FifoSink` that takes chunks
  later cannot set FULL.
- The draft `dispatch` compares no `INDIRECT_FIFO_DATA` write with the
  FIFO Space Remaining and returns the same value for a refused write
  and a stored write, so the transport server cannot tell a refused
  write from a stored write. `RecoveryInterface` in the draft has no
  call that returns the FIFO Space Remaining.
  `IndirectFifoStatus::advance_indices` in `services/ocp-recovery/api`
  takes a transfer of any length and wraps the write index at the FIFO
  size.
- The draft `dispatch` serves `HW_STATUS` while `DEVICE_STATUS` reads
  `StatusPending` (0x0), because `RecoveryCommand` in the draft gives
  `HW_STATUS` the scope `Always`. `RecoveryCommand` on the
  `ocp-streaming-recovery` branch gives `HW_STATUS` scope R.
- The draft `RecoveryInterface` has no call through which the transport
  server latches protocol error `CrcError` (0x4), so the transport
  server cannot report a write whose PEC did not match.
- No code holds the boot selector, no code connects the boot path with
  `TrialBoot`, and no code hands the reason for the recovery or an open
  trial record to the OCP recovery firmware.
- No code holds the setting that writes `RunningRecoveryImage` for an
  unconfirmed streamed image and `DeviceHealthy` at the confirm.
- The draft `dispatch` latches protocol error `UnsupportedCommand` (0x1)
  for a FIFO command that `dispatch` refuses because of the Device
  state, where this page states `GeneralProtocolError` (0xff).
  `StagingError` in the draft has no variant for a `FifoSink` that
  cannot restart, and the draft `dispatch` latches
  `UnsupportedParameter` (0x2) for every `StagingError`.
- No code gives the recovery flow a time source for a hold time above 0,
  and the draft `RecoveryInterface` does not record that a Recovery
  Agent read `RECOVERY_STATUS`.
- The draft `dispatch` stores a `DEVICE_RESET` write in every state and
  has no board parameter for the refusal in `DeviceHealthy` and
  `RunningRecoveryImage`.
- `hal/blocking/ocp_recovery` names these states with a shorter name
  than the spec words that `services/ocp-recovery/api` and this page
  use:

  | Register | `hal/blocking/ocp_recovery` | `services/ocp-recovery/api` and this page |
  | --- | --- | --- |
  | `DEVICE_STATUS` | `Healthy` | `DeviceHealthy` |
  | `DEVICE_STATUS` | `Error` | `DeviceError` |
  | `RECOVERY_STATUS` | `NotInRecovery` | `NotInRecoveryMode` |
  | `RECOVERY_STATUS` | `AwaitingImage` | `AwaitingRecoveryImage` |
  | `RECOVERY_STATUS` | `BootingImage` | `BootingRecoveryImage` |
  | `RECOVERY_STATUS` | `Successful` | `RecoverySuccessful` |
  | `RECOVERY_STATUS` | `Failed` | `RecoveryFailed` |
  | `RECOVERY_STATUS` | `AuthenticationError` | `RecoveryImageAuthenticationError` |
  | `RECOVERY_STATUS` | `ErrorEnteringRecovery` | `ErrorEnteringRecoveryMode` |
  | `RECOVERY_STATUS` | `InvalidCms` | `InvalidComponentAddressSpace` |
