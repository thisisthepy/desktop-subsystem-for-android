// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The guest's graphics memory, where the kernel is a program of the host: /dev/dsa_graphics_memory
 * as a VM's kernel has it (the same commands, the same grants table, the same release slots), with
 * the kernel's own memory lent to the renderer where a VM has memory of the host's.
 *
 * The renderer is the host's program "graphics-memory" (HOSTED_GRAPHICS_MEMORY_LINK). The first
 * time a process opens the device, the kernel connects to it and lends it the memory of the
 * table's first unit (the grants table's first DSA_UNIT_TABLE_BYTES, then the release slots'
 * first DSA_UNIT_SLOT_BYTES), which the renderer writes the table's header into. That connection
 * then carries the renderer's requests: back a piece of the data window, or another unit of the
 * table, and drop one. The kernel makes each with memory of its own, on a connection of its own
 * whose memory the renderer takes (link.c, hosted_link_share), and says on it what the memory is
 * for; a piece larger than one connection lends comes in parts, each on a connection of its own. So the memory is made as apps allocate, one piece for each, and given back as the renderer
 * drops it: nothing is reserved, and the window is only the renderer's address space.
 *
 * Every record on these connections is four __u64s, lowest byte first: what it is, then three
 * numbers (DSA_LINK_*). The renderer numbers each request, and the kernel's answers carry the
 * number, so memory that comes late for a request the kernel refused is never taken for another.
 *
 * A process binds a grant by its key as with a VM's kernel; its mapping is the piece's pages
 * themselves, inserted when it maps them and taken away when it lets the grant go. Letting go of a
 * grant the renderer revoked tells it on its process pipe, as a VM's kernel does, so it takes the
 * grant back at once: the kernel connects to "graphics-process", says DSA_GFX_NOTE_HELLO where a
 * process says its confirm word, then DSA_GFX_NOTE_RELEASED.
 *
 * Without a renderer the device refuses to open, which tells the guest's Vulkan driver to keep its
 * copies as before. When the renderer goes, the grants it made stay with the processes that
 * bound them until they let go; the next open after that connects again.
 */

#include <linux/err.h>
#include <linux/fs.h>
#include <linux/kthread.h>
#include <linux/miscdevice.h>
#include <linux/mm.h>
#include <linux/mutex.h>
#include <linux/net.h>
#include <linux/random.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <linux/uio.h>
#include <linux/workqueue.h>
#include <linux/xarray.h>

#include <asm/host.h>
#include <asm/hosted_link.h>

#include "link.h"

#define DSA_GRAPHICS_GRANULE		0x10000ULL
#define DSA_GRANTS_MAGIC		"DSAGRNT3"
#define DSA_GRANT_ENTRY_BYTES		64
#define DSA_RELEASE_SLOT_ENTRY_BYTES	8
#define DSA_UNIT_SLOTS			8192ULL
#define DSA_UNIT_TABLE_BYTES		(DSA_UNIT_SLOTS * DSA_GRANT_ENTRY_BYTES)
#define DSA_UNIT_SLOT_BYTES		(DSA_UNIT_SLOTS * DSA_RELEASE_SLOT_ENTRY_BYTES)
#define DSA_UNIT_BYTES			(DSA_UNIT_TABLE_BYTES + DSA_UNIT_SLOT_BYTES)
#define DSA_GRANTS_REGION_ID_AT		8
#define DSA_GRANTS_DATA_LENGTH_AT	16
#define DSA_GRANTS_GRANULE_AT		24
#define DSA_GRANTS_SLOTS_AT		56
#define DSA_GRANT_KEY_AT		0
#define DSA_GRANT_OFFSET_AT		8
#define DSA_GRANT_LENGTH_AT		16
#define DSA_GRANT_SEQ_AT		24
#define DSA_SLOT_BOUND			1
#define DSA_SLOT_RELEASED		2

/* What a record is (dsx_hal::graphics_link). */
#define DSA_LINK_TABLE		1	/* kernel: this connection's memory is the table's first unit */
#define DSA_LINK_PIECE		2	/* kernel: this connection's memory is the part at a, b bytes, of request c */
#define DSA_LINK_UNIT		3	/* kernel: this connection's memory is the table's unit a, of request c */
#define DSA_LINK_REFUSED	4	/* kernel: request c (a: what, b: where) is not made */
#define DSA_LINK_READY		8	/* renderer: the header is written; a: the window's bytes, b: its units */
#define DSA_LINK_GROW_PIECE	9	/* renderer: request c, back b bytes at a */
#define DSA_LINK_DROP_PIECE	10	/* renderer: drop the piece at a */
#define DSA_LINK_GROW_UNIT	11	/* renderer: request c, back the table's unit a */
#define DSA_LINK_DROP_UNIT	12	/* renderer: drop the table's unit a */

