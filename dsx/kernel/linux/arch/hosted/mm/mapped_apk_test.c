// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A check for a kernel that is made to be tested: does a program that maps a large file of an
 * APEX see the bytes a read gives?
 *
 * system_server cannot load the resources table of PermissionController.apk (14 MiB stored in
 * the APK, mapped with MAP_SHARED and walked in order) on this kernel, while every smaller APK
 * of the APEXes loads. So once the permission APEX is mounted, the next program that starts
 * maps the APK and walks it in order, so that its pages come in through faults on the mapping
 * as system_server's do, and compares each page with what a read of it gives after. The
 * program after it (another process, which finds the pages in the cache) walks it mapped as
 * well, and compares the same way. Each page that differs is said on the console with its offset and the first bytes
 * of both, and each walk ends with a line that counts them.
 *
 * Both walks run in the program's own context, as it returns to its code after exec, so the
 * mapping is that program's and its pages come through the same faults as system_server's.
 */

#define pr_fmt(fmt) "hosted mapped apk: " fmt

#include <linux/atomic.h>
#include <linux/crc32.h>
#include <linux/limits.h>
#include <linux/binfmts.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/pagemap.h>
#include <linux/sched.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/task_work.h>
#include <linux/uaccess.h>
#include <linux/unaligned.h>
#include <linux/vmalloc.h>
#include <trace/events/sched.h>

#define FOLDER		"/apex/com.android.permission/priv-app"
#define NAME		"PermissionController.apk"
/* Where this image's PermissionController.apk has its resources table. */
#define TABLE_AT	11023628UL
/* Pages said one by one in each walk; the rest are only counted. */
#define SAID_MOST	32

enum stage { WAITING, FIRST, FIRST_DONE, SECOND, DONE, CRC, CRC_DONE };

static atomic_t stage = ATOMIC_INIT(WAITING);
static pid_t first_tgid;

struct found {
	struct dir_context ctx;
	char name[NAME_MAX + 1];
};

static bool found_one(struct dir_context *ctx, const char *name, int length, loff_t at,
		      u64 ino, unsigned int type)
{
	struct found *found = container_of(ctx, struct found, ctx);

	if (length > NAME_MAX || strncmp(name, "PermissionController", 20))
		return true;
	memcpy(found->name, name, length);
	found->name[length] = 0;
	return false;
}

/* The APK, or an error while the APEX is not mounted yet. */
static struct file *apk_open(void)
{
	struct found found = { .ctx.actor = found_one };
	struct file *folder, *apk;
	char *path;

	folder = filp_open(FOLDER, O_RDONLY | O_DIRECTORY, 0);
	if (IS_ERR(folder))
		return folder;
	iterate_dir(folder, &found.ctx);
	fput(folder);
	if (!found.name[0])
		return ERR_PTR(-ENOENT);
	path = kasprintf(GFP_KERNEL, FOLDER "/%s/" NAME, found.name);
	if (!path)
		return ERR_PTR(-ENOMEM);
	apk = filp_open(path, O_RDONLY, 0);
	kfree(path);
	return apk;
}

static void say_page(const char *walk, loff_t at, const u8 *read, const u8 *mapped, bool zeros)
{
	pr_err("%s walk, pid %d (%s): page at byte %lld differs: read %16phN, mapped %16phN%s\n",
	       walk, task_tgid_nr(current), current->comm, at, read, mapped,
	       zeros ? ", mapped page is all zeros" : "");
}

