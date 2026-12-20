// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Disks that are files of the host.
 *
 * Each is a file in one of the folders the host shares, named on the kernel's command line:
 *
 *   hosted_disk=<name>=<folder>/<path of the file in it>
 *
 * and is the block device <name>, to be read only. What a file system reads to know its files goes through the
 * kernel's cache, as for any disk. The files themselves need not: the disk gives a file system
 * that asks (DAX) the host's own pages of the file, so a program that maps or reads one uses
 * the one copy that the host's cache has, as with the files of a shared folder.
 *
 * The host shows the pages 64 KiB at a time, when the first of them is asked for, and they stay
 * shown: nobody says when the last use of one is over, and the memory is the host's cache, which
 * it takes back without asking. What stays is the records of the pages.
 *
 * A disk the guest may write is named with hosted_disk_writable= in the same way. It has no DAX:
 * what is written goes to the host's file, and has reached the host's disk when a flush returns.
 * What the guest says it has no use for any more (a discard) is zeros then, and takes no room on
 * the host's disk. Its file is read and written past the host's cache, in whole pages, so what
 * the kernel's cache has of it is in memory once.
 *
 * When the host has a key for such a disk (disk_key), every page of it is encrypted on the
 * host's disk (AES-256-XTS, the page's number the tweak, with a key made for the disk from the
 * host's), so nothing a file system keeps there, names and sizes included, is plain text on the
 * host. A page that is all zeros on the host's disk was never written, or was discarded, and
 * reads as zeros.
 */

#define pr_fmt(fmt) "hosted_disk: " fmt

#include <crypto/aes.h>
#include <crypto/b128ops.h>
#include <crypto/gf128mul.h>
#include <crypto/sha2.h>
#include <linux/bio.h>
#include <linux/blkdev.h>
#include <linux/dax.h>
#include <linux/err.h>
#include <linux/init.h>
#include <linux/mutex.h>
#include <linux/platform_device.h>
#include <linux/sizes.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/unaligned.h>
#include <linux/xarray.h>

#include <asm/host.h>

#include "places.h"

struct disk {
	/* The host's number for the open file, and how many whole pages the file has. */
	unsigned long open;
	unsigned long pages;
	/* The place of each piece that is shown, by the piece's number in the file. */
	struct xarray pieces;
	struct mutex showing;
	/* The keys of every page (data, tweaks), NULL for a disk the host has no key for. */
	struct crypto_aes_ctx *cipher;
	/* The block device's name, for what the kernel's log says of it. */
	char name[DISK_NAME_LEN];
};

/* The most bytes one call moves through pages of its own. */
#define BOUNCE_ORDER	4
#define BOUNCE_SIZE	(PAGE_SIZE << BOUNCE_ORDER)

/* Has the host show piece `number`, and returns its place, or an error. */
static long piece_show(struct disk *disk, unsigned long number)
{
	long place = place_take();
	long shown;
	int error;

	if (place < 0) {
		pr_err_ratelimited("%s: no place to show bytes %lu to %lu of its file in: %ld\n",
				   disk->name, number << PIECE_SHIFT, (number + 1) << PIECE_SHIFT,
				   place);
		return place;
	}
	shown = hosted_host->file_show(disk->open, (unsigned long)disk, number << PIECE_SHIFT,
				       place_at(place), false);
	if (shown <= 0) {
		pr_err_ratelimited("%s: the host does not show bytes %lu to %lu of its file: %ld\n",
				   disk->name, number << PIECE_SHIFT, (number + 1) << PIECE_SHIFT,
				   shown);
		place_give(place);
		return shown ?: -EIO;
	}
	error = -EIO;
	/* Less than the file had when the kernel started: somebody else made it shorter. */
	if (shown >> PAGE_SHIFT >= min(PIECE_PAGES, disk->pages - number * PIECE_PAGES))
		error = xa_err(xa_store(&disk->pieces, number, xa_mk_value(place), GFP_NOFS));
	else
		pr_err_ratelimited("%s: the host shows %ld bytes from byte %lu of its file, fewer than the disk has there\n",
				   disk->name, shown, number << PIECE_SHIFT);
	if (error) {
		hosted_host->file_hide(place_at(place));
		place_give(place);
		return error;
	}
	return place;
}