/* The renderer's process pipe and what the kernel says on it (dsx_graphics_memory.h). */
#define DSA_GFX_NOTE_LINK	"graphics-process"
#define DSA_GFX_NOTE_HELLO	101
#define DSA_GFX_NOTE_RELEASED	0x31525344 /* "DSR1" */

struct dsa_graphics_memory_info {
	__u64 length;
	__u64 granule;
	__u64 region_id;
	__u64 ack_bytes;
};

struct dsa_graphics_memory_grant {
	__u64 offset;
	__u64 length;
	__u64 key;
};

#define DSA_GRAPHICS_MEMORY_INFO	_IOR('D', 0x51, struct dsa_graphics_memory_info)
#define DSA_GRAPHICS_MEMORY_BIND	_IOW('D', 0x52, struct dsa_graphics_memory_grant)
#define DSA_GRAPHICS_MEMORY_RELEASE	_IOW('D', 0x53, __u64)

/*
 * A unit of the table, or a part of a piece of the window: memory lent to the renderer on a
 * connection. A connection lends at most HOSTED_LINK_SHARED_MOST bytes, so a larger piece comes in
 * parts, each on its own connection, one after the other.
 */
struct gfx_part {
	struct socket *sock;
	struct link_shared *shared;
	u64 at;			/* the part's offset in the window, or the unit's number */
	u64 length;
	u64 piece;		/* the offset of the piece the part is of */
};

/* One grant a file holds. Stored at each of its granules in the file's xarray. */
struct gfx_binding {
	u64 start;
	u64 count;
	u64 slot;
	u64 seq;
};

struct gfx_file {
	struct xarray grants;
};

/*
 * What the renderer and the kernel share now. Its parts stay until every binding of its grants is
 * let go, after the renderer went too.
 */
struct gfx_table {
	struct socket *sock;		/* the renderer's requests and the kernel's answers */
	struct gfx_part *first;		/* the table's first unit, the connection's own memory */
	struct xarray units;		/* the units past the first, by number */
	struct xarray window;		/* the window's pieces, at each of their granules */
	u64 window_length;
	u64 units_most;
	unsigned long bound;		/* how many grants files hold */
	bool gone;			/* the renderer ended the connection */
};

/* Guards the table, every file's bindings and the bound entries. */
static DEFINE_MUTEX(gfx_lock);
/* Held while an open connects to the renderer, so one connection is made at a time. */
static DEFINE_MUTEX(gfx_connecting);
static struct gfx_table *gfx;
/* The entries some file holds, by entry: one file holds a grant at a time. */
static DEFINE_XARRAY(gfx_bound);
static struct address_space *gfx_mapping;

static int gfx_send(struct socket *sock, u64 what, u64 a, u64 b, u64 c)
{
	__le64 record[4] = { cpu_to_le64(what), cpu_to_le64(a), cpu_to_le64(b), cpu_to_le64(c) };
	struct msghdr msg = { .msg_flags = MSG_NOSIGNAL };
	struct kvec vec = { .iov_base = record, .iov_len = sizeof(record) };
	int sent = kernel_sendmsg(sock, &msg, &vec, 1, sizeof(record));

	if (sent == sizeof(record))
		return 0;
	return sent < 0 ? sent : -EIO;
}

/* The next record on `sock`: 1, 0 at the connection's end, or an error. */
static int gfx_receive(struct socket *sock, u64 *what, u64 *a, u64 *b, u64 *c)
{
	__le64 record[4];
	size_t got = 0;

	while (got < sizeof(record)) {
		struct msghdr msg = {};
		struct kvec vec = { .iov_base = (u8 *)record + got, .iov_len = sizeof(record) - got };
		int read = kernel_recvmsg(sock, &msg, &vec, 1, vec.iov_len, 0);

		if (read <= 0)
			return read;
		got += read;
	}
	*what = le64_to_cpu(record[0]);
	*a = le64_to_cpu(record[1]);
	*b = le64_to_cpu(record[2]);
	*c = le64_to_cpu(record[3]);
	return 1;
}

/* Lets go of a part: the renderer has dropped it, or the table goes. */
static void gfx_part_free(struct gfx_part *part)
{
	if (!part)
		return;
	if (part->sock)
		sock_release(part->sock);
	if (!IS_ERR_OR_NULL(part->shared))
		hosted_link_unshare(part->shared);
	kfree(part);
}

