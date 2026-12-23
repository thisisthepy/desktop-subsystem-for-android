#!/usr/bin/env bash
# disk-words.sh <disk image> <from> <to>: every 8 bytes of the image between the two places hold
# the number of their own place, lowest byte first, as tests/init.S wrote them.
set -eu
perl -e '
  my ($file, $from, $to) = @ARGV;
  open(my $disk, "<:raw", $file) or die "$file: $!\n";
  seek($disk, $from, 0);
  read($disk, my $bytes, $to - $from) == $to - $from or die "$file ends too early\n";
  my $at = $from;
  for my $word (unpack("Q<*", $bytes)) {
    die "byte $at of the disk holds what belongs at byte $word\n" if $word != $at;
    $at += 8;
  }
  print "each word of the disk from byte $from to $to is where it belongs\n";
' "$1" "$2" "$3"
