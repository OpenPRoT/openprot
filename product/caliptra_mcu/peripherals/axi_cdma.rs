// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Driver for the AMD AXI Central Direct Memory Access (CDMA) core in simple
//! mode (AMD product guide PG034).
//!
//! The CDMA copies bytes from one address on the AXI bus to another. It is in
//! the Caliptra MCU FPGA's block design and the caliptra-mcu-sw emulator
//! models it, both at [`AXI_CDMA_ADDR`]. The driver starts a transfer and
//! polls the status register until the transfer ends. It leaves the CDMA's
//! interrupts disabled.
//!
//! Addresses are AXI addresses. On the FPGA the MCU has the same address for
//! the same memory. On the emulator it can have another one.
//!
//! The CDMA does not check the addresses of a transfer. It can overwrite the
//! memory that the MCU runs from. [`AxiCdma::copy`] takes any addresses and
//! is unsafe. [`AxiCdma::copy_between`] copies from a [`Source`] to a
//! [`Destination`], which are ranges that their makers guarantee the CDMA
//! can read or write, and checks that the copy is inside them.
//! [`AxiCdma::copy_from`] copies from a slice to a [`Destination`].
//!
//! PG034 says that the CDMA reports an error when a subordinate answers a
//! transfer with an error or when no subordinate is at an address, and that
//! it then accepts no transfer until a soft reset ([`AxiCdma::reset`]).
//!
//! In a simulation of the core as the FPGA builds it, a transfer whose
//! source did not answer stayed open, and a soft reset did not end until the
//! source answered. [`AxiCdma::copy`] returns [`Error::Timeout`] for such a
//! transfer.
//!
//! On the FPGA, a subordinate can check the AxUSER value of a transfer. The
//! MCI does so for the MCU SRAM. [`FpgaCdmaUser`] sets the value that the
//! CDMA's transfers carry.
//!
//! The emulator's model differs from the core:
//!
//! - It is not idle until its first reset.
//! - It copies only between the MCU SRAM and the external test SRAM, and into
//!   the SRAMs of the MCU mailboxes.
//! - It sets none of the error bits that the driver reads, so a transfer that
//!   the model rejects returns `Ok`.

#![cfg_attr(not(test), no_std)]

use core::marker::PhantomData;
use core::mem::offset_of;
use core::ptr::{with_exposed_provenance, with_exposed_provenance_mut};

use caliptra_ss_registers::axicdma;
use veer_mailbox::AxiAddr;

mod axi_cdma_fpga;

pub use axi_cdma_fpga::{
    FpgaCdmaUser, WrapperMmio, WrapperMmioBlock, WrapperReg, FPGA_WRAPPER_ADDR,
};

/// Address of the CDMA's registers on the MCU's bus, on the FPGA and on the
/// emulator.
pub const AXI_CDMA_ADDR: usize = axicdma::AXICDMA_ADDR as usize;

/// The most bytes that the driver moves in one transfer, which bounds the
/// number of status reads that one transfer may take. [`AxiCdma::copy`]
/// splits a longer copy. The length register of the core holds larger
/// values.
const MAX_TRANSFER: u32 = 0x10_0000;

/// `CDMACR`: soft reset. It reads 1 until the reset is done.
const CONTROL_RESET: u32 = 1 << 2;

/// `CDMASR`: no transfer is in progress.
const STATUS_IDLE: u32 = 1 << 1;
/// `CDMASR`: internal error of the core.
const STATUS_ERR_INTERNAL: u32 = 1 << 4;
/// `CDMASR`: a subordinate answered with an error.
const STATUS_ERR_SUBORDINATE: u32 = 1 << 5;
/// `CDMASR`: no subordinate is at the address.
const STATUS_ERR_DECODE: u32 = 1 << 6;

/// Status reads that a soft reset may take.
const RESET_POLLS: u32 = 100_000;

/// Status reads that a transfer may take: this many, and
/// [`POLLS_PER_BYTE`] more for each byte.
const TRANSFER_BASE_POLLS: u32 = 100_000;
const POLLS_PER_BYTE: u32 = 16;

