// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AST1060 I2C controller implementation.
//!
//! [`I2c`] owns one controller's register block and its buffer block, each through the PAC
//! peripheral its ownership token handed over, and reaches the registers through the PAC's safe
//! `Deref`.

use super::timing::configure_timing;
use super::types::{I2cConfig, I2cXferMode};
use super::{constants, error::I2cError};
use crate::tokens::Owned;
use ast1060_pac::{i2c::RegisterBlock, i2cbuff::RegisterBlock as BuffRegisterBlock};
use core::ops::Deref;

/// A controller register block: `ast1060_pac::I2c`..`I2c13`, or any type that derefs to it.
pub trait Controller: Deref<Target = RegisterBlock> {}
impl<T: Deref<Target = RegisterBlock>> Controller for T {}

/// A buffer register block: `ast1060_pac::I2cbuff`..`I2cbuff13`, or any type that derefs to it.
pub trait Buffer: Deref<Target = BuffRegisterBlock> {}
impl<T: Deref<Target = BuffRegisterBlock>> Buffer for T {}

/// Main I2C hardware abstraction.
///
/// `C` and `B` are the controller and buffer blocks of one bus, for example
/// `ast1060_pac::I2c2` and `ast1060_pac::I2cbuff2`. Build it from the matching tokens:
/// `I2c::new(p.i2c2, p.i2cbuff2, &config, yield_ns)`.
///
/// `Y` is the caller-supplied yield closure. [`wait_completion`] calls
/// it as `(yield_ns)(100_000)` between status polls so the runtime can
/// hand the CPU back to a scheduler instead of busy-looping. For a
/// pure busy-wait, pass `|_| core::hint::spin_loop()`.
#[allow(clippy::struct_excessive_bools)]
pub struct I2c<'a, C, B, Y: FnMut(u32)> {
    /// This bus's controller register block.
    ctrl: C,
    /// This bus's buffer register block.
    buff: B,

    /// Transfer mode (visible to other modules for optimization decisions)
    pub(crate) xfer_mode: I2cXferMode,
    multi_master: bool,
    smbus_alert: bool,
    #[allow(dead_code)]
    bus_recover: bool,

    // Transfer state (visible to transfer/master modules)
    /// Current device address being communicated with
    pub(crate) current_addr: u8,
    /// Current transfer length
    pub(crate) current_len: u32,
    /// Bytes transferred so far
    pub(crate) current_xfer_cnt: u32,
    /// Completion flag for synchronous operations
    pub(crate) completion: bool,
    /// Master DMA staging buffer (non-cached SRAM, caller-owned)
    pub(crate) master_dma_buf: Option<&'a mut [u8]>,
    /// Slave DMA buffer for slave RX (non-cached SRAM, caller-owned)
    pub(crate) slave_dma_buf: Option<&'a mut [u8]>,
    /// Permission to admit one more slave frame, granted by the consumer's
    /// drain. A parked frame costs two buffer arms — one for its address byte,
    /// one for its data — and both come out of this single grant.
    pub slave_rx_credit: bool,
    /// Cooperative yield invoked between status polls in
    /// [`wait_completion`]. Argument is the suggested wait window in
    /// nanoseconds.
    pub(crate) yield_ns: Y,
}

impl<'a, C: Controller, B: Buffer, Y: FnMut(u32)> I2c<'a, C, B, Y> {
    /// Take ownership of one bus, proven by its controller and buffer tokens, and initialize
    /// the hardware.
    ///
    /// `ctrl` and `buff` are the same bus's tokens, for example `p.i2c2` and `p.i2cbuff2`.
    /// Performs full hardware init (controller reset, multi-master, timing, interrupts). Use
    /// [`from_initialized`](Self::from_initialized) when the bus has already been brought up
    /// by the board or a previous `new()` call.
    ///
    /// # Errors
    /// Returns the hardware init failure, for example an invalid timing configuration.
    pub fn new<TC, TB>(
        ctrl: TC,
        buff: TB,
        config: &I2cConfig,
        yield_ns: Y,
    ) -> Result<Self, I2cError>
    where
        TC: Owned<Pac = C>,
        TB: Owned<Pac = B>,
    {
        let mut i2c = Self::from_initialized(ctrl, buff, config, yield_ns);
        i2c.init_hardware(config)?;
        Ok(i2c)
    }

