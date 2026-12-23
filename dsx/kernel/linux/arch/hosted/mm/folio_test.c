// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A block of a disk that is read into a folio by itself goes into the page it belongs to,
 * whatever the folio's size. A file system reads a folio that way when the folio's blocks do not
 * follow each other on the disk, as in an APEX whose equal blocks are stored once. Where in the
 * folio a block goes is taken from its address (bh_offset()), so the pages of a folio must
 * begin at a multiple of its size. In memory that began at an odd multiple of 64 KiB, the halves of
 * every folio of 128 KiB read that way were swapped.
 */

#include <linux/blkdev.h>
#include <linux/buffer_head.h>
#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/mm.h>
#include <linux/string.h>

/* A disk whose every page says which one it is. */
static void numbers_submit(struct bio *bio)
{
	struct bvec_iter iter;
	struct bio_vec bvec;

	bio_for_each_segment(bvec, bio, iter) {
		void *at = bvec_kmap_local(&bvec);

		memset64(at, iter.bi_sector >> PAGE_SECTORS_SHIFT, bvec.bv_len / sizeof(u64));
		kunmap_local(at);
	}
	bio_endio(bio);
}

static const struct block_device_operations numbers_operations = {
	.submit_bio	= numbers_submit,
};

/* How many pages of a folio of 2^order do not hold their block, or -1 if one was not read. */
static long __init folio_read(struct block_device *disk, struct folio *folio, unsigned int order)
{
	unsigned long count = 1UL << order, i;
	struct buffer_head *block = alloc_buffer_head(GFP_KERNEL);
	long wrong = 0;

	if (!block)
		return -1;
	/* The disk's page 0 and what a new page holds say the same, so it is not read. */
	for (i = 0; i < count; i++) {
		folio_set_bh(block, folio, i << PAGE_SHIFT);
		block->b_bdev = disk;
		block->b_size = PAGE_SIZE;
		block->b_blocknr = count + i;
		clear_buffer_uptodate(block);
		set_buffer_mapped(block);
		if (bh_read(block, 0) < 0) {
			wrong = -1;
			goto free;
		}
	}
	for (i = 0; i < count; i++)
		if (*(u64 *)(folio_address(folio) + (i << PAGE_SHIFT)) != count + i)
			wrong++;
free:
	free_buffer_head(block);
	return wrong;
}

static int __init folio_test(void)
{
	struct queue_limits limits = {
		.logical_block_size	= PAGE_SIZE,
		.physical_block_size	= PAGE_SIZE,
	};
	struct gendisk *disk = blk_alloc_disk(&limits, NUMA_NO_NODE);
	unsigned int order, failed = 0;

	if (IS_ERR(disk)) {
		pr_info("hosted_folio: FAILED: no disk (%ld)\n", PTR_ERR(disk));
		return 0;
	}
	disk->fops = &numbers_operations;
	disk->flags |= GENHD_FL_NO_PART;
	strscpy(disk->disk_name, "hosted_numbers", DISK_NAME_LEN);
	set_capacity(disk, (sector_t)PAGE_SECTORS << (MAX_PAGE_ORDER + 1));
	if (add_disk(disk)) {
		pr_info("hosted_folio: FAILED: the disk was not added\n");
		put_disk(disk);
		return 0;
	}
	for (order = 0; order <= MAX_PAGE_ORDER; order++) {
		struct folio *folio = folio_alloc(GFP_KERNEL | __GFP_ZERO | __GFP_NOWARN, order);
		long wrong = folio ? folio_read(disk->part0, folio, order) : -1;

		if (wrong) {
			pr_info("hosted_folio: order %u at %px: %ld of %lu pages wrong (-1: not read)\n",
				order, folio ? folio_address(folio) : NULL, wrong, 1UL << order);
			failed++;
		}
		if (folio)
			folio_put(folio);
	}
	del_gendisk(disk);
	put_disk(disk);
	pr_info("hosted_folio: %s: %u of %u sizes of folio read wrong\n",
		failed ? "FAILED" : "PASSED", failed, MAX_PAGE_ORDER + 1);
	return 0;
}
late_initcall(folio_test);