/*
 * Makes `length` bytes of memory on a connection of its own and lends them to the renderer, then
 * says on it what they are for (`what`, `at`) and for which request. NULL when the memory or the
 * connection cannot be made.
 */
static struct gfx_part *gfx_part_make(u64 what, u64 at, u64 length, u64 request)
{
	struct gfx_part *part = kzalloc(sizeof(*part), GFP_KERNEL);

	if (!part)
		return NULL;
	part->at = at;
	part->length = length;
	if (hosted_link_connect(HOSTED_GRAPHICS_MEMORY_LINK, &part->sock)) {
		part->sock = NULL;
		goto fail;
	}
	part->shared = hosted_link_share(part->sock, DIV_ROUND_UP(length, HOSTED_SHARE_PIECE));
	if (IS_ERR(part->shared))
		goto fail;
	/*
	 * A piece of the window backs one allocation of an app's, which the renderer hands to the
	 * GPU's driver as a whole when it maps it: the driver takes only committed memory. A unit of
	 * the table is committed piece by piece where the renderer or the kernel first touches it.
	 */
	if (what == DSA_LINK_PIECE) {
		unsigned long piece;

		for (piece = 0; piece < DIV_ROUND_UP(length, HOSTED_SHARE_PIECE); piece++)
			if (hosted_link_ready(hosted_link_piece(part->shared, piece)))
				goto fail;
	}
	if (gfx_send(part->sock, what, at, what == DSA_LINK_PIECE ? length : 0, request))
		goto fail;
	return part;
fail:
	gfx_part_free(part);
	return NULL;
}

/*
 * The byte `offset` of a part, which no u64 there crosses the end of a piece at, or NULL when the
 * host has no memory for its piece: a piece is committed when it is first touched, and the
 * kernel has it committed before it touches it.
 */
static u8 *gfx_part_at(struct gfx_part *part, u64 offset)
{
	struct page *first = hosted_link_piece(part->shared, offset / HOSTED_SHARE_PIECE);

	if (hosted_link_ready(first))
		return NULL;
	return page_address(first) + offset % HOSTED_SHARE_PIECE;
}

/* Unit `unit` of the table, or NULL when it is not backed. Under gfx_lock. */
static struct gfx_part *gfx_unit(struct gfx_table *table, u64 unit)
{
	return unit ? xa_load(&table->units, unit) : table->first;
}

/* Entry `slot`'s bytes, or NULL when its unit is not backed or has no memory. Under gfx_lock. */
static u8 *gfx_entry(struct gfx_table *table, u64 slot)
{
	struct gfx_part *unit = gfx_unit(table, (slot + 1) / DSA_UNIT_SLOTS);

	if (!unit)
		return NULL;
	return gfx_part_at(unit, ((slot + 1) % DSA_UNIT_SLOTS) * DSA_GRANT_ENTRY_BYTES);
}

/*
 * Entry `slot`'s release slot, or NULL when its unit is not backed or has no memory. Under
 * gfx_lock.
 */
static u64 *gfx_slot(struct gfx_table *table, u64 slot)
{
	struct gfx_part *unit = gfx_unit(table, (slot + 1) / DSA_UNIT_SLOTS);

	if (!unit)
		return NULL;
	return (u64 *)gfx_part_at(unit, DSA_UNIT_TABLE_BYTES +
				  ((slot + 1) % DSA_UNIT_SLOTS) * DSA_RELEASE_SLOT_ENTRY_BYTES);
}

static u64 gfx_load(const u8 *at)
{
	return READ_ONCE(*(const u64 *)at);
}

/* Every part of `table`, and the table: nothing binds its grants any more. */
static void gfx_table_free(struct gfx_table *table)
{
	struct gfx_part *part;
	unsigned long index;

	xa_for_each(&table->window, index, part) {
		if (part->at / DSA_GRAPHICS_GRANULE == index)
			gfx_part_free(part);
	}
	xa_destroy(&table->window);
	xa_for_each(&table->units, index, part)
		gfx_part_free(part);
	xa_destroy(&table->units);
	gfx_part_free(table->first);
	if (table->sock)
		sock_release(table->sock);
	kfree(table);
}

/*
 * The renderer is gone and no grant of its table is bound: it goes. Its reader ended already: it
 * says the renderer is gone as the last thing it does with the table. Under gfx_lock.
 */
