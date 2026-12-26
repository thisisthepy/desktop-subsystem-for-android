#!/usr/bin/env bash
# Checks that a Linux package cannot be made without a program an installed DSA starts, or without
# the kernel Android runs with, in the package's own list of files and named by its configuration.
# Stand-in programs are packaged by the real script. The .rpm and
# the real programs are checked by the same script in .github/actions/linux-packages, for the
# package test and every release.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
build="$root/subsystems/dsa/host/platform/linux/packaging/build-packages.sh"
check="$root/.github/scripts/release/check-linux-package-kernel.sh"
action="$root/.github/actions/linux-packages/action.yml"
packaging="$root/subsystems/dsa/host/platform/linux/packaging"

fail() {
    echo "fr48 Linux package's kernel: $*" >&2
    exit 1
}

# Every package, tested or released, is built by this action, which checks what it built.
grep -Fq 'check-linux-package-kernel.sh --arch "$ARCH" "$OUT"/*.deb "$OUT"/*.rpm' "$action" \
    || fail "the built packages are not checked"

# fr15_every_program_of_the_linux_host_is_one_the_package_must_have
# A new program is added to the list the package is held to.
# dsa-notice is not one of them: Windows starts it before a process is ended, and Linux has nothing
# that would.
made="$(for manifest in host/platform/linux host/platform/linux/settings host/kernel host/cli; do
    sed -n '/^\[\[bin\]\]/,/^$/s/^name = "\(.*\)"\r\{0,1\}$/\1/p' "$root/subsystems/dsa/$manifest/Cargo.toml"
done | grep -vx 'dsa-notice' | sort)"
[[ "$made" == "$(tr -d '\r' < "$packaging/programs" | sort)" ]] \
    || fail "packaging/programs is not the list of the Linux host's programs: $made"

# x_fr7_the_service_attaches_the_containers_guard_itself
# dsx-process-guard is not in the package on purpose. It is the small privileged program that keeps
# Android's container from the host's own services for a service without the privilege to do it.
# DSA's service has that privilege and does it itself, so nothing would ever start the program. A
# service that lost either capability would leave Android without a network, with no program to help.
unit="$packaging/systemd/dsa-hostd.service"
for capability in CAP_NET_ADMIN CAP_BPF; do
    grep -Eq "^CapabilityBoundingSet=.*\b$capability\b" "$unit" \
        || fail "the service has no $capability, so it needs dsx-process-guard, which no package has"
done
if grep -q '^User=' "$unit"; then
    fail "the service is not root, so it needs dsx-process-guard, which no package has"
fi

if [[ "$(uname -s)" != Linux ]]; then
    echo "fr48 Linux package's kernel: a package is built on Linux only"
    exit 0
fi

case "$(uname -m)" in
    x86_64) arch=amd64; own='\x3e'; other='\xb7' ;;
    aarch64) arch=arm64; own='\xb7'; other='\x3e' ;;
    *) fail "no package is made for $(uname -m)" ;;
esac

scratch="$(mktemp -d "${TMPDIR:-/tmp}/fr48-package.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT

# The header of a program for processor $1 that names no loader.
static_program() {
    printf '\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00'
    printf "$1"'\x00\x01\x00\x00\x00'
    head -c 28 /dev/zero
    printf '\x40\x00\x38\x00\x00\x00\x40\x00\x00\x00\x00\x00'
}

# The line a C library $1 leaves in a program it is inside of.
c_library() { printf 'GNU C Library (Ubuntu GLIBC %s-0ubuntu8.6) stable release version %s.\n' "$1" "$1"; }

bin="$scratch/bin"
geodata="$scratch/geodata"
mkdir "$bin" "$geodata"
# A program that loads the computer's libraries, as the others are.
loading="$(readlink -f "$(type -P true)")"
restore() {
    while read -r program; do install -m 0755 "$loading" "$bin/$program"; done < "$packaging/programs"
    { static_program "$own"; c_library 2.39; } > "$bin/dsa-process"
    chmod 0755 "$bin/dsa-process"
    static_program "$own" > "$scratch/vmlinux"
}
for file in address-boundaries.bin NOTICE.txt; do echo stand-in > "$geodata/$file"; done

# The runner may have no gettext, and the translations are not what this checks.
mkdir "$scratch/tools"
printf '#!/bin/sh\n: > "$3"\n' > "$scratch/tools/msgfmt"
chmod 0755 "$scratch/tools/msgfmt"
PATH="$scratch/tools:$PATH"

package() {
    rm -rf "$scratch/out"
    "$build" --bin-dir "$bin" --version 1.3.0 --out "$scratch/out" --arch "$arch" --no-rpm --no-repo \
        --hosted-kernel "$scratch/vmlinux" \
        --geodata-dir "$geodata" --image-list-url https://example.invalid/hosted-images.json \
        --trusted-key "$(printf '0%.0s' {1..64})" > "$scratch/log" 2>&1
}
deb="$scratch/out/desktop-subsystem-for-android_1.3.0_$arch.deb"

