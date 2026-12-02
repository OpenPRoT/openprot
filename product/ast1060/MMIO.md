# AST10x0 MMIO Policy

This file adds the AST10x0 rules to the general
[MMIO policy](../../docs/src/design/mmio.md). Read that first: the invariants,
the prohibited patterns, and the "added lines are held to the policy" rule apply
here unchanged. This file only says where the boundary is on AST10x0, what the
legacy code looks like, and how the checks run.

## Boundary

Registers are accessed through `ast1060_pac`, an svd2rust-style PAC pinned in
`third_party/ast1060-pac/versions.bzl`. The boundary is the per-peripheral
`registers.rs` under `chip/peripherals/<peripheral>/`. Only those files may call
`Pac::ptr()`, use `Pac::PTR`, dereference a register-block pointer, or use
volatile accesses. Everything above them uses the safe methods. No peripheral
has a `registers.rs` today, since each wrapper moved to a token-owned driver
(below). The form stays as the boundary for a peripheral that cannot hold a
token, and the example below shows it.

A peripheral that has moved to ownership tokens (see Ownership) has no
`registers.rs`. Its PAC peripheral is created in one place,
`chip/peripherals/tokens.rs`, and its driver reaches the register block through the
PAC's safe `Deref`, with no raw pointer. HACE is the first: `hace/device.rs`
holds `ast1060_pac::Hace` and implements the typed register methods on `Hace`.

A few raw-pointer dereferences remain outside the boundary, each one marked
`// nosemgrep: ast1060-raw-deref-outside-boundary` with a `// SAFETY:` comment: the shared
`mmio::Mmio<T>` (`peripherals/mmio.rs`), the I3C interrupt handler's `IsrRegs`, the I2C DMA
teardown guard, the HACE DMA context buffers, and the SGPIOM register the PAC has no accessor
for. A new one needs the same marker, so it is visible in review.

```rust
// chip/peripherals/<peripheral>/registers.rs  (the boundary; illustrative)
pub struct PeriphRegisters {
    base: *const device::gpio::RegisterBlock,
    // MMIO handles must not cross threads or be shared by reference.
    _not_send_sync: PhantomData<*const ()>,
}

impl PeriphRegisters {
    /// Set the direction bit for `pin`.
    pub fn set_output(&self, pin: u8) {
        // ... safe typed access over self.regs() ...
    }

    fn regs(&self) -> &device::gpio::RegisterBlock {
        // SAFETY: the constructor guarantees `base` points to the GPIO block,
        // which is mapped for the lifetime of the device.
        unsafe { &*self.base }
    }
}
```

Specific to this target:

- `Pac::steal()` is allowed only in `chip/entry.rs` (`jtag_init`), before the
  kernel runs, with a `SAFETY` comment.
- `regs()` is `pub(crate)` on several wrappers today. New code adds a typed
  method instead of calling `regs().xxx().write(|w| unsafe { w.bits(..) })`
  from a driver. Inside `registers.rs`, `bits()` closures are the normal way to
  write.
- The wrapper is `!Send + !Sync` (`PhantomData<*const ()>`), as the example
  does. A token-owned driver such as `Scu` gets this from the PAC peripheral it holds.

## Ownership