static void gfx_table_done(void)
{
	struct gfx_table *table = gfx;

	if (!table || !table->gone || table->bound)
		return;
	gfx = NULL;
	gfx_table_free(table);
}

/* Takes the part away from the window's granules. Under gfx_lock. */
static void gfx_window_erase(struct gfx_table *table, struct gfx_part *part)
{
	u64 granule;

	for (granule = 0; granule < part->length / DSA_GRAPHICS_GRANULE; granule++)
		xa_erase(&table->window, part->at / DSA_GRAPHICS_GRANULE + granule);
}

/* Puts the part at each of its granules of the window. Under gfx_lock. */
static int gfx_window_insert(struct gfx_table *table, struct gfx_part *part)
{
	u64 granule;
	int error = 0;

	for (granule = 0; granule < part->length / DSA_GRAPHICS_GRANULE; granule++) {
		error = xa_insert(&table->window, part->at / DSA_GRAPHICS_GRANULE + granule, part,
				  GFP_KERNEL);
		if (error)
			break;
	}
	if (error) {
		while (granule--)
			xa_erase(&table->window, part->at / DSA_GRAPHICS_GRANULE + granule);
	}
	return error;
}

/*
 * Drops the piece at `offset`: each of its parts, which the renderer no longer maps and no file
 * binds.
 */
static void gfx_drop_piece(struct gfx_table *table, u64 offset)
{
	struct gfx_part *part;
	u64 at = offset;

	for (;;) {
		mutex_lock(&gfx_lock);
		part = at < table->window_length ?
			xa_load(&table->window, at / DSA_GRAPHICS_GRANULE) : NULL;
		if (part && part->piece == offset && part->at == at)
			gfx_window_erase(table, part);
		else
			part = NULL;
		mutex_unlock(&gfx_lock);
		if (!part)
			return;
		at += part->length;
		gfx_part_free(part);
	}
}

/*
 * Backs `length` bytes of the window at `offset`, as the renderer asked: a part on a connection
 * of its own for each HOSTED_LINK_SHARED_MOST bytes, in order.
 */
static int gfx_grow_piece(struct gfx_table *table, u64 offset, u64 length, u64 request)
{
	struct gfx_part *part;
	u64 at, size;
	int error = 0;

	if (!length || offset % DSA_GRAPHICS_GRANULE || length % DSA_GRAPHICS_GRANULE ||
	    offset >= table->window_length || length > table->window_length - offset)
		return -EINVAL;
	for (at = offset; at < offset + length; at += size) {
		size = min_t(u64, offset + length - at, HOSTED_LINK_SHARED_MOST);
		part = gfx_part_make(DSA_LINK_PIECE, at, size, request);
		if (!part) {
			error = -ENOMEM;
			break;
		}
		part->piece = offset;
		mutex_lock(&gfx_lock);
		error = gfx_window_insert(table, part);
		mutex_unlock(&gfx_lock);
		if (error) {
			gfx_part_free(part);
			break;
		}
	}
	/* The parts made before stay with the renderer, which drops the piece it did not get. */
	if (error)
		gfx_drop_piece(table, offset);
	return error;
}

static int gfx_grow_unit(struct gfx_table *table, u64 unit, u64 request)
{
	struct gfx_part *part;
	int error;

	if (!unit || unit >= table->units_most)
		return -EINVAL;
	part = gfx_part_make(DSA_LINK_UNIT, unit, DSA_UNIT_BYTES, request);
	if (!part)
		return -ENOMEM;
	mutex_lock(&gfx_lock);
	error = xa_insert(&table->units, unit, part, GFP_KERNEL);
	mutex_unlock(&gfx_lock);
	if (error)
		gfx_part_free(part);
	return error;
}

static void gfx_drop_unit(struct gfx_table *table, u64 unit)
{
	struct gfx_part *part;

	mutex_lock(&gfx_lock);
	part = unit ? xa_erase(&table->units, unit) : NULL;
	mutex_unlock(&gfx_lock);
	gfx_part_free(part);
}

/*
 * Serves the renderer's requests until it ends the connection. The thread sleeps in the
 * connection's read, which the host wakes when a record comes.
 */
