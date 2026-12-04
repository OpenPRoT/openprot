// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Driver for the direct access interface (DAI) of the Caliptra-SS OTP fuse
//! controller (`otp_ctrl`).
//!
//! The OTP memory is an array of bytes, divided into the partitions of
//! [`fuses::OTP_PARTITIONS`]. An offset in this driver is a byte offset into
//! that array, as in the generated `fuses` constants. The driver reads and
//! writes 32-bit words. A word holds the byte at the lowest offset in its
//! least significant bits.
//!
//! The DAI runs one command at a time: read, write or digest. Software
//! writes the address and the data, writes the command, and waits for the
//! `DAI_IDLE` bit of the status register. The driver polls for it.
//!
//! The DAI accesses 4 bytes at a time, or 8 bytes in these places (`p_size_sel`
//! in `otp_ctrl_dai.sv`):
//!
//! - a secret partition,
//! - the digest of a partition,
//! - the zeroization marker of a zeroizable partition.
//!
//! The controller ignores the address bits below the access size, so reading
//! the second word of an 8-byte place returns both of its words.
//! [`Otp::read`] returns the word that the offset names. [`Otp::write`]
//! writes an 8-byte place only as a whole.
//!
//! A command can end with an error and leave the DAI usable: an access that
//! the controller does not allow, or a write of 0 to a bit that is 1. The
//! driver returns [`Error::Dai`], and the next command clears the error. Any
//! other error puts the DAI in a state that it leaves only on reset, in which
//! `DAI_IDLE` stays 0. The driver then returns [`Error::Timeout`].
//!
//! The controller completes a read or a digest in which the OTP macro
//! corrected an ECC error, and reports [`ErrorCode::MacroEccCorrectable`].
//! The driver returns the result of the command. [`Status::dai_error`] is set
//! until the next command.
//!
//! After software clears `DIRECT_ACCESS_REGWEN`, the controller ignores writes
//! to the DAI registers until reset. Before each command the driver writes two
//! different addresses to the address register and reads each one back. It
//! returns [`Error::Locked`] when a value read differs from the value written.
//!
//! The caliptra-mcu-sw ROM sets up the controller's background checks and
//! locks their configuration before it starts the runtime image (`Otp::init`
//! in `romtime/src/otp.rs`). The driver does not use the check registers, the
//! read lock and volatile lock registers, or the DAI's zeroize command.
//!
//! The emulator's model differs from the controller:
//!
//! - It reports the error code of the DAI in the error code register of
//!   partition 0, so [`Error::Dai`] holds [`ErrorCode::None`].
//! - It clears the error of the DAI soon after the command ends, without a
//!   new command.
//! - It does not lock partitions. An access that the controller rejects with
//!   [`ErrorCode::Access`] succeeds.

#![cfg_attr(not(test), no_std)]

use core::marker::PhantomData;
use core::mem::offset_of;
use core::ptr::{with_exposed_provenance, with_exposed_provenance_mut};

use caliptra_ss_registers::{fuses, otp_ctrl};
use otp_ctrl::bits::{DirectAccessCmd, ErrCodeRegT, OtpStatus};
use tock_registers::LocalRegisterCopy;

/// Status reads that one DAI command may take.
const IDLE_POLLS: u32 = 1_000_000;

/// The address bit that differs between the two addresses the driver writes
/// to find a locked DAI.
const ADDRESS_PROBE_BIT: u32 = 1 << 2;

/// The error bits of the status register: all bits below `DAI_IDLE`.
const STATUS_ERRORS: u32 = (1 << OtpStatus::DaiIdle.shift) - 1;

/// The `otp_ctrl` registers this driver uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reg {
    /// `STATUS`.
    Status,
    /// `ERR_CODE` of the DAI. The error codes of the partitions come first.
    DaiErrCode,
    /// `DIRECT_ACCESS_CMD`. A write starts a command.
    DirectAccessCmd,
    /// `DIRECT_ACCESS_ADDRESS`.
    DirectAccessAddress,
    /// `DIRECT_ACCESS_WDATA_0`: the data of a write, or its low word.
    DirectAccessWdata0,
    /// `DIRECT_ACCESS_WDATA_1`: the high word of an 8-byte write.
    DirectAccessWdata1,
    /// `DIRECT_ACCESS_RDATA_0`: the data of a read, or its low word.
    DirectAccessRdata0,
    /// `DIRECT_ACCESS_RDATA_1`: the high word of an 8-byte read.
    DirectAccessRdata1,
}