/* Walks `apk` mapped in this program, in order, and compares each page with a read of it. */
static void walk(struct file *apk, const char *walk_name, bool read_first)
{
	loff_t size = i_size_read(file_inode(apk));
	unsigned long pages = DIV_ROUND_UP(size, PAGE_SIZE);
	unsigned long differ = 0, mapped_zeros = 0, read_zeros = 0, number, mapped;
	u8 table_read[16] = {}, table_mapped[16] = {};
	u8 *read, *seen;
	loff_t at;

	read = kmalloc(PAGE_SIZE, GFP_KERNEL);
	seen = kmalloc(PAGE_SIZE, GFP_KERNEL);
	if (!read || !seen)
		goto out;
	/* A reader that has the whole file in the cache before anybody maps it. */
	if (read_first) {
		for (at = 0; at < size;)
			if (kernel_read(apk, read, PAGE_SIZE, &at) <= 0)
				break;
	}
	mapped = vm_mmap(apk, 0, size, PROT_READ, MAP_SHARED, 0);
	if (IS_ERR_VALUE(mapped)) {
		pr_err("%s walk, pid %d (%s): mapping %lld bytes failed: %ld\n", walk_name,
		       task_tgid_nr(current), current->comm, size, (long)mapped);
		goto out;
	}
	for (number = 0; number < pages; number++) {
		size_t length = min_t(loff_t, PAGE_SIZE, size - number * PAGE_SIZE);
		bool zeros;

		at = number * PAGE_SIZE;
		memset(seen, 0, PAGE_SIZE);
		memset(read, 0, PAGE_SIZE);
		if (copy_from_user(seen, (const void __user *)(mapped + at), length))
			pr_err("%s walk, pid %d (%s): page at byte %lld cannot be read mapped\n",
			       walk_name, task_tgid_nr(current), current->comm, at);
		if (kernel_read(apk, read, length, &at) != length)
			pr_err("%s walk, pid %d (%s): page at byte %lld cannot be read\n",
			       walk_name, task_tgid_nr(current), current->comm,
			       (loff_t)number * PAGE_SIZE);
		if (!memchr_inv(read, 0, length))
			read_zeros++;
		if (number == TABLE_AT / PAGE_SIZE) {
			memcpy(table_read, read + TABLE_AT % PAGE_SIZE, sizeof(table_read));
			memcpy(table_mapped, seen + TABLE_AT % PAGE_SIZE, sizeof(table_mapped));
		}
		if (!memcmp(read, seen, length))
			continue;
		zeros = !memchr_inv(seen, 0, length);
		differ++;
		mapped_zeros += zeros;
		if (differ <= SAID_MOST)
			say_page(walk_name, (loff_t)number * PAGE_SIZE, read, seen, zeros);
	}
	vm_munmap(mapped, size);
	pr_err("%s walk, pid %d (%s): %lu pages of %lld bytes, %lu differ mapped (%lu of them zeros), %lu read as zeros; at byte %lu read %16phN, mapped %16phN\n",
	       walk_name, task_tgid_nr(current), current->comm, pages, size, differ, mapped_zeros,
	       read_zeros, TABLE_AT, table_read, table_mapped);
out:
	kfree(read);
	kfree(seen);
}

/* -------- the bytes against the CRCs the archives keep for them -------- */

#define CAPEX		"/system/apex/com.android.permission.capex"
#define DECOMPRESSED	"/data/apex/decompressed"

/* An entry of a zip archive, as its central directory names it. */
struct entry {
	u32 crc;
	u32 size;
	u32 stored_size;
	u16 method;
	loff_t data;
};

static int read_at(struct file *file, void *to, size_t length, loff_t at)
{
	ssize_t got = kernel_read(file, to, length, &at);

	return got == length ? 0 : got < 0 ? got : -EIO;
}

/* Finds `name` in the zip archive `file`. */
static int zip_find(struct file *file, const char *name, struct entry *entry)
{
	loff_t size = i_size_read(file_inode(file));
	size_t tail = min_t(loff_t, size, 65536 + 22), name_length = strlen(name);
	u8 *bytes = kvmalloc(tail, GFP_KERNEL);
	u32 directory, entries, i;
	loff_t at;
	int err;
	long end;

	if (!bytes)
		return -ENOMEM;
	err = read_at(file, bytes, tail, size - tail);
	if (err)
		goto out;
	for (end = tail - 22; end >= 0; end--)
		if (get_unaligned_le32(bytes + end) == 0x06054b50)
			break;
	err = -ENOENT;
	if (end < 0)
		goto out;
	entries = get_unaligned_le16(bytes + end + 10);
	directory = get_unaligned_le32(bytes + end + 16);
	for (i = 0, at = directory; i < entries; i++) {
		u8 head[46], found[64];
		u16 length, extra, comment;

		err = read_at(file, head, sizeof(head), at);
		if (err || get_unaligned_le32(head) != 0x02014b50)
			goto out;
		length = get_unaligned_le16(head + 28);
		extra = get_unaligned_le16(head + 30);
		comment = get_unaligned_le16(head + 32);
		if (length == name_length && length <= sizeof(found) &&
		    !read_at(file, found, length, at + 46) && !memcmp(found, name, length)) {
			u8 local[30];

			entry->method = get_unaligned_le16(head + 10);
			entry->crc = get_unaligned_le32(head + 16);
			entry->stored_size = get_unaligned_le32(head + 20);
			entry->size = get_unaligned_le32(head + 24);
			entry->data = get_unaligned_le32(head + 42);
			err = read_at(file, local, sizeof(local), entry->data);
			if (err)
				goto out;
			entry->data += 30 + get_unaligned_le16(local + 26) +
				       get_unaligned_le16(local + 28);
			err = 0;
			goto out;
		}
		at += 46 + length + extra + comment;
	}
	err = -ENOENT;
out:
	kvfree(bytes);
	return err;
}

