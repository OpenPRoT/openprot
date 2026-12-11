# PLDM-FD as IPC Server

How the PLDM Firmware Device (FD) and the orchestrator communicate when the FD
runs as an IPC server and the orchestrator is its client. The FD answers the
Update Agent (UA), the PLDM requester on the BMC, over MCTP. The design follows
the MCTP server and client split. The FD process runs a dispatch loop that
decodes IPC requests and routes them to the firmware-device state machine. The
orchestrator sends each request as an async call over `AsyncTransport`, queued
by a `Lane`, and the response raises a signal in the `WaitGroup` of the
orchestrator.

pldm-lib holds the firmware-device state machine with its phases and drives the
PLDM protocol. pldm-lib knows nothing about the orchestrator, so pldm-lib stays
platform independent. The FdOps implementation runs in the FD process and
executes the firmware operations, and it is the only code in the FD process that
talks to the orchestrator. `download_fw_data` writes chunks to flash through the
device server. `verify` sends the check request to the crypto service, and the
crypto service reads the staged image from the device server. `apply` and
`activate` take the board-specific logic from the platform driver trait and run
it through the device server. The platform driver is a trait linked at build
time, not a service, and board-specific behaviour enters through trait
implementations.

Before the download, before verify and before apply, the FdOps implementation
nudges the orchestrator and waits for an order (AcceptOffer, PerformVerify,
PerformApply). pldm-lib keeps polling the same callback, and the state machine
stays in the phase it entered. The orchestrator decides activation earlier, when
apply finishes (section Activation reporting). The orchestrator can refuse any
phase, for example RejectVerify for an isolated component, which the FD reports
to the UA as a verify failure. The orchestrator executes none of the operations.

The orchestrator waits on no call, so it handles an asynchronous event such as
CompromiseDetected while an update runs. Each request the orchestrator sends, an
op to the FD, the write range or the SVN floor write, is an async call, and its
completion signal sits in the WaitGroup of the orchestrator next to the event
signals. In transport, an FdOps callback returns on each poll and does not block
on an order or a verdict, because the UA can send CancelUpdate at any point and
the responder in the FD has to answer CancelUpdate. Out of transport the
callback blocks for the whole sequence, for the reason the bullet on how the
paths wait gives.

Design decisions:

- Each request in the table below is an async call on a kernel channel. The
  caller adds the channel handle from `as_raw()` to its WaitGroup at wiring
  time, and `object_wait` on the WaitGroup sleeps the thread until a signal
  arrives. A channel carries 1 transaction at a time. In the orchestrator a
  `Lane` queues each command behind the command in flight and holds a deadline
  for each command. A handler that dies raises no signal, the same missing
  peer-closed signal the open question on FD death describes. The table names
  the layer each caller uses:

  | Caller | Callee | Request | Layer |
  |---|---|---|---|
  | orchestrator | FD | the ops under IPC operations | `AsyncTransport`, queued by a `Lane` |
  | orchestrator | device server | write range, SVN floor write | `AsyncTransport`, queued by a `Lane` |
  | FD | device server | firmware chunk write | `AsyncTransaction` |
  | FD | crypto service | check request | `AsyncTransport` |
  | FD | device server | apply, activate, cancel | `AsyncTransport` |

The write filter has no row, because the open question on the SMC write filter
decides whether the orchestrator calls the device server or writes a register.
The chunk writes use `AsyncTransaction`, because `AsyncTransaction::start` takes
the `'static` send buffer that the FD fills with the chunk.
`AsyncChannelTransport` would copy each request into the send buffer it holds, a
second copy of every chunk. The rules for the buffers the kernel holds during a
transaction are in the module comment of util/ipc/async_transaction.rs. `cancel`
on either type ends the transaction in flight with `channel_async_cancel`.
- The orchestrator waits on no call. Its WaitGroup multiplexes FD nudge
  signals, completion signals, CompromiseDetected and timers, and the
  orchestrator handles each event on the next wake, whatever else is in flight.
  In transport the FD does not park either. A polled FdOps callback returns at
  once whether or not the order has arrived, and reports 0% progress until the
  order arrives, so the dispatch loop and the MCTP responder keep running
  through the wait.
- The FD executes download, verify, and apply through FdOps callbacks.
  FdOps::verify sends the check request to the crypto service over IPC, because
  a separate process holds the keys. The crypto service reads the staged image
  from the device server, so the FD relays no image data. The orchestrator reads
  no flash and checks no signature.
- Before verify and apply the FdOps implementation nudges the
  orchestrator and waits for an order or a refusal. For activation it nudges as
  soon as apply finishes. The orchestrator can refuse any phase (for example the
  component is isolated, or the update violates policy), and the FdOps callback
  returns the refusal to the UA through its return value.
- Perform gates add no PLDM states. pldm-lib moves the state machine into
  Verify and Apply per DSP0267, and the gate sits inside the polled FdOps
  callback, not in the state machine. pldm-lib calls verify and apply
  repeatedly through `fd_progress`, and the FdOps implementation returns success
  with 0% progress until the orchestrator orders. Between polls the dispatch
  loop and the MCTP responder keep running, so the FD answers CancelUpdate and
  GetStatus during the wait.
- FdOps::verify sends the check request to the crypto service on the first
  poll, then checks for the completion signal on each later
  poll. The crypto service runs the full pipeline (read from the device server,
  hash, check signature) in the crypto service process. The FD holds no image
  data and no hash state, so a cancel discards no partial work. Section "Image
  checks" in [Platform Driver and Board](platform-driver.md) describes the check
  and the verdict.
- Nudges go from the FD to the orchestrator only, as level-triggered USER
  signals. The i2c and i3c server runtimes raise USER the same way, to tell the
  client that data waits (`object_set_peer_user_signal` in
  services/i2c/server-runtime/src/lib.rs). The FdOps implementation raises the
  signal when the orchestrator needs to act (offer ready, order needed, phase
  complete) and clears it when it answers QueryStatus. pldm-lib does not raise
  it.
