// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Writes the values that fill a VeeR pw_kernel system config template for
//! one product. `caliptra_mcu_product` builds this tool with each product's
//! crate, and `render_system_config` fills a template from the output.
//!
//! Each output line is a placeholder, a space and its value.
//!
//! Usage: system_config_values <output>

use caliptra_mcu_config::{McuMemoryMap, McuStraps};
use caliptra_mcu_product::{
    MCU_MBOX_IRQ, MCU_MBOX_SRAM_SIZES, MCU_MEMORY_MAP, MCU_STRAPS, PRIMARY_FLASH_CTRL_ADDR,
    SECONDARY_FLASH_CTRL_ADDR, STAGING_BASE,
};
use caliptra_ss_registers::mci;
use core::mem::offset_of;
use veer_mcu_mbox::{CSR_OFFSET, MBOX0_OFFSET, MBOX1_OFFSET};

/// Offset of the kernel's RAM within MCU SRAM. This is OpenPRoT's own layout
/// choice (code first, data after), not part of the upstream memory map.
const KERNEL_RAM_OFFSET: u32 = 0x4_0000;

/// Offset of the kernel's RAM within MCU SRAM for an image whose code does
/// not fit in `KERNEL_RAM_OFFSET` bytes.
const LARGE_KERNEL_RAM_OFFSET: u32 = 0x6_0000;

