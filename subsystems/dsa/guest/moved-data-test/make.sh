#!/usr/bin/env bash
# Makes what the kernel needs to receive the example data:
#
#   make.sh <the folder to make>
#
# `user` is the folder of the user's disk as the host has it: the disk, data.img, and the host
# files beside it in `contents`. `first.cpio` holds init.c built for this computer's processor,
# as /moved. The example, data.pages and contents, is what the last version of DSA with a VM
# makes of a VM user's data, and that version's tests check that it does. Each page in
# data.pages has its number (4 bytes, little endian) before it. It needs clang and cpio.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
out="$1"
rm -rf "$out"
mkdir -p "$out/user" "$out/files"

cp -r "$here/contents" "$out/user/contents"
# misc is 1 MiB, metadata 64 MiB, and userdata the 8 MiB after them.
truncate -s 73M "$out/user/data.img"
record=4100
count=$(($(stat -c %s "$here/data.pages") / record))
for ((i = 0; i < count; i++)); do
  number=$(od -An -tu4 --endian=little -j $((i * record)) -N 4 "$here/data.pages" | tr -d ' ')
  tail -c +$((i * record + 5)) "$here/data.pages" | head -c 4096 |
    dd of="$out/user/data.img" bs=4096 seek="$number" conv=notrunc iflag=fullblock status=none
done

clang -static -O2 -Wall -Werror -o "$out/files/moved" "$here/init.c"
(cd "$out/files" && printf 'moved\n' | cpio --quiet -o -H newc -R 0:0) > "$out/first.cpio"
rm -rf "$out/files"
