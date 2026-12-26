// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A limit to what the files of a hosted_data mounted with `plain` take of the host's disk:
 *
 *   mount -t hosted_data -o contents=...,plain,limit=<bytes>,used=<bytes> <folder of an ext4> <where>
 *
 * `used` is what the files take at the start. Whoever mounts counts it, with nothing writing to them. From then
 * on the count is kept here: what is about to take room is counted before the host gives it, and refused with
 * ENOSPC past the limit. What a removed or shorter file took is given back at once, although the host
 * has it back only when the ext4's disk has the change (data_queue()).
 *
 * A file counts whole pages up to its end. One that has holes counts only where it has room, in pieces of
 * 64 KiB, as that is how a Windows host gives room to such a file. The names and attributes in the ext4 are not
 * counted. `used` may be past the limit, when that was made lower: then files can only be removed or shortened.
 *
 * Whoever changes what a file takes holds the mapping's invalidate lock, or has it shared and `showing` of the
 * pages, or has the inode's lock and `showing`.
 */

#include <linux/cleanup.h>
#include <linux/fs.h>
#include <linux/mm.h>
#include <linux/pagemap.h>
#include <linux/sched.h>
#include <linux/sizes.h>
#include <linux/xarray.h>

#include <asm/host.h>

#include "data_inode.h"
#include "limit.h"
#include "plain.h"

#define PIECE		SZ_64K
#define PIECE_SHIFT	16

/* The bytes that a crash left and the mount of an ext4 let go of, in pages, by its super_block. */
static DEFINE_XARRAY(left);

void limit_left(struct super_block *ext4, u64 bytes)
{
	unsigned long at = (unsigned long)ext4, pages = bytes >> PAGE_SHIFT;
	void *had;

	if (!pages)
		return;
	/* One mount calls this, for one file after the other. */
	had = xa_load(&left, at);
	if (had)
		pages += xa_to_value(had);
	xa_store(&left, at, xa_mk_value(pages), GFP_NOFS | __GFP_NOFAIL);
}

void limit_begin(struct limit *limit, struct super_block *ext4)
{
	void *had = xa_erase(&left, (unsigned long)ext4);

	if (had)
		atomic64_sub((u64)xa_to_value(had) << PAGE_SHIFT, &limit->used);
}

void limit_file_begin(struct limit_file *file)
{
	file->known = false;
	file->room = 0;
	ida_init(&file->pieces);
}

/* Counts `bytes` more, unless that is past the limit. */
static int limit_add(struct limit *limit, u64 bytes)
{
	if (!bytes)
		return 0;
	if (atomic64_add_return(bytes, &limit->used) <= (s64)limit->most)
		return 0;
	atomic64_sub(bytes, &limit->used);
	return -ENOSPC;
}

/* What of a file has no holes, `length` bytes long. */
static u64 limit_pages(loff_t length)
{
	return round_up((u64)length, PAGE_SIZE);
}

static u64 limit_piece_count(loff_t pos, loff_t end)
{
	return pos < end ? ((end - 1) >> PIECE_SHIFT) - (pos >> PIECE_SHIFT) + 1 : 0;
}

/* The pieces from `pos` up to `end` have room. Returns how many had none, or an error. */
static long limit_mark(struct ida *pieces, loff_t pos, loff_t end)
{
	unsigned int piece = pos >> PIECE_SHIFT;
	u64 count = limit_piece_count(pos, end);
	long added = 0;

	for (; count; count--, piece++) {
		int got = ida_alloc_range(pieces, piece, piece, GFP_NOFS);

		if (got >= 0)
			added++;
		else if (got != -ENOSPC)
			return got;
		cond_resched();
	}
	return added;
}

/*
 * What the host's file takes, as limit_says() says it. Puts its pieces into `pieces` and what those come
 * to in `whole`, unless they are NULL.
 */
static long limit_look(unsigned long open, loff_t length, struct ida *pieces, u64 *whole)
{
	loff_t at = 0, counted = 0;
	u64 room = 0;
	bool holes = false;

	while (at < length) {
		unsigned long past = length;
		long hole = hosted_host->file_hole(open, at, length - at, &past);

		if (hole < 0)
			return hole;
		holes |= hole < length;
		if (hole > at) {
			loff_t from = max(at, counted);

			room += limit_piece_count(from, hole) << PIECE_SHIFT;
			if (pieces) {
				long err = limit_mark(pieces, at, hole);

				if (err < 0)
					return err;
			}
			/* Two parts of one piece are one. */
			counted = max(counted, round_up(hole, PIECE));
		}
		if (past <= at)
			break;
		at = past;
		cond_resched();
	}
	if (whole)
		*whole = room;
	return holes ? room : limit_pages(length);
}

