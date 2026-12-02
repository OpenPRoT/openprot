// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use crate::tokens::Owned;
use ast1060_pac::uart::RegisterBlock;
use bitflags::bitflags;
use core::ops::Deref;
use embedded_hal_nb::serial as serial_nb;
use embedded_io::{Read, Write};

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Error {
    Frame,
    Parity,
    Noise,
    BufFull,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let msg = match self {
            Error::Frame => "framing error",
            Error::Parity => "parity error",
            Error::Noise => "noise error",
            Error::BufFull => "buffer full",
        };
        f.write_str(msg)
    }
}

// embedded-io 0.7 requires `embedded_io::Error: core::error::Error`.
impl core::error::Error for Error {}

#[derive(Debug)]
pub enum InterruptDecoding {
    ModemStatusChange = 0,
    TxEmpty = 1,
    RxDataAvailable = 2,
    LineStatusChange = 3,
    CharacterTimeout = 6,
    Unknown = -1,
}

impl TryFrom<u8> for InterruptDecoding {
    type Error = ();

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value & 0x07 {
            0 => Ok(InterruptDecoding::ModemStatusChange),
            1 => Ok(InterruptDecoding::TxEmpty),
            2 => Ok(InterruptDecoding::RxDataAvailable),
            3 => Ok(InterruptDecoding::LineStatusChange),
            6 => Ok(InterruptDecoding::CharacterTimeout),
            _ => Err(()),
        }
    }
}

/// Receiver FIFO Interrupt trigger level
#[derive(Debug)]
#[repr(u8)]
pub enum FifoTriggerLevel {
    // 1 byte trigger level
    OneByte = 0b00,
    // 4 byte trigger level
    FourByte = 0b01,
    // 8 byte trigger level
    EightByte = 0b10,
    // 14 byte trigger level
    FourteenByte = 0b11,
}

bitflags! {
    #[derive(Debug)]
    pub struct LineStatus: u8 {
        /// here is at least one parity error, framing error, or break indication in the FIFO.
        ///
        /// This bit is only active when FIFOs are enabled.
        /// This bit is cleared when the `UART_LSR` is read.
        const ErrorInReceiverFifo = 0x80;
        /// Transmitter empty
        ///
        /// When FIFO enabled, the Transmitter Shift Register and FIFO are both empty.
        /// When FIFO disabled, the Transmitter Shift Register and UART_THR are both empty.
        const TransmitterEmpty = 0x40;
        /// Transmitter Holding Register Empty
        ///
        /// This bit is set whenever data is transferred from UART_THR
        /// or TX FIFO to the transmitter shift register
        /// and no new data has been written to the UART THR or TX FIFO.
        /// This also causes a THRE Interrupt to occur, if THRE Interrupt is enabled
        const TransmitterHoldingRegisterEmpty = 0x20;
        /// Break interrupt
        ///
        /// The serial input is held in a logic `0` state for longer
        /// than the sum of start time + data bits + parity + stop bits.
        /// A break condition on serial input causes one and only one character,
        /// consisting of all zeros, to be received by the UART
        const BreakInterrupt = 0x10;
        /// Framing error
        ///
        /// A received character did not have a valid stop bit.
        const FramingError = 0x08;
        /// Parity error
        ///
        /// Receive parity error while parity enable was set.
        const ParityError = 0x04;
        /// Overrun error
        ///
        /// Character was received while the receiver or FIFO was full.
        const OverrunError = 0x02;
        /// Data ready
        ///
        /// The receiver contains at least one character.
        const DataReady = 0x01;
    }
}
/// The UART register block type, for code that names it, such as a userspace server that wraps
/// the block it was granted in an [`Mmio`](crate::mmio::Mmio).
pub type UartRegisterBlock = RegisterBlock;

/// The UART5 (debug UART) register block's base address, from the PAC.
pub const UART5_BASE: usize = <ast1060_pac::Uart as crate::scu::pins::PeriphAddr>::ADDR;

/// A UART register block: `ast1060_pac::Uart`, or any type that derefs to it.
pub trait UartBlock: Deref<Target = RegisterBlock> {}
impl<T: Deref<Target = RegisterBlock>> UartBlock for T {}

