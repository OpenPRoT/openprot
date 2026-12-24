# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""QEMU with an I3C target mode for the AST1060, built from source.

Upstream QEMU at a pinned commit, with the patches in `patches/` on top. They add
a target mode to the DesignWare I3C core, an `i3c-socket` controller device so a
program on the host can play the I3C controller of the AST1060 under QEMU, and an
`i3c-proxy-target` device that carries the I3C bus of one QEMU process to
another. The build needs the host packages that `third_party/qemu/README.md`
lists.
"""

load("@bazel_tools//tools/build_defs/repo:git.bzl", "git_repository")

# A full QEMU build took about 2 minutes on a 16-core machine, so the repository rule gets an hour for slower hosts.
_BUILD_TIMEOUT_SECONDS = 3600

_PATCHES = [
    Label("//third_party/qemu/patches:0001-hw-i3c-add-a-target-mode-to-the-DW-I3C-core-and-an-I.patch"),
    Label("//third_party/qemu/patches:0002-hw-i3c-match-the-Caliptra-socket-and-the-DW-databook.patch"),
    Label("//third_party/qemu/patches:0003-hw-i3c-dw-i3c-ignore-the-parity-bit-of-a-dynamic-add.patch"),
    Label("//third_party/qemu/patches:0004-hw-i3c-add-a-target-that-forwards-to-another-QEMU-pr.patch"),
]

def _qemu_arm_i3c_build_impl(rctx):
    src_root = rctx.path(rctx.attr.src).dirname
    res = rctx.execute(
        [
            rctx.path(rctx.attr._build_script),
            src_root,
            rctx.path("build"),
            rctx.path("qemu-system-arm"),
        ],
        quiet = False,
        timeout = _BUILD_TIMEOUT_SECONDS,
    )
    if res.return_code != 0:
        fail("Failed to build QEMU:\n" + res.stdout + res.stderr)
    rctx.file("BUILD.bazel", """\
package(default_visibility = ["//visibility:public"])

exports_files(["qemu-system-arm"])
""")

_qemu_arm_i3c_build = repository_rule(
    implementation = _qemu_arm_i3c_build_impl,
    attrs = {
        "src": attr.label(
            doc = "A file at the root of the QEMU source repository.",
        ),
        "_build_script": attr.label(
            default = ":build_qemu_arm.sh",
            executable = True,
            cfg = "exec",
        ),
    },
)

def _qemu_arm_i3c_repos():
    # Upstream QEMU (the merge of tag `pull-hex-20261216`) plus the patches. The
    # patches are the commits of branch `i3c-target-mode` of
    # `EnmanuelParache/qemu` on top of this commit.
    git_repository(
        name = "qemu_arm_i3c_src",
        remote = "https://github.com/qemu/qemu.git",
        commit = "7d4a0db378a08964c9926612835471bc32e33b29",
        patches = _PATCHES,
        patch_args = ["-p1"],
        build_file_content = """exports_files(["configure"])""",
    )
    _qemu_arm_i3c_build(
        name = "qemu_arm_i3c",
        src = "@qemu_arm_i3c_src//:configure",
    )

qemu_arm_i3c = module_extension(
    implementation = lambda _: _qemu_arm_i3c_repos(),
)