u64 limit_says(unsigned long open, loff_t length)
{
	long room = limit_look(open, length, NULL, NULL);

	return room < 0 ? 0 : room;
}

/* How far the host's file of `inode` goes that is the file's. */
static loff_t limit_length(struct inode *inode)
{
	struct data_inode *di = DI(inode);

	return di->mark & PLAIN_PAST ? max(i_size_read(inode), di->host_end) : i_size_read(inode);
}

int limit_know(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	struct limit *limit = &FS(inode->i_sb)->limit;
	struct limit_file *file = &di->limit;
	long host, said = 0;
	u64 room = 0;

	if (!limit->most || file->known)
		return 0;
	if (!di->mark) {
		file->room = limit_pages(i_size_read(inode));
		file->known = true;
		return 0;
	}
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	/* The host may say that there is a hole where its disk does not have yet what was written. */
	if (host > 0 && di->unsynced)
		said = data_sync_host(di);
	if (host > 0 && !said)
		said = limit_look(host, limit_length(inode), &file->pieces, &room);
	mutex_unlock(&di->host_lock);
	if (host < 0 || said < 0) {
		ida_destroy(&file->pieces);
		return host < 0 ? host : said;
	}
	/* In pieces it may come to a little more than it was counted as. It takes no more for that. */
	atomic64_add((s64)room - said, &limit->used);
	file->room = room;
	file->known = true;
	return 0;
}

int limit_take(struct inode *inode, loff_t pos, loff_t end)
{
	struct data_inode *di = DI(inode);
	struct limit *limit = &FS(inode->i_sb)->limit;
	struct limit_file *file = &di->limit;
	unsigned int piece;
	u64 more = 0, count;
	long added;
	int err;

	if (!limit->most)
		return 0;
	err = limit_know(inode);
	if (err)
		return err;
	if (!di->mark) {
		if (limit_pages(end) <= file->room)
			return 0;
		more = limit_pages(end) - file->room;
		err = limit_add(limit, more);
		if (!err)
			file->room += more;
		return err;
	}
	piece = pos >> PIECE_SHIFT;
	for (count = limit_piece_count(pos, end); count; count--, piece++) {
		if (!ida_exists(&file->pieces, piece))
			more += PIECE;
		cond_resched();
	}
	err = limit_add(limit, more);
	if (err || !more)
		return err;
	file->room += more;
	added = limit_mark(&file->pieces, pos, end);
	/* Without memory for the numbers the count stays too high for this file until it is cut or gone. */
	return added < 0 ? added : 0;
}

/* The pieces from number `first` up to `last`, which is not one of them, have no room any more. */
static void limit_unmark(struct inode *inode, unsigned int first, unsigned int last)
{
	struct limit_file *file = &DI(inode)->limit;
	u64 less = 0;

	while (first < last) {
		int piece = ida_find_first_range(&file->pieces, first, last - 1);

		if (piece < 0)
			break;
		ida_free(&file->pieces, piece);
		less += PIECE;
		first = piece + 1;
		cond_resched();
	}
	less = min(less, file->room);
	file->room -= less;
	atomic64_sub(less, &FS(inode->i_sb)->limit.used);
}

void limit_ends(struct inode *inode, bool cut)
{
	struct data_inode *di = DI(inode);
	struct limit *limit = &FS(inode->i_sb)->limit;
	u64 room;

	if (!limit->most || !di->limit.known)
		return;
	if (di->mark) {
		if (cut)
			limit_unmark(inode, limit_piece_count(0, i_size_read(inode)), INT_MAX);
		return;
	}
	room = limit_pages(i_size_read(inode));
	if (room < di->limit.room) {
		atomic64_sub(di->limit.room - room, &limit->used);
		di->limit.room = room;
	}
}