    /// Take ownership of one bus from pre-initialized hardware (NO hardware init).
    ///
    /// Lightweight constructor that writes nothing to hardware. Use when:
    /// - The board initialized the bus before this driver was built
    /// - The bus was initialized by a previous `new()` call
    /// - You want to avoid redundant re-initialization overhead
    ///
    /// Precondition (caller-ensured): hardware is already configured. The I2C global registers
    /// (I2CG0C, I2CG10) are set (see [`super::global::init_i2c_global`]), the controller is
    /// enabled (I2CC00), timing is configured and pin mux is configured.
    #[must_use]
    pub fn from_initialized<TC, TB>(ctrl: TC, buff: TB, config: &I2cConfig, yield_ns: Y) -> Self
    where
        TC: Owned<Pac = C>,
        TB: Owned<Pac = B>,
    {
        Self::from_registers(ctrl.release(), buff.release(), config, yield_ns)
    }

    /// Like [`new`](Self::new), and attach separate master and slave DMA buffers.
    ///
    /// Both buffers must reside in non-cached SRAM (e.g. `#[link_section = ".ram_nc"]`) so that
    /// the DMA engine and CPU see the same data without cache maintenance.
    ///
    /// - `master_dma_buf`: staging buffer for master TX/RX DMA (up to 4096 B)
    /// - `slave_dma_buf`: receive buffer for slave RX DMA (256 B recommended)
    ///
    /// # Errors
    /// Returns the hardware init failure.
    pub fn new_with_dma<TC, TB>(
        ctrl: TC,
        buff: TB,
        config: &I2cConfig,
        master_dma_buf: &'a mut [u8],
        slave_dma_buf: &'a mut [u8],
        yield_ns: Y,
    ) -> Result<Self, I2cError>
    where
        TC: Owned<Pac = C>,
        TB: Owned<Pac = B>,
    {
        let mut i2c = Self::from_initialized_with_dma(
            ctrl,
            buff,
            config,
            master_dma_buf,
            slave_dma_buf,
            yield_ns,
        );
        i2c.init_hardware(config)?;
        Ok(i2c)
    }

    /// Like [`from_initialized`](Self::from_initialized), and attach separate master and slave
    /// DMA buffers (NO hardware init).
    ///
    /// Both buffers must reside in non-cached SRAM and remain valid for this driver's
    /// lifetime.
    #[must_use]
    pub fn from_initialized_with_dma<TC, TB>(
        ctrl: TC,
        buff: TB,
        config: &I2cConfig,
        master_dma_buf: &'a mut [u8],
        slave_dma_buf: &'a mut [u8],
        yield_ns: Y,
    ) -> Self
    where
        TC: Owned<Pac = C>,
        TB: Owned<Pac = B>,
    {
        let mut i2c = Self::from_initialized(ctrl, buff, config, yield_ns);
        i2c.master_dma_buf = Some(master_dma_buf);
        i2c.slave_dma_buf = Some(slave_dma_buf);
        i2c
    }

    /// Build the driver over register blocks that are not reached through a token, with NO
    /// hardware init.
    ///
    /// For code that owns its register blocks by other means, such as the userspace I2C
    /// backend, which maps them by grant. Kernel code should use the token constructors.
    #[must_use]
    pub fn from_registers(ctrl: C, buff: B, config: &I2cConfig, yield_ns: Y) -> Self {
        Self {
            ctrl,
            buff,
            xfer_mode: config.xfer_mode,
            multi_master: config.multi_master,
            smbus_alert: config.smbus_alert,
            bus_recover: true,
            current_addr: 0,
            current_len: 0,
            current_xfer_cnt: 0,
            completion: false,
            master_dma_buf: None,
            slave_dma_buf: None,
            slave_rx_credit: false,
            yield_ns,
        }
    }

    /// Like [`from_registers`](Self::from_registers), and attach separate master and slave DMA
    /// buffers.
    #[must_use]
    pub fn from_registers_with_dma(
        ctrl: C,
        buff: B,
        config: &I2cConfig,
        master_dma_buf: &'a mut [u8],
        slave_dma_buf: &'a mut [u8],
        yield_ns: Y,
    ) -> Self {
        let mut i2c = Self::from_registers(ctrl, buff, config, yield_ns);
        i2c.master_dma_buf = Some(master_dma_buf);
        i2c.slave_dma_buf = Some(slave_dma_buf);
        i2c
    }