impl Reg {
    /// Byte offset of the register from the base of the controller's
    /// registers.
    pub const fn offset(self) -> usize {
        use otp_ctrl::regs::OtpCtrl;
        match self {
            Reg::Status => offset_of!(OtpCtrl, otp_status),
            Reg::DaiErrCode => offset_of!(OtpCtrl, err_code_rf_err_code_24),
            Reg::DirectAccessCmd => offset_of!(OtpCtrl, direct_access_cmd),
            Reg::DirectAccessAddress => offset_of!(OtpCtrl, direct_access_address),
            Reg::DirectAccessWdata0 => offset_of!(OtpCtrl, dai_wdata_rf_direct_access_wdata_0),
            Reg::DirectAccessWdata1 => offset_of!(OtpCtrl, dai_wdata_rf_direct_access_wdata_1),
            Reg::DirectAccessRdata0 => offset_of!(OtpCtrl, dai_rdata_rf_direct_access_rdata_0),
            Reg::DirectAccessRdata1 => offset_of!(OtpCtrl, dai_rdata_rf_direct_access_rdata_1),
        }
    }
}

/// Access to the `otp_ctrl` registers. The driver is generic over this trait
/// so that host tests can use a model in place of the hardware.
pub trait Mmio {
    fn read(&self, reg: Reg) -> u32;
    fn write(&mut self, reg: Reg, value: u32);
}

/// The controller's memory-mapped registers.
pub struct MmioBlock {
    base: usize,
}

impl MmioBlock {
    /// # Safety
    ///
    /// `base` must be the address of the `otp_ctrl` register block. The block
    /// must be mapped for the caller, and no other code may access the
    /// registers in [`Reg`].
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }
}

impl Mmio for MmioBlock {
    fn read(&self, reg: Reg) -> u32 {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: every `Reg` is the offset of a register inside the block that
        // the caller of `new` guaranteed is mapped.
        unsafe { with_exposed_provenance::<u32>(addr).read_volatile() }
    }

    fn write(&mut self, reg: Reg, value: u32) {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: as for `read`.
        unsafe { with_exposed_provenance_mut::<u32>(addr).write_volatile(value) }
    }
}

/// The error code that the controller reports for the DAI (`otp_err_e` in
/// `otp_ctrl_pkg.sv`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrorCode {
    /// No error.
    None,
    /// The OTP macro failed.
    Macro,
    /// The OTP macro corrected an ECC error, and the command is complete.
    /// The driver does not return this code in [`Error::Dai`].
    MacroEccCorrectable,
    /// An ECC error that the OTP macro could not correct.
    MacroEccUncorrectable,
    /// The write had a 0 for a bit that is 1.
    MacroWriteBlank,
    /// The controller does not allow the access: the partition is locked, the
    /// address is in no partition, or the command does not apply to the
    /// partition.
    Access,
    /// A background check failed.
    CheckFail,
    /// The DAI is in its terminal error state.
    FsmState,
}

impl ErrorCode {
    const fn from_bits(bits: u32) -> Self {
        match bits & 7 {
            0 => ErrorCode::None,
            1 => ErrorCode::Macro,
            2 => ErrorCode::MacroEccCorrectable,
            3 => ErrorCode::MacroEccUncorrectable,
            4 => ErrorCode::MacroWriteBlank,
            5 => ErrorCode::Access,
            6 => ErrorCode::CheckFail,
            _ => ErrorCode::FsmState,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The offset is not a multiple of 4, or the access is not inside one
    /// partition.
    Address,
    /// A write covers part of an 8-byte place.
    Granule,
    /// The controller did not take an address. `DIRECT_ACCESS_REGWEN` is
    /// clear, and the DAI takes no commands until reset.
    Locked,
    /// The DAI did not become idle.
    Timeout,
    /// The command ended with the DAI error bit of the status register set
    /// and a code other than [`ErrorCode::MacroEccCorrectable`].
    Dai(ErrorCode),
}

/// A copy of the status register.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status(u32);

impl Status {
    /// The register value.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// The error bits: one for each partition, then the DAI, the life cycle
    /// interface, the check timeout, the two FSM errors and the bus integrity
    /// error. 0 if the controller reports no error.
    pub const fn errors(self) -> u32 {
        self.0 & STATUS_ERRORS
    }

    /// Whether the DAI is ready for a command.
    pub fn dai_idle(self) -> bool {
        self.reg().is_set(OtpStatus::DaiIdle)
    }

    /// Whether the last DAI command ended with an error, or completed after
    /// the OTP macro corrected an ECC error.
    pub fn dai_error(self) -> bool {
        self.reg().is_set(OtpStatus::DaiError)
    }

    /// Whether a background check is waiting to run.
    pub fn check_pending(self) -> bool {
        self.reg().is_set(OtpStatus::CheckPending)
    }

    fn reg(self) -> LocalRegisterCopy<u32, OtpStatus::Register> {
        LocalRegisterCopy::new(self.0)
    }
}

/// The size of a DAI access.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Granule {
    /// 4 bytes.
    Word,
    /// 8 bytes.
    Dword,
}

/// The partition that holds the byte at `offset`.
fn partition_at(offset: usize) -> Option<&'static fuses::OtpPartitionInfo> {
    fuses::OTP_PARTITIONS.iter().find(|p| {
        offset
            .checked_sub(p.byte_offset)
            .is_some_and(|byte| byte < p.byte_size)
    })
}