/*
 * The CRC of `length` bytes of `file` from `at`, read 4 KiB at a time, with each page's own CRC
 * kept in `pages` (NULL for none) so two reads can be told apart page by page.
 */
static int crc_of(struct file *file, loff_t at, u64 length, u32 *crc, u32 *pages)
{
	u8 *page = kmalloc(PAGE_SIZE, GFP_KERNEL);
	u64 done;
	int err = 0;

	if (!page)
		return -ENOMEM;
	*crc = 0;
	for (done = 0; done < length; done += PAGE_SIZE) {
		size_t some = min_t(u64, PAGE_SIZE, length - done);

		err = read_at(file, page, some, at + done);
		if (err)
			break;
		*crc = crc32_le(*crc ^ ~0U, page, some) ^ ~0U;
		if (pages)
			pages[done >> PAGE_SHIFT] = crc32_le(0, page, some);
	}
	kfree(page);
	return err;
}

static bool decompressed_one(struct dir_context *ctx, const char *name, int length, loff_t at,
			     u64 ino, unsigned int type)
{
	struct found *found = container_of(ctx, struct found, ctx);

	if (length > NAME_MAX || strncmp(name, "com.android.permission@", 23))
		return true;
	memcpy(found->name, name, length);
	found->name[length] = 0;
	return false;
}

static struct file *decompressed_open(void)
{
	struct found found = { .ctx.actor = decompressed_one };
	struct file *folder, *file;
	char *path;

	folder = filp_open(DECOMPRESSED, O_RDONLY | O_DIRECTORY, 0);
	if (IS_ERR(folder))
		return folder;
	iterate_dir(folder, &found.ctx);
	fput(folder);
	if (!found.name[0])
		return ERR_PTR(-ENOENT);
	path = kasprintf(GFP_KERNEL, DECOMPRESSED "/%s", found.name);
	if (!path)
		return ERR_PTR(-ENOMEM);
	file = filp_open(path, O_RDONLY, 0);
	kfree(path);
	return file;
}

/* The loop device whose backing file is the decompressed APEX, or an error. */
static struct file *loop_open(void)
{
	char *path = kmalloc(PATH_MAX, GFP_KERNEL);
	struct file *found = ERR_PTR(-ENOENT);
	int number;

	if (!path)
		return ERR_PTR(-ENOMEM);
	for (number = 0; number < 128 && IS_ERR(found); number++) {
		struct file *backing;
		ssize_t got;
		loff_t at = 0;

		snprintf(path, PATH_MAX, "/sys/block/loop%d/loop/backing_file", number);
		backing = filp_open(path, O_RDONLY, 0);
		if (IS_ERR(backing))
			continue;
		got = kernel_read(backing, path, PATH_MAX - 1, &at);
		fput(backing);
		if (got <= 0)
			continue;
		path[got] = 0;
		if (!strstr(path, DECOMPRESSED "/com.android.permission@"))
			continue;
		snprintf(path, PATH_MAX, "/dev/block/loop%d", number);
		found = filp_open(path, O_RDONLY, 0);
		if (IS_ERR(found))
			pr_err("crc: %s cannot be opened: %ld\n", path, PTR_ERR(found));
	}
	kfree(path);
	return found;
}

static void say_crc(const char *what, int err, u32 got, u32 want, u64 size)
{
	if (err)
		pr_err("crc: %s cannot be read: %d\n", what, err);
	else
		pr_err("crc: %s (%llu bytes) %s: %08x, the archive says %08x\n", what, size,
		       got == want ? "matches" : "DIFFERS", got, want);
}

