# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Shared definitions for crates that run on any pw_kernel target."""

# Compatible with every pw_kernel target, which are the bare-metal platforms;
# incompatible everywhere else (e.g. host). Use this instead of a chip's
# CHIP_COMPATIBLE_WITH or TARGET_COMPATIBLE_WITH for crates that don't depend
# on chip-specific code. It names no chip, so that shared code does not depend
# on a class directory.
KERNEL_COMPATIBLE_WITH = select({
    "@platforms//os:none": [],
    "//conditions:default": ["@platforms//:incompatible"],
})