/// The size of the DAI access to the word at `offset`, or `None` if `offset`
/// is in no partition.
fn granule(offset: usize) -> Option<Granule> {
    let partition = partition_at(offset)?;
    let dword = offset & !7;
    let end = partition.byte_offset.wrapping_add(partition.byte_size);
    if partition.secret
        || partition.digest_offset == Some(dword)
        || (partition.zeroizable && dword.wrapping_add(8) == end)
    {
        Some(Granule::Dword)
    } else {
        Some(Granule::Word)
    }
}

/// The OTP fuse controller.
pub struct Otp<M: Mmio = MmioBlock> {
    mmio: M,
    // !Send + !Sync: exclusive ownership of one physical peripheral
    _not_send_sync: PhantomData<*mut ()>,
}

impl Otp<MmioBlock> {
    /// `base` is the address of the controller's registers (`otp_offset` in
    /// the caliptra-mcu-sw memory map).
    ///
    /// # Safety
    ///
    /// The `otp_ctrl` register block must be at `base` and stay mapped for
    /// the caller, and no other code may use the DAI.
    pub const unsafe fn new(base: usize) -> Self {
        // SAFETY: the caller guarantees that the block is mapped and that
        // nothing else uses the DAI registers.
        Self::with_mmio(unsafe { MmioBlock::new(base) })
    }
}

impl<M: Mmio> Otp<M> {
    /// Constructs the driver over `mmio`.
    pub const fn with_mmio(mmio: M) -> Self {
        Self {
            mmio,
            _not_send_sync: PhantomData,
        }
    }

    /// Reads the status register.
    pub fn status(&self) -> Status {
        Status(self.mmio.read(Reg::Status))
    }

    /// Reads the word at `offset`.
    pub fn read_word(&mut self, offset: usize) -> Result<u32, Error> {
        let mut word = [0];
        self.read(offset, &mut word)?;
        let [word] = word;
        Ok(word)
    }

    /// Reads `words.len()` words, starting at `offset`. The words have to be
    /// in one partition.
    ///
    /// A secret partition reads as the values that were written to it. Its
    /// digest and its zeroization marker stay readable when the partition is
    /// read-locked.
    pub fn read(&mut self, offset: usize, words: &mut [u32]) -> Result<(), Error> {
        check_range(offset, words.len(), false)?;
        let mut at = offset;
        // The second word of an 8-byte place, read with its first word.
        let mut second = None;
        for word in words {
            *word = match second.take() {
                Some(second) => second,
                None => match granule(at).ok_or(Error::Address)? {
                    Granule::Word => self.command(DirectAccessCmd::Rd::SET, at, None)?.0,
                    Granule::Dword => {
                        let (low, high) = self.command(DirectAccessCmd::Rd::SET, at & !7, None)?;
                        if at & 4 != 0 {
                            high
                        } else {
                            second = Some(high);
                            low
                        }
                    }
                },
            };
            at = at.wrapping_add(4);
        }
        Ok(())
    }

    /// Writes `words`, starting at `offset`. The words have to be in one
    /// partition. The controller sets the bits that are 1 in `words`.
    ///
    /// The range has to hold each 8-byte place it touches as a whole, or the
    /// driver returns [`Error::Granule`] and writes nothing. When the
    /// controller ends a write with an error, the words before it are
    /// written.
    ///
    /// The controller scrambles what it stores in a secret partition. It does
    /// not write the digest of a partition that has a hardware digest; see
    /// [`write_hw_digest`](Self::write_hw_digest). A partition that has a
    /// software digest takes a write of its digest. From the next reset, a
    /// nonzero digest locks a partition that is configured to lock on its
    /// digest (`write_lock` and `read_lock` of `PartInfo` in
    /// `otp_ctrl_part_pkg.sv`).
    pub fn write(&mut self, offset: usize, words: &[u32]) -> Result<(), Error> {
        check_range(offset, words.len(), true)?;
        let mut at = offset;
        let mut rest = words;
        while let Some((&first, tail)) = rest.split_first() {
            rest = tail;
            match granule(at).ok_or(Error::Address)? {
                Granule::Word => {
                    self.command(DirectAccessCmd::Wr::SET, at, Some((first, None)))?;
                }
                Granule::Dword => {
                    let (&second, tail) = rest.split_first().ok_or(Error::Granule)?;
                    rest = tail;
                    self.command(DirectAccessCmd::Wr::SET, at, Some((first, Some(second))))?;
                    at = at.wrapping_add(4);
                }
            }
            at = at.wrapping_add(4);
        }
        Ok(())
    }

