// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The real flash client on channels of a [`PartitionServer`], over an
//! in-memory transport. The devices are RAM.

use core::cell::RefCell;
use std::rc::Rc;

use openprot_flash_client::{FlashClient, FlashTransport};

use super::*;

const DEVICE_SIZE: usize = 0x4_0000;
const SMALL: usize = 0x1000;
const LARGE: usize = 0x1_0000;
const ERASE_SIZES: u32 = (SMALL | LARGE) as u32;

/// Flash in RAM. Programming ANDs, as on NOR flash. Panics on an erase that is
/// not aligned on the device, which the server should have rejected.
struct RamFlash {
    data: Vec<u8>,
    erase_sizes: u32,
    accesses: usize,
}

impl RamFlash {
    fn new() -> Self {
        Self {
            data: vec![0xff; DEVICE_SIZE],
            erase_sizes: ERASE_SIZES,
            accesses: 0,
        }
    }
}

impl Flash for RamFlash {
    type Error = ErrorCode;

    fn geometry(&mut self) -> Result<(NonZero<usize>, PowerOf2Usize, u32), ErrorCode> {
        Ok((
            NonZero::new(self.data.len()).unwrap(),
            PowerOf2Usize::new(SMALL).unwrap(),
            self.erase_sizes,
        ))
    }

    fn read(&mut self, addr: FlashAddress, buf: &mut [u8]) -> Result<(), ErrorCode> {
        self.accesses += 1;
        let start = addr.offset() as usize;
        buf.copy_from_slice(&self.data[start..start + buf.len()]);
        Ok(())
    }

    fn erase(&mut self, addr: FlashAddress, size: PowerOf2Usize) -> Result<(), ErrorCode> {
        self.accesses += 1;
        let start = addr.offset() as usize;
        assert_eq!(start % size.get(), 0, "erase not aligned on the device");
        self.data[start..start + size.get()].fill(0xff);
        Ok(())
    }

    fn program(&mut self, addr: FlashAddress, data: &[u8]) -> Result<(), ErrorCode> {
        self.accesses += 1;
        let start = addr.offset() as usize;
        for (stored, new) in self.data[start..start + data.len()].iter_mut().zip(data) {
            *stored &= new;
        }
        Ok(())
    }
}

/// Channel 0 and 1 are on device 0, channel 2 on device 1.
const WINDOWS: [Window; 3] = [
    Window {
        device: 0,
        offset: 0,
        size: LARGE,
        access: Access::ReadWrite,
    },
    Window {
        device: 0,
        offset: LARGE,
        size: 2 * LARGE,
        access: Access::ReadWrite,
    },
    Window {
        device: 1,
        offset: LARGE,
        size: LARGE,
        access: Access::ReadWrite,
    },
];

type Shared = Rc<RefCell<PartitionServer<'static, RamFlash, 2>>>;

fn server() -> Shared {
    let server = PartitionServer::new([RamFlash::new(), RamFlash::new()], &WINDOWS);
    Rc::new(RefCell::new(server.ok().unwrap()))
}

/// One channel of the server. Joins a request's pieces, runs the server on
/// them, and splits the reply across the caller's pieces, as the kernel
/// channel does.
struct Channel {
    server: Shared,
    channel: usize,
    scratch: Vec<u8>,
}

impl FlashTransport for Channel {
    fn transact(&mut self, send: &[&[u8]], recv: &mut [&mut [u8]]) -> Result<usize, ErrorCode> {
        let mut len = 0;
        for piece in send {
            self.scratch[len..len + piece.len()].copy_from_slice(piece);
            len += piece.len();
        }
        let frame_len = self
            .server
            .borrow_mut()
            .handle_frame(self.channel, &mut self.scratch, len);

        let mut rest = &self.scratch[..frame_len];
        for piece in recv.iter_mut() {
            let take = piece.len().min(rest.len());
            let (head, tail) = rest.split_at(take);
            piece[..take].copy_from_slice(head);
            rest = tail;
        }
        if !rest.is_empty() {
            return Err(error::IPC_ERROR_RSP_TOO_LARGE);
        }
        Ok(frame_len)
    }
}

fn client(server: &Shared, channel: usize) -> FlashClient<Channel> {
    let transport = Channel {
        server: server.clone(),
        channel,
        scratch: vec![0; 8192],
    };
    FlashClient::new(transport).ok().unwrap()
}

fn addr(offset: usize) -> FlashAddress {
    FlashAddress::new(offset as u32)
}

fn size(bytes: usize) -> PowerOf2Usize {
    PowerOf2Usize::new(bytes).unwrap()
}