static long piece_place(struct disk *disk, unsigned long number)
{
	void *entry = xa_load(&disk->pieces, number);
	long place;

	if (entry)
		return xa_to_value(entry);
	mutex_lock(&disk->showing);
	entry = xa_load(&disk->pieces, number);
	place = entry ? xa_to_value(entry) : piece_show(disk, number);
	mutex_unlock(&disk->showing);
	return place;
}

static long disk_direct_access(struct dax_device *dax, pgoff_t page, long count,
			       enum dax_access_mode mode, void **address, unsigned long *pfn)
{
	struct disk *disk = dax_get_private(dax);
	unsigned long within = page % PIECE_PAGES;
	unsigned long at;
	long place;

	if (!disk)
		return -ENXIO;
	if (page >= disk->pages)
		return -ERANGE;
	place = piece_place(disk, page / PIECE_PAGES);
	if (place < 0)
		return place;
	at = place_at(place) + (within << PAGE_SHIFT);
	if (address)
		*address = __va(at);
	if (pfn)
		*pfn = at >> PAGE_SHIFT;
	return min(PIECE_PAGES - within, disk->pages - page);
}

static int disk_zero_page_range(struct dax_device *dax, pgoff_t page, size_t count)
{
	return -EROFS;
}

static const struct dax_operations disk_dax_operations = {
	.direct_access		= disk_direct_access,
	.zero_page_range	= disk_zero_page_range,
};

/*
 * Encrypts or decrypts the `length` bytes at `bytes`, whole pages from byte `at` of the disk:
 * AES-256-XTS, each page a unit whose number is its tweak. The kernel's AES library does it,
 * which is there from the start, before the crypto API's algorithms are.
 */
static int disk_crypt(struct disk *disk, char *bytes, unsigned long at, unsigned long length,
		      bool encrypt)
{
	unsigned long done, offset;

	for (done = 0; done < length; done += PAGE_SIZE) {
		u8 first[AES_BLOCK_SIZE] = {};
		le128 tweak;

		/* Never written, or discarded: zeros, as a disk without a key has them. */
		if (!encrypt && !memchr_inv(bytes + done, 0, PAGE_SIZE))
			continue;
		put_unaligned_le64((at + done) >> PAGE_SHIFT, first);
		aes_encrypt(&disk->cipher[1], first, first);
		memcpy(&tweak, first, sizeof(tweak));
		for (offset = 0; offset < PAGE_SIZE; offset += AES_BLOCK_SIZE) {
			le128 *block = (le128 *)(bytes + done + offset);

			le128_xor(block, block, &tweak);
			if (encrypt)
				aes_encrypt(&disk->cipher[0], (u8 *)block, (u8 *)block);
			else
				aes_decrypt(&disk->cipher[0], (u8 *)block, (u8 *)block);
			le128_xor(block, block, &tweak);
			gf128mul_x_ble(&tweak, &tweak);
		}
		memzero_explicit(&tweak, sizeof(tweak));
	}
	return 0;
}

/* Moves `length` bytes, whole pages, between `bytes` and the disk's file at byte `at`. */
static int disk_move(struct disk *disk, char *bytes, unsigned long at, unsigned long length,
		     bool write)
{
	long moved;

	if (write)
		moved = hosted_host->file_write(disk->open, at, bytes, length);
	else
		moved = hosted_host->file_read(disk->open, at, bytes, length);
	if (moved == length)
		return 0;
	/* The bio fails as a whole: no part of it is taken as read or written. */
	pr_err_ratelimited("%s: %s %lu bytes at byte %lu of its file moved %ld\n", disk->name,
			   write ? "writing" : "reading", length, at, moved);
	return moved < 0 ? moved : -EIO;
}