    /// Has the controller compute the digest of the partition at
    /// `partition_offset` and write it. From the next reset, the digest
    /// locks the partition as [`write`](Self::write) describes.
    ///
    /// The partition must have a hardware digest (`hw_digest` in
    /// [`fuses::OtpPartitionInfo`]), or the driver returns
    /// [`Error::Address`].
    pub fn write_hw_digest(&mut self, partition_offset: usize) -> Result<(), Error> {
        if !fuses::OTP_PARTITIONS
            .iter()
            .any(|p| p.byte_offset == partition_offset && p.hw_digest)
        {
            return Err(Error::Address);
        }
        self.command(DirectAccessCmd::Digest::SET, partition_offset, None)?;
        Ok(())
    }

    /// Runs one DAI command and returns the two read data registers.
    ///
    /// `wdata` is the low word of the data to write and, for an 8-byte
    /// access, the high word.
    fn command(
        &mut self,
        cmd: impl Into<u32>,
        address: usize,
        wdata: Option<(u32, Option<u32>)>,
    ) -> Result<(u32, u32), Error> {
        self.wait_idle()?;
        // The partitions end below 4 GiB, so the cast keeps the address.
        let address = address as u32;
        // A locked DAI keeps the value of its address register, so it reads
        // back at most one of two different addresses.
        for value in [address ^ ADDRESS_PROBE_BIT, address] {
            self.mmio.write(Reg::DirectAccessAddress, value);
            if self.mmio.read(Reg::DirectAccessAddress) != value {
                return Err(Error::Locked);
            }
        }
        if let Some((low, high)) = wdata {
            self.mmio.write(Reg::DirectAccessWdata0, low);
            if let Some(high) = high {
                self.mmio.write(Reg::DirectAccessWdata1, high);
            }
        }
        self.mmio.write(Reg::DirectAccessCmd, cmd.into());
        if self.wait_idle()?.dai_error() {
            let code = LocalRegisterCopy::<u32, ErrCodeRegT::Register>::new(
                self.mmio.read(Reg::DaiErrCode),
            )
            .read(ErrCodeRegT::ErrCode);
            let code = ErrorCode::from_bits(code);
            if code != ErrorCode::MacroEccCorrectable {
                return Err(Error::Dai(code));
            }
        }
        Ok((
            self.mmio.read(Reg::DirectAccessRdata0),
            self.mmio.read(Reg::DirectAccessRdata1),
        ))
    }

    /// Polls until the DAI is idle and returns the status.
    fn wait_idle(&self) -> Result<Status, Error> {
        for _ in 0..IDLE_POLLS {
            let status = self.status();
            if status.dai_idle() {
                return Ok(status);
            }
            core::hint::spin_loop();
        }
        Err(Error::Timeout)
    }
}