fn accesses(server: &Shared) -> usize {
    server.borrow().devices.iter().map(|d| d.accesses).sum()
}

#[test]
fn a_client_sees_its_window_as_a_flash_from_zero() {
    let server = server();
    let (total, page, erase_sizes) = client(&server, 1).geometry().unwrap();
    assert_eq!(total.get(), 2 * LARGE);
    assert_eq!(page.get(), SMALL);
    assert_eq!(erase_sizes, ERASE_SIZES);
}

#[test]
fn requests_land_at_the_window_offset_on_its_device() {
    let server = server();
    let mut one = client(&server, 1);
    let mut two = client(&server, 2);
    one.program(addr(0x10), b"one").unwrap();
    two.program(addr(0x10), b"two").unwrap();

    {
        let server = server.borrow();
        assert_eq!(server.devices[0].data[LARGE + 0x10..][..3], *b"one");
        assert_eq!(server.devices[1].data[LARGE + 0x10..][..3], *b"two");
        // Channel 0's window, at the start of device 0, is unchanged.
        assert_eq!(server.devices[0].data[0x10..][..3], [0xff; 3]);
    }

    let mut buf = [0; 3];
    one.read(addr(0x10), &mut buf).unwrap();
    assert_eq!(buf, *b"one");
    client(&server, 0).read(addr(0x10), &mut buf).unwrap();
    assert_eq!(buf, [0xff; 3]);
}

#[test]
fn requests_outside_the_window_are_rejected_without_a_device_access() {
    let server = server();
    let mut zero = client(&server, 0);
    let before = accesses(&server);

    assert!(zero.read(addr(LARGE - 1), &mut [0; 2]).is_err());
    assert!(zero.read(addr(LARGE), &mut [0; 1]).is_err());
    assert!(zero.program(addr(LARGE - 1), &[0; 2]).is_err());
    assert!(zero.erase(addr(LARGE), size(SMALL)).is_err());
    assert_eq!(accesses(&server), before);
    // The next window on the device, which starts at `LARGE`, is unchanged.
    assert_eq!(server.borrow().devices[0].data[LARGE..][..2], [0xff; 2]);
}

#[test]
fn an_erase_aligned_in_the_window_is_aligned_on_the_device() {
    let server = server();
    let mut one = client(&server, 1);
    // Both erase sizes at both large-block boundaries of the window. The
    // device panics on an erase that is not aligned on it.
    for offset in [0, LARGE] {
        one.erase(addr(offset), size(LARGE)).unwrap();
        one.erase(addr(offset), size(SMALL)).unwrap();
    }
    // An erase not aligned in the window is rejected before the device.
    let before = accesses(&server);
    assert!(one.erase(addr(SMALL), size(LARGE)).is_err());
    assert_eq!(accesses(&server), before);
}

#[test]
fn a_channel_without_a_window_gets_an_empty_reply() {
    let server = server();
    let before = accesses(&server);
    let mut buf = [0; 64];
    assert_eq!(
        server.borrow_mut().handle_frame(WINDOWS.len(), &mut buf, 8),
        0
    );
    assert_eq!(accesses(&server), before);
}

#[test]
fn new_rejects_windows_that_do_not_fit_or_are_not_aligned() {
    fn check(window: Window, expected: ErrorCode) {
        let windows = [window];
        let result = PartitionServer::new([RamFlash::new(), RamFlash::new()], &windows);
        assert_eq!(result.err(), Some(expected), "{window:?}");
    }
    let out_of_bounds = error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS;
    let window = |device, offset, size| Window {
        device,
        offset,
        size,
        access: Access::ReadWrite,
    };

    check(window(2, 0, LARGE), FLASH_PARTITION_VEER_NO_DEVICE);
    check(window(0, 0, 0), out_of_bounds);
    check(window(0, DEVICE_SIZE - LARGE, 2 * LARGE), out_of_bounds);
    check(window(0, LARGE, usize::MAX), out_of_bounds);
    check(window(0, SMALL, SMALL), error::FLASH_GENERIC_BAD_ALIGNMENT);
    check(
        window(0, LARGE, SMALL + 1),
        error::FLASH_GENERIC_INVALID_SIZE,
    );
    check(
        window(0, LARGE, SMALL / 2),
        error::FLASH_GENERIC_INVALID_SIZE,
    );
}

