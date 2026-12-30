// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SMC controller register access, over every PAC block type that has the SMC layout.
//!
//! The FMC and the two SPI flash controllers share one register layout, but the PAC gives
//! them two block types: `fmc::RegisterBlock` (`fmc000()`...) and `spi::RegisterBlock`
//! (`spi000()`...). [`SmcRegs`] is implemented for both, so the controller driver reaches any
//! of the three through the PAC peripheral it owns, with no raw pointer.
//!
//! # Topology logic boundary
//!
//! **This trait is pure register abstraction. No topology logic belongs here.**
//!
//! All decisions about when to call these operations, how to interpret results based on
//! controller role, and topology-gated behaviors (decode-range sizing, calibration skip,
//! control register programming per role) live in the controller layer (`controller.rs`).
//! Register naming follows the AST1060 PAC convention: methods are named by what the
//! register does, with the offset in the doc comment (`FMC000`, `FMC080`...).

use crate::smc::helpers::{
    SPI_DMA_DISCARD_REQ_MAGIC, SPI_DMA_GET_REQ_MAGIC, SPI_DMA_GRANT, SPI_DMA_REQUEST,
};

/// Register access for one SMC controller (FMC, SPI1 or SPI2).
pub trait SmcRegs {
    /// FMC000: Configuration register
    fn read_config(&self) -> u32;

    fn write_config(&self, value: u32);

    /// FMC004: 4-byte mode and address width control
    fn read_addr_width(&self) -> u32;

    fn write_addr_width(&self, value: u32);

    /// FMC008: DMA status
    fn read_dma_status(&self) -> u32;

    /// FMC008: Clear DMA status bits (write-1-to-clear).
    fn clear_dma_status(&self, clear_mask: u32);

    /// FMC008: Enable DMA interrupt (bit 3, `dmaintenbl`).
    ///
    /// Call at end of each DMA launch, not at init time.
    fn enable_dma_irq(&self);

    /// FMC008: Disable DMA interrupt (bit 3, `dmaintenbl`).
    ///
    /// Call at the top of the IRQ handler before processing status bits.
    fn disable_dma_irq(&self);

    /// FMC010: CS0 control register
    fn read_cs0_ctrl(&self) -> u32;

    fn write_cs0_ctrl(&self, value: u32);

    /// FMC014: CS1 control register
    fn read_cs1_ctrl(&self) -> u32;

    fn write_cs1_ctrl(&self, value: u32);

    /// Dispatch CS control register read by index.
    fn read_cs_ctrl(&self, cs: crate::smc::types::ChipSelect) -> u32;

    /// Dispatch CS control register write by index.
    fn write_cs_ctrl(&self, cs: crate::smc::types::ChipSelect, value: u32);

    /// FMC030: CS0 segment register (memory mapping)
    fn read_cs0_segment(&self) -> u32;

    fn write_cs0_segment(&self, value: u32);

    /// FMC034: CS1 segment register (memory mapping)
    fn read_cs1_segment(&self) -> u32;

    fn write_cs1_segment(&self, value: u32);

    /// FMC06C: SPI I/O mode register
    fn read_spi_mode(&self) -> u32;

    fn write_spi_mode(&self, value: u32);

    /// FMC080: DMA control register
    fn read_dma_ctrl(&self) -> u32;

    fn write_dma_ctrl(&self, value: u32);

    /// FMC080: Disable DMA — full two-write sequence matching aspeed-rust `dma_disable()`.
    ///
    /// 1. Write `0x0` — deasserts `DMAEnbl` and `DMADirection`.
    /// 2. Write `SPI_DMA_DISCARD_REQ_MAGIC` — releases DMA bus grant on SPI1/SPI2.
    ///    On FMC, bits 20–31 are Reserved; the second write is a no-op.
    fn disable_dma(&self);

    /// FMC080/SPI080: Acquire the DMA bus arbiter before programming DMA registers.
    ///
    /// Writes `SPI_DMA_GET_REQ_MAGIC` (0xaeed_0000) to assert `DMAReq` (bit 31),
    /// then spins until `DMAGrant` (bit 30) is set.
    ///
    /// On FMC, bits 20–31 of `fmc080` are Reserved (AST1060 PAC: `Reserved0R`).
    /// The write is ignored and bit 31 reads back 0, so the spin condition is
    /// immediately false — no loop is entered. This method is safe to call on
    /// all three controllers without branching on `controller_id`.
    ///
    /// Matches aspeed-rust `spicontroller.rs::read_dma` arbitration sequence.
    fn acquire_dma_arbiter(&self);

