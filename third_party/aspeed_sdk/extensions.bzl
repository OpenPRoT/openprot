# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""The prebuilt OpenBMC image of the ASPEED SDK, for QEMU `ast2600-evb`.

The image is the QEMU test image of release v11.01 of `AspeedTech-BMC/openbmc`.
QEMU's own functional tests pin the same file. It is fetched only by the targets
that name it, and `third_party/aspeed_sdk/README.md` says how to use it.
"""

load("@bazel_tools//tools/build_defs/repo:http.bzl", "http_archive")

aspeed_sdk = module_extension(
    implementation = lambda _: _aspeed_sdk_repos(),
)

def _aspeed_sdk_repos():
    http_archive(
        name = "aspeed_sdk_ast2600",
        build_file_content = """exports_files(["image-bmc"])""",
        url = "https://github.com/AspeedTech-BMC/openbmc/releases/download/v11.01/ast2600-default-image.tar.gz",
        strip_prefix = "ast2600-default-image",
        sha256 = "3c5b4d4ccf27b0d208a073f98426db54cd751b96143180cd15df1a83978f832c",
    )
