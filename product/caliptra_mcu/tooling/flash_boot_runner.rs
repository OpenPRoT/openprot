// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Runs the caliptra-mcu-sw emulator program booting from flash, and reports
//! what the MCU ROM and the firmware print.
//!
//! The emulator runs as a separate program, as caliptra-mcu-sw's flash-based
//! boot tests run it. The hardware model can preload only the primary flash
//! device. The emulator library, run in the test process, ends that process
//! when the firmware writes its exit code, unless the exit is captured, and
//! only the hardware model can capture it.
//!
//! The program prints the UART output as text and drops the test-result bytes
//! that the hardware model reads. After the firmware shuts down, the MCU resets
//! and the ROM boots again, so the program does not end by itself. The result
//! therefore comes from the text: the kernel's `PASS` or `FAIL` line, or a
//! fatal error of the ROM. The runner stops the program once it has a result,
//! or when the time limit passes.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use caliptra_mcu_config_emulator::EMULATOR_MEMORY_MAP;
use test_boot_files::BootFiles;

/// How a flash boot ended: the first result the program printed.
///
/// The runner stops at the first result and reads nothing after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The firmware printed `PASS`. This says nothing about which partition
    /// the ROM booted; see [`Report::booted_from`].
    Passed,
    /// The firmware printed this `FAIL` line.
    Failed(String),
    /// The ROM or the emulator printed this fatal error.
    Fatal(String),
    /// The program ended without a result, with this exit code.
    Exited(Option<i32>),
    /// No result before the time limit. This is also how a run ends when
    /// [`FlashBoot::rom`] is not built to boot from flash: no image is loaded
    /// from flash, and nothing is printed that the runner reads as a result.
    TimedOut,
}

/// What a flash boot printed, and how it ended.
#[derive(Debug)]
pub struct Report {
    pub outcome: Outcome,
    /// The partition in each "Booting from Partition" line of the ROM, in
    /// order. The ROM prints one each time it boots, so a boot that reaches
    /// the firmware prints two: the cold boot, and the boot after Caliptra
    /// loads the firmware. A test that expects a partition checks it here:
    /// [`Outcome::Passed`] does not.
    pub booted_from: Vec<char>,
    /// Every line printed, without terminal color codes. The program's
    /// standard output and standard error are read by two threads, so their
    /// lines are interleaved in the order they arrive, which can differ from
    /// the order the program printed them. Each stream's own lines are in
    /// order, and the ROM's and the firmware's lines all come on standard
    /// error.
    pub log: Vec<String>,
    /// The contents of the primary flash device when the program stopped,
    /// from address 0, without its trailing 0xFF bytes. Pass it as
    /// [`FlashBoot::primary_flash`] to boot again from what the firmware
    /// wrote. Empty if the program stopped before it created the device's
    /// file, for example after a bad argument.
    pub primary_flash: Vec<u8>,
    /// The contents of the secondary flash device when the program stopped,
    /// as [`Report::primary_flash`].
    pub secondary_flash: Vec<u8>,
}

/// A boot of the emulator from flash.
pub struct FlashBoot<'a> {
    /// The emulator program.
    pub emulator: &'a Path,
    /// The MCU ROM image. It must be built to boot from flash; otherwise the
    /// run ends in [`Outcome::TimedOut`].
    pub rom: &'a Path,
    /// The Caliptra ROM and firmware, the SoC manifest, the MCU runtime and
    /// the vendor public key hash. The MCU ROM loads the images from flash,
    /// and the emulator also takes them as files.
    pub boot: &'a BootFiles,
    /// The contents of the primary flash device, from address 0.
    pub primary_flash: &'a [u8],
    /// The contents of the secondary flash device, from address 0.
    pub secondary_flash: &'a [u8],
    /// How long to wait for a result.
    pub time_limit: Duration,
}