/// Register block base and PIC interrupt number of the I3C core that the straps
/// select for MCTP: core 0 (IRQ 2), or core 1 (IRQ 3) when `active_i3c` is 1. Any
/// other value is core 0, as the MCU ROM treats it.
fn active_i3c(map: &McuMemoryMap, straps: &McuStraps) -> (u32, u32) {
    if straps.active_i3c == 1 {
        (map.i3c1_offset, 3)
    } else {
        (map.i3c_offset, 2)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, output] = args.as_slice() else {
        panic!("usage: system_config_values <output>");
    };

    let map = &MCU_MEMORY_MAP;
    assert!(
        KERNEL_RAM_OFFSET < map.sram_size,
        "KERNEL_RAM_OFFSET is outside MCU SRAM"
    );
    assert!(
        LARGE_KERNEL_RAM_OFFSET < map.sram_size,
        "LARGE_KERNEL_RAM_OFFSET is outside MCU SRAM"
    );

    // Placeholder -> value. Add new template variables here.
    //
    // Placeholders
    //   @KERNEL_FLASH_START@  Start of MCU SRAM. MCU ROM jumps here, so the
    //                         kernel image starts here.
    //   @KERNEL_RAM_START@    Where the system generator starts placing app
    //                         data: KERNEL_RAM_OFFSET into MCU SRAM.
    //   @LARGE_KERNEL_RAM_START@ The same for an image with more code:
    //                         LARGE_KERNEL_RAM_OFFSET into MCU SRAM.
    //   @MCI_BASE@            MCI register block (timer, device mappings).
    //   @MCI_FW_FLOW_STATUS@  The MCI's FW_FLOW_STATUS register, which holds
    //                         the boot milestones.
    //   @MBOX_BASE@           Caliptra mailbox registers.
    //   @MCU_MBOX0_BASE@      SRAM of MCU mailbox 0.
    //   @MCU_MBOX0_CSR_BASE@  Registers of MCU mailbox 0.
    //   @MCU_MBOX0_SRAM_SIZE@ Size in bytes of the SRAM of MCU mailbox 0.
    //   @MCU_MBOX1_BASE@, @MCU_MBOX1_CSR_BASE@, @MCU_MBOX1_SRAM_SIZE@
    //                         The same for MCU mailbox 1.
    //   @SOC_IFC_BASE@        Caliptra SoC interface registers.
    //   @PRIMARY_FLASH_CTRL@  Registers of the primary flash controller.
    //   @SECONDARY_FLASH_CTRL@ Registers of the secondary flash controller.
    //                         Not defined for a product that has none.
    //   @I3C_BASE@            Register block of the active Caliptra-SS I3C core.
    //   @I3C_IRQ@             PIC interrupt number of that core.
    //   @MCU_MBOX_IRQ@        PIC line on which the kernel wakes the MCU
    //                         mailbox service.
    //   @HANDOFF_BASE@        Handoff table that the MCU ROM leaves in DCCM.
    //   @STAGING_BASE@        The MCU's address of the staging memory, which
    //                         Caliptra has at `staging_sram_offset` on its
    //                         AXI bus.
    //
    // The memory map does not include the flash controllers, the sizes of the
    // MCU mailboxes, the MCU's address of the staging memory or the line of the
    // MCU mailbox service, so the product crate gives them.
    let (i3c_base, i3c_irq) = active_i3c(map, &MCU_STRAPS);
    let mut values = vec![
        // Start of MCU SRAM. MCU ROM will jump here.
        ("@KERNEL_FLASH_START@", map.sram_offset),
        // Where the system generator starts placing app data
        ("@KERNEL_RAM_START@", map.sram_offset + KERNEL_RAM_OFFSET),
        (
            "@LARGE_KERNEL_RAM_START@",
            map.sram_offset + LARGE_KERNEL_RAM_OFFSET,
        ),
        // MCI register block base offset
        ("@MCI_BASE@", map.mci_offset),
        (
            "@MCI_FW_FLOW_STATUS@",
            map.mci_offset + offset_of!(mci::regs::Mci, mci_reg_fw_flow_status) as u32,
        ),
        // Caliptra mailbox registers
        ("@MBOX_BASE@", map.mbox_offset),
        // The MCU mailboxes, which are inside the MCI block
        ("@MCU_MBOX0_BASE@", map.mci_offset + MBOX0_OFFSET as u32),
        (
            "@MCU_MBOX0_CSR_BASE@",
            map.mci_offset + (MBOX0_OFFSET + CSR_OFFSET) as u32,
        ),
        ("@MCU_MBOX0_SRAM_SIZE@", MCU_MBOX_SRAM_SIZES[0]),
        ("@MCU_MBOX1_BASE@", map.mci_offset + MBOX1_OFFSET as u32),
        (
            "@MCU_MBOX1_CSR_BASE@",
            map.mci_offset + (MBOX1_OFFSET + CSR_OFFSET) as u32,
        ),
        ("@MCU_MBOX1_SRAM_SIZE@", MCU_MBOX_SRAM_SIZES[1]),
        // Caliptra SoC interface registers
        ("@SOC_IFC_BASE@", map.soc_offset),
        ("@PRIMARY_FLASH_CTRL@", PRIMARY_FLASH_CTRL_ADDR),
        // Register block and interrupt of the I3C core the straps select
        ("@I3C_BASE@", i3c_base),
        ("@I3C_IRQ@", i3c_irq),
        ("@MCU_MBOX_IRQ@", MCU_MBOX_IRQ),
        // Handoff table from the MCU ROM
        ("@HANDOFF_BASE@", map.handoff_offset),
        ("@STAGING_BASE@", STAGING_BASE),
    ];
    if let Some(addr) = SECONDARY_FLASH_CTRL_ADDR {
        values.push(("@SECONDARY_FLASH_CTRL@", addr));
    }

    let mut lines = String::new();
    for (placeholder, value) in values {
        lines.push_str(&format!("{placeholder} {value:#x}\n"));
    }
    std::fs::write(output, lines).unwrap_or_else(|e| panic!("writing {output}: {e}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAP: &McuMemoryMap = &MCU_MEMORY_MAP;

    fn straps(active_i3c: u8) -> McuStraps {
        McuStraps {
            active_i3c,
            ..MCU_STRAPS
        }
    }

    #[test]
    fn core_0_is_the_default() {
        assert_eq!(active_i3c(MAP, &straps(0)), (MAP.i3c_offset, 2));
    }

    #[test]
    fn strap_1_selects_core_1() {
        assert_eq!(active_i3c(MAP, &straps(1)), (MAP.i3c1_offset, 3));
    }

    #[test]
    fn an_invalid_strap_falls_back_to_core_0() {
        assert_eq!(active_i3c(MAP, &straps(2)), (MAP.i3c_offset, 2));
    }

    #[test]
    fn the_two_cores_differ() {
        assert_ne!(MAP.i3c_offset, MAP.i3c1_offset);
    }
}