/*
 * Whether every piece of `bio` begins at a page and is whole pages: the host's file then moves
 * them itself, past its cache.
 */
static bool disk_whole_pages(struct bio *bio)
{
	struct bvec_iter iter;
	struct bio_vec part;

	bio_for_each_bvec(part, bio, iter)
		if (!PAGE_ALIGNED(bvec_virt(&part)) || !PAGE_ALIGNED(part.bv_len))
			return false;
	return true;
}

/*
 * Moves the bytes of `bio` between its pages and the disk's file through pages of this call's
 * own: what is written to a disk with a key is encrypted there, and pieces that are not whole
 * pages are put together there.
 */
static int disk_bounce(struct disk *disk, struct bio *bio, bool write)
{
	unsigned long at = bio->bi_iter.bi_sector << SECTOR_SHIFT;
	unsigned long left = bio->bi_iter.bi_size;
	struct bvec_iter iter = bio->bi_iter;
	unsigned int order = BOUNCE_ORDER;
	struct page *pages;
	char *bounce;
	int error = 0;

	pages = alloc_pages(GFP_NOIO | __GFP_NORETRY | __GFP_NOWARN, order);
	if (!pages) {
		order = 0;
		pages = alloc_page(GFP_NOIO);
		if (!pages)
			return -ENOMEM;
	}
	bounce = page_address(pages);
	while (!error && left) {
		unsigned long length = min(left, PAGE_SIZE << order), done;

		if (!write) {
			error = disk_move(disk, bounce, at, length, false);
			if (!error && disk->cipher)
				error = disk_crypt(disk, bounce, at, length, false);
			if (error)
				break;
		}
		for (done = 0; done < length;) {
			struct bio_vec part = bio_iter_iovec(bio, iter);
			unsigned int some = min_t(unsigned long, part.bv_len, length - done);

			if (write)
				memcpy(bounce + done, bvec_virt(&part), some);
			else
				memcpy(bvec_virt(&part), bounce + done, some);
			bio_advance_iter_single(bio, &iter, some);
			done += some;
		}
		if (write) {
			if (disk->cipher)
				error = disk_crypt(disk, bounce, at, length, true);
			if (!error)
				error = disk_move(disk, bounce, at, length, true);
		}
		at += length;
		left -= length;
	}
	__free_pages(pages, order);
	return error;
}

/* Moves the bytes of `bio` between its pages and the disk's file. Returns an error or 0. */
static int disk_transfer(struct disk *disk, struct bio *bio, bool write)
{
	unsigned long at = bio->bi_iter.bi_sector << SECTOR_SHIFT;
	struct bvec_iter iter;
	struct bio_vec part;

	/* What is written to a disk with a key goes through pages of its own, encrypted. */
	if ((write && disk->cipher) || !disk_whole_pages(bio))
		return disk_bounce(disk, bio, write);
	bio_for_each_bvec(part, bio, iter) {
		char *bytes = bvec_virt(&part);
		int error = disk_move(disk, bytes, at, part.bv_len, write);

		if (!error && disk->cipher)
			error = disk_crypt(disk, bytes, at, part.bv_len, false);
		if (error)
			return error;
		at += part.bv_len;
	}
	return 0;
}

/*
 * The keys of the disk `name`, made for it from the one the host has: one for the data and one
 * for the tweaks. NULL when the host has none for it.
 */
static struct crypto_aes_ctx * __init disk_cipher(const char *name)
{
	u8 secret[HOSTED_DISK_KEY], key[SHA512_DIGEST_SIZE];
	struct crypto_aes_ctx *cipher;
	long answer;
	int error;