    /// Give the register blocks back, for code that reuses one bus for another driver.
    ///
    /// The hardware is left as it is. The DMA buffers, if any, are released.
    #[must_use]
    pub fn release(self) -> (C, B) {
        (self.ctrl, self.buff)
    }

    /// Pointer to the controller block, for the short-lived DMA teardown guard
    /// ([`super::dma::ArmedDma`]) that must outlive an `&mut self` borrow. The pointer targets
    /// MMIO, not a Rust object, and is only dereferenced under this driver's exclusive use.
    #[inline]
    pub(crate) fn regs_ptr(&self) -> *const RegisterBlock {
        core::ptr::from_ref::<RegisterBlock>(self.regs())
    }

    /// I2C register block. Driver-internal use.
    #[inline]
    pub(crate) fn regs(&self) -> &RegisterBlock {
        &self.ctrl
    }

    /// I2CBUFF register block. Driver-internal use.
    #[inline]
    pub(crate) fn buff_regs(&self) -> &BuffRegisterBlock {
        &self.buff
    }

    /// Initialize hardware
    #[inline(never)]
    pub fn init_hardware(&mut self, config: &I2cConfig) -> Result<(), I2cError> {
        // PRECONDITION: I2C global registers must be initialized by app before use.
        // See: super::global::init_i2c_global().

        // Reset I2C controller
        unsafe {
            self.regs().i2cc00().write(|w| w.bits(0));
        }

        // Configure multi-master
        if !self.multi_master {
            self.regs()
                .i2cc00()
                .modify(|_, w| w.dis_multimaster_capability_for_master_fn_only().set_bit());
        }

        // Enable master function and bus auto-release
        self.regs().i2cc00().modify(|_, w| {
            w.enbl_bus_autorelease_when_scllow_sdalow_or_slave_mode_inactive_timeout()
                .set_bit()
                .enbl_master_fn()
                .set_bit()
        });

        // Configure timing
        configure_timing(self.regs(), config)?;

        // Clear all interrupts
        unsafe {
            self.regs().i2cm14().write(|w| w.bits(0xffff_ffff));
        }

        // Enable interrupts for packet mode
        self.regs().i2cm10().modify(|_, w| {
            w.enbl_pkt_cmd_done_int()
                .set_bit()
                .enbl_bus_recover_done_int()
                .set_bit()
        });

        if self.smbus_alert {
            self.regs()
                .i2cm10()
                .modify(|_, w| w.enbl_smbus_dev_alert_int().set_bit());
        }

        Ok(())
    }

    /// Enable interrupts
    pub fn enable_interrupts(&mut self, mask: u32) {
        unsafe {
            self.regs().i2cm10().write(|w| w.bits(mask));
        }
    }

    /// Clear interrupts
    pub fn clear_interrupts(&mut self, mask: u32) {
        unsafe {
            self.regs().i2cm14().write(|w| w.bits(mask));
        }
    }

    /// Check if bus is busy
    ///
    /// Checks if any I2C transfer is currently active by examining status register bits.
    #[must_use]
    pub fn is_bus_busy(&self) -> bool {
        let status = self.regs().i2cm14().read().bits();
        // Bus is busy if any transfer command bits are set
        (status
            & (constants::AST_I2CM_TX_CMD
                | constants::AST_I2CM_RX_CMD
                | constants::AST_I2CM_START_CMD))
            != 0
    }

    /// Wait for completion with timeout (visible to master/transfer modules).
    /// Calls the caller-supplied `yield_ns` closure between status polls.
    pub(crate) fn wait_completion(&mut self, timeout_us: u32) -> Result<(), I2cError> {
        let mut timeout = timeout_us;
        self.completion = false;

        while timeout > 0 && !self.completion {
            self.handle_interrupt()?;
            timeout = timeout.saturating_sub(1);
            (self.yield_ns)(100_000);
        }

        if self.completion {
            Ok(())
        } else {
            Err(I2cError::Timeout)
        }
    }
}