void limit_clears(struct inode *inode, loff_t pos, loff_t end, bool all)
{
	struct data_inode *di = DI(inode);
	unsigned int first = round_up(pos, PIECE) >> PIECE_SHIFT;

	if (!FS(inode->i_sb)->limit.most || !di->mark || limit_know(inode))
		return;
	limit_unmark(inode, first, all ? INT_MAX : end >> PIECE_SHIFT);
}

void limit_rest(struct inode *inode, loff_t pos, loff_t end)
{
	struct data_inode *di = DI(inode);
	unsigned int edges[] = { pos >> PIECE_SHIFT, (end - 1) >> PIECE_SHIFT };
	int i;

	if (!FS(inode->i_sb)->limit.most || !(READ_ONCE(di->mark) & PLAIN_HOLES))
		return;
	inode_lock(inode);
	filemap_invalidate_lock(inode->i_mapping);
	mutex_lock(&di->host_lock);
	for (i = 0; i < ARRAY_SIZE(edges) && di->limit.known; i++) {
		unsigned long at = (unsigned long)edges[i] << PIECE_SHIFT, past = at;
		long host = data_host(inode, false);

		if (host <= 0 || !ida_exists(&di->limit.pieces, edges[i]))
			continue;
		if (di->unsynced && data_sync_host(di))
			break;
		if (hosted_host->file_hole(host, at, PIECE, &past) == (long)at && past >= at + PIECE)
			limit_unmark(inode, edges[i], edges[i] + 1);
	}
	mutex_unlock(&di->host_lock);
	filemap_invalidate_unlock(inode->i_mapping);
	inode_unlock(inode);
}

int limit_pieces(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	struct limit *limit = &FS(inode->i_sb)->limit;
	loff_t size = i_size_read(inode);
	u64 room = limit_piece_count(0, size) << PIECE_SHIFT;
	long added;
	int err;

	if (!limit->most)
		return 0;
	err = limit_know(inode) ?: limit_add(limit, room > di->limit.room ? room - di->limit.room : 0);
	if (err)
		return err;
	di->limit.room = max(di->limit.room, room);
	added = limit_mark(&di->limit.pieces, 0, size);
	if (added < 0) {
		limit_whole(inode);
		return added;
	}
	return 0;
}

void limit_whole(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	struct limit *limit = &FS(inode->i_sb)->limit;
	u64 room = limit_pages(i_size_read(inode));

	if (!limit->most || !di->limit.known)
		return;
	ida_destroy(&di->limit.pieces);
	atomic64_add((s64)room - (s64)di->limit.room, &limit->used);
	di->limit.room = room;
}

void limit_drops(struct inode *inode, loff_t length, loff_t end)
{
	struct limit *limit = &FS(inode->i_sb)->limit;

	if (limit->most && !DI(inode)->mark && limit_pages(length) > limit_pages(end))
		atomic64_sub(limit_pages(length) - limit_pages(end), &limit->used);
}

void limit_gone(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	struct limit *limit = &FS(inode->i_sb)->limit;

	if (!limit->most)
		return;
	filemap_invalidate_lock(inode->i_mapping);
	/* It is known to have no room from here on, so that limit_file_end() takes off nothing more. */
	if (!limit_know(inode)) {
		atomic64_sub(di->limit.room, &limit->used);
		di->limit.room = 0;
		ida_destroy(&di->limit.pieces);
	}
	filemap_invalidate_unlock(inode->i_mapping);
}

void limit_file_end(struct inode *inode, bool gone)
{
	struct data_inode *di = DI(inode);
	struct limit *limit = &FS(inode->i_sb)->limit;

	/* The host still has what the file held, so it can say how much that is of one with holes. */
	if (limit->most && gone && !limit_know(inode))
		atomic64_sub(di->limit.room, &limit->used);
	ida_destroy(&di->limit.pieces);
	di->limit.known = false;
}

void limit_statfs(struct limit *limit, struct kstatfs *buf)
{
	u64 most, used;

	if (!limit->most)
		return;
	most = limit->most / buf->f_bsize;
	used = DIV_ROUND_UP_ULL(max_t(s64, atomic64_read(&limit->used), 0), buf->f_bsize);
	buf->f_blocks = min(buf->f_blocks, most);
	buf->f_bfree = min_t(u64, buf->f_bfree, used < most ? most - used : 0);
	buf->f_bavail = min(buf->f_bavail, buf->f_bfree);
}
