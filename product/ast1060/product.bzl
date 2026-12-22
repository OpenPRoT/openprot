# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0

"""Defines a product of the AST1060 class.

A product is a directory of the class directory. Its BUILD file calls
`ast1060_product` and defines the product's crate, `:product_crate`.

The product crate has the crate name `ast1060_product`. It exports
`SYS_TICK_HZ`, the rate of the clock that drives SysTick in Hz, as a `u32`.
"""

load("@pigweed//pw_build:merge_flags.bzl", "flags_from_dict")

def ast1060_product(name):
    """Defines the Bazel platform of a product.

    Defines these targets:

    - `<name>`: the product's Bazel platform. Name the product after its
      directory, so that the platform is `//product/ast1060/<name>`.
    - `product`: the product's value of the `//product/ast1060:product`
      constraint, for a `select()`.

    Args:
        name: Name of the product.
    """
    native.constraint_value(
        name = "product",
        constraint_setting = "//product/ast1060:product",
        visibility = ["//product/ast1060:__subpackages__"],
    )

    native.platform(
        name = name,
        constraint_values = [":product"],
        flags = flags_from_dict({
            "//product/ast1060:product_crate": "//{}:product_crate".format(native.package_name()),
        }),
        parents = ["//product/ast1060/chip:ast1060"],
        visibility = ["//visibility:public"],
    )