# fr48_the_package_carries_the_programs_and_the_kernel_its_configuration_names
restore
package || fail "the package was not made: $(cat "$scratch/log")"
dpkg-deb --contents "$deb" | awk '{ print $6 }' > "$scratch/contents"
for path in bin/dsa-kernel bin/dsa-process kernel/vmlinux installed-package.json; do
    grep -Fxq "./usr/lib/dsa/$path" "$scratch/contents" || fail "the package has no $path"
done
"$check" --arch "$arch" "$deb" >/dev/null || fail "a complete package was refused"
# An upgrade keeps an edited configuration and replaces the record.
dpkg-deb --ctrl-tarfile "$deb" | tar -xO ./conffiles > "$scratch/conffiles"
grep -Fxq /etc/dsa/dsa-hostd.json "$scratch/conffiles" || fail "an upgrade replaces the user's configuration"
if grep -Fq installed-package.json "$scratch/conffiles"; then
    fail "an upgrade would keep an older package's record"
fi

# fr15_an_upgrade_takes_the_vms_configuration_file_away
# dpkg leaves a configuration file the new package no longer has, unless all three scripts ask its
# helper. The upgrade itself is run in the Linux package test, for the .rpm in a bare Fedora
# container. That has no runuser and may lack the others, so only what runs under systemd uses one.
upgrade_check="$root/.github/scripts/release/check-linux-package-upgrade.sh"
if sed -e '/^ *#/d' -e '/^    if service_runs; then/,/^    fi/d' "$upgrade_check" \
    | grep -En '(^|[ (|])(runuser|su|sudo|find|ps|jq|awk) '; then
    fail "the upgrade check uses a command a bare Fedora may not have"
fi
if grep -Fxq /etc/apparmor.d/dsa-vm "$scratch/conffiles"; then fail "the package still has the VM's profile"; fi
for script in preinst postinst postrm; do
    dpkg-deb --ctrl-tarfile "$deb" | tar -xO "./$script" > "$scratch/$script"
    sh -n "$scratch/$script" || fail "$script is not a script"
    grep -Fxq 'dpkg-maintscript-helper rm_conffile /etc/apparmor.d/dsa-vm -- "$@"' "$scratch/$script" \
        || fail "$script does not take the VM's profile away"
done

# fr48_no_package_is_made_without_one_of_them
mapfile -t needed < "$packaging/programs"
for missing in "${needed[@]/#/$bin/}" "$scratch/vmlinux"; do
    restore
    rm "$missing"
    if package; then fail "a package was made without $(basename "$missing")"; fi
    grep -Fq "$(basename "$missing")" "$scratch/log" || fail "what is missing is not named: $(cat "$scratch/log")"
done

# fr15_a_built_package_without_a_program_it_starts_is_refused
restore
package || fail "the package was not made: $(cat "$scratch/log")"
for missing in "${needed[@]}"; do
    rm -rf "$scratch/cut"
    dpkg-deb --raw-extract "$deb" "$scratch/cut"
    rm "$scratch/cut/usr/lib/dsa/bin/$missing"
    dpkg-deb --root-owner-group --build "$scratch/cut" "$scratch/cut.deb" >/dev/null
    if "$check" --arch "$arch" "$scratch/cut.deb" > "$scratch/log" 2>&1; then
        fail "a package without $missing was accepted"
    fi
    grep -Fq "has no $missing," "$scratch/log" \
        || fail "what is missing is not named: $(cat "$scratch/log")"
done

# fr48_a_package_with_the_wrong_files_is_refused
refused() {
    package || fail "the package was not made: $(cat "$scratch/log")"
    if "$check" --arch "$arch" "$deb" > "$scratch/log" 2>&1; then fail "$1 was accepted"; fi
    grep -Fq "$2" "$scratch/log" || fail "the refusal of $1 says something else: $(cat "$scratch/log")"
}
restore
static_program "$other" > "$scratch/vmlinux"
refused "the kernel of another processor" "vmlinux of $(basename "$deb") is not for $arch"
restore
install -m 0755 "$loading" "$bin/dsa-process"
refused "a dsa-process that loads libraries" "loads the computer's libraries"
for library in 2.35 2.4; do
    restore
    { static_program "$own"; c_library "$library"; } > "$bin/dsa-process"
    refused "a dsa-process with glibc $library" "has the C library $library inside it"
done
restore
static_program "$own" > "$bin/dsa-process"
refused "a dsa-process whose C library is not known" "of no known version"
# nfr7_a_program_that_links_a_library_the_package_does_not_name_is_refused
# Such a library would have to be shipped, under its own licence, or be missing on the user's computer.
restore
foreign="$(readlink -f "$(type -P bash)")"
library="$(LC_ALL=C readelf -dW "$foreign" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' | grep -v '^libc\.so' | head -n 1)"
[[ -n "$library" ]] || fail "$foreign, the stand-in for such a program, links no library"
install -m 0755 "$foreign" "$bin/dsa-kernel"
refused "a program that links $library" "dsa-kernel of $(basename "$deb") links $library, which the package does not ask for"

echo "fr48 Linux package's kernel: ok"