- The FD answers each op from the orchestrator at once with
  `ServiceLoop::reply` and defers none (`ServiceLoop` in util/service/lib.rs).
- Dispatch follows the MCTP server pattern: `pldm_server::dispatch` decodes a
  request header, calls the method for the op, and encodes the response.
- In-transport and out-of-transport are separate UA commands, not 1 flow with
  a step removed. In-transport runs the DSP0267 update state machine.
  Out-of-transport is an ActivatePendingComponentImage that the FD answers in
  Idle. The per-phase gates are the same on both paths, and the ops around them
  differ. AcceptOffer, RejectOffer and AckCancel are in-transport only, and
  ApprovePendingImage is out-of-transport only, because on that path the
  decision has to precede the UA command.
- The in-transport and out-of-transport paths wait differently, because of the
  state machine. In transport the FD is inside a DSP0267 update session. The UA
  runs its timers, and the FD has to answer CancelUpdate and GetStatus
  mid-phase, so the gate returns at 0% and does not park. Out of transport the
  state machine stays in Idle, no session timer runs, and the UA has 1
  outstanding command whose response carries the outcome. So the whole sequence
  can run inside handle_pending_component, and the UA sees only a longer wait
  for that response.
- The FD writes the firmware into the final staging region, and the crypto
  service verifies the image there. FdOps::download_fw_data writes to the
  staging address through the device server, and the crypto service reads from
  there. The image passes through no intermediate buffer between download,
  verify and apply. The FD copies each chunk once, from the MCTP message into
  the send buffer of the chunk write.

## In-transport image transfer

The FD pulls firmware chunks from the UA over MCTP. FdOps::download_fw_data
writes each chunk to the staging region with an async call to the flash device
server. Firmware bytes do not pass through the orchestrator. After the
transfer, the FD requests the verify order from the orchestrator, then runs
FdOps::verify, which sends the check request to the crypto service, and the
crypto service reads the staged image from the device server. The orchestrator
also orders apply before the FD commits the image, and the orchestrator decides
activation. Activation does not touch the security revision. The UA sends a
separate command for the security revision later (section Security revision
commit).

```mermaid
sequenceDiagram
    participant UA as UA (BMC)<br/>remote, over MCTP
    participant FD as PLDM-FD (server)<br/>dispatch loop + run_terminus
    participant Orch as Orchestrator (client)<br/>AsyncTransport + Lane
    participant DevSrv as Device Server<br/>manages the SPI flash
    participant Crypto as Crypto Service<br/>hash + signature verification

    Note over UA, Crypto: Blue background: orchestrator IPC. Green background: FdOps service IPC.

    Note over UA, Orch: NEGOTIATION (PLDM protocol, MCTP only)

    UA->>FD: RequestUpdate (MCTP)
    FD-->>UA: RequestUpdate response (accepted)
    UA->>FD: PassComponentTable (MCTP)
    FD-->>UA: PassComponentTable response
    UA->>FD: UpdateComponent (MCTP)
    FD-->>UA: UpdateComponent response

    Note over FD, Orch: FD has an offer, nudge the orchestrator

    FD->>Orch: USER signal (nudge: offer ready)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::OfferPending { target, total, mode: InTransport }
    Note right of Orch: validate target + total,<br/>platform driver picks<br/>staging address,<br/>reserve staging,<br/>open staging window
    Orch->>FD: AcceptOffer { base: FlashAddress }
    FD-->>Orch: Ok
    deactivate Orch
    end

    Note over UA, DevSrv: TRANSFER (FD pulls from UA, FdOps writes to flash)

    rect rgb(230, 255, 230)
    loop FdOps::download_fw_data per chunk
        FD->>UA: RequestFirmwareData (MCTP)
        UA-->>FD: firmware chunk
        FD->>DevSrv: write chunk
        DevSrv-->>FD: signal: Ok
    end
    end

    Note over FD, Orch: transfer done, nudge the orchestrator for the verify order

    FD->>UA: TransferComplete (MCTP)
    FD->>Orch: USER signal (nudge: verify pending)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::VerifyPending
    Note right of Orch: check isolation, update policy,<br/>close staging window
    Orch->>FD: PerformVerify
    FD-->>Orch: Ok
    deactivate Orch
    end

    Note over FD, Crypto: FdOps::verify

    rect rgb(230, 255, 230)
    FD->>Crypto: VerifyRequest { addr, size }
    Crypto->>DevSrv: read staged image
    DevSrv-->>Crypto: image data
    loop fd_progress poll
        Note over FD: verify() returns 0%, no signal yet
    end
    Crypto-->>FD: signal: Verdict
    Note over FD: verify() poll: poll -> 100% + verdict
    end
    FD->>UA: VerifyComplete (MCTP)

    Note over FD, Orch: verify done, nudge the orchestrator for the apply order

    FD->>Orch: USER signal (nudge: apply pending)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::ApplyPending
    Orch->>FD: PerformApply
    FD-->>Orch: Ok
    deactivate Orch
    end

    Note over FD, DevSrv: FdOps::apply

    rect rgb(230, 255, 230)
    FD->>DevSrv: apply: commit staged image
    loop fd_progress poll
        Note over FD: apply() returns 0%, no signal yet
    end
    DevSrv-->>FD: signal: Ok
    Note over FD: apply() poll: poll -> 100%
    end
    FD->>UA: ApplyComplete (MCTP)

    Note over FD, Orch: apply done, decide activation before the UA requests it

    FD->>Orch: USER signal (nudge: activation decision)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::ActivationPending
    Note right of Orch: check isolation, update policy
    Orch->>FD: PerformActivate
    FD-->>Orch: Ok
    deactivate Orch
    end

    Note over UA, Orch: ACTIVATION (FdOps::activate, any time later)

    UA->>FD: ActivateFirmware (MCTP)
    FD-->>UA: ActivateFirmware response (accepted, from the stored order)

    rect rgb(230, 255, 230)
    FD->>DevSrv: FdOps::activate: set boot preference
    DevSrv-->>FD: signal: Ok
    end

    FD->>Orch: USER signal (nudge: activated)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::Idle { reason: ActivateFw }
    Note right of Orch: release staging,<br/>start judging the boot
    deactivate Orch
    end

    Note over UA, DevSrv: SVN COMMIT (later, FD back in IDLE, new image running)

    Note right of Orch: judge the boot, then<br/>TrialBoot::confirm or revert
    UA->>FD: UpdateSecurityRevision (MCTP, 0x22)
    FD->>Orch: USER signal (nudge: SVN commit requested)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::SvnCommitPending { component }
    Note right of Orch: a confirmed trial only,<br/>else RejectSvnCommit
    Orch->>DevSrv: SvnFloor::advance<br/>(SvnFloorBinding::Erot only,<br/>a PLDM FD commits<br/>the SVN floor it holds)
    DevSrv-->>Orch: signal: Ok
    Orch->>FD: PerformSvnCommit
    FD-->>Orch: Ok
    deactivate Orch
    end

    FD-->>UA: UpdateSecurityRevision response (success)

    Note over UA, Orch: CANCEL (between AcceptOffer and activation)
    UA->>FD: CancelUpdate (MCTP)
    rect rgb(230, 255, 230)
    FD->>DevSrv: FdOps::cancel_update_component
    DevSrv-->>FD: signal: Ok
    end
    FD-->>UA: CancelUpdate response
    FD->>Orch: USER signal (nudge: cancelled)
    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::Cancelled
    Note right of Orch: release staging,<br/>close staging window
    Orch->>FD: AckCancel
    FD-->>Orch: Ok
    deactivate Orch
    end
```

