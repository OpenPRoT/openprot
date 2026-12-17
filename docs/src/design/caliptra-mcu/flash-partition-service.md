# Flash partition service

This is a port of the flash stack of
[caliptra-mcu-sw](https://github.com/chipsalliance/caliptra-mcu-sw) to the
OpenPRoT runtime image for the Caliptra MCU. The runtime image replaces
caliptra-mcu-sw's runtime on the MCU, and the external behavior stays the same:
the partition table and the flash images keep caliptra-mcu-sw's format, so the
caliptra-mcu-sw ROM boots from them as it does on caliptra-mcu-sw. caliptra-mcu-sw's
runtime runs on the Tock kernel and the OpenPRoT runtime image runs on
`pw_kernel`, so the code that serves flash is different.

This page describes how the runtime image divides the flash into partitions,
limits each client to the partitions it needs, and lets clients read and change
the A/B partition table. Where it says what caliptra-mcu-sw does, it refers to
revision `47d6c1bda2389583ff514eb5990233b3c89b6812`, the one that OpenPRoT builds,
and links to its documentation and code at that revision. VeeR is the MCU's
processor core, and the crates for it are named `veer_…`.

## Terms

- **Partition.** A region of one flash device, with an offset and a size. In code
  it is `Partition` in `veer_flash_layout` (`ImageA`, `Staging`, `CertStore` and so
  on), and `FlashPartition` in caliptra-mcu-sw. "Partition A" and "partition B" are
  the two image partitions, `ImageA` and `ImageB`.
- **Partition ID.** `PartitionId`: A, B, none or staging. It has no offset or size.
  The partition table uses one for the active partition, and a staging value reads
  back from the table as none. A `BootConfig` operation takes one to name the image
  partition it acts on.
- **Partition status.** `PartitionStatus`, which the partition table stores for
  each of A and B: `Invalid`, `Valid`, `BootFailed` or `BootSuccessful`.
- **Partition table.** The 24-byte table in the `PartitionTable` partition: the
  active partition, a status and a boot count for each of A and B, a rollback flag
  and a checksum.
- **Active, inactive and pending partition.** The active partition is the one that
  the partition table names. The ROM boots it, or boots the other one if the active
  one fails, rollback is enabled, and the other one's status is `Valid` or
  `BootSuccessful`. The inactive partition is the other of A and
  B. The pending partition is the inactive one when its status is `Valid`, which
  means a firmware update has written it and it has not booted yet.
- **Flash image.** caliptra-mcu-sw's v3 [flash image][cms-flash-layout] format: a
  header, an entry for each image, and then the images, such as the Caliptra
  firmware, the SoC manifest and the MCU runtime. Each image partition holds one.
- **Device.** One of the two flash devices, primary and secondary. A partition's
  offset is relative to its device.
- **Erase size.** Flash can only be erased in whole blocks. The erase size is how
  many bytes one erase clears. The flash driver tells the code above it which sizes
  it supports. A window starts at a multiple of the device's largest erase size,
  and its size is a multiple of the smallest.
- **Window.** A slice of one flash device that one client may use, over one
  channel. The client sees the slice as a whole flash: address 0 is the start of
  the slice, and the client cannot read or write outside it. A window is read-only
  or read-write.

  A window usually covers one partition. Two windows can cover the same one, for
  example one read-only and one read-write. No window covers the partition table.
- **Access.** What the client of a window may do: `ReadOnly` or `ReadWrite`.
- **Channel.** A kernel IPC channel between one client and the partition service.
  A window channel serves one window. A table channel lets one client call the
  `BootConfig` operations on the partition table, and each client that needs the
  table has its own.
- **`BootConfig`.** The trait of the operations on the partition table: read the
  active, inactive or pending partition, a status, a boot count or the rollback
  flag, and change them. `veer_flash_layout` implements it for `PartitionFlash`,
  its type that reads and writes partitions on the two devices.
- **Flash service.** `services/flash`: a shared service that lets clients use a
  flash device over IPC, as one flat range. Other products use it too.
- **Flash server.** The serving side of the flash service: the request handler,
  `Server`, and a process that runs it and serves each flash device on its own
  channel.
- **Partition service.** The process that owns both flash controllers and serves
  the window channels and the table channels. Its core is `PartitionService`,
  from `veer_partition_service`, which owns the devices and sends each request to
  its window or to the partition table proxy.
- **Partition table proxy.** The part of the partition service that runs the
  `BootConfig` operations on the partition table for the clients of table
  channels: `BootConfigServer`, in `veer_boot_config_ipc`.
- **Permission.** For one table channel, the list of changes to the partition
  table that its client may make.

## From caliptra-mcu-sw to the runtime image

Each row names a part of caliptra-mcu-sw's [flash stack][cms-flash-controller] and
the code in the runtime image that does the same job. A capsule is a driver in the
Tock kernel.

| In caliptra-mcu-sw | In the OpenPRoT runtime image |
|---|---|
| Flash controller driver | `SoftFlash` in `product/caliptra_mcu/chip/peripherals/flash.rs`, which presents the emulator's or the FPGA's flash controller as NOR flash |
| Flash virtualizer, which serializes the operations of the partitions | The partition service's request loop, `veer_partition_service_runtime::run`, which runs one request to completion before it takes the next |
| Flash partition capsule: a partition is an offset and a size | Windows, in `veer_flash_partition` (`product/caliptra_mcu/flash_partition`) |
| Flash userland API, with a driver number for each partition | The flash client, `FlashIpcClient`, on a window channel |
| The capsules run in the Tock kernel | The partition service, a userspace process. It runs in the test image `product/caliptra_mcu/tests/flash_partition`. |
| `BootConfig` (ROM) and `BootConfigAsync` (runtime) | `BootConfig` in `veer_flash_layout` (`product/caliptra_mcu/flash_layout`) |
| The runtime reads and writes the partition table through the partition driver | The partition table proxy, [described below](#the-partition-table-proxy) |
| The partition table and the v3 flash image | The same bytes, using caliptra-mcu-sw's types |
| The MCU ROM | caliptra-mcu-sw's ROM, unchanged. OpenPRoT has no ROM for the MCU. |

The flash driver moves data between the flash and the controller a 256-byte page
at a time, and offers 4 KiB erase blocks. A program ANDs the new bytes into the
stored ones, as on NOR flash. The flash service serves one device on one IPC
channel as a flat range, and other products use it too, so it does not know about
partitions. The partition service owns the controllers itself instead of calling a
flash server, which keeps the flash service unchanged and saves an IPC hop. It
runs each window request through the flash server's request handler, so a client
uses the ordinary flash client on a window channel.

## Partitions

The emulator has two flash devices. caliptra-mcu-sw's emulator configuration,
[`platforms/emulator/config/src/flash.rs`][cms-emulator-flash-config], gives each
partition's offset and size, and `veer_flash_layout` uses these partitions:

| Partition | Device | Holds |
|---|---|---|
| `PartitionTable` | primary | The A/B partition table. |
| `ImageA` | primary | The flash image of partition A. |
| `ExtOtp` | primary | The IDevID certificates, which caliptra-mcu-sw reads through its external OTP driver. See [Not covered](#not-covered). |
| `ImageB` | secondary | The flash image of partition B. |
| `Staging` | secondary | An image that a firmware update has received and not yet copied to an image partition. |
| `CertStore` | secondary | The SPDM endorsement certificate chains. |

The caliptra-mcu-sw ROM is built with the same offsets for the partition table
and the A/B image partitions, and reads the table and boots the images there, so
the runtime image has to use them. It keeps caliptra-mcu-sw's offsets for the
other partitions too.

The same configuration also defines a `logging` partition, and a `crash_log`
partition when it is built with the `crash-log` feature, which caliptra-mcu-sw's
kernel uses for its logs. `veer_flash_layout` does not include them.

caliptra-mcu-sw's FPGA layout is different: it has `staging`, `emulated_ext_otp`,
`logging` and `crash_log`, and no A/B images, partition table or certificate store.
OpenPRoT defines its own layout for the FPGA, with the sizes of the emulator's
partitions, in `product/caliptra_mcu/fpga/flash_layout.rs`. The FPGA's MCU ROM does
not read a partition table, so nothing on the FPGA boots from one.

The partition table's last field is a checksum, the negated sum of the other bytes.
In caliptra-mcu-sw, the ROM only reads the table, and the runtime's image loader
and firmware update write it. Its format is the one in the emulator configuration.
caliptra-mcu-sw's [A/B partition mechanism][cms-ab] page shows a different table,
with one-byte fields, as an example, because how a system chooses the partition to
boot is up to the system.

## Windows and access

`PartitionServer::new` checks the windows when the service starts. It rejects a
window that is empty, does not fit its device, does not start at a multiple of the
device's largest erase size, or is not a multiple of its smallest. It also rejects
two windows on one device that overlap without covering the same range. Two
windows on the same range are allowed, with the same or different access, which is
how one process can read a partition that another writes. `PartitionService::new`
also rejects a window that overlaps the partition table, so the table's bytes are
reached only through the table channels.

For each request, `PartitionServer` checks the address and length against the
window before the request reaches the device. An erase or program on a read-only
window fails before it reaches the device.

The windows are set in two places. The service's code gives the window of each
channel, and the image's `system.json5` gives each channel to a client process.

## The partition service process

The partition service is one process, isolated by the MPU like every
`pw_kernel` process. It is the only process with the flash controllers'
registers mapped, and it runs one thread with four parts:

- The runtime loop, `veer_partition_service_runtime::run`, reads one request,
  passes it to `PartitionService`, sends the reply, and only then reads the next
  request. It also logs why a table request was refused.
- `PartitionService`, in `veer_partition_service`, owns the primary and secondary
  devices and picks the server for each request from its channel: the window
  channels first, then the table channels.
- `PartitionServer` checks a window request against its window and runs it
  through the flash server's request handler.
- `BootConfigServer`, the partition table proxy, checks a table request against
  the channel's permission and runs the `BootConfig` operation on the table,
  through a `PartitionFlash` over the devices that `PartitionService` lends it.

Only the runtime loop uses the kernel, so the routing, the window checks and the
permission checks are tested on the host.

The test image `tests/flash_partition` has five windows: the A image, a
second, read-only window on the A image, the B image, the staging partition and the
certificate store.

The server runs at `Level15` and its client at `Level10`. A higher level is more
important, so a call from the client goes to a higher level, as
[Thread priorities](../thread-priorities.md) recommends. The server runs one
request at a time, so a long erase for one client delays the others.

## The partition table proxy

Clients call the `BootConfig` operations on the partition table over IPC, and the
partition service runs them on the two devices it owns. The bytes on flash, and
what the caliptra-mcu-sw ROM reads, do not change.

`veer_boot_config_ipc` has both sides, and neither uses the kernel.
`BootConfigServer` is a `util_transport::Dispatch` that the partition service
runs for each table request. `BootConfigClient` implements `BootConfig` over a
`util_transport::Transport`, such as `util_ipc::ChannelTransport` on a kernel
channel.

### Operations and who calls them

The protocol carries all ten `BootConfig` operations, listed under
[Wire protocol](#wire-protocol), so a client crate can implement the trait over
IPC. Each client may call only the operations it needs.

In caliptra-mcu-sw, the runtime apps call these:

| Client | Operations | Source |
|---|---|---|
| Firmware update | `get_inactive_partition`, `set_partition_status` (`Invalid`, then `Valid`) | [`firmware_update/mod.rs`][cms-firmware-update-app] |
| Image loader | `get_active_partition`, `get_pending_partition`, `set_partition_status` (`BootSuccessful`), `set_active_partition` | [`image_loader/mod.rs`][cms-image-loader-app] |

The ROM reads the table directly, before the runtime starts, so it does not use the
proxy. A search of caliptra-mcu-sw at the pinned revision found no other caller of
`get_partition_status`, `get_boot_count`, `increment_boot_count`,
`is_rollback_enabled` or `set_rollback_enable` outside tests.

### Permissions

Each client has its own table channel, and the service keeps a permission for each
one. A change that the channel's permission does not allow fails before it reaches
the flash.

- Every channel may call the operations that read the table:
  `get_active_partition`, `get_inactive_partition`, `get_pending_partition`,
  `get_partition_status`, `get_boot_count` and `is_rollback_enabled`.
- The firmware update channel may set a status to `Invalid` or `Valid`, and make no
  other change.
- The image loader channel may set a status to `BootSuccessful`, and set the active
  partition to A or B.
- No channel may increment a boot count or change the rollback flag. A permission
  grows when a client needs more.

Every table channel has a permission: the runtime loop does not start if the
channels do not match the windows and the permissions.

### Wire protocol

As in the flash service, a request is a four-byte opcode followed by its
arguments, and a reply is a status word followed by the result if the status is
zero. Every argument and result is one little-endian `u32` word. A partition ID is
0 for none, 1 for A, 2 for B and 3 for staging, and a partition status is 0 to 3
in the order `Invalid`, `Valid`, `BootFailed`, `BootSuccessful`.

The table gives the words that each operation sends and gets back. The Operation
column names the `BootConfig` operation. The Request column lists the words that
follow the opcode, in order. The Reply column gives the word that follows the
status when the status is zero. "None" means no words. Operations in one row send
and get back the same words, but each operation has its own opcode.

| Operation | Request | Reply |
|---|---|---|
| `get_active_partition`, `get_inactive_partition`, `get_pending_partition` | none | the partition ID |
| `set_active_partition` | the partition ID | none |
| `get_partition_status` | the partition ID | the status |
| `set_partition_status` | the partition ID, the status | none |
| `get_boot_count`, `increment_boot_count` | the partition ID | the boot count |
| `is_rollback_enabled` | none | 0 or 1 |
| `set_rollback_enable` | 0 or 1 | none |

The service checks a request in this order: that it holds an opcode the service
knows, that its length is the operation's, that each word is a value of its type, and then the
channel's permission. Only then does it run the operation, so a request that fails
a check changes nothing.

### Errors

The client's error type is `BootConfigError`, because the `BootConfig` trait
returns it. A failure of the table operation reaches the client as the same
variant the operation returned, so `ReadFailed`, `WriteFailed`, `InvalidPartition`
and `InvalidStatus` keep the meanings they have in `veer_flash_layout`. A request
that never became a table operation reaches the client as `Unknown`: a change that
is not permitted, a malformed request, or a failure of the transport.
`BootConfigError` has no variant for these, and adding one would change a type that
belongs to caliptra-mcu-sw. The service logs the reason when a request fails a
check or is not permitted.

A reply that does not fit the client's receive buffer cannot be delivered, so the
service answers with an empty reply instead, which the client reports as
`Unknown`.

`Unknown` does not say whether the operation ran. A request that was not permitted
or could not be decoded changed nothing. A failure of the transport, or a reply
the client cannot use, can come after the service ran a change, so after `Unknown`
from an operation that changes the table, a client reads the table again before it
decides what to do.

### Serialization and borrowing

The service runs one request at a time. A change to the table runs to completion
before the next request starts, so changes cannot overlap, which `BootConfig`
requires. A change erases the table's 4 KiB block and programs the 24-byte table,
and requests on the other channels wait while it runs.

`PartitionService` owns the two devices, in its `PartitionServer`. For a table
request, it borrows them with `PartitionServer::devices_mut`, builds a
`PartitionFlash` over them, and runs `BootConfigServer` on it. A client never
receives a device.

## Behavior that follows caliptra-mcu-sw

- **The table's bytes.** The layout, the checksum and the order of the fields are
  caliptra-mcu-sw's, so that its ROM can read a table that `veer_flash_layout`
  wrote.
- **Operations, results and errors.** `BootConfig` has the operations, results and
  `BootConfigError` of caliptra-mcu-sw's `BootConfig` and `BootConfigAsync`
  traits. The boot count wraps from 65535 to 0, as it does in caliptra-mcu-sw's
  release build.
- **Writes to the active image are not refused.** caliptra-mcu-sw's kernel
  [partition capsule][cms-partition-capsule] checks only that a request is inside
  the partition. Its firmware update asks the table for the inactive partition and
  writes there. Nothing stops a client from writing the active image, and the
  service does not either. The window access and the channels a client holds are
  the limits.
- **A lost table is not repaired.** In caliptra-mcu-sw, a table that cannot be
  read or has a bad checksum stops the ROM with its fatal error `InitBootCfg`, and
  the runtime fails every operation. Nothing rewrites it, and only caliptra-mcu-sw's
  build tooling writes the first table. The service offers no repair either. Every
  operation fails with `ReadFailed`, and a lost table is recovered by writing the
  flash again from outside the service.

Where OpenPRoT differs on purpose:

- **The operations take `&mut self`.** caliptra-mcu-sw's take `&self` to read the
  table and to increment a boot count. Reading flash through the `Flash` trait
  needs exclusive access, and `&mut self` gives it without interior mutability.
- **An operation that would not change the table does not write it.**
  caliptra-mcu-sw writes the table on every change, even one that stores the value
  already there. Its image loader makes two changes on every flash boot: it marks
  the partition `BootSuccessful` and makes it active. On a normal boot both values
  are already stored, so skipping them saves two erases of the table's block.
- **A write erases first.** The flash driver ANDs the bytes it programs into the
  stored ones, so a write to flash that holds data must erase it first.
  `veer_flash_layout` erases the table's block before it writes the table, and a
  firmware update must erase the inactive partition before it copies an
  image into it. caliptra-mcu-sw writes the table, and copies an image into the
  inactive partition, without erasing first. Its driver writes whole pages, and its
  emulated flash controller replaces a page's bytes outright, so the write works
  there. On real flash it would AND the new bytes into the old ones. `SoftFlash`
  ANDs the bytes on the emulator too, so code that forgets to erase fails in the
  tests.

## Not covered

- Booting the FPGA from the partition table. Its MCU ROM boots the flash image at
  offset 0 of the primary flash and reads no table.
- The `logging` and `crash_log` partitions (#862).
- External OTP. caliptra-mcu-sw's `cert_store` app reads the IDevID certificates
  through it at boot, and its provisioning command writes and locks the
  partition. Whether OpenPRoT needs it is decided with the SPDM certificate store.
- A check that the windows and permissions in the service code match the channels
  in the image's `system.json5`.
- The A/B firmware update and the image loader. They are the clients of the
  partition service and of the proxy.
- The certificate store app, which would be a client of the `CertStore` window.

[cms-flash-layout]: https://github.com/chipsalliance/caliptra-mcu-sw/blob/47d6c1bda2389583ff514eb5990233b3c89b6812/docs/src/flash_layout.md
[cms-ab]: https://github.com/chipsalliance/caliptra-mcu-sw/blob/47d6c1bda2389583ff514eb5990233b3c89b6812/docs/src/firmware_update.md#ab-partition-mechanism
[cms-flash-controller]: https://github.com/chipsalliance/caliptra-mcu-sw/blob/47d6c1bda2389583ff514eb5990233b3c89b6812/docs/src/flash_controller.md
[cms-emulator-flash-config]: https://github.com/chipsalliance/caliptra-mcu-sw/blob/47d6c1bda2389583ff514eb5990233b3c89b6812/platforms/emulator/config/src/flash.rs
[cms-firmware-update-app]: https://github.com/chipsalliance/caliptra-mcu-sw/blob/47d6c1bda2389583ff514eb5990233b3c89b6812/platforms/emulator/runtime/userspace/apps/user/src/firmware_update/mod.rs
[cms-image-loader-app]: https://github.com/chipsalliance/caliptra-mcu-sw/blob/47d6c1bda2389583ff514eb5990233b3c89b6812/platforms/emulator/runtime/userspace/apps/user/src/image_loader/mod.rs
[cms-partition-capsule]: https://github.com/chipsalliance/caliptra-mcu-sw/blob/47d6c1bda2389583ff514eb5990233b3c89b6812/runtime/kernel/capsules/src/flash_partition.rs