    /// FMC084: DMA flash side start address (`R_DMA_FLASH_ADDR`).
    ///
    /// Receives the flash-side byte offset of the DMA source window.
    /// Matches aspeed-rust `fmc084` / QEMU `R_DMA_FLASH_ADDR`.
    fn read_dma_flash_addr(&self) -> u32;

    fn write_dma_flash_addr(&self, value: u32);

    /// FMC088: DMA DRAM/SRAM side start address (`R_DMA_DRAM_ADDR`).
    ///
    /// Receives the DRAM/SRAM destination address for the DMA transfer.
    /// Matches aspeed-rust `fmc088` / QEMU `R_DMA_DRAM_ADDR`.
    fn read_dma_dram_addr(&self) -> u32;

    fn write_dma_dram_addr(&self, value: u32);

    /// FMC08C: DMA length register (`R_DMA_LEN`).
    ///
    /// Receives `transfer_length - 1`.
    /// Matches aspeed-rust `fmc08c` / QEMU `R_DMA_LEN`.
    fn write_dma_len(&self, value: u32);

    /// FMC080: Start a DMA read (flash → DRAM).
    ///
    /// Uses read-modify-write to preserve timing calibration fields (bits 8–19)
    /// while setting `DMAEnbl = 1` and `DMADirection = Read`.
    /// Matches aspeed-rust `fmccontroller.rs::read_dma` kick sequence.
    fn kick_dma_read(&self);

    /// FMC090: DMA checksum (CRC)
    fn read_dma_checksum(&self) -> u32;

    /// FMC094: CS0 calibration status
    fn read_cs0_timing_compensation(&self) -> u32;

    /// FMC094: CS0 calibration status
    fn write_cs0_timing_compensation(&self, value: u32);

    /// FMC098: CS1 calibration status
    fn read_cs1_timing_compensation(&self) -> u32;

    /// FMC098: CS0 calibration status
    fn write_cs1_timing_compensation(&self, value: u32);

    fn write_cs_timing_compensation(&self, cs: crate::smc::types::ChipSelect, value: u32);

    fn already_calibrated(&self, cs: crate::smc::types::ChipSelect) -> bool;
}

