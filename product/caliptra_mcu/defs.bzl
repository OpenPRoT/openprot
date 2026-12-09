# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0

"""Common definitions used by all veer targets.
"""

load("@pigweed//pw_kernel/tooling:system_image.bzl", "system_image")
load("//product:unittest_image.bzl", "unittest_image")
load("//product/caliptra_mcu/tooling:caliptra_runner.bzl", "caliptra_mcu_image")

TARGET_COMPATIBLE_WITH = select({
    "//product/caliptra_mcu/chip:target_veer": [],
    "//conditions:default": ["@platforms//:incompatible"],
})

def veer_system_config(name, src, **kwargs):
    """Renders a pw_kernel system config for the selected target type.

    `src` is a system config template containing `@KERNEL_FLASH_START@`,
    `@KERNEL_RAM_START@`, `@LARGE_KERNEL_RAM_START@`, `@MCI_BASE@`,
    `@MBOX_BASE@`, `@SOC_IFC_BASE@`,
    `@I3C_BASE@`, `@HANDOFF_BASE@`, `@STAGING_BASE@`, `@PRIMARY_FLASH_CTRL@`,
    `@SECONDARY_FLASH_CTRL@` and/or the
    placeholders for the MCU mailboxes (`@MCU_MBOX0_BASE@`,
    `@MCU_MBOX0_CSR_BASE@`, `@MCU_MBOX0_SRAM_SIZE@` and the same for mailbox
    1). They are
    filled in from upstream caliptra-mcu-sw's EMULATOR_MEMORY_MAP /
    FPGA_MEMORY_MAP and the flash controller addresses by
    //product/caliptra_mcu/tooling:render_system_config. The output is `<name>.json5`.
    """
    tool = "//product/caliptra_mcu/tooling:render_system_config"
    cmd = "$(execpath {}) {{}} $(execpath {}) $@".format(tool, src)
    native.genrule(
        name = name,
        srcs = [src],
        outs = [name + ".json5"],
        cmd = select({
            "//product/caliptra_mcu:ast1080": cmd.format("ast1080"),
            "//product/caliptra_mcu:fpga": cmd.format("fpga"),
            "//conditions:default": cmd.format("emulator"),
        }),
        tools = [tool],
        **kwargs
    )

def veer_system_image(name, visibility = None, tags = None, soc_images = None, **kwargs):
    """Defines a Pigweed `system_image` plus its signed `<name>_image_emulator` and `<name>_image_fpga` `caliptra_mcu_image` targets.

    Args:
        name: Name of the `system_image`.
        visibility: Visibility of the targets.
        tags: Tags of the targets.
        soc_images: SoC images for the SoC manifests, as a dict from an
            interface (`"emulator"` or `"fpga"`) to the `soc_images` of that
            interface's `caliptra_mcu_image`.
        **kwargs: Arguments of `system_image`.
    """
    system_image(
        name = name,
        tags = tags,
        visibility = visibility,
        **kwargs
    )
    _veer_mcu_images(name, visibility, tags, soc_images)

def veer_unittest_image(name, visibility = None, tags = None, **kwargs):
    """Like `veer_system_image`, but wraps the kernel with `unittest_image` so `#[unittest::test]` cases are compiled in."""
    unittest_image(
        name = name,
        tags = tags,
        visibility = visibility,
        **kwargs
    )
    _veer_mcu_images(name, visibility, tags)

def _veer_mcu_images(name, visibility, tags, soc_images = None):
    """Defines the signed `<name>_image_emulator` and `<name>_image_fpga` targets for image `:<name>`."""
    soc_images = soc_images or {}
    for interface in ["emulator", "fpga"]:
        caliptra_mcu_image(
            name = "{}_image_{}".format(name, interface),
            image = ":" + name,
            interface = interface,
            soc_images = soc_images.get(interface, {}),
            tags = tags,
            visibility = visibility,
        )