## Out-of-transport image transfer

Out-of-transport is a different UA command, not the same session with the
transfer step removed. A third party writes the image into the staging region,
and the UA then sends ActivatePendingComponentImage (DSP0267 0x1F). pldm-lib
answers that command only in Idle and rejects it in every other state
(activate_pending_component_rsp in
pldm-interface/src/firmware_device/fd_context.rs). So this path has no
RequestUpdate, no PassComponentTable, no UpdateComponent and no update mode, and
the FD does not enter the download, verify and apply states.

FdOps::handle_pending_component carries the whole path. pldm-lib decodes the
request and calls FdOps::handle_pending_component, which is synchronous and
returns a PendingComponentResult: Activated, ActivationNotRequired, or
NotPermitted. The image is already in staging, so the FD downloads nothing on
this path. Verify, apply and activate all run inside that callback, on the
`run_terminus` loop in the FD process, because pldm-lib calls the callback from
that loop. The 0x1F response goes back to the UA once the sequence has finished.

The orchestrator approves the image ahead of the UA command. A blocking callback
could query the orchestrator inline, but the orchestrator has to reserve staging
and close the writer window before 0x1F arrives, so the orchestrator has already
decided by then. ApprovePendingImage carries that decision and names the
component and where the image sits. handle_pending_component answers from the
approval. With an approval it runs the sequence. Without an approval it returns
ActivationNotRequired, which is the "no pending image" of DSP0267 Table 44 and
tells the UA that the orchestrator approved no image. NotPermitted is for an FD
that does not do pending activation at all, so this FD does not return
NotPermitted. The FD uses up the approval when the sequence starts, so after a
failed run the next 0x1F finds no approval and does not retry the image. The
orchestrator has to send ApprovePendingImage again.

The per-phase gates still run. Verify, apply and activate go through the same
async calls and the same orchestrator nudges as in-transport, issued from inside
the callback. pldm-lib drives nothing here. Its state machine stays Idle, so no
fd_progress polls and no PLDM state reports the phase.

The callback holds the responder for the whole sequence, so the UA gets no
answer to CancelUpdate or GetStatus until the callback returns. The 0x1F
response then carries the real outcome, so the FD reports a verify or apply
failure to the UA in the completion code instead of through the status path. A
policy refusal still reads to the UA as no pending image, because Table 44 has
no other code for it. Only the orchestrator records that the refusal came from
policy.