static int gfx_read(void *data)
{
	struct gfx_table *table = data;
	u64 what, a, b, c;
	int error;

	while (gfx_receive(table->sock, &what, &a, &b, &c) == 1) {
		switch (what) {
		case DSA_LINK_GROW_PIECE:
			error = gfx_grow_piece(table, a, b, c);
			if (error)
				gfx_send(table->sock, DSA_LINK_REFUSED, DSA_LINK_PIECE, a, c);
			break;
		case DSA_LINK_DROP_PIECE:
			gfx_drop_piece(table, a);
			break;
		case DSA_LINK_GROW_UNIT:
			error = gfx_grow_unit(table, a, c);
			if (error)
				gfx_send(table->sock, DSA_LINK_REFUSED, DSA_LINK_UNIT, a, c);
			break;
		case DSA_LINK_DROP_UNIT:
			gfx_drop_unit(table, a);
			break;
		}
	}
	/* The last this thread does with the table: whoever lets go of its last grant frees it. */
	mutex_lock(&gfx_lock);
	table->gone = true;
	gfx_table_done();
	mutex_unlock(&gfx_lock);
	return 0;
}

/*
 * Connects to the renderer and lends it the table's first unit, which it writes the header into.
 * Under gfx_connecting, not gfx_lock; 0 once `gfx` is the renderer's table.
 */
static int gfx_connect(void)
{
	struct task_struct *reader;
	struct gfx_table *table;
	u64 what, a, b, c;
	const u8 *header;
	int error;

	error = -ENOMEM;
	table = kzalloc(sizeof(*table), GFP_KERNEL);
	if (!table)
		goto out;
	xa_init(&table->units);
	xa_init(&table->window);
	error = hosted_link_connect(HOSTED_GRAPHICS_MEMORY_LINK, &table->sock);
	if (error) {
		table->sock = NULL;
		goto fail;
	}
	error = -ENOMEM;
	table->first = kzalloc(sizeof(*table->first), GFP_KERNEL);
	if (!table->first)
		goto fail;
	table->first->length = DSA_UNIT_BYTES;
	table->first->shared = hosted_link_share(table->sock, DSA_UNIT_BYTES / HOSTED_SHARE_PIECE);
	if (IS_ERR(table->first->shared)) {
		error = PTR_ERR(table->first->shared);
		goto fail;
	}
	/* The renderer writes the header in the first piece as soon as it has it. */
	error = hosted_link_ready(hosted_link_piece(table->first->shared, 0));
	if (error)
		goto fail;
	error = gfx_send(table->sock, DSA_LINK_TABLE, 0, 0, 0);
	if (error)
		goto fail;
	/* The renderer writes the header, then says so. */
	error = gfx_receive(table->sock, &what, &a, &b, &c);
	if (error != 1 || what != DSA_LINK_READY) {
		error = error < 0 ? error : -ECONNREFUSED;
		goto fail;
	}
	header = gfx_part_at(table->first, 0);
	if (!header || memcmp(header, DSA_GRANTS_MAGIC, 8) || !a || a % DSA_GRAPHICS_GRANULE || !b ||
	    gfx_load(header + DSA_GRANTS_DATA_LENGTH_AT) != a ||
	    gfx_load(header + DSA_GRANTS_GRANULE_AT) != DSA_GRAPHICS_GRANULE) {
		error = -EPROTO;
		goto fail;
	}
	table->window_length = a;
	table->units_most = b;
	/* The table is the device's before its reader runs, which may find the renderer gone. */
	mutex_lock(&gfx_lock);
	gfx = table;
	mutex_unlock(&gfx_lock);
	reader = kthread_run(gfx_read, table, "dsa-graphics-memory");
	if (IS_ERR(reader)) {
		mutex_lock(&gfx_lock);
		gfx = NULL;
		mutex_unlock(&gfx_lock);
		error = PTR_ERR(reader);
		goto fail;
	}
	pr_info("dsa_graphics_memory: a window of %llu MiB shared with the renderer\n", a >> 20);
	return 0;
fail:
	if (table) {
		xa_destroy(&table->units);
		xa_destroy(&table->window);
		gfx_part_free(table->first);
		if (table->sock)
			sock_release(table->sock);
		kfree(table);
	}
out:
	return error;
}

/*
 * Telling the renderer that a grant it revoked was let go: a work item, so letting go never waits
 * on a connection, and let-gos that come while one is queued share its note.
 */
static void gfx_note(struct work_struct *work)
{
	struct socket *sock;
	struct msghdr msg = { .msg_flags = MSG_NOSIGNAL };
	u32 words[2] = { DSA_GFX_NOTE_HELLO, DSA_GFX_NOTE_RELEASED };
	struct kvec vec = { .iov_base = words, .iov_len = sizeof(words) };
	int error;

	error = hosted_link_connect(DSA_GFX_NOTE_LINK, &sock);
	if (!error) {
		error = kernel_sendmsg(sock, &msg, &vec, 1, sizeof(words));
		error = error == sizeof(words) ? 0 : error < 0 ? error : -EIO;
		sock_release(sock);
	}
	if (error)
		pr_info_ratelimited("dsa_graphics_memory: the renderer was not told of released memory: %d\n",
				    error);
}

