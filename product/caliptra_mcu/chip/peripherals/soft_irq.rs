// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! An interrupt of the VeeR PIC that software raises. The kernel raises it
//! to wake a userspace process that waits on an interrupt object for it.
//!
//! The PIC has no register that makes an interrupt pending, but its gateway
//! can. A gateway latches `input ^ polarity` until software writes its clear
//! register (`meigwclr`), and in edge mode the PIC takes the pending bit
//! from the latch. On a line whose input is 0, setting the polarity to
//! active low and then back to active high latches one interrupt. This is
//! `el2_configurable_gw` in `el2_pic_ctrl.sv` of the VeeR EL2 RTL, and the
//! emulator models the same (`sw-emulator/lib/cpu/src/pic.rs` in
//! caliptra-sw).
//!
//! pw_kernel's PIC driver writes the clear register when it claims an
//! interrupt, and disables the interrupt until the handler or the userspace
//! process acknowledges it. A raise while the interrupt is pending adds
//! nothing. A raise after the claim latches the interrupt again, and the PIC
//! delivers it once the interrupt is enabled again. A raise is not lost.
//!
//! The input of the line must be 0. The line of an input that a device
//! drives also delivers the interrupts of the device.

#![cfg_attr(not(test), no_std)]

use core::marker::PhantomData;

pub use veer_mmio::{Mmio, MmioBlock, Register};

/// Offset of `meigwctrl` of line 0 from the base of the PIC.
const GATEWAY_CONTROL_OFFSET: usize = 0x4000;

/// `meigwctrl`: the input is active low.
const ACTIVE_LOW: u32 = 1 << 0;

/// `meigwctrl`: the gateway is edge triggered.
const EDGE: u32 = 1 << 1;

/// A line of the PIC: 1 to 255. Line 0 does not exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line(u8);

impl Line {
    /// Line `number`, or `None` if it is not 1 to 255.
    pub const fn new(number: u32) -> Option<Self> {
        if number == 0 || number > 255 {
            None
        } else {
            Some(Self(number as u8))
        }
    }
}

/// The registers of the PIC that the driver uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reg {
    /// `meigwctrl` of a line.
    GatewayControl(Line),
}

impl Register for Reg {
    fn offset(self) -> usize {
        match self {
            Reg::GatewayControl(line) => GATEWAY_CONTROL_OFFSET + 4 * line.0 as usize,
        }
    }
}

/// An interrupt that software raises, on one line of the PIC.
pub struct SoftIrq<M: Mmio<Reg> = MmioBlock<Reg>> {
    mmio: M,
    line: Line,
    // The driver must not cross threads or be shared by reference.
    _not_send_sync: PhantomData<*mut ()>,
}

impl<M: Mmio<Reg>> SoftIrq<M> {
    /// The interrupt on `line`. `mmio` is the PIC.
    pub const fn with_mmio(mmio: M, line: Line) -> Self {
        Self {
            mmio,
            line,
            _not_send_sync: PhantomData,
        }
    }

    /// Raises the interrupt. The gateway of the line is edge triggered and
    /// active high afterwards.
    pub fn raise(&mut self) {
        let reg = Reg::GatewayControl(self.line);
        self.mmio.write(reg, EDGE | ACTIVE_LOW);
        // The read keeps the polarity inverted for at least the time of the
        // read, so that the gateway latches it.
        let _ = self.mmio.read(reg);
        self.mmio.write(reg, EDGE);
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;

    use super::*;

    /// The gateways of `el2_configurable_gw`, with every input at 0. Each
    /// write is one clock cycle of the gateway.
    struct Gateways {
        control: [u32; 256],
        latch: [bool; 256],
    }

    impl Gateways {
        fn pending(&self, line: u8) -> bool {
            let line = usize::from(line);
            let input = self.control[line] & ACTIVE_LOW != 0;
            if self.control[line] & EDGE != 0 {
                input || self.latch[line]
            } else {
                input
            }
        }

        /// What the kernel does when it claims the interrupt.
        fn clear(&mut self, line: u8) {
            self.latch[usize::from(line)] = false;
            self.sample(line);
        }

        fn sample(&mut self, line: u8) {
            let line = usize::from(line);
            self.latch[line] |= self.control[line] & ACTIVE_LOW != 0;
        }
    }

    struct FakePic(RefCell<Gateways>);

    impl Mmio<Reg> for &FakePic {
        fn read(&self, reg: Reg) -> u32 {
            let Reg::GatewayControl(line) = reg;
            self.0.borrow().control[usize::from(line.0)]
        }

        fn write(&mut self, reg: Reg, value: u32) {
            let Reg::GatewayControl(line) = reg;
            let mut gateways = self.0.borrow_mut();
            gateways.control[usize::from(line.0)] = value;
            gateways.sample(line.0);
        }
    }

    fn pic() -> FakePic {
        FakePic(RefCell::new(Gateways {
            control: [0; 256],
            latch: [false; 256],
        }))
    }

    const LINE: Line = match Line::new(31) {
        Some(line) => line,
        None => panic!(),
    };

    #[test]
    fn lines_are_1_to_255() {
        assert_eq!(Line::new(0), None);
        assert_eq!(Line::new(1), Some(Line(1)));
        assert_eq!(Line::new(255), Some(Line(255)));
        assert_eq!(Line::new(256), None);
    }

    #[test]
    fn the_registers_are_meigwctrl() {
        assert_eq!(Reg::GatewayControl(LINE).offset(), 0x4000 + 31 * 4);
    }

    #[test]
    fn raise_latches_one_interrupt() {
        let pic = pic();
        let mut irq = SoftIrq::with_mmio(&pic, LINE);
        irq.raise();
        {
            let gateways = pic.0.borrow();
            assert!(gateways.pending(31));
            assert_eq!(gateways.control[31], EDGE, "the polarity is active high");
            assert!(
                (0..=255u8).filter(|&line| gateways.pending(line)).eq([31]),
                "only line 31 is pending"
            );
        }
        // Two raises before the claim are one interrupt.
        irq.raise();
        pic.0.borrow_mut().clear(31);
        assert!(!pic.0.borrow().pending(31));

        // A raise after the claim is another interrupt.
        irq.raise();
        assert!(pic.0.borrow().pending(31));
    }
}