	answer = hosted_host->disk_key(name, strlen(name), secret);
	if (answer == -ENOENT)
		return NULL;
	if (answer)
		return ERR_PTR(answer);
	/* Two AES-256 keys, for this disk alone. */
	hmac_sha512_usingrawkey(secret, sizeof(secret), name, strlen(name), key);
	memzero_explicit(secret, sizeof(secret));
	cipher = kmalloc_array(2, sizeof(*cipher), GFP_KERNEL);
	error = -ENOMEM;
	if (cipher) {
		error = aes_expandkey(&cipher[0], key, AES_KEYSIZE_256);
		if (!error)
			error = aes_expandkey(&cipher[1], key + AES_KEYSIZE_256, AES_KEYSIZE_256);
	}
	memzero_explicit(key, sizeof(key));
	if (error) {
		kfree_sensitive(cipher);
		return ERR_PTR(error);
	}
	return cipher;
}

/* Does what `bio` asks of the disk's file. Returns an error or 0. */
static int disk_change(struct disk *disk, struct bio *bio)
{
	if (bio_op(bio) == REQ_OP_WRITE)
		return disk_transfer(disk, bio, true);
	if (!bio->bi_iter.bi_size)
		return 0;
	return hosted_host->file_clear(disk->open, bio->bi_iter.bi_sector << SECTOR_SHIFT,
				       bio->bi_iter.bi_size);
}

static void disk_submit(struct bio *bio)
{
	struct disk *disk = bio->bi_bdev->bd_disk->private_data;
	int error = 0;

	switch (bio_op(bio)) {
	case REQ_OP_READ:
		error = disk_transfer(disk, bio, false);
		break;
	case REQ_OP_WRITE:
	case REQ_OP_DISCARD:
	case REQ_OP_WRITE_ZEROES:
		/* What was written before this is to be on the disk first, when it says so. */
		if (bio->bi_opf & REQ_PREFLUSH)
			error = hosted_host->file_sync(disk->open);
		if (!error)
			error = disk_change(disk, bio);
		if (!error && (bio->bi_opf & REQ_FUA))
			error = hosted_host->file_sync(disk->open);
		break;
	default:
		error = -EOPNOTSUPP;
	}
	/* A host's disk that is full is told as that, and not as a broken one. */
	bio->bi_status = errno_to_blk_status(error);
	bio_endio(bio);
}

static const struct block_device_operations disk_operations = {
	.submit_bio	= disk_submit,
};

/* Opens the file that `path` names: a folder, a '/' and the file's path in it. */
static int __init file_find(const char *path, unsigned long how, struct hosted_about *about,
			    unsigned long *open)
{
	const char *inside = strchr(path, '/');
	long answer;

	if (!inside)
		return -EINVAL;
	answer = hosted_host->folder_find(path, inside - path);
	if (answer < 0)
		return answer;
	answer = hosted_host->file_open(answer, inside, strlen(inside), how, about, open);
	if (answer)
		return answer;
	if (about->kind != HOSTED_FILE || about->size < PAGE_SIZE) {
		hosted_host->file_close(*open);
		return -EINVAL;
	}
	return 0;
}

