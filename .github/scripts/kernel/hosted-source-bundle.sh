#!/usr/bin/env bash
# Writes the complete corresponding source of the kernel the Windows installers carry (the
# shared core's kernel with Android's options, which dsa-kernel.exe runs) as one tarball, to
# ship beside every release that ships that kernel: the GPL-2.0 asks that the source go with
# the binary.
#
# Usage: hosted-source-bundle.sh --arch x86_64|arm64 <out.tar.gz> <config>
#
# Run it after .github/scripts/kernel/core-build.sh build, which leaves the kernel's source at
# the pinned revision in DSX_KERNEL_SRC. The tarball holds:
#   linux/        Android's common kernel at the revision dsx/kernel/linux/revision names, as
#                 fetched, with no build output
#   dsx-kernel/   dsx/kernel/linux: the architecture (arch/hosted), build.sh and the revision
#   android-options.config  what Android adds to the core's options (dsa/kernel/hosted.config)
#   config        the merged .config the kernel was built with
#   README        how to build the shipped vmlinux again from the above
set -euo pipefail

[[ "${1:-}" == --arch ]] || { echo "usage: hosted-source-bundle.sh --arch x86_64|arm64 <out.tar.gz> <config>" >&2; exit 2; }
arch="${2:?--arch needs x86_64 or arm64}"
out="${3:?usage: hosted-source-bundle.sh --arch x86_64|arm64 <out.tar.gz> <config>}"
config="${4:?the merged .config the kernel was built with}"
case "$arch" in
    x86_64 | arm64) ;;
    *) echo "--arch is x86_64 or arm64, not $arch" >&2; exit 2 ;;
esac

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
src="${DSX_KERNEL_SRC:?DSX_KERNEL_SRC names the kernel checkout core-build.sh setup made}"
revision="$(grep -v '^#' "$repo/dsx/kernel/linux/revision" | tr -d '[:space:]')"
[[ "$(git -C "$src" rev-parse HEAD)" == "$revision" ]] \
    || { echo "$src is not at $revision" >&2; exit 1; }

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
# The source as fetched: the files of the pinned commit, without the architecture the build
# put into it (that is dsx-kernel/arch/hosted) and without .git.
mkdir -p "$stage/linux"
git -C "$src" archive --format=tar HEAD | tar -x -C "$stage/linux"
mkdir -p "$stage/dsx-kernel"
cp -r "$repo/dsx/kernel/linux/arch" "$repo/dsx/kernel/linux/build.sh" \
    "$repo/dsx/kernel/linux/revision" "$stage/dsx-kernel/"
cp "$repo/dsa/kernel/hosted.config" "$stage/android-options.config"
cp "$config" "$stage/config"

cat > "$stage/README" <<README
The kernel Desktop Subsystem for Android runs as a program of the computer (vmlinux, for
$arch), and everything it is built from.

linux/          Android's common kernel at commit $revision
                (https://android.googlesource.com/kernel/common)
dsx-kernel/     the architecture this kernel runs on (arch/hosted), the script that builds it
                and the revision it is written for
android-options.config
                the options Android adds to the architecture's own (arch/hosted/configs/hosted.config)
config          the configuration the shipped kernel was built with

To build the same kernel, with clang, lld and llvm installed:

  cp -r dsx-kernel/arch/hosted linux/arch/hosted
  make -C linux O=\$PWD/out ARCH=hosted LLVM=1 \\
       CLANG_TARGET_FLAGS_hosted=$( [[ "$arch" == arm64 ]] && echo aarch64-linux-gnu || echo x86_64-linux-gnu ) \\
       tinyconfig hosted.config
  cat android-options.config >> out/.config
  make -C linux O=\$PWD/out ARCH=hosted LLVM=1 \\
       CLANG_TARGET_FLAGS_hosted=$( [[ "$arch" == arm64 ]] && echo aarch64-linux-gnu || echo x86_64-linux-gnu ) \\
       olddefconfig vmlinux

config is the result of the first two steps; copying it to out/.config instead gives the
same kernel. dsx-kernel/build.sh does all of this with DSX_KERNEL_SRC=linux,
DSX_KERNEL_ARCH=$arch and DSX_KERNEL_CONFIG=android-options.config.
README

mkdir -p "$(dirname "$out")"
tar -C "$stage" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 \
    -czf "$out" linux dsx-kernel android-options.config config README
ls -l "$out"