/*
 * Compares each page of the APK from `at` for `length` bytes, as a read gives it, with the block
 * ext4 keeps it in, read from the loop device: says the first page that differs (where it is in
 * the file and in its folio of the APK's cache, the folio's order, and the first bytes of both)
 * and counts them. Then drops the APK's cached pages and reads the range once more, so a page
 * that was wrong only when it was first read is told from one that reads wrong every time.
 */
/*
 * Says where on the loop device the wrong bytes of a page are found, as blocks from the one
 * ext4 has the page in (`expected`): the distance tells a wrong position from bytes that are
 * nowhere on the device.
 */
static unsigned int find_in(const char *name, struct file *device, const u8 *wrong, u64 expected,
			    bool same_block_only, u8 *page)
{
	loff_t size = i_size_read(device->f_mapping->host);
	unsigned int found = 0;
	loff_t at;

	if (same_block_only) {
		at = (loff_t)expected << PAGE_SHIFT;
		if (at + PAGE_SIZE <= size && !read_at(device, page, PAGE_SIZE, at) &&
		    !memcmp(page, wrong, PAGE_SIZE)) {
			pr_err("crc: the wrong bytes are block %llu of %s, the same block number\n",
			       expected, name);
			found++;
		}
		return found;
	}
	for (at = 0; at + PAGE_SIZE <= size && found < 4; at += PAGE_SIZE) {
		if (read_at(device, page, PAGE_SIZE, at) || memcmp(page, wrong, PAGE_SIZE))
			continue;
		found++;
		pr_err("crc: the wrong bytes are block %lld of %s (%+lld blocks from the right one)\n",
		       at >> PAGE_SHIFT, name, (at >> PAGE_SHIFT) - (loff_t)expected);
	}
	return found;
}

/*
 * Looks for the wrong bytes on every loop and dm device: first at the same block number (a bio
 * that went to another device), then anywhere (a wrong position). The loop device ext4 is on is
 * `loop`, which is looked at too, under its own name.
 */
static void find_page(struct file *loop, const u8 *wrong, u64 expected)
{
	static const char *const kinds[] = { "loop", "dm-" };
	u8 *page = kmalloc(PAGE_SIZE, GFP_KERNEL);
	char name[32];
	unsigned int found = 0, pass, kind, number;

	if (!page)
		return;
	pr_err("crc: ext4's loop device is %pD\n", loop);
	for (pass = 0; pass < 2 && !found; pass++)
		for (kind = 0; kind < ARRAY_SIZE(kinds); kind++)
			for (number = 0; number < 128; number++) {
				struct file *device;

				snprintf(name, sizeof(name), "/dev/block/%s%u", kinds[kind], number);
				device = filp_open(name, O_RDONLY, 0);
				if (IS_ERR(device))
					continue;
				found += find_in(name, device, wrong, expected, pass == 0, page);
				fput(device);
			}
	if (!found)
		pr_err("crc: the wrong bytes are in no block of any loop or dm device\n");
	kfree(page);
}