macro_rules! impl_smc_regs {
    ($block:ty, $r000:ident, $r004:ident, $r008:ident, $r010:ident, $r014:ident, $r030:ident, $r034:ident, $r06c:ident, $r080:ident, $r084:ident, $r088:ident, $r08c:ident, $r090:ident, $r094:ident, $r098:ident) => {
        impl SmcRegs for $block {
            fn read_config(&self) -> u32 {
                self.$r000().read().bits()
            }

            fn write_config(&self, value: u32) {
                // SAFETY: Value always valid; PAC ensures register width.

                self.$r000().write(|w| unsafe { w.bits(value) });
            }

            fn read_addr_width(&self) -> u32 {
                self.$r004().read().bits()
            }

            fn write_addr_width(&self, value: u32) {
                self.$r004().write(|w| unsafe { w.bits(value) });
            }

            fn read_dma_status(&self) -> u32 {
                self.$r008().read().bits()
            }

            fn clear_dma_status(&self, clear_mask: u32) {
                self.$r008().write(|w| unsafe { w.bits(clear_mask) });
            }

            fn enable_dma_irq(&self) {
                self.$r008().modify(|_, w| w.dmaintenbl().set_bit());
            }

            fn disable_dma_irq(&self) {
                self.$r008().modify(|_, w| w.dmaintenbl().clear_bit());
            }

            fn read_cs0_ctrl(&self) -> u32 {
                self.$r010().read().bits()
            }

            fn write_cs0_ctrl(&self, value: u32) {
                self.$r010().write(|w| unsafe { w.bits(value) });
            }

            fn read_cs1_ctrl(&self) -> u32 {
                self.$r014().read().bits()
            }

            fn write_cs1_ctrl(&self, value: u32) {
                self.$r014().write(|w| unsafe { w.bits(value) });
            }

            fn read_cs_ctrl(&self, cs: crate::smc::types::ChipSelect) -> u32 {
                match cs {
                    crate::smc::types::ChipSelect::Cs0 => self.read_cs0_ctrl(),

                    crate::smc::types::ChipSelect::Cs1 => self.read_cs1_ctrl(),
                }
            }

            fn write_cs_ctrl(&self, cs: crate::smc::types::ChipSelect, value: u32) {
                match cs {
                    crate::smc::types::ChipSelect::Cs0 => self.write_cs0_ctrl(value),

                    crate::smc::types::ChipSelect::Cs1 => self.write_cs1_ctrl(value),
                }
            }

            fn read_cs0_segment(&self) -> u32 {
                self.$r030().read().bits()
            }

            fn write_cs0_segment(&self, value: u32) {
                self.$r030().write(|w| unsafe { w.bits(value) });
            }

            fn read_cs1_segment(&self) -> u32 {
                self.$r034().read().bits()
            }

            fn write_cs1_segment(&self, value: u32) {
                self.$r034().write(|w| unsafe { w.bits(value) });
            }

            fn read_spi_mode(&self) -> u32 {
                self.$r06c().read().bits()
            }

            fn write_spi_mode(&self, value: u32) {
                self.$r06c().write(|w| unsafe { w.bits(value) });
            }

            fn read_dma_ctrl(&self) -> u32 {
                self.$r080().read().bits()
            }

            fn write_dma_ctrl(&self, value: u32) {
                self.$r080().write(|w| unsafe { w.bits(value) });
            }

            fn disable_dma(&self) {
                self.$r080().write(|w| unsafe { w.bits(0x0) });

                self.write_dma_ctrl(SPI_DMA_DISCARD_REQ_MAGIC);
            }

            fn acquire_dma_arbiter(&self) {
                self.write_dma_ctrl(SPI_DMA_GET_REQ_MAGIC);

                if self.read_dma_ctrl() & SPI_DMA_REQUEST != 0 {
                    while self.read_dma_ctrl() & SPI_DMA_GRANT == 0 {}
                }
            }

            fn read_dma_flash_addr(&self) -> u32 {
                self.$r084().read().bits()
            }

            fn write_dma_flash_addr(&self, value: u32) {
                self.$r084().write(|w| unsafe { w.bits(value) });
            }

            fn read_dma_dram_addr(&self) -> u32 {
                self.$r088().read().bits()
            }

            fn write_dma_dram_addr(&self, value: u32) {
                self.$r088().write(|w| unsafe { w.bits(value) });
            }

            fn write_dma_len(&self, value: u32) {
                self.$r08c().write(|w| unsafe { w.bits(value) });
            }

            fn kick_dma_read(&self) {
                self.$r080().modify(|_, w| {
                    w.dmaenbl().enable_dma_operation();

                    w.dmadirection()
                        .read_flash_move_from_flash_to_external_memory()
                });
            }

            fn read_dma_checksum(&self) -> u32 {
                self.$r090().read().bits()
            }

            fn read_cs0_timing_compensation(&self) -> u32 {
                self.$r094().read().bits()
            }

            fn write_cs0_timing_compensation(&self, value: u32) {
                self.$r094().write(|w| unsafe { w.bits(value) });
            }

            fn read_cs1_timing_compensation(&self) -> u32 {
                self.$r098().read().bits()
            }

            fn write_cs1_timing_compensation(&self, value: u32) {
                self.$r098().write(|w| unsafe { w.bits(value) });
            }

            fn write_cs_timing_compensation(&self, cs: crate::smc::types::ChipSelect, value: u32) {
                match cs {
                    crate::smc::types::ChipSelect::Cs0 => self.write_cs0_timing_compensation(value),

                    crate::smc::types::ChipSelect::Cs1 => self.write_cs1_timing_compensation(value),
                }
            }

            fn already_calibrated(&self, cs: crate::smc::types::ChipSelect) -> bool {
                match cs {
                    crate::smc::types::ChipSelect::Cs0 => self.read_cs0_timing_compensation() != 0,

                    crate::smc::types::ChipSelect::Cs1 => self.read_cs1_timing_compensation() != 0,
                }
            }
        }
    };
}

impl_smc_regs!(
    ast1060_pac::fmc::RegisterBlock,
    fmc000,
    fmc004,
    fmc008,
    fmc010,
    fmc014,
    fmc030,
    fmc034,
    fmc06c,
    fmc080,
    fmc084,
    fmc088,
    fmc08c,
    fmc090,
    fmc094,
    fmc098
);

impl_smc_regs!(
    ast1060_pac::spi::RegisterBlock,
    spi000,
    spi004,
    spi008,
    spi010,
    spi014,
    spi030,
    spi034,
    spi06c,
    spi080,
    spi084,
    spi088,
    spi08c,
    spi090,
    spi094,
    spi098
);