```mermaid
sequenceDiagram
    participant UA as UA (BMC)<br/>remote, over MCTP
    participant FD as PLDM-FD (server)<br/>dispatch loop + run_terminus
    participant Orch as Orchestrator (client)<br/>AsyncTransport + Lane
    participant DevSrv as Device Server<br/>manages the SPI flash
    participant Crypto as Crypto Service<br/>hash + signature verification

    Note over UA, Crypto: Blue background: orchestrator IPC. Green background: FdOps service IPC.

    Note over UA, Crypto: STAGING (no PLDM session, FD state machine in Idle)

    Note right of Orch: a third party writes the image<br/>into the staging region.<br/>How it learns the address,<br/>and what tells the orchestrator<br/>the copy finished, are open

    rect rgb(230, 240, 255)
    Note right of Orch: platform driver picks<br/>the staging address,<br/>reserve staging,<br/>close the writer window
    Orch->>FD: ApprovePendingImage { component, base, total }
    FD-->>Orch: Ok
    end

    Note over UA, FD: ACTIVATION REQUEST (DSP0267 0x1F, answered only in Idle)

    UA->>FD: ActivatePendingComponentImage (MCTP)
    activate FD
    Note over FD: FdOps::handle_pending_component:<br/>approved, so run verify, apply and<br/>activate before returning

    Note over FD, Crypto: VERIFY (inside the callback, the pldm-lib state machine stays Idle)

    FD->>Orch: USER signal (nudge: verify pending)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::VerifyPending
    Note right of Orch: check isolation, update policy
    Orch->>FD: PerformVerify
    FD-->>Orch: Ok
    deactivate Orch
    end

    rect rgb(230, 255, 230)
    FD->>Crypto: VerifyRequest { addr, size }
    Crypto->>DevSrv: read staged image
    DevSrv-->>Crypto: image data
    Crypto-->>FD: signal: Verdict
    end

    Note over FD, Orch: verify done, nudge the orchestrator for the apply order

    FD->>Orch: USER signal (nudge: apply pending)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::ApplyPending
    Orch->>FD: PerformApply
    FD-->>Orch: Ok
    deactivate Orch
    end

    rect rgb(230, 255, 230)
    FD->>DevSrv: apply: commit staged image
    DevSrv-->>FD: signal: Ok
    end

    Note over FD, Orch: apply done, nudge the orchestrator for the activation order

    FD->>Orch: USER signal (nudge: activation decision)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::ActivationPending
    Note right of Orch: check isolation, update policy
    Orch->>FD: PerformActivate
    FD-->>Orch: Ok
    deactivate Orch
    end

    rect rgb(230, 255, 230)
    FD->>DevSrv: set boot preference
    DevSrv-->>FD: signal: Ok
    end

    FD->>Orch: USER signal (nudge: activated)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::Idle { reason: ActivateFw }
    Note right of Orch: release staging,<br/>start judging the boot
    deactivate Orch
    end

    Note over FD: handle_pending_component returns
    FD-->>UA: response: Activated
    deactivate FD

    Note over UA, DevSrv: SVN COMMIT (same as in-transport)

    Note right of Orch: judge the boot, then<br/>TrialBoot::confirm or revert
    UA->>FD: UpdateSecurityRevision (MCTP, 0x22)
    Note over FD, Orch: nudge, QueryStatus, PerformSvnCommit or RejectSvnCommit

    Note over UA, Orch: FAILURE (verify or apply)

    FD->>Orch: USER signal (nudge: phase failed)

    rect rgb(230, 240, 255)
    activate Orch
    Orch->>FD: QueryStatus
    FD-->>Orch: Status::PhaseFailed { phase, result }
    Note right of Orch: release staging,<br/>the FD already used up the approval
    deactivate Orch
    end
```

This path has no CancelUpdate. The UA sent 1 command and still waits for its
answer, cancel_update_rsp returns NOT_IN_UPDATE_MODE because the FD is not in
update mode, and the callback holds the responder until the sequence ends. What
stops a sequence that is already running, and how the UA learns that it
stopped, is open (section Open questions).

## Write-access containment

The FD holds no flash handle. It writes through the device server, 1 async call
per chunk, so the device server enforces the containment.

The first layer runs in software. At AcceptOffer the orchestrator sets a write
range on the device server, with the base address and total it just handed the
FD, and clears the write range when the staging window closes, by the rule
below. The device server refuses writes outside that range. The write range
catches offset bugs in the FD. It does not catch a compromised FD, which can
still have the device server write anywhere inside the window. The diagrams do
not show the calls from the orchestrator to the device server that set and clear
the write range.

The second layer runs in hardware. The SMC write filter raises
`SmcInterrupt::WriteProtected` on writes outside the allowed region
(target/ast10x0/peripherals/smc/interrupts.rs). The filter sits in the
controller the eRoT drives, so it checks every flash write through that
controller and cannot tell eRoT-side writers apart. The board wiring decides
whether the host can write staging at all, and this filter does not settle that.
The orchestrator opens the region at AcceptOffer and closes it by the same rule.
The hardware has to keep whoever drives erase and program away from the
write-protect registers, and how to get that is open. The candidates are a
separate chip select for staging, a separate MPU region over the filter
registers, or lock-until-reset bits. The separate chip select is the current
preference, and it keeps the host off staging as well. Picking a candidate needs
the AST10x0 register layout, and the choice does not block the rest of this
design.

Both windows close before PerformVerify and stay closed until the next
AcceptOffer. Verify hashes what is on flash, and the verdict has to match the
image that apply later commits, so no writer may touch staging from the order
onward. The orchestrator closes the window on the verify-pending nudge, on
RejectVerify, on Cancelled, on PhaseFailed, and when the backstop timer from the
FD death open question fires. Closing twice is harmless. Clearing the write
range on the device server is an async call too, so the orchestrator sends
PerformVerify after the completion signal of that call arrives. A board whose
apply writes into the staging slot would break that rule, and how to handle such
a board waits until such a board exists.

Both layers cover staging only. Apply and activate are a separate problem. The
FD starts both as async calls to the device server, and the order gate for them
sits inside the FdOps callback in the FD. A compromised FD skips that gate and
calls the device server directly. Closing that gap means the device server
refuses apply and activate without an order that came from the orchestrator,
which remains open.

Out of transport the FD writes nothing, so the first layer does not apply. The
writer is the third party the orchestrator handed the staging address to, and
the same questions hold on that path: what bounds the writes, and who opens the
filter for them. This page answers neither. The writer window closes before
ApprovePendingImage, which makes the image eligible for activation. The
orchestrator closes it when it learns the copy finished, and how it learns that
is open.

## Activation reporting

The orchestrator decides activation before the UA requests it. FdOps::activate
is synchronous, and what it returns is the completion code in the
ActivateFirmware response. fd_progress does not poll Activate either, so the FD
cannot report 0% and wait there the way it does for verify and apply. Instead
the FD nudges when apply completes, the orchestrator checks its policy while no
UA command waits on the answer, and sends PerformActivate or RejectActivate. The
FD stores that verdict and answers ActivateFirmware from it. An order returns
success and starts the boot-preference call. A refusal returns
INCOMPLETE_UPDATE, and per DSP0267 the FD then stays in READY XFER without
activating. The time before the UA requests activation is unbounded, so the
orchestrator can revoke the order. A RejectActivate that arrives later overrides
a stored order, so CompromiseDetected can still stop an activation the UA has
not requested yet. Once the request arrives, the FD has answered and the
boot-preference call is running, so a refusal racing that request loses. Closing
that race needs the device server to refuse activate without an order from the
orchestrator, the containment gap above. A session that ends any way but
activation, a cancel or an FD_T1 timeout alike, invalidates a stored order. The
FD nudges again when activation is done, so the orchestrator can release staging
and start judging the boot.

