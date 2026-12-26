/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * The most that what the files of a hosted_data mounted with `plain` hold may take of the host's disk
 * (limit.c): options limit=<bytes>,used=<bytes>.
 */
#ifndef _HOSTED_LIMIT_H
#define _HOSTED_LIMIT_H

#include <linux/atomic.h>
#include <linux/fs.h>
#include <linux/idr.h>
#include <linux/statfs.h>

struct limit {
	/* The most, in bytes: 0 when only the host's disk says how much. */
	u64 most;
	/* What the files take now. */
	atomic64_t used;
};

/* What is counted of one file. */
struct limit_file {
	/* Whether the rest says what the file takes. Until then it is part of `used` unseen. */
	bool known;
	u64 room;
	/* The pieces of a file with holes that have room, by their numbers. */
	struct ida pieces;
};

void limit_file_begin(struct limit_file *file);
/* The file system over `ext4` begins: what limit_left() was told of it is taken off. */
void limit_begin(struct limit *limit, struct super_block *ext4);
/* So many bytes that a crash left were let go of as `ext4` was mounted. */
void limit_left(struct super_block *ext4, u64 bytes);

/*
 * What the host's file `open` with `length` bytes takes, as whoever says `used` counts it: whole pages up to
 * the end, or whole pieces of 64 KiB where it has holes.
 */
u64 limit_says(unsigned long open, loff_t length);

/*
 * The file is to have room from byte `pos` up to `end`, and to be that long: counted when this returns 0, and
 * -ENOSPC past the limit. The caller keeps the length and the room of the file as they are.
 */
int limit_take(struct inode *inode, loff_t pos, loff_t end);
/* Before the file gets shorter: what it takes is looked at while the host still has it. */
int limit_know(struct inode *inode);
/*
 * The file ends where i_size says: what was counted after that is not any more. Without `cut` the file did
 * not get as long as was asked for, and room that a program keeps past the end stays counted.
 */
void limit_ends(struct inode *inode, bool cut);
/* The bytes from `pos` up to `end` were cleared, which was all of the file after `pos` with `all`. */
void limit_clears(struct inode *inode, loff_t pos, loff_t end, bool all);
/* The pieces at both ends of what was cleared may have no room left either. No lock is held. */
void limit_rest(struct inode *inode, loff_t pos, loff_t end);
/* The file is about to have holes or room past its end, and has none yet; or it has them no more. */
int limit_pieces(struct inode *inode);
void limit_whole(struct inode *inode);
/* The host's file was `length` bytes longer than the file as it was first opened, and is not any more. */
void limit_drops(struct inode *inode, loff_t length, loff_t end);
/*
 * The file has no name any more, and nobody has it open: it counts for nothing, although its inode may last. No
 * lock is held but the inode's, if that is.
 */
void limit_gone(struct inode *inode);
/* The file is gone, or only its inode. The host's file may be opened still. */
void limit_file_end(struct inode *inode, bool gone);
void limit_statfs(struct limit *limit, struct kstatfs *buf);

#endif