static DECLARE_WORK(gfx_note_work, gfx_note);

/* Whether `file` holds a grant covering `size` bytes at `offset`. Under gfx_lock. */
static bool gfx_holds(struct gfx_file *file, u64 offset, u64 size)
{
	struct gfx_binding *binding = xa_load(&file->grants, offset / DSA_GRAPHICS_GRANULE);
	u64 end;

	if (!binding)
		return false;
	end = (binding->start + binding->count) * DSA_GRAPHICS_GRANULE;
	return size <= end - offset;
}

/*
 * Lets `binding` go: every mapping of its pages goes, then the release slot tells the renderer.
 * Under gfx_lock.
 */
static void gfx_let_go(struct gfx_file *file, struct gfx_binding *binding)
{
	struct gfx_table *table = gfx;
	const u8 *entry;
	u64 *slot;
	u64 i;

	for (i = 0; i < binding->count; i++)
		xa_erase(&file->grants, binding->start + i);
	if (gfx_mapping)
		unmap_mapping_range(gfx_mapping, binding->start * DSA_GRAPHICS_GRANULE,
				    binding->count * DSA_GRAPHICS_GRANULE, 1);
	xa_erase(&gfx_bound, binding->slot);
	smp_mb();
	/* A renderer keeps the entry's unit while the entry is bound; one that went keeps nothing. */
	slot = gfx_slot(table, binding->slot);
	entry = gfx_entry(table, binding->slot);
	if (slot && entry) {
		WRITE_ONCE(*slot, (binding->seq << 2) | DSA_SLOT_RELEASED);
		/*
		 * Then the key, after a full barrier: the renderer zeroes the key, then reads the
		 * slot. Either it sees "released", or this sees the key gone and tells it.
		 */
		smp_mb();
		if (!table->gone && !gfx_load(entry + DSA_GRANT_KEY_AT))
			schedule_work(&gfx_note_work);
	}
	table->bound--;
	kfree(binding);
	gfx_table_done();
}

/*
 * The entry whose key is `key`, among as many as the header counts now, or U64_MAX. Under gfx_lock.
 *
 * The renderer writes an entry wherever it has a free one and tells the kernel nothing, so the
 * entries are looked at one after the other, as the VM's driver does: a run of entries in each
 * piece, with the unit and the piece found once for the run rather than for each entry.
 */
static u64 gfx_find(struct gfx_table *table, u64 key)
{
	const u8 *header = gfx_part_at(table->first, DSA_GRANTS_SLOTS_AT);
	const u64 each = HOSTED_SHARE_PIECE / DSA_GRANT_ENTRY_BYTES;
	u64 count, slot = 0;

	if (!header)
		return U64_MAX;
	count = min(gfx_load(header), table->units_most * DSA_UNIT_SLOTS - 1);
	while (slot < count) {
		/* Entry `slot` is entry `in` of its unit; the unit's entry 0 is the header. */
		u64 in = (slot + 1) % DSA_UNIT_SLOTS;
		u64 run = min(each - in % each, count - slot);
		struct gfx_part *unit = gfx_unit(table, (slot + 1) / DSA_UNIT_SLOTS);
		const u8 *entry;
		u64 i;

		if (!unit)
			break;
		entry = gfx_part_at(unit, in * DSA_GRANT_ENTRY_BYTES);
		if (!entry)
			break;
		for (i = 0; i < run; i++, entry += DSA_GRANT_ENTRY_BYTES)
			if (gfx_load(entry + DSA_GRANT_KEY_AT) == key)
				return slot + i;
		slot += run;
	}
	return U64_MAX;
}