/// The AST10x0 UART, owned.
///
/// `U` is the UART's register block, for example `ast1060_pac::Uart` (UART5, the debug UART).
/// Build it from the block's token with [`Usart::new`], which also configures the port.
pub struct Usart<U> {
    usart: U,
}

impl<U: UartBlock> embedded_io::ErrorType for Usart<U> {
    type Error = Error;
}

impl embedded_io::Error for Error {
    fn kind(&self) -> embedded_io::ErrorKind {
        embedded_io::ErrorKind::Other
    }
}

impl serial_nb::Error for Error {
    fn kind(&self) -> serial_nb::ErrorKind {
        match self {
            Error::Frame => serial_nb::ErrorKind::FrameFormat,
            Error::Parity => serial_nb::ErrorKind::Parity,
            Error::Noise => serial_nb::ErrorKind::Noise,
            Error::BufFull => serial_nb::ErrorKind::Overrun,
        }
    }
}

impl<U: UartBlock> serial_nb::ErrorType for Usart<U> {
    type Error = Error;
}

impl<U: UartBlock> Write for Usart<U> {
    fn flush(&mut self) -> Result<(), Error> {
        while !self.is_tx_idle() {}
        Ok(())
    }

    #[inline(always)]
    fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        let mut written = 0;
        for byte in buf.iter() {
            if !self.is_tx_full() {
                // This is unsafe because we can transmit 7, 8 or 9 bits but the
                // interface can't know what it's been configured for.
                self.regs()
                    .uartthr()
                    .write(|w| unsafe { w.bits(*byte as u32) });
                written += 1;
            } else {
                if written == 0 {
                    // spec demands to block until at least one byte has been written.
                    // `continue` would skip to the next byte rather than retrying
                    // this one, so we busy-wait inline instead.
                    while self.is_tx_full() {}
                    self.regs()
                        .uartthr()
                        .write(|w| unsafe { w.bits(*byte as u32) });
                    written += 1;
                } else {
                    break;
                }
            }
        }
        // Two invariants hold that LLVM cannot prove through value range analysis
        // due to the busy-wait inner loop and early break:
        //
        // 1. n <= buf.len(): `written` is incremented at most once per element of
        //    `buf.iter()`. Without this, `write_all`'s `buf = &buf[n..]` retains
        //    a bounds-check panic. The `min` makes the assert mathematically sound.
        //
        // 2. n > 0 when buf is non-empty: the busy-wait guarantees at least one
        //    byte is written before returning. Without this, `write_all`'s
        //    `Ok(0) => panic!` branch is retained even though it is unreachable.
        let n = written.min(buf.len());
        unsafe {
            core::hint::assert_unchecked(n <= buf.len());
            core::hint::assert_unchecked(n > 0 || buf.is_empty());
        }
        Ok(n)
    }
}

impl<U: UartBlock> Read for Usart<U> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
        if out.is_empty() {
            return Ok(0);
        }

        let mut count = 0;
        // Block until at least one byte is available, then drain what is immediately readable.
        while count == 0 {
            match self.try_read_byte() {
                Ok(byte) => {
                    out[count] = byte;
                    count += 1;
                }
                Err(nb::Error::WouldBlock) => continue,
                Err(nb::Error::Other(e)) => return Err(e),
            }
        }

        while count < out.len() {
            match self.try_read_byte() {
                Ok(byte) => {
                    out[count] = byte;
                    count += 1;
                }
                Err(nb::Error::WouldBlock) => break,
                Err(nb::Error::Other(e)) => return Err(e),
            }
        }

        Ok(count)
    }
}

impl<U: UartBlock> serial_nb::Write<u8> for Usart<U> {
    fn write(&mut self, word: u8) -> nb::Result<(), Self::Error> {
        if !self.is_tx_full() {
            // This is unsafe because we can transmit 7, 8 or 9 bits but the
            // interface can't know what it's been configured for.
            self.regs()
                .uartthr()
                .write(|w| unsafe { w.bits(word as u32) });
            Ok(())
        } else {
            Err(nb::Error::WouldBlock)
        }
    }

    fn flush(&mut self) -> nb::Result<(), Self::Error> {
        if self.is_tx_idle() {
            Ok(())
        } else {
            Err(nb::Error::WouldBlock)
        }
    }
}