The FD answers CancelUpdate at once too, from the state the FD holds, the way
pldm-lib already does it. AckCancel records the cancel on the orchestrator side
and authorizes nothing.

The ActivateFirmware response means accepted, and the FD does not roll back a
failed activation. The UA learns the outcome from GetStatus AuxStateStatus and
from GetFirmwareParameters, which shows the version that is active. The diagrams
do not show that poll.

After a failed activation the boot preference still names the old image, so the
old image keeps booting and the UA can retry. A bad new image goes to the trial
boot instead. The SVN floor keeps the SVN it has until UpdateSecurityRevision,
so the superseded image stays bootable and TrialBoot can revert to it. Section
Security revision commit describes the same window from the success side.

## Security revision commit

Activation does not raise the SVN floor. If activation raised the SVN floor, the
trial boot could not revert: the superseded image would sit below the new SVN
floor and refuse to run. DSP0267 1.3.0 keeps activation and the SVN floor apart
with UpdateSecurityRevision (command 0x22, section 12.19), which the UA sends
once the UA accepts the image. The FD applies and activates without touching the
revision, and until 0x22 arrives a downgrade stays allowed, which is the window
the trial boot needs. With the Security Revision Number Delayed Update option
(`UpdateOptionFlags` bit 2) on UpdateComponent the UA announces that it will
send 0x22 later. The design does not key off the bit. The orchestrator gates
0x22 on the boot verdict whether or not the UA announced it.

The FD accepts 0x22 only in the IDLE state, so 0x22 arrives outside update mode,
minutes or days after activation. It acts on the active running image, not a
pending one, so the orchestrator can gate it on the boot verdict.

The binding decides who writes the SVN floor (`SvnFloorBinding` in [Platform
Driver and Board](platform-driver.md)). For a component bound
`SvnFloorBinding::Erot` the eRoT keeps the SVN floor, and on a confirmed trial
the orchestrator advances `SvnFloor` for the component before sending
PerformSvnCommit. A PLDM Firmware Device commits the SVN floor it holds, which
is the default binding here, so the eRoT holds no SVN floor for it and
PerformSvnCommit carries only the verdict. With either binding the FD relays the
request and the answer and the orchestrator decides, the split the rest of this
design uses for every irreversible step. On an unconfirmed or absent trial the
orchestrator rejects with PolicyViolation and the FD returns
UPDATE_SECURITY_REVISION_NOT_PERMITTED. DSP0267 has no code for a policy
refusal, so that capability code is the nearest fit.

## IPC operations

The ops the orchestrator sends to the FD. Each op is an async call: request in,
response out, and the wire keeps no state between them. The FD answers every op
from state it already holds, so the answer is back by the next wake of the
orchestrator.

| Op | Purpose |
|---|---|
| AcceptOffer | Accept with a staging base address (in-transport) |
| ApprovePendingImage | Out-of-transport: a staged image is eligible for activation, and the FD answers the ActivatePendingComponentImage from the UA from this approval. Not a Perform* op, because it precedes the UA command and orders no phase |
| RejectOffer | Refuse the offer, with the reason the FD passes to the UA in the next response |
| PerformVerify | Order the FD to run FdOps::verify |
| RejectVerify | Block verify (for example an isolated component); the FD returns failure to the UA |
| PerformApply | Order the FD to run FdOps::apply |
| RejectApply | Block apply; the FD returns failure to the UA |
| QueryStatus | Read the current FD state (phase, result, error); for OfferPending, the offer data (target, total, SVN delayed) |
| PerformActivate | Order activation ahead of the request from the UA; the FD stores the order |
| RejectActivate | Refuse activation, or revoke a stored order; the FD answers the UA with INCOMPLETE_UPDATE |
| AckCancel | Acknowledge the cancel and release orchestrator-side resources |
| PerformSvnCommit | Tell the FD that the SVN floor is raised, so the FD can answer the UA |
| RejectSvnCommit | Block the commit, reason PolicyViolation (no confirmed trial); the FD answers the UA with UPDATE_SECURITY_REVISION_NOT_PERMITTED |

A rejected offer ends with TransferComplete. In the diagrams the FD answers
UpdateComponent before the orchestrator sends QueryStatus, so when the
orchestrator rejects, no UA command is pending that the FD could fail. The FD
sends TransferComplete with FdAbortedTransfer (0x03) instead of waiting for the
protocol to time out, and calls FdOps::cancel_update_component on the way out.

## Status

QueryStatus answers with the condition the FD is in. Some of those conditions
are DSP0267 states. Idle carries the reason the FD went idle, a
GetStatusReasonCode value: ActivateFw after an activation, a cancel reason, a
timeout reason like VerifyTimeout, and no reason after a fresh start, so the
orchestrator can tell a restarted FD from an FD that finished. ReadyXfer is the
spec state of the same name. Other conditions have no spec name. PhaseFailed is
a phase plus a failed request, and it carries the phase and the DSP0267 result
code the FD already sent the UA. The rest are decisions the FD waits for from
the orchestrator, the pending phases and SvnCommitPending.

PhaseFailed is a state the FD stays in. A failed verify or apply leaves the FD
in that phase with its request marked failed, waiting for the UA to cancel
(process_verify_complete_rsp in
pldm-interface/src/firmware_device/fd_context.rs). FD_T1 resets on every
message, so a polling UA can hold the FD there indefinitely. The orchestrator
therefore releases staging and closes the window on PhaseFailed, not on the
cancel that may follow much later, and a retry enters through a new offer and
reserves staging again. The UA chooses how the session continues, and no status
field records the choice. A CancelUpdateComponent puts the FD in ReadyXfer, and
a CancelUpdate puts it in Idle. That exit is in-transport only. Out of transport
the state machine is already Idle and cancel returns NOT_IN_UPDATE_MODE, so
PhaseFailed there is a condition of the loop in the FD that the UA cannot clear.