static long gfx_bind(struct gfx_file *file, void __user *arg)
{
	struct dsa_graphics_memory_grant grant;
	struct gfx_table *table;
	struct gfx_binding *binding;
	struct gfx_part *part, *last;
	u64 index, count, slot, seq, i;
	const u8 *entry;
	u64 *release;
	long err = 0;

	if (copy_from_user(&grant, arg, sizeof(grant)))
		return -EFAULT;
	if (!grant.key || !grant.length || grant.offset % DSA_GRAPHICS_GRANULE ||
	    grant.length % DSA_GRAPHICS_GRANULE)
		return -EINVAL;
	index = grant.offset / DSA_GRAPHICS_GRANULE;
	count = grant.length / DSA_GRAPHICS_GRANULE;
	binding = kzalloc(sizeof(*binding), GFP_KERNEL);
	if (!binding)
		return -ENOMEM;

	mutex_lock(&gfx_lock);
	table = gfx;
	if (!table || table->gone || grant.offset >= table->window_length ||
	    grant.length > table->window_length - grant.offset) {
		err = table && !table->gone ? -EINVAL : -ENODEV;
		goto out;
	}
	/* The grant lies in one piece the renderer backed. */
	part = xa_load(&table->window, index);
	last = xa_load(&table->window, index + count - 1);
	if (!part || !last || part->piece != last->piece) {
		err = -EACCES;
		goto out;
	}
	slot = gfx_find(table, grant.key);
	if (slot == U64_MAX) {
		err = -EACCES;
		goto out;
	}
	entry = gfx_entry(table, slot);
	release = gfx_slot(table, slot);
	if (!entry || !release) {
		err = -ENOMEM;
		goto out;
	}
	smp_rmb();
	seq = gfx_load(entry + DSA_GRANT_SEQ_AT);
	if (gfx_load(entry + DSA_GRANT_OFFSET_AT) != grant.offset ||
	    gfx_load(entry + DSA_GRANT_LENGTH_AT) != grant.length) {
		err = -EACCES;
		goto out;
	}
	if (xa_load(&gfx_bound, slot) || xa_load(&file->grants, index)) {
		err = -EBUSY;
		goto out;
	}
	err = xa_err(xa_store(&gfx_bound, slot, xa_mk_value(1), GFP_KERNEL));
	if (err)
		goto out;
	WRITE_ONCE(*release, (seq << 2) | DSA_SLOT_BOUND);
	/* Between saying "bound" and reading the key again; the renderer's revoke mirrors it. */
	smp_mb();
	if (gfx_load(entry + DSA_GRANT_KEY_AT) != grant.key) {
		WRITE_ONCE(*release, (seq << 2) | DSA_SLOT_RELEASED);
		xa_erase(&gfx_bound, slot);
		err = -EACCES;
		goto out;
	}
	binding->start = index;
	binding->count = count;
	binding->slot = slot;
	binding->seq = seq;
	for (i = 0; i < count; i++) {
		err = xa_err(xa_store(&file->grants, index + i, binding, GFP_KERNEL));
		if (err)
			break;
	}
	if (err) {
		while (i--)
			xa_erase(&file->grants, index + i);
		WRITE_ONCE(*release, (seq << 2) | DSA_SLOT_RELEASED);
		xa_erase(&gfx_bound, slot);
		goto out;
	}
	table->bound++;
	binding = NULL;
out:
	mutex_unlock(&gfx_lock);
	kfree(binding);
	return err;
}

static long gfx_release_grant(struct gfx_file *file, u64 __user *arg)
{
	struct gfx_binding *binding;
	u64 offset;
	long err = -EINVAL;

	if (get_user(offset, arg))
		return -EFAULT;
	if (offset % DSA_GRAPHICS_GRANULE)
		return -EINVAL;
	mutex_lock(&gfx_lock);
	binding = xa_load(&file->grants, offset / DSA_GRAPHICS_GRANULE);
	if (binding && binding->start == offset / DSA_GRAPHICS_GRANULE) {
		gfx_let_go(file, binding);
		err = 0;
	}
	mutex_unlock(&gfx_lock);
	return err;
}

static long gfx_ioctl(struct file *filp, unsigned int cmd, unsigned long arg)
{
	struct gfx_file *file = filp->private_data;
	struct dsa_graphics_memory_info info = { .granule = DSA_GRAPHICS_GRANULE };

	switch (cmd) {
	case DSA_GRAPHICS_MEMORY_INFO:
		mutex_lock(&gfx_lock);
		if (gfx && !gfx->gone) {
			/* The header's piece was committed before the renderer wrote it. */
			const u8 *id = gfx_part_at(gfx->first, DSA_GRANTS_REGION_ID_AT);

			info.length = gfx->window_length;
			info.region_id = id ? gfx_load(id) : 0;
		}
		mutex_unlock(&gfx_lock);
		return copy_to_user((void __user *)arg, &info, sizeof(info)) ? -EFAULT : 0;
	case DSA_GRAPHICS_MEMORY_BIND:
		return gfx_bind(file, (void __user *)arg);
	case DSA_GRAPHICS_MEMORY_RELEASE:
		return gfx_release_grant(file, (u64 __user *)arg);
	default:
		return -ENOTTY;
	}
}

