# VeeR MMIO Policy

This file adds the VeeR rules to the general
[MMIO policy](../../docs/src/design/mmio.md). Read that first: the invariants,
the prohibited patterns, and the "added lines are held to the policy" rule apply
here unchanged. This file says where the boundary is on VeeR, what the
exceptions and the legacy code are, and how the checks run.

## Boundary

The boundary is the crate `veer_mmio`
([`chip/peripherals/mmio.rs`](chip/peripherals/mmio.rs)). It has three items:

- `Register`: a 32-bit register, as its byte offset from the base of its block.
- `Mmio<R>`: `read` and `write` of the registers `R`.
- `MmioBlock<R>`: the registers `R` at a base address. Its `read` and `write`
  are the volatile accesses.

Only `mmio.rs` may use `read_volatile` or `write_volatile` on a register, or
turn an address into a pointer. It does that with
`core::ptr::with_exposed_provenance`.

A driver lists the registers it uses in an enum named `Reg` and is generic over
`Mmio<Reg>`. The bit fields, and most of the offsets, are from
`caliptra_ss_registers` ([`registers/`](registers/README.md)), which
caliptra-mcu-sw generates in the tock-registers format. The driver uses a
generated register struct only for `offset_of!` and never makes a reference to
one.

```rust
// chip/peripherals/wdt.rs  (a driver)
pub use veer_mmio::{Mmio, MmioBlock, Register};

pub enum Reg {
    Timer1En,
    Status,
}

impl Register for Reg {
    fn offset(self) -> usize {
        match self {
            Reg::Timer1En => offset_of!(mci::regs::Mci, mci_reg_wdt_timer1_en),
            Reg::Status => offset_of!(mci::regs::Mci, mci_reg_wdt_status),
        }
    }
}

pub struct Wdt<M: Mmio<Reg> = MmioBlock<Reg>> {
    mmio: M,
    // The driver must not cross threads or be shared by reference.
    _not_send_sync: PhantomData<*mut ()>,
}

impl<M: Mmio<Reg>> Wdt<M> {
    pub const fn with_mmio(mmio: M) -> Self { /* ... */ }

    pub fn timer1_expired(&self) -> bool {
        let status = self.mmio.read(Reg::Status);
        LocalRegisterCopy::<u32, WdtStatus::Register>::new(status).is_set(WdtStatus::T1Timeout)
    }
}
```

Specific to this target:

- A safe `read` or `write` can reach only the registers in `Reg`, so a driver
  bug cannot turn into an access to another address. Keep `Reg` to the
  registers the driver uses.
- `Mmio<Reg>` is also what host tests replace. A `#[cfg(test)]` module
  implements it for a model of the peripheral and builds the driver with
  `with_mmio`.
- A block that has more than fixed registers wraps `MmioBlock` in its own type
  and checks the range before each access. `FpgaMmioBlock` in `fpga/flash.rs`
  (the page buffer, through `BufWord`) and `MboxMmioBlock` in `mcu_mbox.rs`
  (the mailbox SRAM) are the examples. The wrapper has no volatile access of
  its own.
- A driver is `!Send + !Sync` (`PhantomData<*mut ()>`), as `Wdt` and `Mci` are.
  The flash drivers, `I3cRecovery` and `FpgaCdmaUser` do not have the marker.

## Ownership

VeeR has no ownership token for a peripheral yet. `MmioBlock::new(base)` is
`unsafe`, and its caller promises that the registers are mapped and that
nothing else uses them. Until a token exists:

- A new driver takes its `Mmio<Reg>` by value (`with_mmio`). Do not add a
  `pub unsafe fn new*()` constructor to a driver.
- The existing `unsafe fn new(base)` constructors of the drivers are legacy.
  Calling one, or `MmioBlock::new`, is allowed when a `// SAFETY:` comment says
  why the block is mapped (machine mode, or the process's mapping in
  `system.json5`) and who owns the peripheral.
- The constructor of a block wrapper, such as `MboxMmioBlock::new`, is
  `unsafe` and passes its contract on to `MmioBlock::new`.

Three blocks are shared by several drivers. Each driver has its own `Reg`
with only the registers it uses:

- The MCI block: `veer_mci`, `veer_wdt` and `veer_mcu_mbox`.
- The i3c-core block: `caliptra_i3c_target` (the TTI registers) and
  `veer_ocp_recovery` (the recovery registers).
- The VeeR PIC: `pw_kernel`'s interrupt controller and `veer_soft_irq`,
  which writes the gateway of one line that no hardware drives.

## Exceptions

