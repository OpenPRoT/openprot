#!/usr/bin/env bash
# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
#
# Builds the OpenBMC `core-image-minimal` image for QEMU `ast2600-evb` with the
# `meta-openprot` layer: a kernel with the AST2600 I3C controller turned on and
# a device node for private I3C transfers. See meta-openprot/README.md.
#
# Usage: third_party/openbmc/build_image.sh
#
# Environment:
#   OPENBMC_DIR     where OpenBMC is cloned and built
#                   (default: ${XDG_CACHE_HOME:-$HOME/.cache}/openprot/openbmc)
#   OPENBMC_COMMIT  the OpenBMC commit to build (default: the pinned one)
#
# The build needs about 45 GB of disk and took about 1 hour 15 minutes on 16
# cores. OpenBMC's host prerequisites apply: see its README.
set -euo pipefail

PINNED_COMMIT=f64d1417738ea330e0e36719642e76e117fcb1c4
REMOTE=https://github.com/openbmc/openbmc.git
MIN_FREE_GB=50

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
layer="$here/meta-openprot"
dir=${OPENBMC_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/openprot/openbmc}
commit=${OPENBMC_COMMIT:-$PINNED_COMMIT}

mkdir -p "$dir"
free_gb=$(df -Pk "$dir" | awk 'NR == 2 { print int($4 / 1048576) }')
if [ "$free_gb" -lt "$MIN_FREE_GB" ]; then
    echo "warning: $free_gb GB free in $dir, the build needs about 45 GB" >&2
fi

# Fetch only the commit that is built.
if [ ! -d "$dir/.git" ]; then
    git -C "$dir" init -q
    git -C "$dir" remote add origin "$REMOTE"
    git -C "$dir" fetch --depth 1 origin "$commit"
    git -C "$dir" checkout -q FETCH_HEAD
elif [ "$(git -C "$dir" rev-parse HEAD)" != "$commit" ]; then
    echo "warning: $dir is at $(git -C "$dir" rev-parse --short HEAD), not $commit; building what is there" >&2
fi

cd "$dir"
# `setup` creates build/evb-ast2600 with the default configuration for the
# machine and puts the shell in it; it is meant to be sourced.
set +u
# shellcheck disable=SC1091
. ./setup evb-ast2600 > /dev/null
set -u

if ! bitbake-layers show-layers 2> /dev/null | grep -q meta-openprot; then
    bitbake-layers add-layer "$layer"
fi

# Settings for a test image that runs on QEMU only: the image is signed with
# the public key of the OpenBMC tree, root has no password, and the serial
# console logs in by itself.
conf=conf/local.conf
add_setting() {
    grep -qxF "$1" "$conf" || echo "$1" >> "$conf"
}
add_setting 'ALLOW_INSECURE_SIGNING = "1"'
add_setting 'EXTRA_IMAGE_FEATURES += "empty-root-password allow-empty-password allow-root-login serial-autologin-root"'
add_setting 'IMAGE_INSTALL:append = " openprot-i3c-tool"'

bitbake core-image-minimal

deploy="$dir/build/evb-ast2600/tmp/deploy/images/evb-ast2600"
echo
echo "Image: $deploy/core-image-minimal-evb-ast2600.static.mtd"
