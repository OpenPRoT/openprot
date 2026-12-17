# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0

"""Defines a product of the Caliptra MCU class.

A product is a directory of the class directory. Its BUILD file calls
`caliptra_mcu_product` and defines the product's crate, `:product_crate`.

The product crate has the crate name `caliptra_mcu_product` and builds for the
MCU and for the build machine. It exports:

- `MCU_MEMORY_MAP` and `MCU_STRAPS`, a caliptra-mcu-sw `McuMemoryMap` and
  `McuStraps`.
- `SYSTEM_CLOCK_HZ: u64`, the rate of the system clock and of `mtime`.
- `PRIMARY_FLASH_CTRL_ADDR: u32` and `SECONDARY_FLASH_CTRL_ADDR: Option<u32>`,
  the addresses of the registers of the flash controllers.
- `MCU_MBOX_SRAM_SIZES: [u32; 2]`, the sizes in bytes of the SRAMs of MCU
  mailbox 0 and 1.
- `MCU_MBOX_IRQ: u32`, the PIC line on which the kernel wakes the MCU mailbox
  service. No hardware may drive the line.
- `STAGING_BASE: u32`, the MCU's address of the staging memory.
- `REPORTS_EXIT: bool`, whether a host takes the exit code of a test.
- `IMAGE_A_PARTITION`, `IMAGE_B_PARTITION`, `PARTITION_TABLE`,
  `STAGING_PARTITION`, `CERT_STORE_PARTITION` and `EXT_OTP_PARTITION`, the
  `caliptra_mcu_config::flash::FlashPartition` of each partition of the flash:
  its offset and size on its device. `Partition::device` in
  `//product/caliptra_mcu/flash_layout` says which device holds each. Only a
  product that uses `flash_layout` exports them.

A product whose flash controllers `veer_flash` can drive also exports
`FlashCtrl`, the driver for them. It implements `veer_flash::PageController`
and has the unsafe constructors `primary()` and `secondary()`.

In a build for the MCU it also exports:

- `console_write_all(buf: &[u8])`, which writes to the console. It takes no
  lock. The chip's console backend calls it under a lock.
- `report_exit(code: u32)`, which reports the exit code of a test to the host.
  0 is a pass. It does nothing if `REPORTS_EXIT` is false.
"""

load("@pigweed//pw_build:merge_flags.bzl", "flags_from_dict")
load("@rules_rust//rust:defs.bzl", "rust_binary", "rust_test")

def caliptra_mcu_product(name, flags = {}):
    """Defines the Bazel platform of a product and what the class needs from it.

    Defines these targets:

    - `<name>`: the product's Bazel platform. Name the product after its
      directory, so that the platform is `//product/caliptra_mcu/<name>`.
    - `product`: the product's value of the `//product/caliptra_mcu:product`
      constraint, for a `select()`.
    - `system_config_values`: the values that `veer_system_config` fills a
      system config template with, computed from the product crate.
    - `system_config_values_test`: host tests of that computation.

    Args:
        name: Name of the product.
        flags: Dict of flags that the platform sets besides those of the chip's
            platform and the ones that select this product.
    """
    package = "//" + native.package_name()

    native.constraint_value(
        name = "product",
        constraint_setting = "//product/caliptra_mcu:product",
        visibility = ["//product/caliptra_mcu:__subpackages__"],
    )

    native.platform(
        name = name,
        constraint_values = [":product"],
        flags = flags_from_dict({
            "//product/caliptra_mcu:product_crate": package + ":product_crate",
            "//product/caliptra_mcu:system_config_values": package + ":system_config_values",
        } | flags),
        parents = ["//product/caliptra_mcu/chip:veer"],
        visibility = ["//visibility:public"],
    )

    rust_binary(
        name = "system_config_values_tool",
        srcs = ["//product/caliptra_mcu/tooling:system_config_values.rs"],
        crate_root = "//product/caliptra_mcu/tooling:system_config_values.rs",
        edition = "2024",
        target_compatible_with = ["@platforms//os:linux"],
        deps = [
            ":product_crate",
            "//product/caliptra_mcu/chip/peripherals:mcu_mbox",
            "//product/caliptra_mcu/chip/registers",
            "@rust_caliptra_crates_host//:caliptra-mcu-config",
        ],
    )

    rust_test(
        name = "system_config_values_test",
        crate = ":system_config_values_tool",
        edition = "2024",
        target_compatible_with = ["@platforms//os:linux"],
    )

    native.genrule(
        name = "system_config_values",
        outs = ["system_config_values.txt"],
        cmd = "$(execpath :system_config_values_tool) $@",
        tools = [":system_config_values_tool"],
        visibility = ["//product/caliptra_mcu:__subpackages__"],
    )