- The crate of each product (`emulator/product.rs`, `fpga/product.rs` and
  `ast1080/product.rs`) writes the console output and the exit code of a test
  to the emulator UART, the FPGA debug FIFO and the AST1080 UART at fixed
  addresses. That code is part of the kernel image and has no driver. Each
  `unsafe` block there has a `SAFETY` comment.

Not MMIO here:

- The tables that the ROM leaves in MCU SRAM, which `handoff.rs` reads.
- The emulator flash controller's page buffer. It is a field of the driver,
  and `emulator/flash.rs` accesses it with volatile operations because the
  controller writes it.
- The AXI address ranges handed to the CDMA (`Source` and `Destination` in
  `axi_cdma.rs`), and staging memory.
- The CSRs that `timers.rs` accesses with `csrr` and `csrw`.

## Patterns in use today

| # | Pattern | Example | Verdict |
|---|---------|---------|---------|
| 1 | `Reg` enum over `veer_mmio::MmioBlock`, driver generic over `Mmio<Reg>` | `wdt.rs`, `mci.rs`, `otp.rs`, `lc_ctrl.rs`, `mcu_mbox.rs`, `soft_irq.rs`, `axi_cdma.rs`, `flash.rs`, `i3c/lib.rs`, `ocp_recovery/ocp_recovery.rs` | Boundary form. Keep. The `unsafe fn new(base)` constructors are legacy. |
| 2 | `&'static` reference to a tock-registers struct, made from an address and stored in the driver | `mailbox.rs` | Violation, legacy. It has no host tests. |
| 3 | Volatile access at a fixed address | `<product>/product.rs` | Allowed only as the exception above. |
| 4 | Volatile access in an on-device test or benchmark | `tests/**/target.rs`, `syscall_latency/main.rs` | Legacy. See the enforcement section. |

### Bad and good

```rust
// Bad: the driver turns an address into a pointer and accesses it.
pub fn stop(&mut self) {
    let en = with_exposed_provenance_mut::<u32>(self.base + TIMER1_EN);
    unsafe { en.write_volatile(0) };
}

// Good: the driver names the register. The unsafe is once, in veer_mmio.
pub fn stop(&mut self) {
    self.mmio.write(Reg::Timer1En, 0);
}
```

```rust
// Bad: a new constructor that asks the caller to promise exclusivity.
let dev = unsafe { Device::new(DEVICE_BASE) };

// Good: the driver takes the block, and the promise is made once, for the block.
// SAFETY: `system.json5` maps the device's registers for this process, and
// only this process uses the device.
let dev = Device::with_mmio(unsafe { MmioBlock::new(DEVICE_BASE) });
```

## Enforcement

The Semgrep rule [`mmio.semgrep.yml`](mmio.semgrep.yml) flags `read_volatile` /
`write_volatile`, integer-to-pointer conversions (`with_exposed_provenance`,
`without_provenance`, `0x... as *const T`), and `pub unsafe fn new*` outside
`chip/peripherals/mmio.rs`. The
[`veer-mmio.yml`](../../.github/workflows/veer-mmio.yml) workflow runs it on
pull requests that change `product/caliptra_mcu/`. It compares against the base
commit, so only violations the pull request introduces fail, including new lines
in a file that already has legacy ones.

What it does not cover, so review checks it:

- `tests/`, the `<product>/product.rs` files and `handoff.rs` are not scanned. New
  tests should still use the drivers where they can.
- Calls to the existing unsafe constructors, references to tock-registers
  structs, and missing `SAFETY` comments.
- When a new violation is textually identical to existing ones in the same
  file, Semgrep reports the extra match but may point at an earlier identical
  line.

The rule matches text, so it also flags code that is not MMIO, such as a
volatile access to a buffer or an `unsafe` constructor that needs machine mode.
Put `// nosemgrep: veer-raw-mmio-outside-boundary` on the line above, next to
the `SAFETY` comment or the `# Safety` section that says what the code
accesses.

Run it before pushing, from the repository root. The root `.semgrepignore` skips
`product/`, so the flag below ignores it:

```console
semgrep --config product/caliptra_mcu/mmio.semgrep.yml --error \
  --x-ignore-semgrepignore-files --baseline-commit upstream/main product/caliptra_mcu
```

## Adding or changing a peripheral

1. List the registers in a `Reg` enum that implements `veer_mmio::Register`,
   with offsets from `caliptra_ss_registers`.
2. Make the driver generic over `Mmio<Reg>`, with a constructor that takes it.
3. Add host tests that run the driver over a model that implements
   `Mmio<Reg>`.
4. Run `./pw presubmit` and the Semgrep command above.