#[test]
fn a_window_size_need_only_be_a_multiple_of_the_smallest_erase_size() {
    // Not a multiple of the large erase size. A large erase that would cross
    // the window's end is rejected, and the small erases cover the window.
    const ODD_SIZE: [Window; 1] = [Window {
        device: 0,
        offset: LARGE,
        size: LARGE + SMALL,
        access: Access::ReadWrite,
    }];
    let server = PartitionServer::new([RamFlash::new(), RamFlash::new()], &ODD_SIZE);
    let server: Shared = Rc::new(RefCell::new(server.ok().unwrap()));
    let mut flash = client(&server, 0);
    assert!(flash.erase(addr(LARGE), size(LARGE)).is_err());
    flash.erase(addr(LARGE), size(SMALL)).unwrap();
}

#[test]
fn two_channels_with_the_same_window_share_its_data() {
    // Channels 0 and 1 have the same window, channel 2 another one on the
    // same device.
    const SHARED: [Window; 3] = [
        Window {
            device: 0,
            offset: LARGE,
            size: LARGE,
            access: Access::ReadWrite,
        },
        Window {
            device: 0,
            offset: LARGE,
            size: LARGE,
            access: Access::ReadWrite,
        },
        Window {
            device: 0,
            offset: 2 * LARGE,
            size: LARGE,
            access: Access::ReadWrite,
        },
    ];
    let server = PartitionServer::new([RamFlash::new(), RamFlash::new()], &SHARED);
    let server: Shared = Rc::new(RefCell::new(server.ok().unwrap()));
    let (mut first, mut second, mut other) =
        (client(&server, 0), client(&server, 1), client(&server, 2));

    first.program(addr(0x20), b"shared").unwrap();
    let mut buf = [0; 6];
    second.read(addr(0x20), &mut buf).unwrap();
    assert_eq!(buf, *b"shared");

    // An erase on one channel clears the data for the other.
    second.erase(addr(0), size(SMALL)).unwrap();
    first.read(addr(0x20), &mut buf).unwrap();
    assert_eq!(buf, [0xff; 6]);

    // The channel with the neighboring window sees none of it.
    first.program(addr(0x20), b"shared").unwrap();
    other.read(addr(0x20), &mut buf).unwrap();
    assert_eq!(buf, [0xff; 6]);
}

#[test]
fn a_read_only_window_reads_and_rejects_writes_without_a_device_access() {
    const READ_ONLY: [Window; 1] = [Window {
        device: 0,
        offset: LARGE,
        size: LARGE,
        access: Access::ReadOnly,
    }];
    let server = PartitionServer::new([RamFlash::new(), RamFlash::new()], &READ_ONLY);
    let server: Shared = Rc::new(RefCell::new(server.ok().unwrap()));
    server.borrow_mut().devices[0].data[LARGE + 0x10..][..4].copy_from_slice(b"data");
    let mut flash = client(&server, 0);

    let mut buf = [0; 4];
    flash.read(addr(0x10), &mut buf).unwrap();
    assert_eq!(buf, *b"data");

    let before = accesses(&server);
    let read_only = Err(FLASH_PARTITION_VEER_READ_ONLY);
    assert_eq!(flash.program(addr(0x10), &[0; 4]), read_only);
    assert_eq!(flash.erase(addr(0), size(SMALL)), read_only);
    assert_eq!(flash.erase(addr(0), size(LARGE)), read_only);
    assert_eq!(accesses(&server), before);
    assert_eq!(
        server.borrow().devices[0].data[LARGE + 0x10..][..4],
        *b"data"
    );

    // The server checks a request before the window does, so a request it
    // rejects gets its error, not the read-only one.
    let misaligned = flash.erase(addr(SMALL), size(LARGE));
    assert!(misaligned.is_err() && misaligned != read_only);
    let outside = flash.program(addr(LARGE), &[0]);
    assert!(outside.is_err() && outside != read_only);
    assert_eq!(accesses(&server), before);
}

#[test]
fn a_read_only_and_a_read_write_channel_may_share_a_range() {
    const MIXED: [Window; 2] = [
        Window {
            device: 0,
            offset: LARGE,
            size: LARGE,
            access: Access::ReadWrite,
        },
        Window {
            device: 0,
            offset: LARGE,
            size: LARGE,
            access: Access::ReadOnly,
        },
    ];
    let server = PartitionServer::new([RamFlash::new(), RamFlash::new()], &MIXED);
    let server: Shared = Rc::new(RefCell::new(server.ok().unwrap()));
    let (mut writer, mut reader) = (client(&server, 0), client(&server, 1));

    writer.program(addr(0x20), b"chain").unwrap();
    let mut buf = [0; 5];
    reader.read(addr(0x20), &mut buf).unwrap();
    assert_eq!(buf, *b"chain");
    assert_eq!(
        reader.erase(addr(0), size(SMALL)),
        Err(FLASH_PARTITION_VEER_READ_ONLY)
    );
    writer.erase(addr(0), size(SMALL)).unwrap();
    reader.read(addr(0x20), &mut buf).unwrap();
    assert_eq!(buf, [0xff; 5]);
}