impl FlashBoot<'_> {
    /// Writes the files into a new directory, runs the emulator there, and
    /// returns what it printed.
    ///
    /// Returns within about [`FlashBoot::time_limit`] after the program
    /// starts, plus the time to stop the program. The program is stopped
    /// whatever the outcome.
    ///
    /// Fails if a file cannot be written, the program cannot be started, or a
    /// flash device file that exists cannot be read after it stops.
    /// Everything else, including a timeout, is an [`Outcome`].
    pub fn run(&self) -> Result<Report, String> {
        let dir = work_dir()?;
        let write = |name: &str, data: &[u8]| -> Result<PathBuf, String> {
            let path = dir.join(name);
            std::fs::write(&path, data).map_err(|e| format!("writing {}: {e}", path.display()))?;
            Ok(path)
        };
        let caliptra_rom = write("caliptra_rom.bin", &self.boot.caliptra_rom)?;
        let caliptra_firmware = write("caliptra_firmware.bin", &self.boot.caliptra_fw)?;
        let soc_manifest = write("soc_manifest.bin", &self.boot.soc_manifest)?;
        let mcu_runtime = write("mcu_runtime.bin", &self.boot.mcu_fw)?;
        let primary = write("primary_flash_image.bin", self.primary_flash)?;
        let secondary = write("secondary_flash_image.bin", self.secondary_flash)?;
        let vendor_pk_hash: String = self
            .boot
            .vendor_pk_hash
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();

        let mut command = Command::new(self.emulator);
        command
            .current_dir(&dir)
            // Where Caliptra reaches the MCI, as caliptra-mcu-sw's flash-based
            // boot tests set it.
            .env("CPTRA_EMULATOR_SS_MCI_OFFSET", "0x00000000a8000000")
            .arg("--rom")
            .arg(self.rom)
            .arg("--firmware")
            .arg(&mcu_runtime)
            .arg("--caliptra-rom")
            .arg(&caliptra_rom)
            .arg("--caliptra-firmware")
            .arg(&caliptra_firmware)
            .arg("--soc-manifest")
            .arg(&soc_manifest)
            .args(["--vendor-pk-hash", &vendor_pk_hash])
            .arg("--flash-based-boot")
            .arg("--primary-flash-image")
            .arg(&primary)
            .arg("--secondary-flash-image")
            .arg(&secondary)
            .args(["--hw-revision", "2.1.0", "--no-stdin-uart", "--log-dir"])
            .arg(&dir);
        for (flag, value) in memory_map() {
            command.arg(flag).arg(format!("0x{value:x}"));
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("starting {}: {e}", self.emulator.display()))?;

        let (lines, received) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            forward_lines(stdout, lines.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            forward_lines(stderr, lines);
        }

        let mut report = Report {
            outcome: Outcome::TimedOut,
            booted_from: Vec::new(),
            log: Vec::new(),
            primary_flash: Vec::new(),
            secondary_flash: Vec::new(),
        };
        let deadline = Instant::now() + self.time_limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let line = match received.recv_timeout(left) {
                Ok(line) => strip_ansi(&line),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    report.outcome = Outcome::Exited(child.wait().ok().and_then(|s| s.code()));
                    break;
                }
            };
            eprintln!("{line}");
            let event = classify(&line);
            report.log.push(line.clone());
            match event {
                Event::BootedFrom(partition) => report.booted_from.push(partition),
                Event::Passed => {
                    report.outcome = Outcome::Passed;
                    break;
                }
                Event::Failed => {
                    report.outcome = Outcome::Failed(line);
                    break;
                }
                Event::Fatal => {
                    report.outcome = Outcome::Fatal(line);
                    break;
                }
                Event::Other => {}
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        // The program keeps each flash device in a file of its working
        // directory and writes each page to it as the firmware programs it.
        report.primary_flash = read_flash(&dir, "primary_flash")?;
        report.secondary_flash = read_flash(&dir, "secondary_flash")?;
        Ok(report)
    }
}

/// The contents of the flash device file `name` in `dir`, without its
/// trailing 0xFF bytes, the erased value that the program fills a device with.
/// Empty if there is no such file.
fn read_flash(dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    let path = dir.join(name);
    let mut data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    let end = data.iter().rposition(|&b| b != 0xff).map_or(0, |i| i + 1);
    data.truncate(end);
    Ok(data)
}

