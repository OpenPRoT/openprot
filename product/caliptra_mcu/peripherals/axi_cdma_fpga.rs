// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The AxUSER value of the AXI CDMA's transfers on the Caliptra MCU FPGA.
//!
//! The CDMA core has no AxUSER signals. The FPGA wrapper adds them to the
//! CDMA's transfers with the value of its `cdma_axi_user` register. The bit
//! `cdma` of the wrapper's `fpga_features` register is 1 when the bitstream
//! has `cdma_axi_user`. A bitstream without the two registers reads
//! `fpga_features` as 0.
//!
//! The register definitions are in caliptra-infra,
//! `hw/2.1/subsystem/fpga/src/caliptra_fpga_realtime_regs.rdl`.

use core::ptr::{with_exposed_provenance, with_exposed_provenance_mut};

/// Address of the FPGA wrapper's `interface_regs` on the MCU's bus.
pub const FPGA_WRAPPER_ADDR: usize = 0xA401_0000;

/// `fpga_features`: the CDMA's interrupt and `cdma_axi_user` are connected.
const FEATURES_CDMA: u32 = 1 << 1;

/// The FPGA wrapper registers this driver uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WrapperReg {
    /// `lsu_user`: the AxUSER value of the MCU's data accesses.
    LsuUser,
    /// `fpga_features`.
    Features,
    /// `cdma_axi_user`.
    CdmaAxiUser,
}

impl WrapperReg {
    /// Byte offset of the register from [`FPGA_WRAPPER_ADDR`].
    pub const fn offset(self) -> usize {
        match self {
            WrapperReg::LsuUser => 0x100,
            WrapperReg::Features => 0x300,
            WrapperReg::CdmaAxiUser => 0x30c,
        }
    }
}

/// Access to the FPGA wrapper registers.
pub trait WrapperMmio {
    fn read(&self, reg: WrapperReg) -> u32;
    fn write(&mut self, reg: WrapperReg, value: u32);
}

/// The FPGA wrapper's memory-mapped registers.
pub struct WrapperMmioBlock {
    base: usize,
}

impl WrapperMmioBlock {
    /// # Safety
    ///
    /// `base` must be the address of the FPGA wrapper's `interface_regs`.
    /// They must be mapped for the caller, and no other code on the MCU may
    /// access the registers in [`WrapperReg`].
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }
}

impl WrapperMmio for WrapperMmioBlock {
    fn read(&self, reg: WrapperReg) -> u32 {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: every `WrapperReg` is the offset of a register inside the
        // block that the caller of `new` guaranteed is mapped.
        unsafe { with_exposed_provenance::<u32>(addr).read_volatile() }
    }

    fn write(&mut self, reg: WrapperReg, value: u32) {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: as for `read`.
        unsafe { with_exposed_provenance_mut::<u32>(addr).write_volatile(value) }
    }
}

/// The AxUSER value of the CDMA's transfers.
pub struct FpgaCdmaUser<M: WrapperMmio = WrapperMmioBlock> {
    mmio: M,
}

impl FpgaCdmaUser<WrapperMmioBlock> {
    /// # Safety
    ///
    /// The code must run on the Caliptra MCU FPGA with the wrapper's
    /// `interface_regs` mapped for the caller, and no other code on the MCU
    /// may access the registers in [`WrapperReg`].
    pub const unsafe fn new() -> Self {
        // SAFETY: the address is the wrapper's. The caller guarantees the
        // rest of `WrapperMmioBlock::new`'s contract.
        Self::with_mmio(unsafe { WrapperMmioBlock::new(FPGA_WRAPPER_ADDR) })
    }
}

impl<M: WrapperMmio> FpgaCdmaUser<M> {
    /// Constructs the driver over `mmio`.
    pub const fn with_mmio(mmio: M) -> Self {
        Self { mmio }
    }

    /// Whether the bitstream has `cdma_axi_user`. Without it,
    /// [`set`](Self::set) has no effect.
    pub fn is_present(&self) -> bool {
        self.mmio.read(WrapperReg::Features) & FEATURES_CDMA != 0
    }

    /// The AxUSER value of the MCU's data accesses. A transfer needs this
    /// value to read the MCU SRAM that the MCU runs from.
    pub fn mcu_user(&self) -> u32 {
        self.mmio.read(WrapperReg::LsuUser)
    }

    /// The AxUSER value of the CDMA's transfers.
    pub fn get(&self) -> u32 {
        self.mmio.read(WrapperReg::CdmaAxiUser)
    }

    /// Sets the AxUSER value of the CDMA's transfers. Call it only while no
    /// transfer is in progress.
    pub fn set(&mut self, user: u32) {
        self.mmio.write(WrapperReg::CdmaAxiUser, user);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three registers as memory. `has_user` is whether the bitstream has
    /// `fpga_features` and `cdma_axi_user`.
    struct FakeWrapper {
        has_user: bool,
        lsu_user: u32,
        cdma_axi_user: u32,
    }

    impl WrapperMmio for FakeWrapper {
        fn read(&self, reg: WrapperReg) -> u32 {
            match reg {
                WrapperReg::LsuUser => self.lsu_user,
                WrapperReg::Features if self.has_user => 7,
                WrapperReg::CdmaAxiUser if self.has_user => self.cdma_axi_user,
                WrapperReg::Features | WrapperReg::CdmaAxiUser => 0,
            }
        }

        fn write(&mut self, reg: WrapperReg, value: u32) {
            if reg == WrapperReg::CdmaAxiUser {
                self.cdma_axi_user = value;
            }
        }
    }

    fn user(has_user: bool) -> FpgaCdmaUser<FakeWrapper> {
        FpgaCdmaUser::with_mmio(FakeWrapper {
            has_user,
            lsu_user: 0x1234_5678,
            cdma_axi_user: 0,
        })
    }

    #[test]
    fn register_offsets_match_the_hardware_map() {
        assert_eq!(WrapperReg::LsuUser.offset(), 0x100);
        assert_eq!(WrapperReg::Features.offset(), 0x300);
        assert_eq!(WrapperReg::CdmaAxiUser.offset(), 0x30c);
    }

    #[test]
    fn set_writes_the_user() {
        let mut user = user(true);
        assert!(user.is_present());
        assert_eq!(user.get(), 0);
        user.set(user.mcu_user());
        assert_eq!(user.get(), 0x1234_5678);
    }

    #[test]
    fn a_bitstream_without_the_register_is_not_present() {
        let mut user = user(false);
        assert!(!user.is_present());
        user.set(1);
        assert_eq!(user.get(), 0);
    }
}