static int __init disk_add(struct device *parent, const char *name, const char *path,
			   bool writable)
{
	struct queue_limits limits = {
		.physical_block_size	= PAGE_SIZE,
		.features		= BLK_FEAT_SYNCHRONOUS,
	};
	struct dax_device *dax = NULL;
	struct hosted_about about;
	struct gendisk *gendisk;
	struct disk *disk;
	int error;

	disk = kzalloc(sizeof(*disk), GFP_KERNEL);
	if (!disk)
		return -ENOMEM;
	xa_init(&disk->pieces);
	mutex_init(&disk->showing);
	strscpy(disk->name, name, DISK_NAME_LEN);
	error = file_find(path,
			  writable ? HOSTED_READ | HOSTED_WRITE | HOSTED_DIRECT : HOSTED_READ, &about,
			  &disk->open);
	if (error)
		goto free;
	disk->pages = about.size >> PAGE_SHIFT;
	if (writable) {
		disk->cipher = disk_cipher(name);
		if (IS_ERR(disk->cipher)) {
			error = PTR_ERR(disk->cipher);
			disk->cipher = NULL;
			goto close;
		}
		/* The host's file is moved in whole pages, past its cache. */
		limits.logical_block_size = PAGE_SIZE;
		limits.dma_alignment = PAGE_SIZE - 1;
		limits.features |= BLK_FEAT_WRITE_CACHE | BLK_FEAT_FUA;
		limits.max_hw_discard_sectors = UINT_MAX >> SECTOR_SHIFT;
		limits.max_write_zeroes_sectors = UINT_MAX >> SECTOR_SHIFT;
		/* A file system need not tell of less: a host may keep the room of it. */
		limits.discard_granularity = SZ_64K;
	} else if (places_exist()) {
		dax = alloc_dax(disk, &disk_dax_operations);
		if (IS_ERR(dax)) {
			error = PTR_ERR(dax);
			goto close;
		}
		limits.features |= BLK_FEAT_DAX;
	}
	gendisk = blk_alloc_disk(&limits, NUMA_NO_NODE);
	if (IS_ERR(gendisk)) {
		error = PTR_ERR(gendisk);
		goto undax;
	}
	gendisk->fops = &disk_operations;
	gendisk->private_data = disk;
	strscpy(gendisk->disk_name, name, DISK_NAME_LEN);
	/* What is left after the last whole page is no part of the disk. */
	set_capacity(gendisk, disk->pages << (PAGE_SHIFT - SECTOR_SHIFT));
	set_disk_ro(gendisk, !writable);
	if (dax) {
		error = dax_add_host(dax, gendisk);
		if (error)
			goto put;
	}
	error = device_add_disk(parent, gendisk, NULL);
	if (!error)
		return 0;
	if (dax)
		dax_remove_host(gendisk);
put:
	put_disk(gendisk);
undax:
	if (dax) {
		kill_dax(dax);
		put_dax(dax);
	}
close:
	kfree_sensitive(disk->cipher);
	hosted_host->file_close(disk->open);
free:
	kfree(disk);
	return error;
}

/* What the command line asks for. It is kept as long as the kernel runs. */
#define MOST_DISKS	32
static struct {
	char *text;
	bool writable;
} asked[MOST_DISKS] __initdata;
static unsigned int asked_count __initdata;

static void __init ask(char *text, bool writable)
{
	if (asked_count == MOST_DISKS) {
		pr_err("%s: there are %u disks already\n", text, MOST_DISKS);
		return;
	}
	asked[asked_count].text = text;
	asked[asked_count++].writable = writable;
}

static int __init disk_ask(char *text)
{
	ask(text, false);
	return 1;
}
__setup("hosted_disk=", disk_ask);

static int __init writable_ask(char *text)
{
	ask(text, true);
	return 1;
}
__setup("hosted_disk_writable=", writable_ask);

static int __init disks_init(void)
{
	struct platform_device *parent;
	unsigned int number;

	if (!asked_count)
		return 0;
	/* The device all of them are under: a guest can tell the host's disks by it. */
	parent = platform_device_register_simple("hosted", PLATFORM_DEVID_NONE, NULL, 0);
	if (IS_ERR(parent))
		return PTR_ERR(parent);
	for (number = 0; number < asked_count; number++) {
		char *path = asked[number].text;
		char *name = strsep(&path, "=");
		int error = -EINVAL;

		if (path && *name && strlen(name) < DISK_NAME_LEN && !strchr(name, '/'))
			error = disk_add(&parent->dev, name, path, asked[number].writable);
		if (error)
			pr_err("%s: no disk of %s: %d\n", name, path ?: "nothing", error);
	}
	return 0;
}
device_initcall(disks_init);
