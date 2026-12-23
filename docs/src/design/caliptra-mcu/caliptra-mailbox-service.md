# Caliptra mailbox service

The Caliptra mailbox is the mailbox in which the MCU is the requester and
the Caliptra core answers. The MCU reaches Caliptra's cryptography, key
management and attestation through it. The mailbox runs one command at a
time, and Caliptra sees every command as coming from the MCU.

The Caliptra mailbox service is a process that maps the mailbox registers,
so that the other processes of its image do not. It sends their commands to
Caliptra, one at a time, and has a policy for each client: the commands
that the client may send.

## Parts

| Part | Crate | What it does |
|---|---|---|
| [`product/caliptra_mcu/chip/peripherals/mailbox.rs`](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/chip/peripherals/mailbox.rs) | `veer_caliptra_mailbox` | The mailbox driver, `Mailbox`, and the trait `CaliptraMailbox` that the drivers of the commands take. |
| [`product/caliptra_mcu/mailbox_service/lib.rs`](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/mailbox_service/lib.rs) | `veer_caliptra_mailbox_service` | The wire format, `Policy`, and `Server`, which checks a request and sends its command. It does not use the kernel. |
| [`product/caliptra_mcu/mailbox_service/client.rs`](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/mailbox_service/client.rs) | `veer_caliptra_mailbox_client` | `MailboxClient`, a `CaliptraMailbox` over a kernel channel. |
| [`product/caliptra_mcu/mailbox_service/server.rs`](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/mailbox_service/server.rs) | `veer_caliptra_mailbox_server` | `serve`, the loop of a server process: it reads a request, gives it to `Server` and answers. |
| [`product/caliptra_mcu/mailbox_service/server_main.rs`](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/mailbox_service/server_main.rs) | | The process `mailbox_server` of the runtime image: its channels and the policy of each. |

An image has its own server process, because the image decides which clients
the service has and how large its buffers are. The process is a `main` that
makes the `Mailbox` and calls `serve` with its channels, their policies and
its buffers. The test images of `product/caliptra_mcu/tests/caliptra_fw` and
`product/caliptra_mcu/tests/pldm` have their own in `mailbox_server.rs`.

## Clients

`CaliptraMailbox` has two methods that an implementation provides:

- `execute` sends a command and waits for its response.
- `send` sends a command without waiting. The mailbox then stays locked
  until the MCU is reset, and every later command fails with
  `MailboxError::Busy`.

`Mailbox` implements them over the registers and `MailboxClient` over a
channel to the service.

The trait has more methods, which call those two. `execute_external`,
`auth_manifest`, `verify_caliptra_firmware` and `load_caliptra_firmware`
call `execute` for a command whose request does not fit in the mailbox:
the request is in memory that Caliptra reads over its AXI bus, and the
mailbox carries its address in the external mailbox command.
`start_mcu_activation` calls `send` for `ACTIVATE_FIRMWARE` of the MCU
image, which Caliptra completes after it has reset the MCU.

A process makes one `Mailbox` or one `MailboxClient`, and each of its
drivers of Caliptra commands holds a `&dyn CaliptraMailbox`, a shared
reference to it. The SPDM responder makes one `MailboxClient` and all of its
drivers refer to it, so their commands go over one channel, and the service
sends them to Caliptra one at a time.

A driver is the same code in a process that has the registers and in a
client of the service. The drivers are `veer_cmk`, `veer_dpe`, `veer_ecdh`,
`veer_ecdsa`, `veer_hkdf`, `veer_hmac`, `veer_image_auth`, `veer_mldsa`,
`veer_pcr_quote`, `veer_rng`, `veer_sha` and `veer_spdm_aes_gcm`. The [MCU
mailbox service](./mcu-mailbox-service.md) takes a `&dyn CaliptraMailbox` as
well.

A client declares a `channel_initiator` to a `channel_handler` of
`mailbox_server` in the image's `system.json5` and passes its handle to
`MailboxClient::new`. It does not map the mailbox registers.

In the runtime image, the SPDM responder is the client of the channel
`spdm`.

## Policy of a channel

Caliptra cannot tell the clients apart, so the service decides what each
may send. A channel has a `Policy` with four fields:

| Field | Contents |
|---|---|
| `execute` | The commands that the client may send and wait for, with the request in the mailbox. |
| `external` | The commands that the client may send in the external mailbox command (`EXTERNAL_MAILBOX_CMD`), for which Caliptra reads the request over AXI. |
| `external_memory` | The addresses on Caliptra's AXI bus that the request of an external command may be in, such as the memory in which an update is staged. |
| `send` | The commands that the client may send without waiting. |

The service refuses a command that the policy of its channel does not have,
does not send it, and logs the channel and the command. The client gets
`MailboxError::NotPermitted`.

For the external mailbox command the service reads the body, which has the
command, the size of its request and the address of its request. The
command has to be in `external` and the whole request in `external_memory`.
Without this check a client could have Caliptra read any address on its AXI
bus. The lists `execute` and `send` do not apply to the external mailbox
command, and a client cannot send it without waiting.

The policy of `spdm` has only `execute`: the commands of the drivers that
the SPDM responder uses. These are the SHA, HMAC, HKDF, ECDH, key import,
random number and SPDM AES-GCM commands of Caliptra's cryptographic mailbox
(the `CM_` commands), `INVOKE_DPE_ECC384` and `QUOTE_PCRS_ECC384`. It has no
command that replaces firmware, authorizes an image or makes Caliptra read
memory over AXI. The servers of `tests/caliptra_fw` and `tests/pldm` have
policies with the other fields.

A new client gets a channel of its own: a `channel_handler` of
`mailbox_server` in `system.json5`, and its handle and its policy in the
call of `serve`.