impl<U: UartBlock> serial_nb::Read<u8> for Usart<U> {
    fn read(&mut self) -> nb::Result<u8, Self::Error> {
        self.try_read_byte()
    }
}
pub enum Rate {
    Baud9600,
    Baud19200,
    MBaud1_5,
}

impl<U: UartBlock> Usart<U> {
    #[inline]
    fn try_read_byte(&self) -> nb::Result<u8, Error> {
        // Read LSR exactly once per byte so error bits and DR correspond to the same FIFO state.
        let lsr = self.regs().uartlsr().read();
        if !lsr.dr().bit() {
            return Err(nb::Error::WouldBlock);
        }

        let byte = self.regs().uartrbr().read().bits() as u8;
        if lsr.fe().bit_is_set() {
            Err(nb::Error::Other(Error::Frame))
        } else if lsr.pe().bit_is_set() {
            Err(nb::Error::Other(Error::Parity))
        } else if self.is_rx_noise_err() {
            Err(nb::Error::Other(Error::Noise))
        } else {
            Ok(byte)
        }
    }

    /// Take ownership of the UART, proven by its token (`Peripherals::uart`), and configure it.
    ///
    /// Configures RX/TX FIFO, 8 byte RX trigger level, 1.5MBaud, 8n1, and enables all
    /// interrupts. For a port the ROM or bootloader already configured, use
    /// [`from_block`](Self::from_block), which writes nothing.
    #[must_use]
    pub fn new<T>(token: T) -> Self
    where
        T: Owned<Pac = U>,
    {
        Self::from_block(token.release()).init()
    }

    /// Wrap a UART register block without writing to any register.
    ///
    /// For code that owns the block by other means (the kernel console, which is called from
    /// everywhere, and the userspace USART server, which maps the block by grant), or that
    /// wants the port left as the bootloader configured it. Call [`init`](Self::init) to
    /// configure it. Kernel code that owns the token should use [`new`](Self::new).
    #[must_use]
    pub const fn from_block(usart: U) -> Self {
        Self { usart }
    }

    /// Configure the port: RX/TX FIFO, 8 byte RX trigger level, 1.5MBaud, 8n1, all interrupts.
    #[must_use]
    pub fn init(self) -> Self {
        // SAFETY: the FIFO control value is the documented enable/reset/trigger-level word.
        unsafe {
            self.regs().uartfcr().write(|w| {
                w.enbl_uartfifo().set_bit();
                w.rx_fiforst().set_bit();
                w.tx_fiforst().set_bit();
                w.define_the_rxr_fifointtrigger_level().bits(0b10)
            });
        }

        self.set_rate(Rate::MBaud1_5).set_8n1().interrupt_enable()
    }

    #[inline]
    fn regs(&self) -> &RegisterBlock {
        &self.usart
    }

    /// Set the baud rate
    ///
    /// These baud rates assume that the uart clock is set to 24Mhz.
    pub fn set_rate(self, rate: Rate) -> Self {
        // These baud rates assume that the uart clock is set to 24Mhz.

        // Enable DLAB to access divisor latch registers
        self.regs().uartlcr().modify(|_, w| w.dlab().set_bit());

        // Divisor = 24M / (13 * 16 * Baud Rate)
        match rate {
            Rate::Baud9600 => {
                self.regs().uartdlh().write(|w| unsafe { w.bits(0) });
                self.regs().uartdll().write(|w| unsafe { w.bits(12) });
            }
            Rate::Baud19200 => {
                self.regs().uartdlh().write(|w| unsafe { w.bits(0) });
                self.regs().uartdll().write(|w| unsafe { w.bits(6) });
            }
            Rate::MBaud1_5 => {
                self.regs().uartdlh().write(|w| unsafe { w.bits(0) });
                self.regs().uartdll().write(|w| unsafe { w.bits(1) });
            }
        }
        // Disable DLAB to access other registers
        self.regs().uartlcr().modify(|_, w| w.dlab().clear_bit());

        self
    }

