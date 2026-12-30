#!/usr/bin/env bash
# Licensed under the Apache-2.0 license
#
# Builds the release targets in checkout $1 exactly as release.yml does and
# copies their output files to directory $2. Used by reproducibility.yml.
#
# Requires RELEASE_PLATFORM and RELEASE_TARGETS in the environment.

set -euo pipefail

src="$1"
out="$2"
: "${RELEASE_PLATFORM:?}" "${RELEASE_TARGETS:?}"

mkdir -p "${out}"
cd "${src}"

bazel --nosystem_rc --nohome_rc build \
    --config=release \
    --platforms="${RELEASE_PLATFORM}" \
    ${RELEASE_TARGETS}

bazel --nosystem_rc --nohome_rc cquery \
    --config=release \
    --platforms="${RELEASE_PLATFORM}" \
    --output=files \
    ${RELEASE_TARGETS} \
  | sort -u > "${out}.paths"

if [ ! -s "${out}.paths" ]; then
  echo "::error::No output files found for ${RELEASE_TARGETS}"
  exit 1
fi
while read -r f; do
  cp -L "$f" "${out}/"
done < "${out}.paths"

(cd "${out}" && sha256sum -- *)

# The target must not reach the non-hermetic Earlgrey signing repos (they read
# $HOME), the pip repo, the locally built QEMU, or the HSM and Caliptra repos.
# The labels go to a file first so a failing bazel call fails the script
# instead of looking like "no matches".
BAD='(^|@@?)//product/earlgrey|nonhermetic|openprot_python_deps|qemu_opentitan|cloud_kms|caliptra'
bazel --nosystem_rc --nohome_rc cquery \
    --config=release \
    --platforms="${RELEASE_PLATFORM}" \
    --output=label \
    "deps(${RELEASE_TARGETS// /+})" > "${out}.closure-labels.txt"
if grep -Ei "${BAD}" "${out}.closure-labels.txt"; then
  echo "::error::The closure reaches a non-hermetic or out-of-scope repo"
  exit 1
fi
# `caliptra_deps+` itself is always present (it is a local_path_override module
# in MODULE.bazel), so only match the repos its extensions fetch
# (`caliptra_deps++...`).
ls "$(bazel --nosystem_rc --nohome_rc info output_base)/external" \
  > "${out}.fetched-repos.txt"
if grep -Ei 'nonhermetic|qemu_opentitan|cloud_kms|openprot_python_deps|caliptra_deps\+\+' "${out}.fetched-repos.txt"; then
  echo "::error::The build fetched a non-hermetic or out-of-scope repo"
  exit 1
fi

# Free disk before the next build; the runner has limited space.
bazel --nosystem_rc --nohome_rc clean --expunge