#[test]
fn new_rejects_a_device_with_no_erase_size() {
    let mut device = RamFlash::new();
    device.erase_sizes = 0;
    let result = PartitionServer::new([device], &WINDOWS[..1]);
    assert_eq!(result.err(), Some(error::FLASH_GENERIC_ERASE_INVALID_SIZE));
}

#[test]
fn a_window_may_cover_a_whole_device() {
    let windows = [Window {
        device: 0,
        offset: 0,
        size: DEVICE_SIZE,
        access: Access::ReadWrite,
    }];
    assert!(PartitionServer::new([RamFlash::new()], &windows).is_ok());
}

#[test]
fn the_window_checks_the_range_before_the_device() {
    // `Server` rejects these requests before they reach the window. Call the
    // window directly to check its own range check.
    let mut device = RamFlash::new();
    let mut window = WindowFlash {
        device: &mut device,
        offset: LARGE,
        size: NonZero::new(SMALL).unwrap(),
        access: Access::ReadWrite,
    };
    let out_of_bounds = Err(error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS);
    assert_eq!(window.read(addr(SMALL - 1), &mut [0; 2]), out_of_bounds);
    assert_eq!(window.program(addr(SMALL), &[0; 1]), out_of_bounds);
    assert_eq!(window.erase(addr(0), size(LARGE)), out_of_bounds);
    window.program(addr(SMALL - 1), &[0]).unwrap();
    assert_eq!(device.accesses, 1);
    assert_eq!(device.data[LARGE + SMALL - 1], 0);
}

#[test]
fn new_rejects_windows_that_partly_overlap() {
    fn check(windows: &[Window], expected: Option<ErrorCode>) {
        let result = PartitionServer::new([RamFlash::new(), RamFlash::new()], windows);
        assert_eq!(result.err(), expected, "{windows:?}");
    }
    let window = |device, offset, size| Window {
        device,
        offset,
        size,
        access: Access::ReadWrite,
    };
    let overlap = Some(FLASH_PARTITION_VEER_OVERLAP);

    // Partly overlapping, in either order, and one inside the other.
    check(
        &[window(0, 0, 2 * LARGE), window(0, LARGE, 2 * LARGE)],
        overlap,
    );
    check(
        &[window(0, LARGE, 2 * LARGE), window(0, 0, 2 * LARGE)],
        overlap,
    );
    check(&[window(0, 0, 3 * LARGE), window(0, LARGE, LARGE)], overlap);
    // One inside the other, with the same start.
    check(&[window(0, 0, 2 * LARGE), window(0, 0, LARGE)], overlap);
    check(&[window(0, 0, LARGE), window(0, 0, 2 * LARGE)], overlap);
    // The overlap is found among more windows.
    check(
        &[
            window(0, 0, LARGE),
            window(1, 0, LARGE),
            window(0, LARGE, 2 * LARGE),
            window(0, 2 * LARGE, 2 * LARGE),
        ],
        overlap,
    );

    // Adjacent windows, the same range on two devices, and the same window on
    // two channels are allowed.
    check(&[window(0, 0, LARGE), window(0, LARGE, LARGE)], None);
    check(&[window(0, 0, LARGE), window(1, 0, LARGE)], None);
    check(&[window(0, LARGE, LARGE), window(0, LARGE, LARGE)], None);

    // Access does not change either rule.
    let read_only = |device, offset, size| Window {
        access: Access::ReadOnly,
        ..window(device, offset, size)
    };
    check(&[window(0, LARGE, LARGE), read_only(0, LARGE, LARGE)], None);
    check(
        &[window(0, 0, 2 * LARGE), read_only(0, LARGE, LARGE)],
        overlap,
    );
}

#[test]
fn the_devices_are_the_ones_the_windows_use() {
    let server = server();
    let last = WINDOWS.len() - 1;
    let window = WINDOWS[last];
    assert_eq!((window.device, window.offset), (1, LARGE));

    // Data put on the device at the window's offset is the window's address 0.
    server.borrow_mut().devices_mut()[window.device].data[window.offset..window.offset + 4]
        .copy_from_slice(&[1, 2, 3, 4]);
    let mut buf = [0; 4];
    client(&server, last).read(addr(0), &mut buf).ok().unwrap();
    assert_eq!(buf, [1, 2, 3, 4]);

    // The other device is not the one at that offset.
    let mut other = [0; 4];
    client(&server, 0).read(addr(0), &mut other).ok().unwrap();
    assert_ne!(other, buf);
}
