# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0

"""Defines a product of the Earl Grey class.

A product is a directory of the class directory. Its BUILD file calls
`earlgrey_product` and defines the product's crate, `:product_crate`.

The product crate has the crate name `earlgrey_product`. It exports the rates
in Hz of the product's clocks, as `u64`:

- `SYSTEM_CLOCK_HZ`, the system clock, which is also the rate of `mtime`.
- `PERIPHERAL_CLOCK_HZ`, the peripheral clock.
- `HI_SPEED_PERIPHERAL_CLOCK_HZ`, the high-speed peripheral clock.
- `AON_CLOCK_HZ`, the always-on clock.
"""

load("@pigweed//pw_build:merge_flags.bzl", "flags_from_dict")

def earlgrey_product(name, flags = {}):
    """Defines the Bazel platform of a product.

    Defines these targets:

    - `<name>`: the product's Bazel platform. Name the product after its
      directory, so that the platform is `//product/earlgrey/<name>`.
    - `product`: the product's value of the `//product/earlgrey:product`
      constraint, for a `select()`.

    Args:
        name: Name of the product.
        flags: Dict of flags that the platform sets besides those of the chip's
            platform and the one that selects this product's crate.
    """
    package = "//" + native.package_name()

    native.constraint_value(
        name = "product",
        constraint_setting = "//product/earlgrey:product",
        visibility = ["//product/earlgrey:__subpackages__"],
    )

    native.platform(
        name = name,
        constraint_values = [":product"],
        flags = flags_from_dict({
            "//product/earlgrey:product_crate": package + ":product_crate",
        } | flags),
        parents = ["//product/earlgrey/chip:earlgrey"],
        visibility = ["//visibility:public"],
    )