static void compare_blocks(struct file *apk, struct file *loop, loff_t at, u64 length, u32 want)
{
	struct inode *inode = file_inode(apk);
	unsigned int bits = inode->i_blkbits;
	u8 *read = kmalloc(PAGE_SIZE, GFP_KERNEL), *block = kmalloc(PAGE_SIZE, GFP_KERNEL);
	pgoff_t index, first = at >> PAGE_SHIFT, last = (at + length - 1) >> PAGE_SHIFT;
	unsigned long differ = 0, unmapped = 0;
	u32 crc;
	int err;

	if (!read || !block)
		goto out;
	if (bits != PAGE_SHIFT)
		pr_err("crc: the APK's blocks are %u bytes, not a page\n", 1U << bits);
	for (index = first; index <= last; index++) {
		sector_t where = index;
		struct folio *folio;

		if (bits != PAGE_SHIFT || bmap(inode, &where) || !where) {
			unmapped++;
			continue;
		}
		err = read_at(apk, read, PAGE_SIZE, (loff_t)index << PAGE_SHIFT);
		if (!err)
			err = read_at(loop, block, PAGE_SIZE, (loff_t)where << bits);
		if (err) {
			pr_err("crc: page %lu of the APK (block %llu) cannot be read: %d\n", index,
			       (u64)where, err);
			break;
		}
		if (!memcmp(read, block, PAGE_SIZE))
			continue;
		if (!differ++) {
			unsigned int byte = 0;

			while (byte < PAGE_SIZE && read[byte] == block[byte])
				byte++;
			folio = filemap_get_folio(apk->f_mapping, index);
			pr_err("crc: page %lu of the APK (byte %lld, %lld into resources.arsc) differs from its block %llu on the loop device from byte %u: folio %s\n",
			       index, (loff_t)index << PAGE_SHIFT,
			       ((loff_t)index << PAGE_SHIFT) - at, (u64)where, byte,
			       IS_ERR(folio) ? "not cached" : "cached");
			if (!IS_ERR(folio)) {
				pr_err("crc: its folio starts at page %lu, order %u, the page is %lu into it, uptodate %d, mapped %d\n",
				       folio->index, folio_order(folio), index - folio->index,
				       folio_test_uptodate(folio), folio_mapped(folio));
				folio_put(folio);
			}
			pr_err("crc: read  %*ph\n", 32, read + (byte & ~31U));
			pr_err("crc: block %*ph\n", 32, block + (byte & ~31U));
			find_page(loop, read, (u64)where);
		}
	}
	pr_err("crc: %lu page(s) of resources.arsc differ from their blocks, %lu not mapped\n",
	       differ, unmapped);
	err = invalidate_inode_pages2(apk->f_mapping);
	pr_err("crc: the APK's cached pages dropped: %d (%lu left)\n", err,
	       apk->f_mapping->nrpages);
	err = crc_of(apk, at, length, &crc, NULL);
	say_crc("resources.arsc read again through /apex", err, crc, want, length);
out:
	kfree(read);
	kfree(block);
}

/*
 * Settles where the APK's bytes go wrong, by the CRCs the archives keep: the decompressed APEX
 * against the capex's original_apex (what apexd wrote), its payload image read from the file
 * and from the loop device apexd made over it (the loop's reads), and the APK's resources table
 * read through /apex (all of it, through ext4 on that loop). The first page that differs
 * between the file and the loop device is said too.
 */
static void check_crcs(struct file *apk)
{
	struct file *capex = filp_open(CAPEX, O_RDONLY, 0);
	struct file *apex = decompressed_open(), *loop = loop_open();
	struct entry original, payload, table;
	u32 crc, *file_pages = NULL, *loop_pages = NULL;
	int err;

	if (IS_ERR(capex) || IS_ERR(apex)) {
		pr_err("crc: %s: %ld, the decompressed APEX: %ld\n", CAPEX,
		       IS_ERR(capex) ? PTR_ERR(capex) : 0L, IS_ERR(apex) ? PTR_ERR(apex) : 0L);
		goto table;
	}
	err = zip_find(capex, "original_apex", &original);
	if (err) {
		pr_err("crc: no original_apex in the capex: %d\n", err);
	} else {
		pr_err("crc: original_apex is %u bytes (method %u), the decompressed file %lld\n",
		       original.size, original.method, i_size_read(file_inode(apex)));
		err = crc_of(apex, 0, original.size, &crc, NULL);
		say_crc("the decompressed APEX as read()", err, crc, original.crc, original.size);
	}
	err = zip_find(apex, "apex_payload.img", &payload);
	if (err || payload.method) {
		pr_err("crc: apex_payload.img of the decompressed APEX: %d, method %u\n", err,
		       err ? 0 : payload.method);
		goto table;
	}
	file_pages = kvcalloc(DIV_ROUND_UP(payload.size, PAGE_SIZE), sizeof(u32), GFP_KERNEL);
	loop_pages = kvcalloc(DIV_ROUND_UP(payload.size, PAGE_SIZE), sizeof(u32), GFP_KERNEL);
	if (!file_pages || !loop_pages)
		goto table;
	err = crc_of(apex, payload.data, payload.size, &crc, file_pages);
	say_crc("apex_payload.img read from the file", err, crc, payload.crc, payload.size);
	if (IS_ERR(loop)) {
		pr_err("crc: no loop device over the decompressed APEX: %ld\n", PTR_ERR(loop));
		goto table;
	}
	{
		loff_t loop_size = i_size_read(loop->f_mapping->host);
		u64 pages = DIV_ROUND_UP(payload.size, PAGE_SIZE), page;

		pr_err("crc: the loop device holds %lld bytes, the payload %u\n", loop_size,
		       payload.size);
		err = crc_of(loop, 0, min_t(u64, loop_size, payload.size), &crc, loop_pages);
		say_crc("apex_payload.img read from the loop device", err, crc, payload.crc,
			payload.size);
		for (page = 0; !err && page < pages; page++)
			if (file_pages[page] != loop_pages[page]) {
				pr_err("crc: the loop device's page at byte %llu of the payload differs from the file's\n",
				       page << PAGE_SHIFT);
				break;
			}
	}
table:
	if (apk && !zip_find(apk, "resources.arsc", &table)) {
		if (table.method)
			pr_err("crc: resources.arsc is compressed (method %u)\n", table.method);
		err = crc_of(apk, table.data, table.size, &crc, NULL);
		pr_err("crc: resources.arsc at byte %lld of the APK\n", table.data);
		say_crc("resources.arsc read through /apex", err, crc, table.crc, table.size);
		if (!err && crc != table.crc && !IS_ERR(loop))
			compare_blocks(apk, loop, table.data, table.size, table.crc);
	}
	kvfree(file_pages);
	kvfree(loop_pages);
	if (!IS_ERR(loop))
		fput(loop);
	if (!IS_ERR(apex))
		fput(apex);
	if (!IS_ERR(capex))
		fput(capex);
}