/// The CDMA registers this driver uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reg {
    /// `CDMACR`: control.
    Control,
    /// `CDMASR`: status.
    Status,
    /// `SA`: source address.
    SrcAddr,
    /// `DA`: destination address.
    DstAddr,
    /// `BTT`: bytes to transfer. A write starts the transfer.
    BytesToTransfer,
}

impl Reg {
    /// Byte offset of the register from the base of the CDMA's registers.
    pub const fn offset(self) -> usize {
        match self {
            Reg::Control => offset_of!(axicdma::regs::Axicdma, axicdma_control),
            Reg::Status => offset_of!(axicdma::regs::Axicdma, axicdma_status),
            Reg::SrcAddr => offset_of!(axicdma::regs::Axicdma, axicdma_src_addr),
            Reg::DstAddr => offset_of!(axicdma::regs::Axicdma, axicdma_dst_addr),
            Reg::BytesToTransfer => {
                offset_of!(axicdma::regs::Axicdma, axicdma_bytes_to_transfer)
            }
        }
    }
}

/// Access to the CDMA registers. The driver is generic over this trait so
/// that host tests can use a model in place of the hardware.
pub trait Mmio {
    fn read(&self, reg: Reg) -> u32;
    fn write(&mut self, reg: Reg, value: u32);
}

/// The CDMA's memory-mapped registers.
pub struct MmioBlock {
    base: usize,
}

impl MmioBlock {
    /// # Safety
    ///
    /// `base` must be the address of the CDMA's registers. They must be
    /// mapped for the caller, and no other code on the MCU may access them.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }
}

impl Mmio for MmioBlock {
    fn read(&self, reg: Reg) -> u32 {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: every `Reg` is the offset of a register inside the block
        // that the caller of `new` guaranteed is mapped.
        unsafe { with_exposed_provenance::<u32>(addr).read_volatile() }
    }

    fn write(&mut self, reg: Reg, value: u32) {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: as for `read`.
        unsafe { with_exposed_provenance_mut::<u32>(addr).write_volatile(value) }
    }
}

/// The AXI address of `len` bytes at `offset` in the `size` bytes at `base`.
/// `None` if the bytes are not all inside.
fn addr_in(base: u32, size: usize, offset: usize, len: usize) -> Option<u32> {
    if offset.checked_add(len)? > size {
        return None;
    }
    base.checked_add(u32::try_from(offset).ok()?)
}

/// A range of AXI addresses that the CDMA can read.
pub struct Source {
    base: u32,
    size: usize,
}

impl Source {
    /// The `size` bytes at AXI address `base`.
    ///
    /// # Safety
    ///
    /// For as long as the value is used, every address of the range must be
    /// memory that answers the CDMA's reads without an error, with the
    /// AxUSER value that the CDMA's transfers carry.
    pub const unsafe fn new(base: u32, size: usize) -> Self {
        Self { base, size }
    }
}

/// A range of AXI addresses that the CDMA can write.
pub struct Destination {
    base: u32,
    size: usize,
}

impl Destination {
    /// The `size` bytes at AXI address `base`.
    ///
    /// # Safety
    ///
    /// For as long as the value is used:
    ///
    /// - Every address of the range must be memory that answers the CDMA's
    ///   writes without an error, with the AxUSER value that the CDMA's
    ///   transfers carry.
    /// - The MCU must not run from memory in the range, and no reference to
    ///   memory in the range may exist.
    pub const unsafe fn new(base: u32, size: usize) -> Self {
        Self { base, size }
    }