/// The memory map of the emulator platform, as caliptra-mcu-sw's tests pass
/// it. The program's defaults differ: its ROM is at address 0.
fn memory_map() -> [(&'static str, u32); 19] {
    let map = &EMULATOR_MEMORY_MAP;
    [
        ("--rom-offset", map.rom_offset),
        ("--rom-size", map.rom_size),
        ("--dccm-offset", map.dccm_offset),
        ("--dccm-size", map.dccm_size),
        ("--sram-offset", map.sram_offset),
        ("--sram-size", map.sram_size),
        ("--pic-offset", map.pic_offset),
        ("--i3c-offset", map.i3c_offset),
        ("--i3c-size", map.i3c_size),
        ("--mci-offset", map.mci_offset),
        ("--mci-size", map.mci_size),
        ("--mbox-offset", map.mbox_offset),
        ("--mbox-size", map.mbox_size),
        ("--soc-offset", map.soc_offset),
        ("--soc-size", map.soc_size),
        ("--otp-offset", map.otp_offset),
        ("--otp-size", map.otp_size),
        ("--lc-offset", map.lc_offset),
        ("--lc-size", map.lc_size),
    ]
}

/// A new, empty directory under the test's temporary directory.
fn work_dir() -> Result<PathBuf, String> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let base = std::env::var_os("TEST_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "flash_boot_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Sends each line that `stream` produces, until it ends.
fn forward_lines(stream: impl Read + Send + 'static, lines: mpsc::Sender<String>) {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
}

/// What a line says about the boot.
#[derive(Debug, PartialEq, Eq)]
enum Event {
    BootedFrom(char),
    Passed,
    Failed,
    Fatal,
    Other,
}

fn classify(line: &str) -> Event {
    if let Some(rest) = line.strip_prefix("[mcu-rom] Booting from Partition ") {
        return rest.chars().next().map_or(Event::Other, Event::BootedFrom);
    }
    if line.contains("Caliptra reported a fatal error") || line.starts_with("MCU fatal error") {
        return Event::Fatal;
    }
    // The kernel's log lines start with a level, such as `[INF]`.
    if line.ends_with("] PASS") {
        return Event::Passed;
    }
    if line.contains("] FAIL") {
        return Event::Failed;
    }
    Event::Other
}

/// `line` without ANSI escape sequences, such as the kernel's log colors.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // An escape sequence ends with a letter.
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rom_s_partition_choice_is_read() {
        assert_eq!(
            classify("[mcu-rom] Booting from Partition A"),
            Event::BootedFrom('A')
        );
        assert_eq!(
            classify("[mcu-rom] Booting from Partition B"),
            Event::BootedFrom('B')
        );
        assert_eq!(classify("[mcu-rom] Booting from Partition "), Event::Other);
    }

    #[test]
    fn the_kernel_s_result_is_read_after_its_colors_are_removed() {
        let pass = strip_ansi("[\u{1b}[2m\u{1b}[36mINF\u{1b}[0m] PASS");
        assert_eq!(pass, "[INF] PASS");
        assert_eq!(classify(&pass), Event::Passed);
        assert_eq!(classify("[INF] FAIL: 13"), Event::Failed);
        assert_eq!(classify("[ERR] FAIL: deliberate failure"), Event::Failed);
    }

    #[test]
    fn fatal_errors_are_read() {
        assert_eq!(
            classify("[mcu-rom] Caliptra reported a fatal error"),
            Event::Fatal
        );
        assert_eq!(classify("MCU fatal error: 0005000B"), Event::Fatal);
    }

    #[test]
    fn other_lines_mean_nothing() {
        for line in [
            "[mcu-rom] Hello from ROM",
            "[INF] Shutting down with code 0",
            "[mcu-rom] Partition B available for rollback",
            "Loading flash image from primary_flash_image.bin",
        ] {
            assert_eq!(classify(line), Event::Other, "{line}");
        }
    }

    #[test]
    fn a_flash_device_file_is_read_without_its_trailing_erased_bytes() {
        let dir = work_dir().unwrap();
        let mut stored = vec![0x12, 0xff, 0x34];
        stored.resize(4096, 0xff);
        std::fs::write(dir.join("primary_flash"), &stored).unwrap();
        std::fs::write(dir.join("secondary_flash"), [0xff; 4096]).unwrap();

        assert_eq!(
            read_flash(&dir, "primary_flash").unwrap(),
            [0x12, 0xff, 0x34]
        );
        assert!(read_flash(&dir, "secondary_flash").unwrap().is_empty());
        assert!(read_flash(&dir, "missing").unwrap().is_empty());
    }
}