Cancelled lasts from 1 command to the next. The FD reports Cancelled from the
CancelUpdate of the UA until the AckCancel of the orchestrator, and afterwards
reports Idle or ReadyXfer, depending on which cancel command arrived. AckCancel
changes only the state the FD reports and orders nothing.

A QueryStatus between nudges answers with the phase in flight, which is what the
backstop timer of the orchestrator probes for. Any well-formed answer means the
FD is alive, so the probe tells a slow transfer from a dead FD without a
separate liveness signal.

ApplyPending carries no verify verdict. The FD enters Apply only from a
successful verify, in the success branch of process_verify_complete_rsp, so a
flag there would always be true. A failed verify shows up as PhaseFailed with
the VerifyResult code instead.

## Wire format

Each request and response opens with a fixed 8-byte header. Most ops carry no
payload.

```text
Request:
+----+-------+-----+----------+
| op | flags | gen | reserved |  + [args]
| 1B |  1B   | 2B  |    4B    |
+----+-------+-----+----------+

Response:
+------+-------+-----+-------------+----------+
| code | flags | gen | payload_len | reserved |  + [payload]
|  1B  |  1B   | 2B  |    2B LE    |    2B    |
+------+-------+-----+-------------+----------+
```

The reserved bytes pad both headers to 8, so args and payload start at the same
offset on either side and a future field needs no reframing. `to_bytes` writes
the reserved bytes as `0` and `from_bytes` ignores them (`ResponseHeader` in
`pldm_api`).

`op` decodes through `TryFrom<u8>`, and an unknown value is a decode error, not
a panic. Decode failures have a separate error type: Truncated, InvalidOpcode,
BufferTooSmall, PayloadTooLarge, InvalidValue. Each op declares the request
length it expects, and the server rejects a longer frame as PayloadTooLarge
instead of ignoring the tail (`expected_request_len` in `pldm_api` and the
dispatch in `pldm_server`). MAX_REQUEST_SIZE and MAX_RESPONSE_SIZE sit in
`pldm_api` and size the buffers on both sides.

`code` is the on-wire result. The client hands it back as
ClientError::Refused, with the code unchanged. The reason behind a refusal
travels from the orchestrator to the FD only. RejectReason (Isolated,
PolicyViolation, UnknownTarget, Busy) is an argument the orchestrator sends on a
Reject* request, and the response header has no field to carry a reason back
(`encode_with_reason` and `ResponseCode` in `pldm_api`). The FD maps the reason
it was given onto a DSP0267 completion code for the UA. A refusal the FD makes
without an order shows up at the orchestrator as a ResponseCode only, which is
transport-level, and an FD-side reason needs a new response field.

The FD answers RequestUpdate from the state machine: an update already in
progress gets ALREADY_IN_UPDATE_MODE and the UA retries. The FD raises no nudge
for that refusal.

`gen` is the FD phase generation, and its use is open (the open question on
whether an order carries a token).

## Nudges

The FD raises a USER signal on the `WaitGroup` of the orchestrator when the FD
state changes. The signal is level-triggered: the kernel ORs it into
active_signals, and it stays set until the FD lowers it. The i2c and i3c server
runtimes raise USER on a bus channel in the same way, and the i2c client answers
with SlaveReceive.

The FD clears the signal when it answers QueryStatus, and raises it again on the
next state change. The orchestrator cannot clear the signal, because
`object_set_peer_user_signal`, the only USER call in pw_kernel, acts on the
peer. The i2c server does the same: it raises the signal on the bus channel and
clears it when it answers SlaveReceive from the client (the `SlaveReceive` match
branch in services/i2c/server-runtime/src/lib.rs).

The FD clears first, before it reads out the state it returns. In 1 thread the
order cannot matter, since no other code runs between the clear and the read.
Clearing first stays correct if the loop ever yields mid-reply, and the i2c
server clears first too.

Events that trigger a nudge:
- Offer ready (UA sent UpdateComponent, FD has target + total)
- Verify pending (transfer complete, FD waiting for PerformVerify)
- Apply pending (verify complete, FD waiting for PerformApply)
- Activation decision needed (apply complete)
- Activated (FdOps::activate done, boot preference set, FD back in Idle)
- SVN commit requested (UA sent UpdateSecurityRevision)
- Cancelled (UA sent CancelUpdate)
- Idle on timeout (a request the FD sent went unanswered for FD_T1)
- Phase failed (verify or apply failed, FD waiting for the UA to cancel)

The nudge carries no data. The orchestrator follows up with QueryStatus to learn
what happened. When the FD raises the signal while the signal is set, the signal
stays set, and QueryStatus returns the latest state, so the orchestrator sees
the state the FD is in now and can miss a state the FD has already left. A
pending phase lasts until the orchestrator answers or the session ends, and
Cancelled lasts until AckCancel, so the orchestrator sees each pending phase
unless the session ends first, and sees each Cancelled. The parentheticals in
the diagrams (for example "nudge: offer ready") name the state the orchestrator
finds through QueryStatus, not data on the signal.

## Crate layout

The crates sit under services/pldm and all build on the host, so the protocol
path builds and tests without a kernel.

| Crate | Holds |
|---|---|
| pldm_api | wire format, opcodes, error types, the seam trait |
| pldm_server | `dispatch` plus the `FdIpcServer` newtype, pure |
| pldm_gate | the policy the orchestrator applies, `Decision` per phase |
| pldm_client | all the marshalling, generic over a Transport |