## Wire format

Words are little-endian.

A request is:

| Bytes | Field |
|---|---|
| 0 to 3 | The operation: 0 to send the command and wait for its response, 1 to send it without waiting. |
| 4 to 7 | The command code. |
| 8 to 11 | The number of response bytes that the client has space for. Operation 1 does not use it. |
| 12 on | The body: the Caliptra request without its first word, the checksum, which the service computes. Its length is a multiple of 4. |

A response is:

| Bytes | Field |
|---|---|
| 0 to 3 | The result code: 0, or the number of a `MailboxError` in the table below. |
| 4 to 7 | The detail of the result, which the table below gives for each result code. |
| 8 on | For result code 0 of operation 0, the start of the Caliptra response, which begins with its checksum and FIPS status words. |

The service returns the Caliptra response to the end of its last 4-byte
word, or as many bytes as the client has space for if that is less. The
detail of result code 0 is the length of the whole Caliptra response, which
can be more than the service returns. For operation 1 it is 0.

The result code tells whether the mailbox completed the command. The FIPS
status of the command is a different value: it is the second word of the
Caliptra response, and the service returns it as Caliptra sent it.

| Result code | `MailboxError` | Detail |
|---|---|---|
| 0 | None: the command completed, or was sent for operation 1 | The length of the Caliptra response in bytes, or 0 for operation 1 |
| 1 | `RequestTooLarge` | 0 |
| 2 | `Busy` | 0 |
| 3 | `Unreadable` | 0 |
| 4 | `Timeout` | 0 |
| 5 | `CommandFailed` | Caliptra's error code |
| 6 | `NoResponse` | 0 |
| 7 | `UnknownStatus` | The mailbox status register |
| 8 | `InvalidChecksum` | 0 |
| 9 | `NotPermitted` | 0 |
| 10 | `ServiceFailed` | 0 |

The service answers without sending the command in three cases:

- `RequestTooLarge`: the request fills the request buffer of the service,
  or the client asks for more response bytes than the response buffer of
  the service holds. The kernel cuts a request that is longer than the
  buffer without saying so, so the service refuses one that fills it.
- `NotPermitted`: the policy of the channel does not have the command.
- `ServiceFailed`: the request is shorter than its header, its operation is
  not 0 or 1, or its body is not a multiple of 4 bytes.

The other errors come from the mailbox driver, and `MailboxError` in
`veer_caliptra_mailbox` describes each. `MailboxClient` also returns
`ServiceFailed` when the kernel call fails or the answer is shorter than its
header. A client cannot tell these causes of `ServiceFailed` apart, so after
it Caliptra may have run the command.

## Buffers

A server process has one request buffer and one response buffer. Its `main`
makes them and passes them to `serve`, so the image sets their sizes. The
sizes set the largest command that a client can send and most of the memory
that the process needs. A request, with its header, has to be shorter than
the request buffer. The response header and the response bytes that the
client asks for have to fit in the response buffer.

`CM_BUFFER_SIZE` of `veer_caliptra_mailbox_server` is the size for the `CM_`
commands, 4620 bytes: the 12-byte request header, 4096 bytes for the largest
data of such a command, and 512 bytes for the fields around the data. The
server of the runtime image uses it for both buffers. A client whose request
or response is larger than that needs larger buffers.

An image whose clients send less data in a command can have smaller buffers.
`cm_buffer_size(n)` of `veer_caliptra_mailbox_server` is the size of a
request buffer or a response buffer for `CM_` commands with at most `n`
bytes of data. A client of a server with such buffers is made with
`MailboxClient::new(channel).with_max_cm_data_size(n)`, and its drivers read
the limit `n` from `CaliptraMailbox::max_cm_data_size`. The server of
`product/caliptra_mcu/tests/pldm` is an example, with 512 bytes.

`veer_sha` splits a message into commands with at most `n` bytes of data.
The other drivers send the data of their caller in one command, up to 4096
bytes, and a server answers `RequestTooLarge` when the request, or the
response that the client asks for, does not fit in its buffer. The response
buffer also has to hold the largest response that a client asks for, such as
a DPE certificate or a PCR quote, whose size does not depend on the limit.

`MailboxClient` has no buffer. A driver gives a request and the space for a
response as a list of parts, and the client passes the parts to the kernel,
which copies between them and the buffers of the service. The client can
pass 16 buffers each way: one for the header, one for each part, and one
more for each part of bytes whose length is not a multiple of 4. A command
that needs more fails with `RequestTooLarge`.

## Waiting and priority

The mailbox driver polls for the response, so the thread of `mailbox_server`
uses the processor while Caliptra executes a command. The driver reads the
mailbox status at most 400,000 times for a command, and 8 times as many for
`FIRMWARE_LOAD`, for which Caliptra resets its core.
[openprot#873](https://github.com/OpenPRoT/openprot/issues/873) is the issue
for a driver that waits for an interrupt. The thread runs at `Level12`:
above its clients, and below the I3C and MCTP servers, so that polling does
not delay a server that an interrupt wakes (see [Thread
priorities](../thread-priorities.md)).

The service answers one request before it reads the next. A client waits
for the commands that other clients sent before its own, and its wait has no
deadline of its own: it ends when the driver has the response or reaches its
poll limit.

## Not covered

- The service has no operation that receives the response of a command
  that was sent without waiting. After such a command the mailbox stays
  locked until the MCU is reset.
- In the runtime image no process sends the commands of a firmware update,
  and the [MCU mailbox service](./mcu-mailbox-service.md) does not run.
- A server process also maps Caliptra's SoC interface registers, from which
  the driver reads Caliptra's error code after a failed command. The service
  gives its clients no other register of that block, such as the reset
  reason.
