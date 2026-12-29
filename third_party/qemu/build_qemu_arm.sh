#!/usr/bin/env bash
# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
#
# Builds qemu-system-arm from a QEMU source tree, for the repository rule in
# arm_i3c.bzl. The build needs ninja, pkg-config and the glib and pixman
# development packages on the host.
set -euo pipefail

if [ "$#" -ne 3 ]; then
    echo "usage: build_qemu_arm.sh <QEMU source> <build directory> <output binary>"
    exit 1
fi

QEMU_ROOT="$1"
BUILD_DIR="$2"
OUT_BINARY="$3"

mkdir -p "$BUILD_DIR"
cd "$BUILD_DIR"

config_log="$PWD/qemu_config.log"
echo "Configuring QEMU (output log in $config_log)..."
if ! "$QEMU_ROOT/configure" \
    --target-list=arm-softmmu \
    --disable-docs \
    --disable-werror \
    &> "$config_log"; then
    echo "Failed (see $config_log)"
    tail -n 20 "$config_log"
    exit 1
fi

build_log="$PWD/qemu_build.log"
echo "Building QEMU (output log in $build_log)..."
if ! ninja qemu-system-arm &> "$build_log"; then
    echo "Failed (see $build_log)"
    tail -n 20 "$build_log"
    exit 1
fi

cp qemu-system-arm "$OUT_BINARY"
