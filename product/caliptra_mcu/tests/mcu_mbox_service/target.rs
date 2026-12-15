// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The kernel of the MCU mailbox service test. It enables the MCI interrupt
//! for a command in an MCU mailbox. The handler acknowledges the
//! notification and raises the interrupt on which the service waits
//! (`veer_soft_irq`).

#![no_std]
#![no_main]

use arch_riscv::Arch;
use console_backend as _;
use entry::exit;
use kernel::interrupt_controller::InterruptController as _;
use target_common::{declare_target, TargetInterface};
use veer_mci::{Events, Mci, Notifications};
use veer_soft_irq::{Line, MmioBlock, SoftIrq};
use veer_wdt::Wdt;

/// The PIC interrupt of the MCI. `system.json5.tmpl` has the same number.
const MCI_IRQ: u32 = 1;

/// The notifications of the MCI for a command in an MCU mailbox.
const MCU_MBOX_NOTIFICATIONS: Notifications =
    Notifications::MBOX0_COMMAND_AVAILABLE.union(Notifications::MBOX1_COMMAND_AVAILABLE);

/// The PIC line on which the MCU mailbox service waits for commands.
/// `system.json5.tmpl` has the same number.
const MCU_MBOX_LINE: Line = match Line::new(kernel_config::MCU_MBOX_IRQ) {
    Some(line) => line,
    None => panic!("MCU_MBOX_IRQ is not a PIC line"),
};

/// Wakes the MCU mailbox service for a command in an MCU mailbox.
pub fn mci_interrupt_handler<K: kernel::Kernel>(_kernel: K) {
    // SAFETY: this code runs in the kernel, which can access the MCI
    // registers. `Target::main` dropped its driver before it enabled this
    // interrupt. The only other code in this image that writes the registers
    // of the driver is the MCU mailbox service, which writes
    // `FW_FLOW_STATUS`, and the handler does not access that register.
    let mut mci = unsafe { Mci::new(kernel_config::MCI_BASE) };
    let mailboxes = mci.pending_notifications() & MCU_MBOX_NOTIFICATIONS;
    if !mailboxes.is_empty() {
        // The notification is acknowledged before the raise. A command that
        // arrives after the acknowledgement makes it pending again.
        mci.acknowledge_notifications(mailboxes);
        // SAFETY: this code runs in the kernel, which can access the PIC
        // registers. pw_kernel's PIC driver writes the gateway of this line
        // only when it starts, before this interrupt is enabled, and no
        // other code in this image writes it.
        let mut irq = SoftIrq::with_mmio(
            unsafe { MmioBlock::new(kernel_config::PIC_BASE) },
            MCU_MBOX_LINE,
        );
        irq.raise();
    }
}

pub struct Target {}

impl TargetInterface for Target {
    const NAME: &'static str = "Caliptra-MCU MCU mailbox service";

    fn main() -> ! {
        // The ROM leaves the watchdog running, and nothing in this image
        // restarts it. The host decides how long the test runs.
        //
        // SAFETY: this code runs in the kernel, which can access the MCI
        // registers, and no other code in this image uses the watchdog.
        unsafe { Wdt::new(kernel_config::MCI_BASE) }.stop();
        {
            // SAFETY: this code runs in the kernel, which can access the MCI
            // registers. `mci_interrupt_handler` does not run while its
            // interrupt is disabled in the PIC, and the MCU mailbox service
            // starts after this block.
            let mut mci = unsafe { Mci::new(kernel_config::MCI_BASE) };
            mci.enable_interrupts(Events {
                notifications: MCU_MBOX_NOTIFICATIONS,
                ..Events::empty()
            });
        }
        <Arch as kernel::Arch>::InterruptController::enable_interrupt(MCI_IRQ);
        codegen::start();
        // The bootstrap thread has nothing left to do.
        loop {
            let _ = kernel::sleep_until(Arch, kernel::Instant::MAX);
        }
    }

    fn shutdown(code: u32) -> ! {
        match code {
            0 => pw_log::info!("PASS"),
            _ => pw_log::info!("FAIL: {}", code as u32),
        };
        exit(code);
    }
}

codegen::declare_kernel_interrupt_handlers!();
declare_target!(Target);