    /// The offset of `addr` in the range, or `None` if it is outside.
    pub const fn offset_of(&self, addr: AxiAddr) -> Option<usize> {
        if addr.hi() != 0 || addr.lo() < self.base {
            return None;
        }
        let offset = (addr.lo() - self.base) as usize;
        if offset < self.size {
            Some(offset)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The length is 0, an address is not a multiple of 4, a range does not
    /// end within the 32-bit address space, the ranges overlap, or the copy
    /// is not inside its source and its [`Destination`].
    InvalidArgument,
    /// [`AxiCdma::copy_from`] was called on a driver without
    /// [`AxiCdma::assume_reads_mcu_memory`].
    McuMemoryNotReadable,
    /// A transfer is in progress.
    Busy,
    /// The CDMA reports the error of an earlier transfer. It accepts no
    /// transfer until it is reset.
    Halted,
    /// The transfer did not end within the poll limit. It is still open.
    Timeout,
    /// The soft reset did not end within the poll limit.
    ResetTimeout,
    /// The core reported an internal error.
    Internal,
    /// A subordinate answered with an error.
    Subordinate,
    /// No subordinate is at an address of the transfer.
    Decode,
}

/// The AXI CDMA.
pub struct AxiCdma<M: Mmio = MmioBlock> {
    mmio: M,
    /// The CDMA can read the slices passed to [`AxiCdma::copy_from`].
    reads_mcu_memory: bool,
    // !Send + !Sync: exclusive ownership of one physical peripheral
    _not_send_sync: PhantomData<*mut ()>,
}

impl AxiCdma<MmioBlock> {
    /// # Safety
    ///
    /// The CDMA's registers must be at `base` ([`AXI_CDMA_ADDR`] on the FPGA
    /// and on the emulator) and stay mapped for the caller, and no other code
    /// on the MCU may use the CDMA.
    pub const unsafe fn new(base: usize) -> Self {
        // SAFETY: the caller guarantees that the registers are mapped and
        // that nothing else uses them.
        Self::with_mmio(unsafe { MmioBlock::new(base) })
    }
}

impl<M: Mmio> AxiCdma<M> {
    /// Constructs the driver over `mmio`.
    pub const fn with_mmio(mmio: M) -> Self {
        Self {
            mmio,
            reads_mcu_memory: false,
            _not_send_sync: PhantomData,
        }
    }

    /// Lets [`copy_from`](Self::copy_from) start transfers.
    ///
    /// # Safety
    ///
    /// For as long as the driver is used, the CDMA must be able to read the
    /// memory of every slice passed to `copy_from`: the AXI address of the
    /// memory is the MCU's address of it, and it answers the CDMA's reads
    /// without an error, with the AxUSER value that the CDMA's transfers
    /// carry.
    pub const unsafe fn assume_reads_mcu_memory(&mut self) {
        self.reads_mcu_memory = true;
    }

    /// Soft-resets the CDMA, which clears a reported error and disables the
    /// CDMA's interrupts. Call it before the first copy.
    pub fn reset(&mut self) -> Result<(), Error> {
        self.mmio.write(Reg::Control, CONTROL_RESET);
        for _ in 0..RESET_POLLS {
            if self.mmio.read(Reg::Control) & CONTROL_RESET == 0 {
                return Ok(());
            }
        }
        Err(Error::ResetTimeout)
    }

    /// Copies `len` bytes from `src_offset` in `src` to `dst_offset` in `dst`
    /// and waits for the copy to end. Returns [`Error::InvalidArgument`] if
    /// the copy is not inside `src` and `dst`. The rest is as for
    /// [`copy`](Self::copy).
    pub fn copy_between(
        &mut self,
        src: &Source,
        src_offset: usize,
        dst: &Destination,
        dst_offset: usize,
        len: usize,
    ) -> Result<(), Error> {
        let src = addr_in(src.base, src.size, src_offset, len).ok_or(Error::InvalidArgument)?;
        let dst = addr_in(dst.base, dst.size, dst_offset, len).ok_or(Error::InvalidArgument)?;
        // SAFETY: the two ranges of the copy are inside `src` and `dst`,
        // whose makers guaranteed what `copy` requires.
        unsafe { self.copy(src, dst, len) }
    }

    /// Copies the first `len` bytes of `src` to `dst_offset` in `dst` and
    /// waits for the copy to end. Returns [`Error::McuMemoryNotReadable`]
    /// without [`assume_reads_mcu_memory`](Self::assume_reads_mcu_memory),
    /// and [`Error::InvalidArgument`] if the copy is not inside `src` and
    /// `dst`. The rest is as for [`copy`](Self::copy).
    pub fn copy_from(
        &mut self,
        src: &[u32],
        dst: &Destination,
        dst_offset: usize,
        len: usize,
    ) -> Result<(), Error> {
        if !self.reads_mcu_memory {
            return Err(Error::McuMemoryNotReadable);
        }
        if len > size_of_val(src) {
            return Err(Error::InvalidArgument);
        }
        let dst = addr_in(dst.base, dst.size, dst_offset, len).ok_or(Error::InvalidArgument)?;
        let src = u32::try_from(src.as_ptr().addr()).map_err(|_| Error::InvalidArgument)?;
        // SAFETY: the caller of `assume_reads_mcu_memory` guaranteed that the
        // CDMA can read `src`, which is borrowed until the copy ends. The
        // destination range is inside `dst`, whose maker guaranteed what
        // `copy` requires.
        unsafe { self.copy(src, dst, len) }
    }

    /// Copies `len` bytes from AXI address `src` to AXI address `dst` and
    /// waits for the copy to end. Both addresses must be multiples of 4.
    /// `len` can be any number of bytes greater than 0. The two ranges must
    /// not overlap.
    ///
    /// After an error other than [`Error::InvalidArgument`] and
    /// [`Error::Busy`], part of the destination can be written.
    ///
    /// # Safety
    ///
    /// The CDMA does not check the two ranges.
    ///
    /// - Every address of both ranges must be memory that answers the CDMA's
    ///   transfers without an error, with the AxUSER value that the transfers
    ///   carry. A transfer to another address can end in an error or stay
    ///   open (see the module documentation).
    /// - The MCU must not run from memory in the destination range, and no
    ///   reference to memory in it may exist.
    pub unsafe fn copy(&mut self, src: u32, dst: u32, len: usize) -> Result<(), Error> {
        let len = u32::try_from(len).map_err(|_| Error::InvalidArgument)?;
        if len == 0 || src & 3 != 0 || dst & 3 != 0 {
            return Err(Error::InvalidArgument);
        }
        let src_last = src.checked_add(len - 1).ok_or(Error::InvalidArgument)?;
        let dst_last = dst.checked_add(len - 1).ok_or(Error::InvalidArgument)?;
        if src <= dst_last && dst <= src_last {
            return Err(Error::InvalidArgument);
        }

        let mut done = 0;
        while done < len {
            let chunk = (len - done).min(MAX_TRANSFER);
            // `done` is less than `len`, so neither sum passes `src_last` or
            // `dst_last`.
            //
            // SAFETY: the transfer is inside the two ranges of the copy.
            unsafe { self.start(src.wrapping_add(done), dst.wrapping_add(done), chunk)? };
            self.wait(chunk)?;
            done += chunk;
        }
        Ok(())
    }

    /// Starts a transfer of `len` bytes, which is at most [`MAX_TRANSFER`].
    ///
    /// # Safety
    ///
    /// As for [`copy`](Self::copy).
    unsafe fn start(&mut self, src: u32, dst: u32, len: u32) -> Result<(), Error> {
        let status = self.mmio.read(Reg::Status);
        if error_of(status).is_some() {
            return Err(Error::Halted);
        }
        if status & STATUS_IDLE == 0 {
            return Err(Error::Busy);
        }
        self.mmio.write(Reg::SrcAddr, src);
        self.mmio.write(Reg::DstAddr, dst);
        self.mmio.write(Reg::BytesToTransfer, len);
        Ok(())
    }

    /// Polls until the transfer of `len` bytes ends.
    fn wait(&mut self, len: u32) -> Result<(), Error> {
        let polls = TRANSFER_BASE_POLLS.saturating_add(len.saturating_mul(POLLS_PER_BYTE));
        for _ in 0..polls {
            let status = self.mmio.read(Reg::Status);
            if let Some(error) = error_of(status) {
                return Err(error);
            }
            if status & STATUS_IDLE != 0 {
                return Ok(());
            }
        }
        Err(Error::Timeout)
    }
}

/// The error that `status` reports, if any.
fn error_of(status: u32) -> Option<Error> {
    if status & STATUS_ERR_DECODE != 0 {
        Some(Error::Decode)
    } else if status & STATUS_ERR_SUBORDINATE != 0 {
        Some(Error::Subordinate)
    } else if status & STATUS_ERR_INTERNAL != 0 {
        Some(Error::Internal)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;

    use super::*;

    /// Bytes of AXI memory that the model has, from address 0.
    const MEMORY_SIZE: usize = 4 * 1024 * 1024;

    /// Status reads that a transfer of the model takes.
    const TRANSFER_READS: u32 = 3;

    /// `CDMASR`: a transfer ended. Write 1 to clear.
    const STATUS_IOC_IRQ: u32 = 1 << 12;
    /// `CDMASR`: a transfer ended with an error. Write 1 to clear.
    const STATUS_ERR_IRQ: u32 = 1 << 14;

    /// A transfer that was started.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct Transfer {
        src: u32,
        dst: u32,
        len: u32,
    }

    struct State {
        control: u32,
        status: u32,
        src: u32,
        dst: u32,
        memory: Vec<u8>,
        /// The transfer in progress and the status reads until it ends.
        running: Option<(Transfer, u32)>,
        /// Control reads until a soft reset ends. `None` when no reset is in
        /// progress.
        reset_reads: Option<u32>,
        /// Every transfer that was started.
        started: Vec<Transfer>,
        /// The error bit that the next transfer ends with.
        fault: Option<u32>,
        /// Transfers never end.
        stalled: bool,
        /// A soft reset never ends.
        reset_stuck: bool,
    }

    impl State {
        fn finish(&mut self, transfer: Transfer) {
            if let Some(fault) = self.fault.take() {
                self.status |= fault | STATUS_ERR_IRQ | STATUS_IDLE;
                return;
            }
            let (src, dst, len) = (
                transfer.src as usize,
                transfer.dst as usize,
                transfer.len as usize,
            );
            self.memory.copy_within(src..src + len, dst);
            self.status |= STATUS_IOC_IRQ | STATUS_IDLE;
        }
    }

    /// A model of the CDMA in simple mode, in front of [`MEMORY_SIZE`] bytes
    /// of memory.
    struct FakeCdma {
        state: RefCell<State>,
    }

    impl FakeCdma {
        /// The state after a reset of the core.
        fn new() -> Self {
            Self {
                state: RefCell::new(State {
                    control: 0,
                    status: STATUS_IDLE,
                    src: 0,
                    dst: 0,
                    memory: vec![0; MEMORY_SIZE],
                    running: None,
                    reset_reads: None,
                    started: Vec::new(),
                    fault: None,
                    stalled: false,
                    reset_stuck: false,
                }),
            }
        }
    }

    impl Mmio for FakeCdma {
        fn read(&self, reg: Reg) -> u32 {
            let mut state = self.state.borrow_mut();
            match reg {
                Reg::Control => match state.reset_reads {
                    Some(0) if !state.reset_stuck => {
                        state.reset_reads = None;
                        state.control = 0;
                        state.status = STATUS_IDLE;
                        state.running = None;
                        state.control
                    }
                    Some(reads) => {
                        state.reset_reads = Some(reads.saturating_sub(1));
                        state.control | CONTROL_RESET
                    }
                    None => state.control,
                },
                Reg::Status => {
                    match state.running {
                        Some((transfer, 0)) if !state.stalled => {
                            state.running = None;
                            state.finish(transfer);
                        }
                        Some((transfer, reads)) if !state.stalled => {
                            state.running = Some((transfer, reads - 1));
                        }
                        _ => {}
                    }
                    state.status
                }
                Reg::SrcAddr => state.src,
                Reg::DstAddr => state.dst,
                Reg::BytesToTransfer => 0,
            }
        }

        fn write(&mut self, reg: Reg, value: u32) {
            let state = self.state.get_mut();
            match reg {
                Reg::Control => {
                    if value & CONTROL_RESET != 0 {
                        state.reset_reads = Some(2);
                    } else {
                        state.control = value;
                    }
                }
                Reg::Status => state.status &= !(value & (STATUS_IOC_IRQ | STATUS_ERR_IRQ)),
                Reg::SrcAddr => state.src = value,
                Reg::DstAddr => state.dst = value,
                Reg::BytesToTransfer => {
                    let halted = state.status
                        & (STATUS_ERR_INTERNAL | STATUS_ERR_SUBORDINATE | STATUS_ERR_DECODE)
                        != 0;
                    if state.status & STATUS_IDLE == 0 || halted {
                        return;
                    }
                    let transfer = Transfer {
                        src: state.src,
                        dst: state.dst,
                        len: value,
                    };
                    state.started.push(transfer);
                    state.status &= !STATUS_IDLE;
                    state.running = Some((transfer, TRANSFER_READS));
                }
            }
        }
    }

    fn cdma() -> AxiCdma<FakeCdma> {
        AxiCdma::with_mmio(FakeCdma::new())
    }

    fn copy(cdma: &mut AxiCdma<FakeCdma>, src: u32, dst: u32, len: usize) -> Result<(), Error> {
        // SAFETY: the model reads and writes only its own memory.
        unsafe { cdma.copy(src, dst, len) }
    }

    /// The 0x100 bytes at 0x1000 of the model's memory.
    fn source() -> Source {
        // SAFETY: as in `copy`.
        unsafe { Source::new(0x1000, 0x100) }
    }

    /// The 0x200 bytes at 0x8000 of the model's memory.
    fn destination() -> Destination {
        // SAFETY: as in `copy`.
        unsafe { Destination::new(0x8000, 0x200) }
    }

    fn fill(cdma: &mut AxiCdma<FakeCdma>, addr: usize, len: usize) {
        for (i, byte) in cdma.mmio.state.get_mut().memory[addr..addr + len]
            .iter_mut()
            .enumerate()
        {
            *byte = (i * 7 + 1) as u8;
        }
    }

    fn memory(cdma: &AxiCdma<FakeCdma>, addr: usize, len: usize) -> Vec<u8> {
        cdma.mmio.state.borrow().memory[addr..addr + len].to_vec()
    }

    fn started(cdma: &AxiCdma<FakeCdma>) -> Vec<Transfer> {
        cdma.mmio.state.borrow().started.clone()
    }

    #[test]
    fn register_offsets_match_the_hardware_map() {
        assert_eq!(Reg::Control.offset(), 0x00);
        assert_eq!(Reg::Status.offset(), 0x04);
        assert_eq!(Reg::SrcAddr.offset(), 0x18);
        assert_eq!(Reg::DstAddr.offset(), 0x20);
        assert_eq!(Reg::BytesToTransfer.offset(), 0x28);
        assert_eq!(AXI_CDMA_ADDR, 0xa408_1000);
    }

    #[test]
    fn copy_moves_the_bytes() {
        let mut cdma = cdma();
        fill(&mut cdma, 0x1000, 0x234);
        assert_eq!(copy(&mut cdma, 0x1000, 0x8000, 0x234), Ok(()));
        assert_eq!(memory(&cdma, 0x8000, 0x234), memory(&cdma, 0x1000, 0x234));
        assert_eq!(
            started(&cdma),
            [Transfer {
                src: 0x1000,
                dst: 0x8000,
                len: 0x234
            }]
        );
    }

    #[test]
    fn copy_between_moves_the_bytes() {
        let mut cdma = cdma();
        fill(&mut cdma, 0x1000, 0x100);
        let (src, dst) = (source(), destination());
        assert_eq!(cdma.copy_between(&src, 0x10, &dst, 0x20, 0x44), Ok(()));
        assert_eq!(memory(&cdma, 0x8020, 0x44), memory(&cdma, 0x1010, 0x44));
        // A copy that ends at the end of both ranges.
        assert_eq!(cdma.copy_between(&src, 0, &dst, 0x100, 0x100), Ok(()));
        assert_eq!(memory(&cdma, 0x8100, 0x100), memory(&cdma, 0x1000, 0x100));
        assert_eq!(
            started(&cdma),
            [
                Transfer {
                    src: 0x1010,
                    dst: 0x8020,
                    len: 0x44
                },
                Transfer {
                    src: 0x1000,
                    dst: 0x8100,
                    len: 0x100
                },
            ]
        );
    }

    #[test]
    fn copy_between_rejects_a_copy_outside_the_ranges() {
        let mut cdma = cdma();
        let (src, dst) = (source(), destination());
        for (src_offset, dst_offset, len) in [
            // Past the end of the source.
            (0, 0, 0x104),
            (0xfc, 0, 8),
            (0x100, 0, 4),
            // Past the end of the destination.
            (0, 0x1fc, 8),
            (0, 0x200, 4),
            // Sums that do not fit.
            (usize::MAX - 3, 0, 8),
            (0, usize::MAX - 3, 8),
        ] {
            assert_eq!(
                cdma.copy_between(&src, src_offset, &dst, dst_offset, len),
                Err(Error::InvalidArgument),
                "{src_offset:#x} {dst_offset:#x} {len:#x}"
            );
        }
        // A range that ends past the last address.
        // SAFETY: as in `copy`.
        let high = unsafe { Source::new(0xffff_fff0, 0x20) };
        assert_eq!(
            cdma.copy_between(&high, 0x10, &dst, 0, 4),
            Err(Error::InvalidArgument)
        );
        assert_eq!(started(&cdma), []);
    }

    #[test]
    fn copy_from_needs_the_assumption() {
        let mut cdma = cdma();
        let words = [0u32; 4];
        assert_eq!(
            cdma.copy_from(&words, &destination(), 0, 16),
            Err(Error::McuMemoryNotReadable)
        );
        assert_eq!(started(&cdma), []);
    }

    #[test]
    fn copy_from_rejects_a_copy_outside_the_ranges() {
        let mut cdma = cdma();
        // SAFETY: the test starts no transfer from a slice.
        unsafe { cdma.assume_reads_mcu_memory() };
        let words = [0u32; 4];
        let dst = destination();
        // Longer than the slice.
        assert_eq!(
            cdma.copy_from(&words, &dst, 0, 17),
            Err(Error::InvalidArgument)
        );
        // Past the end of the destination.
        assert_eq!(
            cdma.copy_from(&words, &dst, 0x1f4, 16),
            Err(Error::InvalidArgument)
        );
        assert_eq!(started(&cdma), []);
    }

    #[test]
    fn offset_of_checks_the_range() {
        let dst = destination();
        assert_eq!(dst.offset_of(AxiAddr::new(0x8000)), Some(0));
        assert_eq!(dst.offset_of(AxiAddr::new(0x81ff)), Some(0x1ff));
        assert_eq!(dst.offset_of(AxiAddr::new(0x7fff)), None);
        assert_eq!(dst.offset_of(AxiAddr::new(0x8200)), None);
        assert_eq!(dst.offset_of(AxiAddr::new(0x1_0000_8000)), None);
    }

    #[test]
    fn copy_moves_a_length_that_is_not_a_multiple_of_4() {
        let mut cdma = cdma();
        fill(&mut cdma, 0x1000, 8);
        assert_eq!(copy(&mut cdma, 0x1000, 0x2000, 5), Ok(()));
        assert_eq!(memory(&cdma, 0x2000, 5), memory(&cdma, 0x1000, 5));
        assert_eq!(memory(&cdma, 0x2005, 3), [0; 3]);
    }

    #[test]
    fn copy_splits_a_long_copy() {
        let mut cdma = cdma();
        let max = MAX_TRANSFER as usize;
        let len = max + 0x100;
        fill(&mut cdma, 0, len);
        assert_eq!(copy(&mut cdma, 0, 0x20_0000, len), Ok(()));
        assert_eq!(memory(&cdma, 0x20_0000, len), memory(&cdma, 0, len));
        assert_eq!(
            started(&cdma),
            [
                Transfer {
                    src: 0,
                    dst: 0x20_0000,
                    len: MAX_TRANSFER
                },
                Transfer {
                    src: MAX_TRANSFER,
                    dst: 0x20_0000 + MAX_TRANSFER,
                    len: 0x100
                },
            ]
        );
    }

    #[test]
    fn copy_rejects_bad_arguments() {
        let mut cdma = cdma();
        for (src, dst, len) in [
            (0x1000, 0x2000, 0),
            (0x1001, 0x2000, 4),
            (0x1000, 0x2002, 4),
            // A range that ends past the last address.
            (0xffff_fff0, 0x2000, 0x11),
            (0x1000, 0xffff_fff0, 0x11),
            // Overlapping ranges.
            (0x1000, 0x1000, 4),
            (0x1000, 0x1004, 8),
            (0x1004, 0x1000, 8),
        ] {
            assert_eq!(
                copy(&mut cdma, src, dst, len),
                Err(Error::InvalidArgument),
                "{src:#x} {dst:#x} {len:#x}"
            );
        }
        assert_eq!(started(&cdma), []);
    }

    #[test]
    fn copy_accepts_ranges_that_touch() {
        let mut cdma = cdma();
        fill(&mut cdma, 0x1000, 8);
        assert_eq!(copy(&mut cdma, 0x1000, 0x1008, 8), Ok(()));
        assert_eq!(memory(&cdma, 0x1008, 8), memory(&cdma, 0x1000, 8));
        // A range that ends at the last address is valid.
        assert_eq!(started(&cdma).len(), 1);
        cdma.mmio.state.get_mut().stalled = true;
        assert_eq!(
            copy(&mut cdma, 0xffff_fff0, 0x2000, 0x10),
            Err(Error::Timeout)
        );
        assert_eq!(started(&cdma).len(), 2);
    }

    #[test]
    fn copy_does_not_start_while_a_transfer_is_in_progress() {
        let mut cdma = cdma();
        cdma.mmio.state.get_mut().stalled = true;
        assert_eq!(copy(&mut cdma, 0x1000, 0x2000, 4), Err(Error::Timeout));
        assert_eq!(copy(&mut cdma, 0x3000, 0x4000, 4), Err(Error::Busy));
        assert_eq!(started(&cdma).len(), 1);
    }

    #[test]
    fn copy_reports_the_error_of_the_transfer() {
        for (bit, error) in [
            (STATUS_ERR_INTERNAL, Error::Internal),
            (STATUS_ERR_SUBORDINATE, Error::Subordinate),
            (STATUS_ERR_DECODE, Error::Decode),
        ] {
            let mut cdma = cdma();
            cdma.mmio.state.get_mut().fault = Some(bit);
            assert_eq!(copy(&mut cdma, 0x1000, 0x2000, 4), Err(error));
        }
    }

    #[test]
    fn copy_stops_at_the_first_failed_transfer() {
        let mut cdma = cdma();
        cdma.mmio.state.get_mut().fault = Some(STATUS_ERR_SUBORDINATE);
        let len = 2 * MAX_TRANSFER as usize;
        assert_eq!(copy(&mut cdma, 0, 0x20_0000, len), Err(Error::Subordinate));
        assert_eq!(started(&cdma).len(), 1);
    }

    #[test]
    fn an_error_halts_the_cdma_until_a_reset() {
        let mut cdma = cdma();
        fill(&mut cdma, 0x1000, 4);
        cdma.mmio.state.get_mut().fault = Some(STATUS_ERR_DECODE);
        assert_eq!(copy(&mut cdma, 0x1000, 0x2000, 4), Err(Error::Decode));
        assert_eq!(copy(&mut cdma, 0x1000, 0x2000, 4), Err(Error::Halted));
        assert_eq!(started(&cdma).len(), 1);

        assert_eq!(cdma.reset(), Ok(()));
        assert_eq!(copy(&mut cdma, 0x1000, 0x2000, 4), Ok(()));
        assert_eq!(memory(&cdma, 0x2000, 4), memory(&cdma, 0x1000, 4));
    }

    #[test]
    fn reset_reports_a_reset_that_does_not_end() {
        let mut cdma = cdma();
        cdma.mmio.state.get_mut().reset_stuck = true;
        assert_eq!(cdma.reset(), Err(Error::ResetTimeout));
    }
}
