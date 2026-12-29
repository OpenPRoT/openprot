# OCP Recovery: the eRoT as Recovery Agent

On this page the eRoT is the Recovery Agent and a downstream device is
the Device. The downstream device serves the OCP Recovery registers, and
the eRoT reads the registers, pushes the image and requests the
activation. [OCP Recovery: the eRoT as Device](./ocp-recovery-device.md)
describes the opposite assignment, where the eRoT serves the registers
and another component on the platform is the Recovery Agent.

The role applies to a downstream device that serves OCP Recovery and
boots from an image a Recovery Agent streams, for example a CPU or a
NIC. Such a downstream device enters recovery mode after it failed to
boot from flash, or on every boot when it holds no image in flash. The
eRoT runs the same sequence in both cases. For a downstream device whose
boot flash the eRoT writes, the orchestrator restores the image through
the `Recovery` capability, and the eRoT sends no OCP Recovery command.

The command codes and register values on this page come from OCP Secure
Firmware Recovery 1.2. This design is compatible with the spec. The
board configuration can select a setting that departs from the spec or
fits only a downstream device that departs from the spec, and
[Deviations from the spec](#deviations-from-the-spec) lists each such
setting.

The eRoT sends each command through a driver that implements
`RegisterAccess`, as a block read or a block write over the bus that
connects the eRoT to the downstream device. Any bus with such a driver
carries the commands: I3C, SMBus, USB, I2C or another bus. The board
decides the bus, and the sequence stays the same on every bus. The
contract of `RegisterAccess` puts every rule of the bus in the driver,
so the sequence passes only the command and the register bytes. On I3C,
for example, the driver assigns the dynamic address of the downstream
device through ENTDAA, appends the PEC to each write, checks the PEC of
each read, and refuses a write longer than the maximum write length that
the downstream device reports.

## When the role runs

A downstream device in reset serves no registers. The orchestrator
keeps the reset line, and the Recovery Agent runs as an app outside the
orchestrator, because a push takes many register accesses and the
orchestrator loop waits for no other app. An IPC channel joins the
orchestrator and the Recovery Agent:

- The orchestrator posts `Released` with a new boot cycle number when it
  releases the downstream device through `BootControl::release`, and
  `Stop` when it puts the downstream device in reset through
  `BootControl::hold_in_reset` or when it stops waiting for the report
  of the Recovery Agent. The wait ends when the checkpoint timeout of
  the downstream device fires, or when the board reads `Booted` for a
  downstream device that reports no end state. The board reads `Booted`
  from the count of activated images or from another signal. A post does
  not block the orchestrator, and a newer post replaces a post the
  Recovery Agent has not taken yet.
- The Recovery Agent sends a report with the boot cycle number of the
  last `Released` post and the status of the push, once after each
  change of the status. The orchestrator drops a report with an older
  boot cycle number.

After a `Released` post the Recovery Agent runs 1 recovery for the boot
cycle. After an end state or a `Stop` post, the Recovery Agent makes no
register access until the next `Released` post. The orchestrator reads
the report as the boot evidence of the downstream device and decides
from the report whether the downstream device booted:

| Report | `BootStatus` |
| --- | --- |
| none yet, or a sequence that runs | `Booting` |
| `RecoverySuccessful` in `RECOVERY_STATUS`, or `DeviceHealthy` or `RunningRecoveryImage` in `DEVICE_STATUS` | `Booted` |
| `RecoveryImageAuthenticationError` in `RECOVERY_STATUS`, `FatalError` in `DEVICE_STATUS`, no image for the requested index, an image size the eRoT refuses, the activation limit, a bug in the sequence code of the Recovery Agent (`SequenceError::Inconsistent`) | `FailedFatal` |
| every other failure state in `RECOVERY_STATUS` or `DEVICE_STATUS`, a write that the downstream device refuses, a failed access that ends the sequence | `FailedRetriable` |
| a step that the Recovery Agent repeats: a failed register read, a failed read from the image source until the repeat limit, a scratch buffer too short for a chunk until the repeat limit, an `INDIRECT_FIFO_CTRL` read back with another CMS or another image size, an `INDIRECT_FIFO_STATUS` with a read-only or unsupported region type or a max transfer size of 0 | `Booting` |
| an image that the image source cannot serve yet (`ImageLookup::NotReady`) | `Booting` |
| no sequence after a `Released` post, the repeat limit after failed reads from the image source or a scratch buffer too short for a chunk | `FailedRetriable` |

The repeat limit (`MaxRepeats`) bounds the repeats of a step that fails
without a register access: a failed read from the image source, or a
scratch buffer too short for a chunk. The state of the downstream device
cannot end these repeats, because the failed step reads no register. A
failed register access that the Recovery Agent repeats does not count
toward the repeat limit. The repeats end when the access succeeds, or at
the next `Released` or `Stop` post.

The report states whether the downstream device booted. The transport
does not authenticate the registers, so the attestation of the
downstream device identifies the image that booted.

A lost `Released` post or a Recovery Agent app that stopped keeps the
evidence at `Booting`, and the checkpoint timeout of the downstream
device ends the wait. While the Recovery Agent repeats a step, the
report names the cause, and the orchestrator reads `Booting` until the
step succeeds, the repeat limit ends the sequence or the checkpoint
timeout ends the wait. While the image source cannot serve the requested
image yet (`ImageLookup::NotReady`), the sequence sets no limit on the
wait. The orchestrator posts `Stop` after the checkpoint timeout, and
after the `Stop` post the Recovery Agent makes no register access, which
ends the wait. For a downstream device that reports no end state, the
orchestrator also reads `Booting` until the checkpoint timeout. For such
a downstream device the board compares the count of activated images in
the report with the count of images the board expects, or reads the boot
evidence from another signal of the downstream device.

Where OCP Recovery loads only the first firmware stage and the
downstream device loads the rest over PLDM firmware update, the
downstream device needs a second checkpoint after the push.

## The Recovery Agent sequence

The sequence follows the Recovery Agent in the Caliptra MCU SW BMC
emulator (`caliptra-mcu-sw/emulator/bmc/src/recovery.rs`) and adds the
failure paths.

```mermaid
stateDiagram-v2
    state "Capability/Discovery (8.1)<br/>ReadProtCap, ReadDeviceStatus,<br/>second PROT_CAP read (push C-image support,<br/>FIFO CMS support)" as CapabilityDiscovery
    state "Recovery Image Push (7.4)<br/>WriteRecoveryCtrl with activate idle (0x0),<br/>DEVICE_STATUS read after the write, WaitForRecoveryStatus,<br/>PushImage, WaitForRecoveryPending" as RecoveryImagePush
    state "Recovery Image Activation (7.6)<br/>WriteRecoveryCtrl with activate 0xf,<br/>DEVICE_STATUS read after the write, ActivateReadRecoveryStatus,<br/>ActivateReadDeviceStatus" as RecoveryImageActivation
    [*] --> Idle
    Idle --> CapabilityDiscovery: the orchestrator posts Released
    CapabilityDiscovery --> RecoveryImagePush: PROT_CAP sets device status capability (bit 4),<br/>push C-image support (bit 7) and FIFO CMS support (bit 12),<br/>DEVICE_STATUS reads RecoveryMode (0x3)
    RecoveryImagePush --> RecoveryImageActivation: DEVICE_STATUS reads RecoveryPending (0x4)
    RecoveryImageActivation --> RecoveryImagePush: DEVICE_STATUS reads RecoveryMode (0x3)
    CapabilityDiscovery --> DeviceHealthy: DEVICE_STATUS reads DeviceHealthy (0x1)<br/>or RunningRecoveryImage (0x5)
    RecoveryImagePush --> DeviceHealthy: after the first RECOVERY_CTRL write,<br/>DEVICE_STATUS reads DeviceHealthy (0x1)<br/>or RunningRecoveryImage (0x5)
    RecoveryImagePush --> Recovered: after an activation,<br/>RECOVERY_STATUS reads RecoverySuccessful (0x3)
    RecoveryImageActivation --> Recovered: RECOVERY_STATUS reads RecoverySuccessful (0x3),<br/>or DEVICE_STATUS reads DeviceHealthy (0x1)<br/>or RunningRecoveryImage (0x5)
    CapabilityDiscovery --> Failed
    RecoveryImagePush --> Failed
    RecoveryImageActivation --> Failed
    DeviceHealthy --> Idle
    Recovered --> Idle
    Failed --> Idle
    note right of Idle
        After a Stop post, every state returns to Idle
    end note
    note right of Failed
        A PROT_CAP without a required bit, a
        failure state in DEVICE_STATUS, a
        failure state in RECOVERY_STATUS after
        an activation, a write that the
        downstream device refuses, a failed
        chunk write or activate write, a failed
        DEVICE_STATUS read after a write, no
        image for the requested index, an image
        size the eRoT refuses and the activation
        limit end the sequence in Failed
    end note
```

The Recovery Agent starts every transfer, so the eRoT polls. A state
repeats its read until the register value matches a transition, or until
a `Stop` post ends the recovery. A `PROT_CAP` without device status
capability (bit 4), push C-image support (bit 7) or FIFO CMS support
(bit 12) ends the sequence with `SequenceError::MissingCapabilities`,
because a repeat of the read, with no reset of the downstream device
between, reports the same missing bits. The diagram draws
`SequenceError::MissingCapabilities` as `Failed`. Before the first
activation, `RecoverySuccessful` or a failure state in `RECOVERY_STATUS`
keeps the eRoT in `WaitForRecoveryStatus`, because the downstream device
can still report either state from an earlier sequence. Without the
wait, the eRoT would end the sequence before the push, while the
downstream device runs the old firmware.

The eRoT reads `PROT_CAP` twice. The first read checks device status
capability (bit 4) before the first `DEVICE_STATUS` read. The second
read checks push C-image support (bit 7) and FIFO CMS support (bit 12)
after `DEVICE_STATUS` reports `RecoveryMode`, because a downstream
device that reports a healthy or a failed state gets no image and can
report both bits as 0. The second read comes before the first
`RECOVERY_CTRL` write. A downstream device without either bit can keep
`RECOVERY_STATUS` at a state other than `AwaitingRecoveryImage`, so the
eRoT would wait for an image request until the caller stops the
sequence. A downstream device without push C-image support can also
refuse the write that selects the image from the CMS with the protocol
error unsupported parameter. Section 8.2.5 lets the Recovery Agent
access `INDIRECT_FIFO_CTRL`, `INDIRECT_FIFO_STATUS` and
`INDIRECT_FIFO_DATA` only when the downstream device sets FIFO CMS
support, so the eRoT checks bit 12 before the push. The FIFO can hold a
log or vendor region next to the code region, so FIFO CMS support alone
does not report that the downstream device takes a pushed image, and the
eRoT checks bit 7 too. The spec does not tell the Recovery Agent to
check bit 7.

`RECOVERY_CTRL` holds the Component Memory Space (CMS) in byte 0, the
recovery image selection in byte 1 and the activate value in byte 2. In
the `RECOVERY_CTRL` write in `ReadDeviceStatus` and in the activate
write in `WaitForRecoveryPending`, byte 0 names the CMS that the eRoT
pushes the image into, the same CMS as byte 0 of `INDIRECT_FIFO_CTRL`.
Byte 1 holds 0x1 in both writes, so the downstream device takes the
image from that CMS. The emulator Recovery Agent writes CMS 0, the
default of the spec, and 0x0 in byte 1, which the spec defines as no
operation.

For the push in `PushImage`, the eRoT writes `INDIRECT_FIFO_CTRL` with
the reset and the image size, reads `INDIRECT_FIFO_CTRL` back to compare
the CMS and the image size, then writes `INDIRECT_FIFO_DATA` in chunks.
The length of a chunk is the smallest of the max transfer size that
`INDIRECT_FIFO_STATUS` reports, the size of the scratch buffer of the
eRoT, the rest of the image and the chunk cap. Before each chunk the
eRoT waits for the EMPTY bit, which is stricter than the rule of 1.2
(write while FULL is clear) and still valid. After each chunk the eRoT
reads `DEVICE_STATUS` for a protocol error. The eRoT pushes only through
the FIFO (`0x2d` to `0x2f`), which a Caliptra subsystem serves, and
sends no indirect memory window command (`0x29` to `0x2b`). The emulator
Recovery Agent checks `PROT_CAP` bit 4 only. OCP Secure Firmware
Recovery 1.2 allows the FIFO commands only where bit 12 is set, so the
eRoT checks bit 12 in `ReadProtCap` as well.

The chunk cap is the FIFO size minus 1 entry. Section 8.2.5 requires a
Device to answer with a NACK any transfer that would cause the Write
Index to advance to equal the Read Index, and in an empty FIFO a chunk
of the whole FIFO size advances the Write Index to the Read Index. The
board configuration can turn the chunk cap off for a downstream device
that needs a write of the whole FIFO size.

`INDIRECT_FIFO_CTRL` states the image size in 4-byte entries, so the
eRoT refuses an image whose size is not a multiple of 4 bytes before the
first write. The spec has no field for a larger multiple and no rule for
padding, so the board configuration sets both. `ImageSizeAlignment` sets
the multiple that the downstream device needs, and the default is 1
entry. The pad setting applies to an image whose size is not a multiple
of `ImageSizeAlignment`. By default the eRoT refuses an image of another size
before the first write. With the pad setting on, the eRoT fills the last
chunk with zero bytes up to the multiple and writes the unpadded image
size to `INDIRECT_FIFO_CTRL`, because the downstream device takes the
image size from `INDIRECT_FIFO_CTRL`. The Caliptra runtime hashes the
MCU image over that size. The eRoT as Device refuses a write that
carries bytes past the announced size, as [OCP Recovery: the eRoT as
Device](./ocp-recovery-device.md) describes.

A board with a Caliptra subsystem changes both settings together: the
chunk cap off and an `ImageSizeAlignment` of 64 entries (256 bytes). Each
chunk then holds 64 entries, the FIFO size of the I3C target of the
Caliptra subsystem, when the scratch buffer of the eRoT holds at least
256 bytes. With the chunk cap on, a chunk holds at most 63 entries. From
the i3c-core RTL, the I3C target does not hand a FIFO of 63 entries to
the Caliptra core before the activation, as [Open
questions](#open-questions) describes.

After a failed access, `RecoverySequence::step` returns
`StepError::Repeating` and the eRoT repeats the same step, except in the
cases below. In each case `step` returns `StepError::Ended` with the
error of the access, which is `SequenceError::Push` for an access that
`FifoImagePush` makes in `PushImage`,
`SequenceError::RegisterAtActivation` for the `RECOVERY_CTRL` write of
`RecoveryImageActivation::ActivateRecoveryImage` and for the
`DEVICE_STATUS` read after that write, and `SequenceError::Register`
for any other access:

- A failed chunk write. The downstream device may have stored the chunk,
  so a second write could store the chunk twice.
- A failed activate write. The downstream device may have taken the
  activation, so a second write could activate the image twice.
- A failed `DEVICE_STATUS` read after a write. The downstream device
  clears the protocol error when the downstream device sends the
  response (section 9.1), so a second read can report no error for a
  write that the downstream device refused.

A write that the downstream device refuses also ends the sequence, with
`SequenceError::Protocol` for a `RECOVERY_CTRL` write and
`SequenceError::Push` for a write that `FifoImagePush` makes, because a
second write would carry the same bytes. The eRoT reads the refusal as a
protocol error in the `DEVICE_STATUS` read after the write.
The diagram draws the errors of the failed accesses and of the refused
writes as `Failed`. When the read back of `INDIRECT_FIFO_CTRL` returns
another CMS or another image size, the eRoT repeats the read. The eRoT
also repeats the `INDIRECT_FIFO_STATUS` read while the register reports
a read-only or unsupported region type, or a max transfer size of 0.

The eRoT runs 1 sequence per boot cycle. After a sequence that ends in
`Failed`, the Recovery Agent reports the failure, and the orchestrator
decides about a retry and bounds the retries with `max_retry`.

`MaxActivationCount` bounds the activations in 1 sequence. The board
configuration sets the value to the count of images that the downstream
device boots from, plus 1 for each repeated request for an index that
the board allows. When the downstream device requests an image after as
many activations as `MaxActivationCount` allows, the eRoT pushes
nothing, reports the activation limit and ends the sequence, and the
orchestrator reads `FailedFatal`. `MaxActivationCount` also bounds the
pushes to a downstream device that returns to `RecoveryMode` after it
refused an image. Without the limit, a downstream device that requests
image after image would keep the eRoT pushing until a `Stop` post, and
the orchestrator would read `Booting` until then. The eRoT cannot
authenticate a register read, so a faulty or compromised downstream
device can make those requests.

A downstream device that boots from several images returns to
`RecoveryMode` after an activation and reports the next recovery image
index in `RECOVERY_STATUS`. The transition from
`RecoveryImageActivation` back to `WaitForRecoveryStatus` in
`RecoveryImagePush` serves that downstream device, and the eRoT pushes
the image the index names. A Caliptra subsystem requests the
Caliptra firmware at index 0, the SoC manifest at index 1 and the MCU
firmware at index 2. At the end of cold boot, the MCU ROM in
caliptra-mcu-sw writes a `RECOVERY_STATUS` of `RecoverySuccessful` by
default, which ends the sequence. With the ROM parameter
`recovery_status_open`, the MCU ROM writes a `RECOVERY_STATUS` of
`BootingRecoveryImage` and no `DEVICE_STATUS`, so the eRoT reports no
end state, and the board reads the boot evidence from the count of
activated images or from another signal, as for any downstream device
without an end state. The eRoT then polls in
`RecoveryImageActivation` until a `Stop` post.

## The image source

The eRoT requests each image from a `RecoveryImageSource` by the
recovery image index that `RECOVERY_STATUS` names. The board integrator
provides the `RecoveryImageSource` implementation, and the party that
fills the image source decides which image the eRoT pushes for an index:
an Update Agent over PLDM, an upstream Recovery Agent over OCP, or the
board integrator with an image in flash. The eRoT does not choose among
images.

The eRoT pushes the image without a verify, because the downstream
device authenticates the image. Section 5.2 of the spec requires the
AC-RoT of a Device to authenticate a downloaded recovery image before
usage. A board that wants a check before the push puts the check into
the `RecoveryImageSource` implementation.

## Board parameters

Where OCP Secure Firmware Recovery 1.2 leaves a behaviour to the
implementer, the board configuration sets the behaviour.
`RecoveryAgentBoardParameters::with_defaults` takes the component memory
space and `MaxActivationCount`, and sets the defaults below for
`ImageSizeAlignment` and `FifoChunkCap`.

| Parameter | Default | Other settings |
| --- | --- | --- |
| Multiple of the image size that the downstream device needs (`ImageSizeAlignment`) | 1 entry (4 bytes) | a larger count of entries, 64 entries for a Caliptra subsystem |
| Image whose size is not the multiple | refuse before the first write | pad the last chunk with zero bytes |
| Chunk cap at the FIFO size minus 1 entry (`FifoChunkCap`) | on | off |
| Limit on the activations in 1 sequence (`MaxActivationCount`) | no default, the board sets the count | a count of activations |

## Deviations from the spec

These settings of the board parameters depart from OCP Secure Firmware
Recovery 1.2, or fit only a downstream device that departs from the
spec:

- With the pad setting on, the last `INDIRECT_FIFO_DATA` write carries
  more bytes than the rest of the image. Section 8.2.5 limits a transfer
  to the max transfer size and the image size remaining, so the setting
  fits only a downstream device that takes the pad bytes.
- With the chunk cap off, the eRoT writes a chunk of the whole FIFO size
  into an empty FIFO when the max transfer size allows that length. The
  eRoT stays within the max transfer size, the limit that section 8.2.5
  sets for a Recovery Agent. Section 8.2.5 requires a Device to answer a
  write of the whole FIFO size with a NACK, so the setting fits only a
  downstream device that departs from the spec and takes that write.

## Open questions

- Does a Caliptra subsystem take a chunk 1 entry shorter than the FIFO
  size? From the i3c-core RTL, the I3C target hands the FIFO to the
  Caliptra core only when the FIFO holds 64 entries or at the
  activation. With the chunk cap on, the FIFO then stays at 63 entries
  after the first chunk, and the eRoT waits for the EMPTY bit until a
  `Stop` post. No test ran a push with chunks of 63 entries, and the
  settings for a Caliptra subsystem on this page follow the RTL.
- What does the orchestrator do with a report that arrives after the
  `Stop` post of the same boot cycle?
- What ends the polls of the Recovery Agent after a lost `Stop` post?
  `MaxActivationCount` bounds the pushes, and no limit bounds the polls.
- Which `BootStatus` does a `PROT_CAP` without device status capability,
  push C-image support or FIFO CMS support report? `RecoverySequence` ends
  with `MissingCapabilities`. `FailedRetriable` fits when a reset of the
  downstream device can change the bits that `PROT_CAP` sets, and
  `FailedFatal` when `PROT_CAP` sets the same bits after every reset.
- How does the eRoT tell a refused image from a request for the next
  image? A downstream device can return to `RecoveryMode` after it
  refused an image. The eRoT as Device returns right after the failure
  status when the hold time is 0, the default, as [OCP Recovery: the
  eRoT as Device](./ocp-recovery-device.md) describes. A poll after the
  activation that reads the failure state in `RECOVERY_STATUS` ends the
  sequence in `Failed`. A poll that misses the failure state reads
  `RecoveryMode` and `AwaitingRecoveryImage` with the same recovery
  image index, and the eRoT pushes the same image again, up to the
  activation limit. At the activation limit the orchestrator reads
  `FailedFatal`, also for a failure state that the report table maps to
  `FailedRetriable`. The eRoT can compare the recovery image index with
  the index of the last push, or read the recovery reason code in
  `DEVICE_STATUS`.

## Gaps

- The orchestrator runs as an app and talks to other apps over IPC only
  on the `ocp-global-demo-wip` branch. On `main`, no app runs
  `AgentServer` or `RecoveryAgentClient`.
- This page describes a `Released` post, and a report that carries a
  boot cycle number and that the Recovery Agent sends after each change
  of the status. The IPC frames of the Recovery Agent process carry a
  `Start` request in place of the `Released` post, and no boot cycle
  number. In place of the report, the server runtime raises the user
  signal of the IPC channel after a change of the status, and the
  orchestrator reads the status from the response to the `QueryStatus`
  request that follows. `RecoveryAgentClient` sends the `Start`, `Stop`
  and `QueryStatus` requests, and `RecoveryAgentLink` drops a `Start`
  response while `RecoveryAgentClient` has a newer control request to
  send.
- Where OCP Recovery loads only the first firmware stage and the
  downstream device loads the later stages over PLDM firmware update, this
  page gives the downstream device a second checkpoint after the push.
  The checkpoint walk passes the second checkpoint on the same `Booted`
  status from `RecoveryAgentStatusReader` that passed the first, so the
  second checkpoint reads no evidence of the PLDM stage.
- The eRoT does not write `DEVICE_RESET` to the downstream device yet,
  so the orchestrator resets the downstream device only through the
  reset line.
- The Recovery Agent code has no pad setting yet. `FifoImagePush::new`
  refuses an image whose size is not a multiple of the
  `ImageSizeAlignment`.
- This page does not say how long the Recovery Agent process waits
  between 2 steps. `RecoverySequence::max_response_time` returns the
  maximum response time from the last `PROT_CAP` that parsed, and no
  code of the Recovery Agent process reads the value. Open: whether the
  wait between 2 steps follows the maximum response time.
- `RecoveryAgentClient` sets no deadline on a response and does not call
  `cancel` of the transport. When the Recovery Agent process stops
  answering, the round-trip in flight stays open, so the client sends
  neither the `Stop` request after the checkpoint timeout nor the
  `Start` request of the next `release`. This page covers the boot
  during which the process stopped: the orchestrator reads `Booting`
  until the checkpoint timeout. For each later boot of the downstream
  device, the orchestrator also reads `Booting` until the checkpoint
  timeout, and the Recovery Agent process runs no sequence for the boot.
  Open: which side gives `RecoveryAgentClient` a deadline for a
  response.
- After a `Start` round-trip that ends with `ClientError::Transport` or
  `ClientError::Response`, `RecoveryAgentClient` sends the `Start`
  request again, and this page does not say what a second `Start`
  request does while a sequence runs. `AgentServer` calls
  `RecoveryAgent::start` on each `Start` request. `RecoveryAgent::start`
  drops the running sequence. The new sequence pushes each image from
  the first byte and counts activations from 0, so each `Start` request
  allows `MaxActivationCount` activations again. Open: whether the
  Recovery Agent process restarts the sequence on a second `Start`
  request.
