#!/usr/bin/env bash
# astray.sh "<timeout command>" <enter example> <kernel image>: a kernel whose memory does not
# begin at a multiple of its largest block of pages refuses to start. It would write what goes to
# a disk to other places on it.
#
# The host reads from a note in the image what the memory has to begin at a multiple of. Here a
# copy of the image says 64 KiB, so the host puts the memory at any such place. By chance that
# may be a right one (one in 512 on Windows), and then the kernel starts; so it has several tries.
set -u
timed=$1
enter=$2
kernel=$3
folder="${RUNNER_TEMP:-.}"
said="$folder/astray.txt"

perl -e '
  binmode STDIN; binmode STDOUT; local $/; my $image = <STDIN>;
  my $note = pack("V3a4", 4, 8, 1, "DSX");
  my $at = index($image, $note);
  die "the image has no note about its largest block\n" if $at < 0;
  my $block = unpack("Q<", substr($image, $at + 16, 8));
  die "the largest block is $block bytes, which every host aligns to\n" if $block <= 65536;
  print STDERR "the largest block of pages is $block bytes\n";
  substr($image, $at + 16, 8) = pack("Q<", 65536);
  print $image;
' < "$kernel" > "$folder/astray-vmlinux" || exit 1

for try in 1 2 3 4 5 6 7 8; do
  status=0
  $timed "$enter" "$folder/astray-vmlinux" "rdinit=/none" > "$said" 2>&1 || status=$?
  if grep -q "hosted: the kernel's memory does not begin at a multiple of its largest block" "$said"; then
    rm -f "$folder/astray-vmlinux"
    if [ "$status" != 1 ] || grep -q "Linux version" "$said"; then
      cat "$said"
      echo "the kernel went on in memory that begins at a wrong place (it ended with $status)" >&2
      exit 1
    fi
    echo "the kernel refused memory that begins at a wrong place, at try $try"
    exit 0
  fi
done
cat "$said"
rm -f "$folder/astray-vmlinux"
echo "the kernel started in memory that does not begin at a multiple of its largest block" >&2
exit 1