/* A page of a grant the file no longer holds: its mapping was taken away when it let go. */
static vm_fault_t gfx_fault(struct vm_fault *vmf)
{
	return VM_FAULT_SIGBUS;
}

static const struct vm_operations_struct gfx_vm_ops = {
	.fault = gfx_fault,
};

/*
 * Maps a grant the file holds: the pages of the piece the renderer backed it with, the same pages
 * the renderer maps, inserted now. Letting the grant go takes them away again.
 */
static int gfx_mmap(struct file *filp, struct vm_area_struct *vma)
{
	struct gfx_file *file = filp->private_data;
	u64 offset = (u64)vma->vm_pgoff << PAGE_SHIFT;
	unsigned long length = vma->vm_end - vma->vm_start;
	unsigned long page, pages = length >> PAGE_SHIFT;
	struct gfx_part *part;
	struct page **each;
	int err = -EACCES;

	if (!(vma->vm_flags & VM_SHARED))
		return -EINVAL;
	each = kvmalloc_array(pages, sizeof(*each), GFP_KERNEL);
	if (!each)
		return -ENOMEM;
	mutex_lock(&gfx_lock);
	if (gfx && gfx_holds(file, offset, length)) {
		/* A grant the file holds lies in parts the renderer backed, which stay while it holds it. */
		for (page = 0; page < pages; page++) {
			u64 at = offset + ((u64)page << PAGE_SHIFT);

			part = xa_load(&gfx->window, at / DSA_GRAPHICS_GRANULE);
			if (!part)
				break;
			at -= part->at;
			each[page] = hosted_link_piece(part->shared, at / HOSTED_SHARE_PIECE) +
				     (at % HOSTED_SHARE_PIECE) / PAGE_SIZE;
		}
		/* A child does not inherit the mapping: the grant is its parent's. */
		if (page == pages) {
			vm_flags_set(vma, VM_DONTEXPAND | VM_DONTDUMP | VM_DONTCOPY);
			vma->vm_ops = &gfx_vm_ops;
			err = vm_insert_pages(vma, vma->vm_start, each, &pages);
		}
	}
	mutex_unlock(&gfx_lock);
	kvfree(each);
	return err;
}

static int gfx_open(struct inode *inode, struct file *filp)
{
	struct gfx_file *file;
	int err = 0;

	mutex_lock(&gfx_connecting);
	mutex_lock(&gfx_lock);
	if (gfx && gfx->gone)
		err = -ENODEV;
	else if (!gfx && !hosted_link_present(HOSTED_GRAPHICS_MEMORY_LINK))
		/* No renderer to wait for: the guest copies through the stream meanwhile. */
		err = -ENODEV;
	else if (!gfx) {
		/* Off the lock: connecting waits for the renderer to answer. */
		mutex_unlock(&gfx_lock);
		err = gfx_connect();
		mutex_lock(&gfx_lock);
	}
	if (!err)
		gfx_mapping = filp->f_mapping;
	mutex_unlock(&gfx_lock);
	mutex_unlock(&gfx_connecting);
	if (err)
		return err == -ENOMEM ? err : -ENODEV;
	file = kzalloc(sizeof(*file), GFP_KERNEL);
	if (!file)
		return -ENOMEM;
	xa_init(&file->grants);
	filp->private_data = file;
	return 0;
}

static int gfx_release(struct inode *inode, struct file *filp)
{
	struct gfx_file *file = filp->private_data;
	struct gfx_binding *binding;
	unsigned long index;

	mutex_lock(&gfx_lock);
	xa_for_each(&file->grants, index, binding) {
		if (binding->start == index)
			gfx_let_go(file, binding);
	}
	mutex_unlock(&gfx_lock);
	xa_destroy(&file->grants);
	kfree(file);
	return 0;
}

static const struct file_operations gfx_fops = {
	.owner = THIS_MODULE,
	.open = gfx_open,
	.release = gfx_release,
	.mmap = gfx_mmap,
	.unlocked_ioctl = gfx_ioctl,
	.compat_ioctl = compat_ptr_ioctl,
};

static struct miscdevice gfx_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "dsa_graphics_memory",
	.fops = &gfx_fops,
	/* SELinux decides who opens it; the keys decide what each file maps. */
	.mode = 0666,
};

static int __init gfx_init(void)
{
	return misc_register(&gfx_device);
}
device_initcall(gfx_init);
