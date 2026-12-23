#!/usr/bin/env bash
# Fetches the kernel's source at the pinned revision, puts this folder's architecture into
# it, and builds as far as the stage asked for:
#
#   build.sh config    the configuration (tinyconfig for this architecture)
#   build.sh prepare   also the headers every file is compiled against
#   build.sh vmlinux   also the kernel itself
#
# DSX_KERNEL_ARCH names the processor the kernel is built for, which is the host's own: x86_64
# (the default) or arm64. DSX_KERNEL_SRC names a checkout to use as it is (nothing is fetched,
# and only arch/hosted in it is replaced). DSX_KERNEL_OUT names the output folder, by default
# out for x86_64 and out-arm64 for arm64. DSX_KERNEL_TEST_INIT=1 puts the test program of that
# processor (tests/init.S, tests/init_arm64.S) into the kernel as its first program, /init, and
# the name of another such file puts that one in. DSX_KERNEL_CONFIG names a file of options
# that one guest needs on top of the ones every guest has. DSX_KERNEL_HOST=macos builds the kernel
# for macOS on Apple silicon (arm64 only): the patches in macos/ are applied to a checkout of its
# own (src-macos), and macos/macos.config is added, so the other hosts' kernels stay as they are.
set -euo pipefail

stage="${1:-vmlinux}"
case "$stage" in
    config | prepare | vmlinux) ;;
    *)
        echo "usage: build.sh [config|prepare|vmlinux]" >&2
        exit 2
        ;;
esac

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
revision="$(grep -v '^#' "$here/revision" | tr -d '[:space:]')"
work="$repo/.scratch/kernel-core/$revision"
case "${DSX_KERNEL_HOST:-}" in
    '') host_src=src host_out= ;;
    macos)
        if [[ "${DSX_KERNEL_ARCH:-}" != arm64 ]]; then
            echo "a kernel for macOS is built for arm64 (DSX_KERNEL_ARCH=arm64)" >&2
            exit 2
        fi
        host_src=src-macos host_out=-macos
        ;;
    *)
        echo "DSX_KERNEL_HOST is macos or empty, not $DSX_KERNEL_HOST" >&2
        exit 2
        ;;
esac
src="${DSX_KERNEL_SRC:-$work/$host_src}"
# The processor decides the compiler's target. Which code of arch/hosted is built follows from
# that target (HOSTED_ARM64 in its Kconfig), so the two never disagree.
case "${DSX_KERNEL_ARCH:-x86_64}" in
    x86_64) target=x86_64-linux-gnu test_init=init.S out="${DSX_KERNEL_OUT:-$work/out}" ;;
    arm64) target=aarch64-linux-gnu test_init=init_arm64.S out="${DSX_KERNEL_OUT:-$work/out-arm64$host_out}" ;;
    *)
        echo "DSX_KERNEL_ARCH is x86_64 or arm64, not $DSX_KERNEL_ARCH" >&2
        exit 2
        ;;
esac

if [[ -z "${DSX_KERNEL_SRC:-}" && ! -e "$src/Makefile" ]]; then
    echo "fetching $revision into $src" >&2
    mkdir -p "$src"
    git -C "$src" init -q
    git -C "$src" fetch -q --depth 1 https://android.googlesource.com/kernel/common "$revision"
    git -C "$src" checkout -q FETCH_HEAD
fi

if [[ -n "${DSX_KERNEL_HOST:-}" ]]; then
    # Each patch once: one the checkout already has is left as it is.
    for patch in "$here/$DSX_KERNEL_HOST"/*.patch; do
        if ! git -C "$src" apply --reverse --check "$patch" 2>/dev/null; then
            git -C "$src" apply "$patch"
        fi
    done
fi

rm -rf "$src/arch/hosted"
cp -r "$here/arch/hosted" "$src/arch/hosted"

mkdir -p "$out"
# The kernel's list of compiler targets has an entry for each architecture it knows, read
# before the architecture's own Makefile. This one's entry is given here instead.
flags=(-C "$src" "O=$out" ARCH=hosted LLVM=1 CLANG_TARGET_FLAGS_hosted=$target "-j$(nproc)")
# The smallest configuration, and on top of it what this kernel needs to be worked on.
make -s "${flags[@]}" tinyconfig hosted.config
# An option whose needs are not met is dropped without a word.
check_kept() {
    local option missed=0
    while read -r option; do
        case "$option" in
            CONFIG_*) grep -qxF "$option" "$out/.config" && continue ;;
            # One that cannot be on is not named at all.
            *) option="${option#\# }"
               option="${option%% *}"
               grep -q "^$option=" "$out/.config" || continue
               option="$option off" ;;
        esac
        echo "the kernel's configuration did not keep $option" >&2
        missed=1
    done < <(grep -E '^(CONFIG_|# CONFIG_.* is not set$)' <(tr -d '\r' < "$1"))
    [[ "$missed" == 0 ]] || exit 1
}
check_kept "$here/arch/hosted/configs/hosted.config"
if [[ -n "${DSX_KERNEL_HOST:-}" ]]; then
    cat "$here/$DSX_KERNEL_HOST/$DSX_KERNEL_HOST.config" >> "$out/.config"
    make -s "${flags[@]}" olddefconfig
    check_kept "$here/$DSX_KERNEL_HOST/$DSX_KERNEL_HOST.config"
fi
if [[ -n "${DSX_KERNEL_CONFIG:-}" ]]; then
    # An option given twice takes its last value.
    cat "$DSX_KERNEL_CONFIG" >> "$out/.config"
    make -s "${flags[@]}" olddefconfig
    check_kept "$DSX_KERNEL_CONFIG"
fi
if [[ -n "${DSX_KERNEL_TEST_INIT:-}" ]]; then
    # A kernel carries its first files inside itself. The test kernel's are one program.
    program="$DSX_KERNEL_TEST_INIT"
    [[ "$program" == 1 ]] && program="$here/tests/$test_init"
    mkdir -p "$out/test-init"
    clang --target=$target -nostdlib -static -fuse-ld=lld \
        -o "$out/test-init/init" "$program"
    # With the console's node, as a guest's own first files have it: the kernel opens it for
    # the program before running it.
    printf 'dir /dev 0755 0 0\ndir /proc 0755 0 0\ndir /dev/pts 0755 0 0\ndir /host 0755 0 0\nnod /dev/console 0600 0 0 c 5 1\nfile /init %s 0755 0 0\n' \
        "$out/test-init/init" > "$out/test-init/files"
    "$src/scripts/config" --file "$out/.config" \
        --set-str INITRAMFS_SOURCE "$out/test-init/files"
    make -s "${flags[@]}" olddefconfig
fi
echo "configured: $out/.config" >&2
[[ "$stage" == config ]] && exit 0

make -s "${flags[@]}" prepare
[[ "$stage" == prepare ]] && exit 0

# DSX_KERNEL_KEEP_GOING: go on past a file that does not compile, to see every error at once.
make -s ${DSX_KERNEL_KEEP_GOING:+-k} "${flags[@]}" vmlinux
echo "built: $out/vmlinux" >&2