/// Checks that the `count` words at `offset` are in one partition. With
/// `whole_granules`, also checks that the range does not hold part of an
/// 8-byte place.
fn check_range(offset: usize, count: usize, whole_granules: bool) -> Result<(), Error> {
    if offset & 3 != 0 {
        return Err(Error::Address);
    }
    let Some(last) = count.checked_sub(1) else {
        return Ok(());
    };
    let last = last
        .checked_mul(4)
        .and_then(|bytes| offset.checked_add(bytes))
        .ok_or(Error::Address)?;
    let partition = partition_at(offset).ok_or(Error::Address)?;
    if !partition_at(last).is_some_and(|p| p.byte_offset == partition.byte_offset) {
        return Err(Error::Address);
    }
    if whole_granules {
        // Inside one partition, a range holds part of an 8-byte place only at
        // its first or its last word.
        let cut_at_start = offset & 4 != 0 && granule(offset) == Some(Granule::Dword);
        let cut_at_end = last & 4 == 0 && granule(last) == Some(Granule::Dword);
        if cut_at_start || cut_at_end {
            return Err(Error::Granule);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use super::*;

    const CMD_READ: u32 = 1;
    const CMD_WRITE: u32 = 2;
    const CMD_DIGEST: u32 = 4;

    const CODE_ECC_CORRECTABLE: u32 = 2;
    const CODE_WRITE_BLANK: u32 = 4;
    const CODE_ACCESS: u32 = 5;
    const CODE_FSM_STATE: u32 = 7;

    /// Status reads for which the model is busy after a command.
    const BUSY_READS: u32 = 3;

    fn partition_index(offset: usize) -> Option<usize> {
        fuses::OTP_PARTITIONS
            .iter()
            .position(|p| (p.byte_offset..p.byte_offset + p.byte_size).contains(&offset))
    }

    /// The offsets of the digest and of the zeroization marker of a
    /// partition (`digest_addr_lut` and `zeroize_addr_lut` in
    /// `otp_ctrl_dai.sv`).
    fn digest_and_marker(p: &fuses::OtpPartitionInfo) -> (Option<usize>, Option<usize>) {
        let end = p.byte_offset + p.byte_size;
        let marker = p.zeroizable.then(|| end - 8);
        let digest =
            (p.hw_digest || p.sw_digest).then(|| end - 8 - if p.zeroizable { 8 } else { 0 });
        (digest, marker)
    }

    /// The offset and the size of the access that the DAI makes for a read
    /// or a write at `address` (`p_size_sel` in `otp_ctrl_dai.sv`).
    fn access(address: usize) -> Option<(usize, usize)> {
        let p = &fuses::OTP_PARTITIONS[partition_index(address)?];
        let (digest, marker) = digest_and_marker(p);
        let dword = address & !7;
        if p.secret || digest == Some(dword) || marker == Some(dword) {
            Some((dword, 8))
        } else {
            Some((address & !3, 4))
        }
    }

    /// The DAI of `otp_ctrl_dai.sv` and its registers, in front of a memory
    /// that holds a secret partition as software wrote it.
    struct FakeOtp {
        mem: Vec<u8>,
        address: u32,
        wdata: [u32; 2],
        rdata: [u32; 2],
        /// The error code of the DAI.
        code: u32,
        /// Status reads until the DAI is idle.
        busy: Cell<u32>,
        /// The DAI is in its terminal error state.
        terminal: bool,
        /// `DIRECT_ACCESS_REGWEN`.
        regwen: bool,
        /// Offsets of the accesses in which the macro corrects an ECC error.
        ecc_corrected: Vec<usize>,
        /// Indexes of the partitions that are locked.
        read_locked: Vec<usize>,
        write_locked: Vec<usize>,
        /// The command and the address of each command that ran.
        commands: Vec<(u32, u32)>,
    }

    impl FakeOtp {
        fn new() -> Self {
            let size = fuses::OTP_PARTITIONS
                .iter()
                .map(|p| p.byte_offset + p.byte_size)
                .max()
                .unwrap();
            Self {
                mem: vec![0; size],
                address: 0,
                wdata: [0; 2],
                rdata: [0; 2],
                code: 0,
                busy: Cell::new(0),
                terminal: false,
                regwen: true,
                ecc_corrected: Vec::new(),
                read_locked: Vec::new(),
                write_locked: Vec::new(),
                commands: Vec::new(),
            }
        }

        fn word(&self, offset: usize) -> u32 {
            u32::from_le_bytes(self.mem[offset..offset + 4].try_into().unwrap())
        }

        fn set_word(&mut self, offset: usize, value: u32) {
            self.mem[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }

        /// Whether software can write the DAI registers.
        fn writable(&self) -> bool {
            self.regwen && !self.terminal && self.busy.get() == 0
        }

        fn run(&mut self, cmd: u32) {
            self.commands.push((cmd, self.address));
            self.busy.set(BUSY_READS);
            self.code = 0;
            let address = self.address as usize;
            let Some(index) = partition_index(address) else {
                self.code = CODE_ACCESS;
                return;
            };
            let p = &fuses::OTP_PARTITIONS[index];
            let (digest, marker) = digest_and_marker(p);
            let (base, size) = access(address).unwrap();
            match cmd {
                CMD_READ => {
                    self.rdata = [0; 2];
                    let stays_readable =
                        (p.hw_digest && digest == Some(base)) || marker == Some(base);
                    if self.read_locked.contains(&index) && !stays_readable {
                        self.code = CODE_ACCESS;
                        return;
                    }
                    self.rdata[0] = self.word(base);
                    if size == 8 {
                        self.rdata[1] = self.word(base + 4);
                    }
                    if self.ecc_corrected.contains(&base) {
                        self.code = CODE_ECC_CORRECTABLE;
                    }
                }
                CMD_WRITE => {
                    // The DAI writes a partition that has a hardware digest
                    // only below the digest.
                    let above_data = p.hw_digest && digest.is_some_and(|digest| base >= digest);
                    if self.write_locked.contains(&index) || p.name == "life_cycle" || above_data {
                        self.code = CODE_ACCESS;
                        return;
                    }
                    let words = size / 4;
                    let blank = (0..words).all(|i| {
                        let stored = self.word(base + 4 * i);
                        stored & self.wdata[i] == stored
                    });
                    if !blank {
                        self.code = CODE_WRITE_BLANK;
                        return;
                    }
                    for i in 0..words {
                        self.set_word(base + 4 * i, self.wdata[i]);
                    }
                }
                CMD_DIGEST => {
                    let locked =
                        self.read_locked.contains(&index) || self.write_locked.contains(&index);
                    if !p.hw_digest || locked {
                        self.code = CODE_ACCESS;
                        return;
                    }
                    let digest = digest.unwrap();
                    self.set_word(digest, 0x0123_4567);
                    self.set_word(digest + 4, 0x89ab_cdef);
                    // The digest reads the partition below its digest.
                    if self
                        .ecc_corrected
                        .iter()
                        .any(|at| (p.byte_offset..digest).contains(at))
                    {
                        self.code = CODE_ECC_CORRECTABLE;
                    }
                }
                _ => panic!("command {cmd:#x}"),
            }
        }
    }

    impl Mmio for FakeOtp {
        fn read(&self, reg: Reg) -> u32 {
            match reg {
                Reg::Status => {
                    let error = if self.code != 0 {
                        OtpStatus::DaiError::SET.into()
                    } else {
                        0
                    };
                    let busy = self.busy.get();
                    if self.terminal {
                        error
                    } else if busy > 0 {
                        self.busy.set(busy - 1);
                        0
                    } else {
                        error | u32::from(OtpStatus::DaiIdle::SET)
                    }
                }
                Reg::DaiErrCode => self.code,
                Reg::DirectAccessAddress => self.address,
                Reg::DirectAccessWdata0 => self.wdata[0],
                Reg::DirectAccessWdata1 => self.wdata[1],
                Reg::DirectAccessRdata0 => self.rdata[0],
                Reg::DirectAccessRdata1 => self.rdata[1],
                Reg::DirectAccessCmd => 0,
            }
        }

        fn write(&mut self, reg: Reg, value: u32) {
            if !self.writable() {
                return;
            }
            match reg {
                Reg::DirectAccessAddress => self.address = value,
                Reg::DirectAccessWdata0 => self.wdata[0] = value,
                Reg::DirectAccessWdata1 => self.wdata[1] = value,
                Reg::DirectAccessCmd => self.run(value),
                Reg::Status
                | Reg::DaiErrCode
                | Reg::DirectAccessRdata0
                | Reg::DirectAccessRdata1 => {
                    panic!("write to read-only register {reg:?}")
                }
            }
        }
    }

    fn otp() -> Otp<FakeOtp> {
        Otp::with_mmio(FakeOtp::new())
    }

    const SVN: usize = fuses::SVN_PARTITION_BYTE_OFFSET;
    const VENDOR_TEST_DIGEST: usize =
        fuses::VENDOR_TEST_PARTITION_BYTE_OFFSET + fuses::VENDOR_TEST_PARTITION_BYTE_SIZE - 8;
    const SECRET_MANUF: usize = fuses::SECRET_MANUF_PARTITION_BYTE_OFFSET;
    const SECRET_MANUF_INDEX: usize = 1;

    #[test]
    fn the_register_layout_follows_the_partitions() {
        // The status bits and the error codes of the partitions come before
        // those of the DAI.
        let partitions = fuses::OTP_PARTITIONS.len();
        assert_eq!(OtpStatus::DaiError.shift, partitions);
        assert_eq!(
            Reg::DaiErrCode.offset(),
            offset_of!(otp_ctrl::regs::OtpCtrl, err_code_rf_err_code_0) + 4 * partitions
        );
        assert_eq!(
            fuses::OTP_PARTITIONS[SECRET_MANUF_INDEX].byte_offset,
            SECRET_MANUF
        );
    }

    #[test]
    fn the_access_size_is_that_of_the_rtl() {
        let end = fuses::OTP_PARTITIONS
            .iter()
            .map(|p| p.byte_offset + p.byte_size)
            .max()
            .unwrap();
        for offset in (0..end + 16).step_by(4) {
            let expected = access(offset).map(|(_, size)| match size {
                8 => Granule::Dword,
                _ => Granule::Word,
            });
            assert_eq!(granule(offset), expected, "offset {offset:#x}");
        }
        for p in fuses::OTP_PARTITIONS {
            // An 8-byte place is at a multiple of 8 and inside its partition.
            assert_eq!(p.byte_offset % 8, 0, "{}", p.name);
            assert_eq!(p.byte_size % 8, 0, "{}", p.name);
            assert_eq!(p.digest_offset, digest_and_marker(p).0, "{}", p.name);
        }
    }

    #[test]
    fn reads_words() {
        let mut otp = otp();
        for i in 0..4 {
            otp.mmio.set_word(SVN + 4 * i, 0x1000 + i as u32);
        }
        let mut words = [0; 3];
        assert_eq!(otp.read(SVN + 4, &mut words), Ok(()));
        assert_eq!(words, [0x1001, 0x1002, 0x1003]);
        assert_eq!(
            otp.mmio.commands,
            [
                (CMD_READ, SVN as u32 + 4),
                (CMD_READ, SVN as u32 + 8),
                (CMD_READ, SVN as u32 + 12)
            ]
        );
        assert_eq!(otp.read_word(SVN), Ok(0x1000));
    }

    #[test]
    fn reads_an_8_byte_place_once() {
        let mut otp = otp();
        for i in 0..4 {
            otp.mmio.set_word(SECRET_MANUF + 4 * i, 0x2000 + i as u32);
        }
        // The second word of one place and both words of the next.
        let mut words = [0; 3];
        assert_eq!(otp.read(SECRET_MANUF + 4, &mut words), Ok(()));
        assert_eq!(words, [0x2001, 0x2002, 0x2003]);
        assert_eq!(
            otp.mmio.commands,
            [
                (CMD_READ, SECRET_MANUF as u32),
                (CMD_READ, SECRET_MANUF as u32 + 8)
            ]
        );
        // The first word of a place.
        assert_eq!(otp.read_word(SECRET_MANUF + 8), Ok(0x2002));
    }

    #[test]
    fn reads_words_and_a_digest() {
        let mut otp = otp();
        for i in 0..4 {
            otp.mmio
                .set_word(VENDOR_TEST_DIGEST - 8 + 4 * i, 0x3000 + i as u32);
        }
        let mut words = [0; 4];
        assert_eq!(otp.read(VENDOR_TEST_DIGEST - 8, &mut words), Ok(()));
        assert_eq!(words, [0x3000, 0x3001, 0x3002, 0x3003]);
        assert_eq!(otp.mmio.commands.len(), 3);
    }

    #[test]
    fn writes_words() {
        let mut otp = otp();
        otp.mmio.set_word(SVN + 4, 0x0f);
        assert_eq!(otp.write(SVN, &[0x11, 0xff]), Ok(()));
        assert_eq!(otp.mmio.word(SVN), 0x11);
        assert_eq!(otp.mmio.word(SVN + 4), 0xff);
        assert_eq!(
            otp.mmio.commands,
            [(CMD_WRITE, SVN as u32), (CMD_WRITE, SVN as u32 + 4)]
        );
    }

    #[test]
    fn writes_an_8_byte_place_as_a_whole() {
        let mut otp = otp();
        let start = VENDOR_TEST_DIGEST - 4;
        assert_eq!(otp.write(start, &[1, 2, 3]), Ok(()));
        assert_eq!(otp.mmio.word(start), 1);
        assert_eq!(otp.mmio.word(VENDOR_TEST_DIGEST), 2);
        assert_eq!(otp.mmio.word(VENDOR_TEST_DIGEST + 4), 3);
        assert_eq!(
            otp.mmio.commands,
            [
                (CMD_WRITE, start as u32),
                (CMD_WRITE, VENDOR_TEST_DIGEST as u32)
            ]
        );
    }

    #[test]
    fn does_not_write_part_of_an_8_byte_place() {
        let mut otp = otp();
        // The range ends with the first word of the digest.
        assert_eq!(
            otp.write(VENDOR_TEST_DIGEST - 4, &[1, 2]),
            Err(Error::Granule)
        );
        // The range starts with the second word of the digest.
        assert_eq!(otp.write(VENDOR_TEST_DIGEST + 4, &[3]), Err(Error::Granule));
        assert_eq!(otp.write(SECRET_MANUF + 4, &[1, 2, 3]), Err(Error::Granule));
        assert!(otp.mmio.commands.is_empty());
    }

    #[test]
    fn a_write_of_0_to_a_set_bit_fails() {
        let mut otp = otp();
        otp.mmio.set_word(SVN, 0b0101);
        assert_eq!(
            otp.write(SVN, &[0b0011]),
            Err(Error::Dai(ErrorCode::MacroWriteBlank))
        );
        assert!(otp.status().dai_error());
        assert_ne!(otp.status().errors(), 0);
        // The next command clears the error.
        assert_eq!(otp.read_word(SVN), Ok(0b0101));
        assert_eq!(otp.status().errors(), 0);
        assert!(otp.status().dai_idle());
    }

    #[test]
    fn returns_the_result_of_a_command_with_a_corrected_ecc_error() {
        let mut otp = otp();
        otp.mmio.set_word(SVN, 5);
        otp.mmio.set_word(SVN + 4, 6);
        otp.mmio.ecc_corrected = vec![SVN, SECRET_MANUF];
        assert_eq!(otp.read_word(SVN), Ok(5));
        assert!(otp.status().dai_error());
        // The read goes on after the word, and its last command clears the
        // error.
        let mut words = [0; 2];
        assert_eq!(otp.read(SVN, &mut words), Ok(()));
        assert_eq!(words, [5, 6]);
        assert!(!otp.status().dai_error());

        assert_eq!(otp.write_hw_digest(SECRET_MANUF), Ok(()));
        assert!(otp.status().dai_error());
        let digest = fuses::SECRET_MANUF_PARTITION.digest_offset.unwrap();
        assert_eq!(otp.read(digest, &mut words), Ok(()));
        assert_ne!(words, [0, 0]);
    }

    #[test]
    fn reports_an_access_that_the_controller_rejects() {
        let mut otp = otp();
        otp.mmio.read_locked.push(SECRET_MANUF_INDEX);
        otp.mmio.write_locked.push(SECRET_MANUF_INDEX);
        assert_eq!(
            otp.read_word(SECRET_MANUF),
            Err(Error::Dai(ErrorCode::Access))
        );
        assert_eq!(
            otp.write(SECRET_MANUF, &[1, 2]),
            Err(Error::Dai(ErrorCode::Access))
        );
        // The digest stays readable.
        let digest = fuses::SECRET_MANUF_PARTITION.digest_offset.unwrap();
        otp.mmio.set_word(digest + 4, 7);
        assert_eq!(otp.read_word(digest + 4), Ok(7));
    }

    #[test]
    fn rejects_a_range_that_is_not_in_one_partition() {
        let mut otp = otp();
        let end = otp.mmio.mem.len();
        let mut words = [0; 2];
        assert_eq!(otp.read_word(end), Err(Error::Address));
        assert_eq!(otp.read_word(SVN + 2), Err(Error::Address));
        assert_eq!(otp.read_word(usize::MAX - 3), Err(Error::Address));
        // The last word of one partition and the first word of the next.
        let last = SVN + fuses::SVN_PARTITION_BYTE_SIZE - 4;
        assert_eq!(otp.read(last, &mut words), Err(Error::Address));
        assert_eq!(otp.write(last, &words), Err(Error::Address));
        assert_eq!(otp.read(SVN, &mut [0; 0x1000]), Err(Error::Address));
        assert_eq!(otp.read(end, &mut []), Ok(()));
        assert!(otp.mmio.commands.is_empty());
    }

    #[test]
    fn has_the_controller_write_a_hardware_digest() {
        let mut otp = otp();
        assert_eq!(otp.write_hw_digest(SECRET_MANUF), Ok(()));
        assert_eq!(otp.mmio.commands, [(CMD_DIGEST, SECRET_MANUF as u32)]);
        let digest = fuses::SECRET_MANUF_PARTITION.digest_offset.unwrap();
        let mut words = [0; 2];
        assert_eq!(otp.read(digest, &mut words), Ok(()));
        assert_ne!(words, [0, 0]);

        // A partition with a software digest, a partition with no digest,
        // and an offset that is not the start of a partition.
        let commands = otp.mmio.commands.len();
        for offset in [
            fuses::VENDOR_TEST_PARTITION_BYTE_OFFSET,
            SVN,
            SECRET_MANUF + 8,
        ] {
            assert_eq!(otp.write_hw_digest(offset), Err(Error::Address));
        }
        assert_eq!(otp.mmio.commands.len(), commands);
    }

    #[test]
    fn detects_a_locked_dai() {
        let mut otp = otp();
        otp.mmio.set_word(SVN, 5);
        otp.mmio.regwen = false;
        assert_eq!(otp.read_word(SVN), Err(Error::Locked));
        assert_eq!(otp.write(SVN, &[1]), Err(Error::Locked));
        assert!(otp.mmio.commands.is_empty());
    }

    #[test]
    fn detects_a_locked_dai_that_holds_the_address() {
        let mut otp = otp();
        otp.mmio.set_word(SVN, 5);
        assert_eq!(otp.read_word(SVN), Ok(5));
        let commands = otp.mmio.commands.len();
        otp.mmio.regwen = false;
        // The address register holds the address of the last command.
        assert_eq!(otp.mmio.address, SVN as u32);
        assert_eq!(otp.read_word(SVN), Err(Error::Locked));
        assert_eq!(otp.write(SVN, &[1]), Err(Error::Locked));
        // The address register holds the other address the driver writes.
        otp.mmio.address = SVN as u32 ^ ADDRESS_PROBE_BIT;
        assert_eq!(otp.read_word(SVN), Err(Error::Locked));
        assert_eq!(otp.write(SVN, &[1]), Err(Error::Locked));
        assert_eq!(otp.mmio.commands.len(), commands);
        assert_eq!(otp.mmio.word(SVN), 5);
    }

    #[test]
    fn times_out_in_the_terminal_error_state() {
        let mut otp = otp();
        otp.mmio.terminal = true;
        otp.mmio.code = CODE_FSM_STATE;
        assert_eq!(otp.read_word(SVN), Err(Error::Timeout));
        assert!(!otp.status().dai_idle());
        assert!(otp.status().dai_error());
        assert!(otp.mmio.commands.is_empty());
    }

    #[test]
    fn status_bits() {
        let status = Status(u32::from(OtpStatus::CheckPending::SET) | 1);
        assert!(status.check_pending());
        assert!(!status.dai_idle());
        assert!(!status.dai_error());
        assert_eq!(status.errors(), 1);
        assert_eq!(status.bits(), 0x8000_0001);
    }
}