No crate in the table is kernel-tagged. The kernel side is the shared
`util_ipc::AsyncChannelTransport` on the client and `util_service::ServiceLoop`
on the server. The loopback is `util_transport::Loopback`
(util/transport/loopback.rs), shared with every service. With the kernel out of
every crate in the table, that loopback runs the real client encoders against
the real dispatch with no kernel. The loopback is also the debugging seam for
interface problems between the 2 processes: malformed frames, reserved bits set,
an order with no offer, an op in the wrong phase.

Each side treats the other as untrusted, since they are separate processes.
Every fault, a malformed frame included, comes back as a well-formed rejection,
and neither dispatch panics. The FD holds the live PLDM session, so a panic in
the FD loses the update.

## FdOps and IPC services

The table below lists only the callbacks this design routes over IPC, and the
trait has more. FdOps callbacks run inside the FD process and make async calls
to the services they need. The platform driver trait (linked at build time)
determines the board-specific details of each operation, and the I/O goes
through the device server. The orchestrator sits in none of these data paths.

The FD does not look up the services it calls. Its channels to the device server
and the crypto service are channel_initiator objects declared in the
system.json5 of the board and fixed at build time, so the FD discovers nothing
at runtime and AcceptOffer carries the staging address only, not a device
identity. Another service the FD calls means another declared channel, not a
lookup. A restarted FD therefore comes back without rediscovering anything,
because the channel is the same object.

| Callback | Async call to | Purpose |
|---|---|---|
| download_fw_data | device server | Write a firmware chunk to the staging region |
| verify | crypto service | Hash and signature check; the crypto service reads the staged image from the device server |
| apply | device server | Commit the staged image (platform driver trait determines what to write) |
| activate | device server | Set boot preference (platform driver trait determines the operation) |
| cancel_update_component | device server | Abort in-flight operations, discard FD transfer state |

pldm-lib decides when cancel_update_component runs, not this design. pldm-lib
calls the callback before answering either cancel command, and again when a
request the FD sent goes unanswered for FD_T1, the only path where the FD
cancels without a UA command. That timeout leaves the FD idle with a per-state
reason, DownloadTimeout or VerifyTimeout and so on, so the orchestrator sees a
nudge and an Idle status, not Cancelled. Once apply has succeeded the
CancelUpdate handler refuses the cancel outright and does not call the callback,
so the session ends at activation or not at all.

The crypto service runs in a separate process because it holds the verification
keys. Verification is 1 async call, and the crypto service runs the full
read-hash-check pipeline.

## Open questions

Whether PerformVerify/PerformApply should carry additional data (for example a
nonce or a policy token) or stay bare order and refusal signals.

How the ops map onto the orchestrator state machine. The state machine enters
`Updating` on `Event::UpdateRequest` and emits
`Effect::AuthenticateStageUpdate`, leaves on `Event::UpdateVerified` with
`Effect::ActivateUpdate` or on `Event::UpdateRejected` with
`Effect::DiscardStaged`, and advances the SVN floor with
`Effect::CommitSvnFloor` (services/orchestrator/sm/src/model.rs). [Platform
Driver and Board](platform-driver.md) settles 2 parts. The offer goes through
`request_update` and becomes `Event::UpdateRequest`, and the FD refuses the
offer when `request_update` returns `DriverError::Unsupervised`. The FD reports
the verdict of the check as `UpdateVerified` or `UpdateRejected`. The rest is
open. The state machine emits `AuthenticateStageUpdate` at the offer, and on
this page the FD sends the check request only after PerformVerify. Open which
ops `ActivateUpdate` and `DiscardStaged` send to the FD, whether
`CommitSvnFloor` sends PerformSvnCommit, and which effect sends AcceptOffer,
PerformApply, RejectApply and AckCancel, since no effect of the state machine
names them.

Which shape the calls from the orchestrator to the device server take. Section
"Where a capability runs" in [Platform Driver and Board](platform-driver.md)
names the SVN floor write a short call that waits for the reply for at most the
IPC deadline. This page sends the SVN floor write and the write range as async
calls, and the orchestrator handles the completion signal on a later wake. Open
which of the 2 shapes the capability takes.

How the FD learns the verdict of the check. In the design of
[Platform Driver and Board](platform-driver.md) and on this page, the crypto
service raises a completion signal to the sender. The crypto client described in
the Gaps of that page instead answers the check request with `Reply::Accepted`
and reports the verdict to a later status query. Open: which shape the crypto
service API takes, and what FdOps::verify polls.

Which state of the orchestrator state machine holds a pending activation order.
The state machine emits `ActivateUpdate` and returns to `Ready` on
`UpdateVerified`. This page puts an apply order and an activation order after
the verify verdict, and the orchestrator can revoke a stored activation order
with RejectActivate until the UA sends ActivateFirmware. No state of the state
machine covers the time between the verdict and the activation, so open: whether
`Updating` lasts until the activated nudge, or a new state holds the order.

What the orchestrator does when the UA omits SVNDelayedUpdate. The DSP0267
default is an automatic bump during the update, which raises the SVN floor
before the orchestrator judges a boot and makes revert useless. Either the FD
refuses to enable a non-delayed update for a component that carries a security
revision, or the orchestrator accepts the automatic path and its risk. Refusing
needs a completion code DSP0267 does not have for UpdateComponent, the same
problem the 0x22 path solved by picking the nearest capability code. The
refusal also has to go out in the UpdateComponent response, not later: by the
time the orchestrator sees the offer over QueryStatus, the FD has already
answered the UA.

What the orchestrator does if the UA does not send UpdateSecurityRevision. The
trial confirms, the image runs, and the SVN floor keeps the SVN it had, so the
superseded image remains bootable indefinitely. Per DSP0267 the UA decides, and
the protocol has no field that says a commit is outstanding:
CapabilitiesDuringUpdate bit 9 in GetFirmwareParameters only says the FD
supports the delayed update at all. Open whether the orchestrator should report
the outstanding commit itself.

