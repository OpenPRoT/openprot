# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Common definitions used by all earlgrey targets.
"""

load("@pigweed//pw_kernel/tooling:system_image.bzl", "system_image")
load("//product:unittest_image.bzl", "unittest_image")

TARGET_COMPATIBLE_WITH = select({
    "//product/earlgrey/chip:target_earlgrey": [],
    "//conditions:default": ["@platforms//:incompatible"],
})

# The products of the class. Each is a directory of this name, whose BUILD file
# calls `earlgrey_product`.
PRODUCTS = [
    "fpga",
    "qemu",
    "silicon",
    "verilator",
]

# The product whose image `:<name>` is in a build that is not for a product,
# such as a build for the build machine.
_DEFAULT_PRODUCT = "silicon"

def earlgrey_system_image(name, visibility = None, tags = None, **kwargs):
    """Defines a Pigweed `system_image` for each product.

    `<name>_<product>` is the image built for the product's Bazel platform.
    `<name>` is the image of the product the build is for, or the silicon's in
    a build that is not for a product.

    Args:
        name: Name of the image.
        visibility: Visibility of the targets.
        tags: Tags of the targets.
        **kwargs: Arguments of `system_image`.
    """
    _earlgrey_images(system_image, name, visibility, tags, **kwargs)

def earlgrey_unittest_image(name, visibility = None, tags = None, **kwargs):
    """Like `earlgrey_system_image`, but wraps the kernel with `unittest_image` so `#[unittest::test]` cases are compiled in."""
    _earlgrey_images(unittest_image, name, visibility, tags, **kwargs)

def _earlgrey_images(image_rule, name, visibility, tags, **kwargs):
    """Defines `<name>_<product>` with `image_rule` for each product, and the `<name>` alias."""
    for product in PRODUCTS:
        image_rule(
            name = "{}_{}".format(name, product),
            platform = "//product/earlgrey/" + product,
            # A wildcard build only builds the images of the default product.
            # Those of the other products are built when something names them.
            tags = (tags or []) + ([] if product == _DEFAULT_PRODUCT else ["manual"]),
            visibility = visibility,
            **kwargs,
        )

    def by_product(suffix = ""):
        choices = {
            "//product/earlgrey/{}:product".format(product): ":{}_{}{}".format(name, product, suffix)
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