    /// Enable all interrupts
    ///
    /// - Modem Status Interrupt
    /// - Receiver Line Status Interrupt
    /// - Transmitter Holding Register Empty Interrupt
    /// - Received Data Available Interrupt
    pub fn interrupt_enable(self) -> Self {
        self.regs().uartier().write(|w| {
            w.erbfi().set_bit(); // Enable Received Data Available Interrupt
            w.etbei().set_bit(); // Enable Transmitter Holding Register Empty Interrupt
            w.elsi().set_bit(); // Enable Receiver Line Status Interrupt
            w.edssi().set_bit(); // Enable Modem Status Interrupt
            w
        });

        self
    }

    /// Set the Receiver FIFO Interrupt trigger level
    pub fn set_rx_fifo_trigger_level(&self, level: FifoTriggerLevel) {
        unsafe {
            self.regs()
                .uartfcr()
                .modify(|_, w| w.define_the_rxr_fifointtrigger_level().bits(level as u8));
        }
    }

    pub fn set_8n1(self) -> Self {
        self
    }

    pub fn is_tx_full(&self) -> bool {
        !self.regs().uartlsr().read().thre().bit()
    }

    pub fn is_rx_empty(&self) -> bool {
        !self.regs().uartlsr().read().dr().bit()
    }

    pub fn is_rx_frame_err(&self) -> bool {
        self.regs().uartlsr().read().fe().bit_is_set()
    }

    pub fn is_rx_parity_err(&self) -> bool {
        self.regs().uartlsr().read().pe().bit_is_set()
    }

    pub fn is_rx_noise_err(&self) -> bool {
        // self.usart.uartlsr().read().rxnoise().bit()
        false
    }

    pub fn read_interrupt_status(&self) -> InterruptDecoding {
        InterruptDecoding::try_from(self.regs().uartiir().read().intdecoding_table().bits() & 0x07)
            .unwrap_or(InterruptDecoding::Unknown)
    }

    pub fn read_line_status(&self) -> LineStatus {
        let status = self.regs().uartlsr().read().bits() as u8;
        LineStatus::from_bits_truncate(status)
    }

    /// Non-blocking drain of the RX FIFO into `out`.
    ///
    /// Copies as many bytes as are immediately available (up to `out.len()`)
    /// and returns the count.  Returns `0` if the FIFO is empty; the caller
    /// should arm the `RX_DATA_AVAILABLE` interrupt and retry.
    pub fn try_read_available(&self, out: &mut [u8]) -> usize {
        let mut count = 0;
        while count < out.len() {
            match self.try_read_byte() {
                Ok(byte) => {
                    out[count] = byte;
                    count += 1;
                }
                Err(nb::Error::WouldBlock) => break,
                Err(nb::Error::Other(_)) => break,
            }
        }
        count
    }

    pub fn read_modem_status(&self) -> u8 {
        self.regs().uartmsr().read().bits() as u8
    }

    pub fn is_tx_idle(&self) -> bool {
        self.regs().uartlsr().read().txter_empty().bit_is_set()
    }

    /// Enables the TX idle interrupt (ETBEI)
    pub fn set_tx_idle_interrupt(&self) {
        self.regs().uartier().modify(|_, w| w.etbei().set_bit());
    }

    /// Disables the TX idle interrupt (ETBEI)
    pub fn clear_tx_idle_interrupt(&self) {
        // self.regs().uartier().write(|w| w.etbei().clear_bit());
        self.regs().uartier().modify(|_, w| w.etbei().clear_bit());
    }

    /// Enables the RX idle interrupt (ERBFI)
    pub fn set_rx_data_available_interrupt(&self) {
        self.regs().uartier().modify(|_, w| w.erbfi().set_bit());
    }

    /// Disables the RX idle interrupt (ERBFI)
    pub fn clear_rx_data_available_interrupt(&self) {
        self.regs().uartier().modify(|_, w| w.erbfi().clear_bit());
    }

    /// Disables all four IER interrupt sources at once.
    pub fn disable_all_interrupts(&self) {
        self.regs().uartier().write(|w| w);
    }

    /// Reads and discards MSR to clear the delta bits (DCTS/DDSR/TERI/DDCD)
    /// that would otherwise keep retriggering EDSSI after enable.
    pub fn drain_modem_status(&self) {
        let _ = self.regs().uartmsr().read().bits();
    }
}