What the UA sees while an out-of-transport sequence runs. The whole sequence
runs inside handle_pending_component, so the responder stays busy until the
0x1F response goes out. A GetStatus sent meanwhile gets no answer, and the
pldm-lib state machine would report Idle anyway, not the phase the sequence is
in. Open whether the sequence should yield to the responder between phases and
what the UA should see if it does.

What stops an out-of-transport sequence once it is running. The FD answers
CancelUpdate with NOT_IN_UPDATE_MODE because the FD is not in update mode, and
the FD cannot answer CancelUpdate at all while the callback holds the responder,
so the UA has no way to stop the sequence. Open whether the orchestrator should
be able to.

Whether FdOps callbacks need priv_data for fw_download/verify/apply.

How the orchestrator finds out the FD died. In this design the orchestrator
sleeps until the FD nudges it, a dead FD sends no nudge, and the kernel has no
"the other side went away" signal to wait on instead. The set is READABLE,
WRITEABLE, ERROR, JOINABLE, USER and the interrupt bits (the `Signals` bitflags
in pw_kernel/syscall/syscall_defs.rs). The staging reservation stays held, from
AcceptOffer in-transport and from before ApprovePendingImage out-of-transport,
until the activated nudge, a cancel, or PhaseFailed. Orchestrator code releases
it, and that code runs only when the FD sends something, so the reservation
stands until the chip resets.

The plan is to learn it from the FD afterwards. A supervisor restarts the FD,
the fresh FD nudges, and QueryStatus comes back Idle, or with a fresh offer,
while the orchestrator still holds an update in flight. That mismatch is the
signal, and the orchestrator then closes the filter and frees staging. The
kernel supports the restart: a supervisor can terminate, join and start a
process again, and the channel survives. When the supervisor terminates the old
FD, the kernel clears a nudge from the old FD. This case needs no `gen` field,
because a restarted FD starts Idle and a new UA session cannot get past
OfferPending without an AcceptOffer from the orchestrator.

The tree has no supervisor: no code calls `process_start` or `task_terminate`,
and target/ast10x0/erot/system.json5 declares no apps. Without a supervisor the
stale nudge stays set too, so the orchestrator can wake on a nudge from an FD
that is already gone. An FD that dies and does not restart sends no nudge, so
the orchestrator still needs a plain timer as a backstop. That timer has to
exceed worst-case transfer plus FD_T1 (120s, `DEFAULT_FD_T1_TIMEOUT` in
pldm-interface/src/config.rs) so a live FD cancels before the timer fires. FD_T1
is an idle timer the FD resets on every message, not a bound on transfer time,
so a polling UA can keep a live FD from ever cancelling. The orchestrator
tolerates that only because it already released staging at PhaseFailed.

What bounds the wait for an order. A deadline the FD keeps, so a wedged or dead
orchestrator does not hold a phase open. The FD gives the orchestrator a fixed
window and treats the expiry as a rejection, failing the phase to the UA instead
of waiting on. The UA sending CancelUpdate is the second backstop, which the FD
answers without the orchestrator. FD_T1 bounds neither: it resets on every
message, so a UA that keeps polling would otherwise hold the FD parked
indefinitely.

Whether a corruption runtime scanner should exist as a separate service, and
if so, how it signals the orchestrator (sync or async).

What happens when the crypto service dies or does not answer. FdOps::verify
sends 1 async call and polls for the completion signal. If the crypto service
does not answer, the FD keeps polling, the UA gets no VerifyComplete, and no
timer in the FD fires. The FD needs a deadline on the check request, kept by a
`Lane` or by a plain timer, and a DSP0267 code for the timeout. The other async
calls from the FD to the device server have the same shape and need the same
answer. The mirror case is crypto answering late: CancelUpdate
reaches cancel_update_component, which talks to the device server only, so a
Verdict for the cancelled session can still arrive and must not be read as the
next session's answer. `channel_async_cancel` is the mechanism, and cancelling
before the channel is reused has to be part of that callback. It does not
settle the race where crypto responds just as the cancel goes in: the syscall
returns Unavailable when no transaction is pending and discards a response that
already landed. The race stays open for a response to the cancelled check
request that the crypto service sends after the FD starts the next request on
the same channel, because the kernel writes that response into the transaction
of the next request, as Gaps against the tree says.

How the orchestrator opens and closes the SMC write filter: an IPC op on the
device server, which already manages the SPI flash, or a register the
orchestrator writes directly. The diagrams show it as an orchestrator note at
AcceptOffer and Activate/Cancel.

## Gaps against the tree

Where the code in the tree differs from this design. Each entry is work still to
do.

The tree has no FD gate. services/pldm holds the Firmware Device as 1 crate,
and its seam to the orchestrator is `FdEventSink`, which reports
`FdEvent::UpdateRequested`. `UpdateRequestLatch` in
services/orchestrator/adapters/pldm turns that event into
`Event::UpdateRequest`. No code raises a nudge, answers QueryStatus or sends an
op from the IPC operations table. The polled gate, the stored activation order,
the refusal ops, the refusal reason field and the out-of-transport path with
ApprovePendingImage do not exist.

The tree has none of the crates under Crate layout: `pldm_api`, `pldm_server`,
`pldm_gate` and `pldm_client`.

The tree has no `Lane` (`util_requester::Lane`). `AsyncTransport::cancel`
documents that a late response is discarded, but the kernel writes a response
that the handler sends after the next start into the new transaction. Until the
fix for the open question on a crypto service that answers late lands, a cancel
followed by the next command on the same channel can receive the response to the
cancelled command.

The device server has a blocking client only (`ChannelTransport` in
services/flash), so the chunk writes have no `AsyncTransaction` path, and the
device server has no write range for staging. No crypto service exists.

The eRoT board declares no apps in target/ast10x0/erot/system.json5, so no
process on this page runs on the eRoT.
