# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0

"""Common definitions used by all veer targets.
"""

load("@pigweed//pw_kernel/tooling:system_image.bzl", "system_image")
load("//product:unittest_image.bzl", "unittest_image")
load("//product/caliptra_mcu/tooling:caliptra_runner.bzl", "INTERFACES", "caliptra_mcu_image")

CHIP_COMPATIBLE_WITH = select({
    "//product/caliptra_mcu/chip:pw_kernel_target": [],
    "//conditions:default": ["@platforms//:incompatible"],
})

# The products of the class. Each is a directory of this name, whose BUILD file
# calls `caliptra_mcu_product`.
PRODUCTS = [
    "ast1080",
    "emulator",
    "fpga",
]

# The product whose image `:<name>` is in a build that is not for a product,
# such as a build for the build machine.
_DEFAULT_PRODUCT = "emulator"

def veer_system_config(name, src, **kwargs):
    """Renders a pw_kernel system config for the product the build is for.

    `src` is a system config template containing `@KERNEL_FLASH_START@`,
    `@KERNEL_RAM_START@`, `@LARGE_KERNEL_RAM_START@`, `@MCI_BASE@`,
    `@MBOX_BASE@`, `@SOC_IFC_BASE@`,
    `@I3C_BASE@`, `@HANDOFF_BASE@`, `@STAGING_BASE@`, `@PRIMARY_FLASH_CTRL@`,
    `@SECONDARY_FLASH_CTRL@` and/or the
    placeholders for the MCU mailboxes (`@MCU_MBOX0_BASE@`,
    `@MCU_MBOX0_CSR_BASE@`, `@MCU_MBOX0_SRAM_SIZE@` and the same for mailbox
    1). //product/caliptra_mcu/tooling:render_system_config fills them in from
    the product's `system_config_values`, which come from the memory map and
    the other values in the product's crate. The output is `<name>.json5`.
    """
    tool = "//product/caliptra_mcu/tooling:render_system_config"
    values = "//product/caliptra_mcu:system_config_values"
    native.genrule(
        name = name,
        srcs = [
            src,
            values,
        ],
        outs = [name + ".json5"],
        cmd = "$(execpath {}) $(execpath {}) $(execpath {}) $@".format(tool, values, src),
        tools = [tool],
        **kwargs,
    )

def veer_system_image(name, visibility = None, tags = None, soc_images = None, **kwargs):
    """Defines a Pigweed `system_image` for each product, and the signed images that the tests boot.

    `<name>_<product>` is the image built for the product's Bazel platform.
    `<name>` is the image of the product the build is for, or the emulator's in
    a build that is not for a product. `<name>_image_emulator` and
    `<name>_image_fpga` are `caliptra_mcu_image` targets.

    Args:
        name: Name of the image.
        visibility: Visibility of the targets.
        tags: Tags of the targets.
        soc_images: SoC images for the SoC manifests, as a dict from an
            interface (`"emulator"` or `"fpga"`) to the `soc_images` of that
            interface's `caliptra_mcu_image`.
        **kwargs: Arguments of `system_image`.
    """
    _veer_images(system_image, name, visibility, tags, soc_images, **kwargs)

def veer_unittest_image(name, visibility = None, tags = None, **kwargs):
    """Like `veer_system_image`, but wraps the kernel with `unittest_image` so `#[unittest::test]` cases are compiled in."""
    _veer_images(unittest_image, name, visibility, tags, **kwargs)

def _veer_images(image_rule, name, visibility, tags, soc_images = None, **kwargs):
    """Defines `<name>_<product>` with `image_rule` for each product, the `<name>` alias and the signed images."""
    for product in PRODUCTS:
        image_rule(
            name = "{}_{}".format(name, product),
            platform = "//product/caliptra_mcu/" + product,
            # A wildcard build only builds the images of the default product.
            # Those of the other products are built when something names them.
            tags = (tags or []) + ([] if product == _DEFAULT_PRODUCT else ["manual"]),
            visibility = visibility,
            **kwargs,
        )

    def by_product(suffix = ""):
        choices = {
            "//product/caliptra_mcu/{}:product".format(product): ":{}_{}{}".format(name, product, suffix)
            for product in PRODUCTS
        }
        choices["//conditions:default"] = ":{}_{}{}".format(name, _DEFAULT_PRODUCT, suffix)
        return select(choices)

    native.alias(
        name = name,
        actual = by_product(),
        tags = tags,
        visibility = visibility,
    )
    if kwargs.get("apps"):
        # `system_image` compiles the apps of an image in `<image>.apps`.
        native.alias(
            name = name + ".apps",
            actual = by_product(".apps"),
            tags = (tags or []) + ["manual"],
            visibility = ["//visibility:private"],
        )

    soc_images = soc_images or {}
    for interface in INTERFACES:
        caliptra_mcu_image(
            name = "{}_image_{}".format(name, interface),
            image = ":{}_{}".format(name, interface),
            interface = interface,
            soc_images = soc_images.get(interface, {}),
            tags = tags,
            visibility = visibility,
        )
