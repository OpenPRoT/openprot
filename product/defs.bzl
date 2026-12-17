# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Shared definitions for crates that run on any pw_kernel target."""

# Compatible with every pw_kernel target defined in this repo; incompatible
# everywhere else (e.g. host). Use this instead of a chip's
# CHIP_COMPATIBLE_WITH or TARGET_COMPATIBLE_WITH for crates that don't depend
# on chip-specific code.
KERNEL_COMPATIBLE_WITH = select({
    "//product/caliptra_mcu/chip:pw_kernel_target": [],
    "//product/earlgrey:target_earlgrey": [],
    "//target/ast10x0:target_ast10x0": [],
    "//conditions:default": ["@platforms//:incompatible"],
})