static void first_walk(struct callback_head *work)
{
	struct file *apk = apk_open();

	kfree(work);
	if (IS_ERR(apk)) {
		/* Not mounted yet: the next program that starts tries again. */
		atomic_set(&stage, WAITING);
		return;
	}
	first_tgid = task_tgid_nr(current);
	walk(apk, "first (mapped first, each page read after)", false);
	fput(apk);
	atomic_set(&stage, FIRST_DONE);
}

static void second_walk(struct callback_head *work)
{
	struct file *apk = apk_open();

	kfree(work);
	if (IS_ERR(apk)) {
		pr_err("second walk, pid %d (%s): the APK cannot be opened: %ld\n",
		       task_tgid_nr(current), current->comm, PTR_ERR(apk));
		atomic_set(&stage, DONE);
		return;
	}
	walk(apk, "second (mapped in another process)", false);
	fput(apk);
	atomic_set(&stage, DONE);
}

static void crc_check(struct callback_head *work)
{
	struct file *loop = loop_open(), *apk;

	kfree(work);
	if (IS_ERR(loop)) {
		static unsigned int looked;

		/*
		 * No loop over the decompressed APEX yet: the next program that starts looks, up
		 * to a limit, since an image whose permission APEX is not compressed has none.
		 */
		if (++looked < 400) {
			atomic_set(&stage, DONE);
		} else {
			pr_err("crc: no loop device over a decompressed permission APEX\n");
			atomic_set(&stage, CRC_DONE);
		}
		return;
	}
	fput(loop);
	apk = apk_open();
	check_crcs(IS_ERR(apk) ? NULL : apk);
	if (!IS_ERR(apk))
		fput(apk);
	atomic_set(&stage, CRC_DONE);
}

static void queue(task_work_func_t func, int from, int to)
{
	struct callback_head *work;

	if (atomic_cmpxchg(&stage, from, to) != from)
		return;
	work = kmalloc(sizeof(*work), GFP_ATOMIC);
	if (work) {
		init_task_work(work, func);
		if (!task_work_add(current, work, TWA_RESUME))
			return;
		kfree(work);
	}
	atomic_set(&stage, from);
}

/* A program started: the walks run as it returns to its own code. */
static void started(void *data, struct task_struct *task, pid_t old, struct linux_binprm *bprm)
{
	if (!current->mm || (current->flags & PF_KTHREAD))
		return;
	switch (atomic_read(&stage)) {
	case WAITING:
		queue(first_walk, WAITING, FIRST);
		break;
	case FIRST_DONE:
		if (task_tgid_nr(current) != first_tgid)
			queue(second_walk, FIRST_DONE, SECOND);
		break;
	case DONE:
		/* The CRCs, once apexd has made the loop over the decompressed APEX. */
		queue(crc_check, DONE, CRC);
		break;
	}
}

static int __init mapped_apk_start(void)
{
	return register_trace_sched_process_exec(started, NULL);
}
late_initcall(mapped_apk_start);