The target form is one owned token per peripheral (`Peripherals::take()` guarded
by an atomic flag, `unsafe steal()` as the escape hatch), as in embassy-stm32,
embassy-nrf and esp-hal. `ast1060_peripherals::Peripherals` (`chip/peripherals/tokens.rs`)
provides it: `Peripherals::take()` returns one zero-sized token per `ast1060_pac`
peripheral, once, and `unsafe Peripherals::steal()` is the escape hatch. A token type is named after its PAC peripheral with a `Token` suffix (`HaceToken`, `I2c2Token`), so it never clashes with the driver it feeds. Each token
wraps the PAC peripheral and hands it over only inside the crate (`into_pac()`), so
a driver's `new(token, ..)` consumes the token and keeps the PAC peripheral. Only
these HALs take a token so far (#756): HACE (`Hace::new`), the SCU (`Scu::new`), the kernel
side of I2C (`I2c::new`, `I2cBuses`, `init_i2c_global`), I3C (`I3c::new`), the kernel side of
the SMC (`FmcUninit::new`, `SpiUninit::new`), the SPI monitor (`SpiMonitor::new`), the OTP
controller (`OtpController::new`), the SGPIOM (`Sgpiom::new`), the watchdogs
(`Watchdog::new`) and the UART (`Usart::new`). The other HALs, GPIO among them, and the
userspace owners still use their own constructors. Until a peripheral has a token:

- Calling an existing `unsafe` constructor (`FmcController::new()`,
  `SwmbxCtrl::new_with_regions()`) is allowed when a `// SAFETY:` comment names who owns the
  peripheral.
- Do not define a new `pub unsafe fn new*()` constructor on a HAL or driver
  outside `registers.rs`, whatever its name.
- A new `registers.rs` may have one `pub(crate) unsafe` constructor, because it
  is the only place a pointer can be created. It must not be `pub`, and no raw
  pointer or PAC type may appear in a public signature.
- When a token exists for the peripheral, use it instead of the constructor.

I2C is split between the kernel and userspace. In the kernel, `I2c<C, B, Y>` (`i2c/device.rs`)
owns one bus's controller and buffer blocks, built from their tokens:
`I2c::new(p.i2c2, p.i2cbuff2, &config, yield)`. The board's descriptor picks buses by number at
runtime, but every bus has its own token types, so `take_i2c_buses!` gathers all 14 into
`I2cBuses`, which brings one up by number. The userspace server re-wraps the same buses
through `i2c_backend::open_bus*`, which is still the legacy `unsafe` path: userspace cannot
receive a kernel token and needs the `Region` grant model, as GPIO does. It reaches the
blocks through the backend's own `Mmio<T>` raw-pointer type, which derefs to the block so it
plugs into the same `I2c`.

I3C is the same shape: `I3c<'s, C, Y>` owns one bus's controller block from its token
(`I3c::new(p.i3c2, &scu, &global, yield)`; the bus number comes from the token's type) and
holds `&'s Scu` and the shared `&'s I3cGlobal`. The interrupt handler cannot hold either
borrow or a second owned block, so it keeps an `IsrRegs` handle: a pointer to the same
controller block, taken from the owned block, with only the registers the handler needs.

A driver generic over its block bounds it with the one `Block<RB>` trait (`peripherals/block.rs`),
where `RB` is the PAC register block type, for example `Usart<U: Block<UartRegisterBlock>>`. The
PAC peripheral from a token satisfies it, and so does any other type that derefs to the block
(`mmio::Mmio<T>`, or a leaked fake in a host test). Each peripheral module exports its
`*RegisterBlock` alias for the bound.

The UART driver is generic over its block, `Usart<U>`. `Usart::new(p.uart)` takes the token
and configures the port; `from_block(block)` wraps a block without writing any register, and
`init()` configures one. Neither of its two users in the tree can hold the token, so both use
`from_block` over `mmio::Mmio`: the kernel console (`console_backend.rs`), which the kernel
calls from its logging path before and apart from any owner of the UART, and the userspace
USART server, which wraps the block it was granted. The console keeps the fixed UART5 address
for that reason.

The watchdog driver is generic over its block, `Watchdog<W>`, with `Watchdog::new(p.wdt)`
(WDT0; `wdt1`..`wdt3` for the other three, which share one PAC block type). The register
accessor is gone: the driver reaches the block through the PAC peripheral it owns.

The SGPIOM driver is generic over its block, `Sgpiom<B>`, with `Sgpiom::new(p.sgpiom)`.
`SgpiomBankPort<B>` owns an `Sgpiom`, so its constructor is safe too, and
`bank_port.sgpiom()` reaches the controller for direct register access. The SGPIOM server runs in
userspace and wraps the block it was granted in `mmio::Mmio` (`Sgpiom::from_block`). `Mmio<T>`
(`peripherals/mmio.rs`) is the one shared raw-pointer block type for such userspace owners; the
I2C and flash backends use it too.

The OTP controller is generic over its secure block, `OtpController<S, L>`, with
`OtpController::new(p.secure, scu.chip_version(), logger)`. The caller reads the chip revision
from the SCU, so the controller does not depend on it. Host unit tests build the controller
over a leaked fake block with `from_block`, since `&'static` block references also deref to
the block; the token constructor is compiled out of that test crate, which builds `otp/mod.rs`
alone.

The SPI monitor has four blocks that share one PAC type, `spipf::RegisterBlock`, so
`SpiMonitorRegs` (`spimonitor/block.rs`) is implemented once for it.
`SpiMonitor::new(p.spipf)` consumes the monitor's token, and the monitor number comes
from the token (`SpimToken`). `SpiMonitor<C, Mode>` keeps the typestate and lends its block
through `regs()`, so register methods work in any state. `apply_spim_wiring` takes the
monitor's token and rejects one that is not the token for `wiring.instance`.

The SMC covers three controllers, FMC, SPI1 and SPI2. The PAC gives them two block types
(`fmc::RegisterBlock` and `spi::RegisterBlock`) with one layout, so `SmcRegs`
(`smc/block.rs`) is implemented for both, and an `SmcInstance` names its controller's block:
`type Block = FmcBlock` (or `Spi1Block`, `Spi2Block`). `Smc::new(p.fmc)` consumes the
matching token, and a token for the wrong controller is a build error. The flash windows
(`0x8000_0000` and the other apertures) are not registers and have no PAC peripheral, so
they are still read and written through raw pointers. The userspace flash server owns the
FMC by memory-map grant, so it builds the controller with `from_block` over its own
raw-pointer `Mmio<T>` type.

The SCU (pinmux, clocks, resets, write-protect unlock) is shared by many
drivers. There is one `Scu`, built from the token with `Scu::new`, and drivers
that need it hold `&'s Scu` (`Hace`, `I3c`) or take `&Scu` as an argument
(`SpiTransaction`, the board's wiring helpers). The SPI monitor and the OTP controller do not
hold it: the caller passes what the SCU provides (`Scu::chip_version()`), or calls the SCU
itself for external-mux routing. The SCU register steps a driver needs (`Scu::enable_hace`,
`Scu::i3c_core_reset_assert` and its siblings) are methods on `Scu`, next to the rest of the
SCU code. So a driver's type carries the lifetime of the
SCU borrow, and the SCU cannot be borrowed `&mut` while a driver holds it. Interrupt
handlers cannot hold the borrow (it is not `'static`), so the I3C interrupt
handle does not use the SCU. The shared-access design is tracked in #757.

Lending `&Scu` and `&I3cGlobal`, and the safe `Ast10x0Board::init`, rely on the PAC peripheral
types being `!Sync`, so a reference cannot reach another thread. `tokens.rs` asserts this for
every token at compile time, so a PAC update that makes one `Sync` fails the build.

## Invariants specific to AST10x0

- **Hardware protocol.** SCU write-protected registers need the unlock key
  `0x1688_A8A8` written to `SCU000` first.
- **Aliases.** The i3c driver's `isr_alias` creates a second handle for the same
  bus and moves it to the interrupt handler with `unsafe impl Send`. That kind
  of alias needs the `SAFETY` justification and sign-off the general policy asks
  for.

Not MMIO here: `buf.as_ptr() as u32` handed to a DMA engine, static buffers
reached through `addr_of_mut!`, and `NVIC::unmask`.

## Patterns in use today

Tests of the migrated peripherals call `Peripherals::take()`, and those drivers have no
`unsafe` constructor left. Elsewhere (GPIO, the userspace owners) ownership is a
`# Safety` comment at each call site. The patterns found, best to worst:

| # | Pattern | Example | Verdict |
|---|---------|---------|---------|
| 1 | Register wrapper: `!Send + !Sync` struct over `*const RegisterBlock`, `unsafe` constructor, safe `regs()` | none left | Boundary form for a peripheral that cannot hold a token. The `unsafe` constructor is legacy. |
| 1a | Token-owned driver: holds the PAC peripheral from its token, safe `Deref` to the register block, `new(token, ..)` | `hace/device.rs`, `scu/device.rs`, `i2c/device.rs`, `i3c/device.rs`, `smc/controller.rs`, `spimonitor/controller.rs`, `otp/mod.rs`, `sgpiom/device.rs`, `wdt/mod.rs`, `uart/mod.rs` | Target form. |
| 2 | Inline `unsafe { &*Pac::ptr() }` in driver code | `gpio/mod.rs` (about 14 times), `i2c/types.rs`, `i2c/global.rs`, `scu/routing.rs`, `board/src/spim_wiring.rs` | Violation. |
| 3 | `Pac::steal()` | `chip/entry.rs` (`jtag_init`) | Allowed only as the early-boot exception above. |
| 4 | Const pointer such as `&*Secure::PTR` | none left | Violation. |
| 5 | Index-to-`ptr()` table | `chip/backend/i2c/src/lib.rs` | Violation, legacy. |
| 6 | Raw `read_volatile` / `write_volatile` or hard-coded address casts | `smc/controller.rs` (flash windows), `pfr/swmbx_ctrl.rs` | Violation, legacy. |
| 7 | `ptr()` in tests | `tests/**/target.rs` | Violation, legacy. See the enforcement section. |

### Bad and good

```rust
// Bad: raw MMIO in a driver (gpio/mod.rs today).
pub fn into_pull_down_input(self) -> Pin<Input<PullDown>> {
    let p = unsafe { &*device::Gpio::ptr() };
    p.dir().modify(|r, w| unsafe { w.bits(r.bits() & !(1 << PIN)) });
    Pin { _mode: PhantomData }
}

// Good: the driver calls a safe method. The unsafe lives once, in registers.rs.
pub fn into_pull_down_input(self, regs: &PeriphRegisters) -> Pin<Input<PullDown>> {
    regs.set_input(PIN);
    Pin { _mode: PhantomData }
}
```

```rust
// Bad: constructor that asks the caller to promise exclusivity.
let flash = unsafe { FmcController::new() }?;

// Good (target form): ownership is proven by moving the token in.
let scu = Scu::new(peripherals.scu);
let dev = Hace::new(peripherals.hace, &scu);
```

## Enforcement

The Semgrep rule [`mmio.semgrep.yml`](mmio.semgrep.yml) flags `Pac::ptr()`,
`Pac::PTR`, `Pac::steal()`, `read_volatile` / `write_volatile`, hard-coded
address casts (`0x... as *const T`), and `pub unsafe fn new*` outside
`registers.rs` and `tokens.rs`. A second rule flags `unsafe { &*ptr }` and `unsafe { &mut *ptr }`
reborrows there; the sanctioned sites listed under Boundary carry a `nosemgrep` marker. The
[`ast1060-mmio.yml`](../../.github/workflows/ast1060-mmio.yml) workflow runs it
on pull requests that change `product/ast1060/`. It compares against the base
commit, so only violations the pull request introduces fail, including new lines
in a file that already has legacy ones.

What it does not cover, so review checks it:

- `tests/` and `chip/entry.rs` are not scanned. No accessor reachable from a
  test exists yet (#755). New tests should still use the safe wrappers where
  they can.
- Calls to existing unsafe constructors, `regs()` accessors, aliases, and
  missing `SAFETY` comments (Clippy lints are not enabled yet, #754).
- When a new violation is textually identical to existing ones in the same file,
  Semgrep reports the extra match but may point at an earlier identical line.

Run it before pushing, from the repository root. The root `.semgrepignore` skips
`product/`, so the flag below ignores it:

```console
semgrep --config product/ast1060/mmio.semgrep.yml --error \
  --x-ignore-semgrepignore-files --baseline-commit <upstream>/main product/ast1060
```

Use the remote that points at `OpenPRoT/openprot`, not a fork's `main`, which can be behind and
report violations the pull request did not add.

## Adding or changing a peripheral

1. Prefer a token-owned driver: take the token in `new`, keep the PAC
   peripheral it hands over, and put the typed register methods on the driver
   (as `hace/device.rs` does). Otherwise put raw access in
   `chip/peripherals/<peripheral>/registers.rs`, behind safe typed methods.
2. Keep drivers, services and backends free of PAC types and `unsafe` register
   access.
3. Prefer taking ownership over an `unsafe` constructor (see Ownership).
4. Run `./pw presubmit` and the Semgrep command above.
