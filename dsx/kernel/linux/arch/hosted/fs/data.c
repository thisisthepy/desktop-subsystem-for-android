// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The guest's data, with the contents of its files in files of the host:
 *
 *   mount -t hosted_data -o contents=<folder>/<path> <a folder of an ext4> <where>
 *
 * The names, owners, modes, times, labels and every other thing ext4 keeps of a file stay in
 * that ext4, which this file system passes each call about them to. Only what a regular file
 * holds is elsewhere: in a file of the host's folder, numbered after the file's inode, under
 * <path>. ext4 hands out the numbers, so a number that a removed file had is the next file's,
 * and the host's file it had is used again once it is emptied: opening a file that is there
 * costs the host far less than making one.
 *
 * The host's file holds what the file holds as ext4 would put it on its disk: encrypted with
 * the file's own key when the file is encrypted, as Android encrypts its files. It is read and
 * written past the host's cache, in whole pages, so the host keeps no copy of it in memory.
 * What a program reads with read() goes from the host's file through a page the call takes for
 * the time it runs, where it is decrypted, into the program's memory: the kernel keeps none of
 * it. A page of a file that a program maps is in that program's memory, where the host puts it
 * as it puts a program's own pages; a page that several programs map is in the kernel's memory
 * once, for all of them. A fault reads ahead as the kernel does for a mapped file (around the
 * page, or on from where the last read ended, as many pages as the file's readahead allows, and
 * only the page when faults seldom find the pages read ahead), and each page it reads goes into
 * the faulting program's memory as the page itself does. Writes go the same ways back.
 * /proc/self/mountstats says how many times the host's files were read.
 *
 * ext4 keeps the length of a file, and points at the host's file with it. What a write adds is
 * on the host's disk before ext4's length says it is there: the length grows when the file is
 * synced or its inode is written. A host file is emptied for the next file only once ext4's
 * removal of its file is on ext4's disk, and the part of a host file that a shorter length let
 * go is given back to the host once that length is there: until then, the file a program had a
 * moment before a crash is the one it finds after.
 *
 * ext4 keeps room on its disk for what each file holds (unwritten blocks that are never
 * written), so the room that each owner and each project of quotas uses is counted as on a
 * disk, and refused when there is none. The disk of that ext4 is a file of the host's that
 * takes room only for what ext4 writes. How large this file system is and how much of it is
 * free are the host's disk's.
 *
 * fs-verity keeps its tree after the end of the file in the host's file, encrypted as the file
 * is, and where it is in an extended attribute of ext4's that programs cannot reach.
 *
 * Android keeps /data as it was before an update until the update is known to start
 * ("checkpoint=block"): dm-bow under the ext4 keeps every block the ext4 changes, and a start
 * that fails gives the ext4 back as it was. The host's files are not on that disk, so while the
 * ext4 is on dm-bow, this file system keeps what the host's files held as well (see "Android's
 * checkpoint" below), lets go of it when Android commits the update, and puts it back when the
 * ext4 was given back.
 */

#include <linux/backing-dev.h>
#include <linux/blkdev.h>
#include <linux/crc32.h>
#include <linux/cred.h>
#include <linux/dcache.h>
#include <linux/falloc.h>
#include <linux/fileattr.h>
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/fs_parser.h>
#include <linux/fscrypt.h>
#include <linux/fsverity.h>
#include <linux/init.h>
#include <linux/kernfs.h>
#include <linux/magic.h>
#include <linux/mm.h>
#include <linux/mount.h>
#include <linux/namei.h>
#include <linux/pagemap.h>
#include <linux/pagevec.h>
#include <linux/posix_acl.h>
#include <linux/posix_acl_xattr.h>
#include <linux/random.h>
#include <linux/rwsem.h>
#include <linux/sched.h>
#include <linux/security.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/splice.h>
#include <linux/statfs.h>
#include <linux/string.h>
#include <linux/uio.h>
#include <linux/wait.h>
#include <linux/workqueue.h>
#include <linux/writeback.h>
#include <linux/xarray.h>
#include <linux/xattr.h>
#include <uapi/linux/fs.h>
#include <uapi/linux/fscrypt.h>

#include <asm/host.h>
#include <asm/own.h>
#include <asm/page.h>

/* What the file's key is, and the call that encrypts and decrypts with it. */
#include "../../../fs/crypto/fscrypt_private.h"
/* What the ext4's own mount is called, for where this one is said to be. */
#include "../../../fs/mount.h"

/* The most pages one call reads or writes on the host at a time. */
#define DATA_ORDER	4
#define DATA_PAGES	(1U << DATA_ORDER)
/* Where fs-verity's tree begins after the end of the file, as ext4 has it. */
#define VERITY_ALIGN	65536
/* The longest path of the folder of contents (and room for a file's in it). */
#define CONTENTS_MAX	200
#define PATH_ROOM	(CONTENTS_MAX + 40)
/* Where fs-verity's descriptor is in the host's file: an attribute nobody else may use. */
#define VERITY_PLACE	XATTR_TRUSTED_PREFIX "dsx.verity"
/* The mark of Android's checkpoint on the ext4's root, which programs cannot reach either. */
#define CHECKPOINT_MARK	XATTR_TRUSTED_PREFIX "dsx.checkpoint"
/* How many faults that read may find no page read ahead before faults read only their page. */
#define DATA_LOTSAMISS	100
/* The flags of ext4's inode that this one has as well. */
#define DATA_FLAGS	(S_SYNC | S_APPEND | S_IMMUTABLE | S_DIRSYNC | S_CASEFOLD)

struct data_fs {
	/* The ext4, mounted for this file system alone, and the folder of it that is the root. */
	struct vfsmount *lower_mnt;
	struct super_block *lower_sb;
	/* What the ext4's own mount is called. */
	char *devname;
	/* The host's folder and the path in it of the files with what files hold. */
	unsigned long folder;
	char *folder_name;
	char *contents;
	/* Whoever mounted it: what ext4 is told after the fact is told as them. */
	const struct cred *creds;
	/* Host files that are to be emptied or cut, once ext4's disk has what let go of them. */
	spinlock_t lock;
	struct list_head releases;
	struct work_struct release_work;
	/* The numbers whose host file is waiting to be emptied, which a new file waits for. */
	struct xarray pending;
	wait_queue_head_t released;
	/* How many times the host's files were read. */
	atomic_long_t reads;
	/*
	 * Android's checkpoint. Whatever changes a host file holds cp_sem to read, so a checkpoint
	 * begins and ends between changes; cp_lock keeps the records of the pages kept.
	 */
	struct rw_semaphore cp_sem;
	struct mutex cp_lock;
	bool cp_on;
	u64 cp_id;
	/* What is kept of each number's host file (struct data_kept). */
	struct xarray cp_files;
	/* What a remount asks of the checkpoint (DATA_CP_*). */
	int cp_ask;
};

enum { DATA_CP_NONE, DATA_CP_MARK, DATA_CP_COMMIT };

struct data_inode {
	struct inode vfs;
	/* ext4's inode. */
	struct inode *lower;
	/* Holds what follows still while it is read or changed. */
	struct mutex host_lock;
	/* The host's open file, 0 while none is open. */
	unsigned long host;
	/* How long the host's file is, once it was opened. */
	loff_t host_end;
	bool known;
	/* The host's file past the page of the end holds nothing that a file held. */
	bool tail_clean;
	/* Written since the host's file last went to the host's disk. */
	bool unsynced;
	/* Made here: its host file may still hold what an earlier file of the number did. */
	bool fresh;
	/* ext4 may lack room under part of what the file holds: room is asked for each write. */
	bool holes;
	/* fs-verity is being turned on. */
	bool verity_busy;
	/* Bytes that ext4 has room for, from the start, when the file has no holes. */
	loff_t allocated;
	/* The length that ext4 has. */
	loff_t durable;
	/* Files open with it. */
	atomic_t opens;
	/*
	 * Whoever last opened it to write, whose open ext4 allowed: ext4 is given the file's length
	 * as them when no caller is at hand (writeback). The mounter is init, which the policy does
	 * not let open a service's files to write.
	 */
	const struct cred *writer;
};

/* A host file to empty (`inode` NULL), or to cut after the end of `inode`. */
struct data_release {
	struct list_head node;
	unsigned long ino;
	struct inode *inode;
};

static struct kmem_cache *data_inodes;

static const struct inode_operations data_dir_iops;
static const struct inode_operations data_file_iops;
static const struct inode_operations data_link_iops;
static const struct inode_operations data_special_iops;
static const struct file_operations data_dir_fops;
static const struct file_operations data_file_fops;
static const struct address_space_operations data_aops;
static const struct xattr_handler * const data_xattr_handlers[];

static inline struct data_inode *DI(struct inode *inode)
{
	return container_of(inode, struct data_inode, vfs);
}

static inline struct data_fs *FS(struct super_block *sb)
{
	return sb->s_fs_info;
}

/* ext4's dentry behind one of this file system's: NULL for a name that has no file any more. */
static inline struct dentry *data_lower(const struct dentry *dentry)
{
	return READ_ONCE(dentry->d_fsdata);
}

/* ext4's dentry of `inode`, held: dput() lets go. */
static struct dentry *data_lower_alias(struct inode *inode)
{
	return d_find_any_alias(DI(inode)->lower);
}

/* -------- what ext4 says of a file, here too -------- */

static void data_copy_attr(struct inode *inode)
{
	struct inode *lower = DI(inode)->lower;

	inode->i_mode = lower->i_mode;
	inode->i_uid = lower->i_uid;
	inode->i_gid = lower->i_gid;
	set_nlink(inode, lower->i_nlink);
	inode_set_atime_to_ts(inode, inode_get_atime(lower));
	inode_set_mtime_to_ts(inode, inode_get_mtime(lower));
	inode_set_ctime_to_ts(inode, inode_get_ctime(lower));
	inode->i_generation = lower->i_generation;
	inode->i_blocks = lower->i_blocks;
	inode_set_flags(inode, lower->i_flags & DATA_FLAGS, DATA_FLAGS);
	/* A regular file's length is its own here: ext4's may not have caught up yet. */
	if (!S_ISREG(inode->i_mode))
		i_size_write(inode, i_size_read(lower));
}

static int data_test(struct inode *inode, void *lower)
{
	return DI(inode)->lower == lower;
}

static int data_set(struct inode *inode, void *lower)
{
	DI(inode)->lower = lower;
	ihold(lower);
	inode->i_ino = ((struct inode *)lower)->i_ino;
	return 0;
}

/* This file system's inode for ext4's at `lower`, held. */
static struct inode *data_inode_get(struct super_block *sb, struct dentry *lower)
{
	struct inode *lower_inode = d_inode(lower);
	struct inode *inode;
	struct data_inode *di;

	inode = iget5_locked(sb, lower_inode->i_ino, data_test, data_set, lower_inode);
	if (!inode)
		return ERR_PTR(-ENOMEM);
	if (!(inode->i_state & I_NEW))
		return inode;
	di = DI(inode);
	/* Times are ext4's, which each change sets there: none are kept here. */
	inode->i_flags |= S_NOATIME | S_NOCMTIME;
	data_copy_attr(inode);
	inode->i_rdev = lower_inode->i_rdev;
	inode->i_blkbits = lower_inode->i_blkbits;
	switch (inode->i_mode & S_IFMT) {
	case S_IFREG: {
		loff_t size = i_size_read(lower_inode);
		loff_t whole = round_up(size, i_blocksize(lower_inode));
		struct { __le64 pos; __le32 size; __le32 unused; } place;

		inode->i_op = &data_file_iops;
		inode->i_fop = &data_file_fops;
		inode->i_mapping->a_ops = &data_aops;
		i_size_write(inode, size);
		di->durable = size;
		di->allocated = whole;
		di->holes = (loff_t)lower_inode->i_blocks << 9 < whole;
		if (IS_ENABLED(CONFIG_FS_VERITY) &&
		    __vfs_getxattr(lower, lower_inode, VERITY_PLACE, &place, sizeof(place)) ==
			    sizeof(place))
			inode->i_flags |= S_VERITY;
		break;
	}
	case S_IFDIR:
		inode->i_op = &data_dir_iops;
		inode->i_fop = &data_dir_fops;
		break;
	case S_IFLNK:
		inode->i_op = &data_link_iops;
		break;
	default:
		inode->i_op = &data_special_iops;
		init_special_inode(inode, inode->i_mode, lower_inode->i_rdev);
		break;
	}
	unlock_new_inode(inode);
	return inode;
}

/* -------- the host's file -------- */

/* The path of the host file of inode number `ino`, in `room`. Returns its length. */
static int data_path(struct data_fs *fs, unsigned long ino, char *room, size_t size)
{
	return snprintf(room, size, "%s/%lx/%lx", fs->contents, ino >> 12, ino);
}

/* Opens the host file of `ino` without making it: 0 for none. */
static long data_open_host(struct data_fs *fs, unsigned long ino, struct hosted_about *about,
			   bool make)
{
	char path[PATH_ROOM];
	unsigned long open;
	long answer;
	int length = data_path(fs, ino, path, sizeof(path));
	int folder_length = strrchr(path, '/') - path;

	if (length >= sizeof(path))
		return -ENAMETOOLONG;
	answer = hosted_host->file_open(fs->folder, path, length,
					HOSTED_READ | HOSTED_WRITE | HOSTED_DIRECT, about, &open);
	if (answer != -ENOENT || !make)
		return answer == -ENOENT ? 0 : answer ?: (long)open;
	answer = hosted_host->file_make(fs->folder, path, length, HOSTED_FILE, about);
	if (answer == -ENOENT) {
		/* The first of 4096 numbers: its folder is made too. */
		answer = hosted_host->file_make(fs->folder, path, folder_length, HOSTED_FOLDER,
						about);
		if (answer && answer != -EEXIST)
			return answer;
		answer = hosted_host->file_make(fs->folder, path, length, HOSTED_FILE, about);
	}
	if (answer && answer != -EEXIST)
		return answer;
	answer = hosted_host->file_open(fs->folder, path, length,
					HOSTED_READ | HOSTED_WRITE | HOSTED_DIRECT, about, &open);
	return answer ?: (long)open;
}

/* -------- Android's checkpoint -------- */

/*
 * While the ext4 is on dm-bow, the folder "checkpoint" of the contents keeps what the host's
 * files held when the checkpoint began:
 *
 *   id            the checkpoint's number, there while the checkpoint lasts;
 *   <n>.undo      the length the host file of number <n> had, then each page of it that has
 *                 changed since, as it was, kept before its first change;
 *   <n>.whole     the host file of a file removed during the checkpoint, moved there instead
 *                 of emptied.
 *
 * Android lays dm-bow under an ext4 only for a checkpoint, and touches nothing of /data between
 * that mount and the moment dm-bow begins keeping blocks ("vdc checkpoint prepareCheckpoint",
 * the first thing of post-fs-data), so the checkpoint begins when this file system is mounted.
 * After prepareCheckpoint, init remounts /data with checkpoint=mark, which writes the number to
 * the ext4's root (CHECKPOINT_MARK): dm-bow keeps that write too. When Android commits, init
 * remounts with checkpoint=commit, and what was kept goes.
 *
 * A start that fails gives the ext4 back as it was, without the mark. So at the next mount, a
 * checkpoint whose number the ext4 has was committed (and the commit's remount did not come),
 * and what was kept goes; one whose number the ext4 lacks was given back, and each host file
 * gets back its kept pages, from the newest record to the oldest so the page as it first was
 * wins, and its length. The kept pages and the moved files take room on the host's disk only
 * while the checkpoint lasts; nothing is set aside before.
 */

#define KEEP_MAGIC	0x315045454b585344ULL	/* "DSXKEEP1" */
#define KEEP_TAIL	0x4b454550U		/* "PEEK" */

/* The start of <n>.undo. */
struct data_kept_head {
	__le64 magic;
	__le64 id;
	__le64 length;
};

/* After each page of <n>.undo: which page it was, and a sum that a record cut short fails. */
struct data_kept_tail {
	__le64 index;
	__le32 sum;
	__le32 magic;
};

#define KEEP_HEAD	sizeof(struct data_kept_head)
#define KEEP_RECORD	(PAGE_SIZE + sizeof(struct data_kept_tail))

/* What is kept of one number's host file while a checkpoint lasts. */
struct data_kept {
	/* <n>.undo, open: 0 until the first page is kept. */
	unsigned long undo;
	/* The host file's length when the checkpoint began: pages after it need no keeping. */
	loff_t length;
	unsigned long records;
	/* The host file was moved whole: what the number's next file holds is no one's to keep. */
	bool whole;
	/* The pages kept. */
	struct xarray pages;
};

/* The path of `name` in the folder of the checkpoint ("" for the folder), in `room`. */
static int data_cp_path(struct data_fs *fs, const char *name, char *room, size_t size)
{
	return snprintf(room, size, "%s/checkpoint%s%s", fs->contents, *name ? "/" : "", name);
}

/* Opens `name` of the checkpoint to do `how` with it, made first with `make`. */
static long data_cp_open(struct data_fs *fs, const char *name, unsigned long how,
			 struct hosted_about *about, bool make)
{
	char path[PATH_ROOM];
	unsigned long open;
	long answer;
	int length = data_cp_path(fs, name, path, sizeof(path));

	if (length >= sizeof(path))
		return -ENAMETOOLONG;
	if (make) {
		answer = hosted_host->file_make(fs->folder, path, length, HOSTED_FILE, about);
		if (answer && answer != -EEXIST)
			return answer;
	}
	answer = hosted_host->file_open(fs->folder, path, length, how, about, &open);
	return answer ?: (long)open;
}

/* Returns when the names of the checkpoint's folder are on the host's disk. */
static long data_cp_sync_folder(struct data_fs *fs)
{
	struct hosted_about about;
	long open = data_cp_open(fs, "", HOSTED_READ, &about, false);
	long answer;

	if (open < 0)
		return open;
	answer = hosted_host->file_sync(open);
	hosted_host->file_close(open);
	return answer;
}

/* The number of a file of the checkpoint named "<hex><suffix>", 0 when it is not one. */
static unsigned long data_cp_number(const char *name, unsigned int length, const char *suffix)
{
	size_t tail = strlen(suffix);
	unsigned long ino;
	char digits[24];

	if (length <= tail || length - tail >= sizeof(digits) ||
	    memcmp(name + length - tail, suffix, tail))
		return 0;
	memcpy(digits, name, length - tail);
	digits[length - tail] = '\0';
	return kstrtoul(digits, 16, &ino) ? 0 : ino;
}

/*
 * Calls `each` for every file of the checkpoint's folder whose name ends with `suffix`, with its
 * number. Stops at the first error.
 */
static int data_cp_each(struct data_fs *fs, const char *suffix,
			int (*each)(struct data_fs *fs, unsigned long ino, u64 id), u64 id)
{
	struct hosted_about about;
	unsigned long from = 0;
	long open, answer;
	char *names;
	int err = 0;

	open = data_cp_open(fs, "", HOSTED_READ, &about, false);
	if (open == -ENOENT)
		return 0;
	if (open < 0)
		return open;
	names = kmalloc(PAGE_SIZE, GFP_KERNEL);
	if (!names) {
		hosted_host->file_close(open);
		return -ENOMEM;
	}
	while (!err && (answer = hosted_host->file_list(open, from, names, PAGE_SIZE)) > 0) {
		long at = 0;

		while (!err && at < answer) {
			const struct hosted_name *name = (const void *)(names + at);
			unsigned long ino = data_cp_number(name->name, name->length, suffix);

			if (ino)
				err = each(fs, ino, id);
			from++;
			at += ALIGN(sizeof(*name) + name->length, 8);
		}
	}
	if (!err && answer < 0)
		err = answer;
	kfree(names);
	hosted_host->file_close(open);
	return err;
}

/*
 * Removes the checkpoint's folder and what it holds, "id" first and on the host's disk before
 * the rest, so that a crash on the way leaves no checkpoint behind.
 */
static int data_cp_clear(struct data_fs *fs)
{
	char path[PATH_ROOM];
	struct hosted_about about;
	unsigned long from = 0;
	long open, answer;
	char *names = NULL;
	int length;

	length = data_cp_path(fs, "id", path, sizeof(path));
	answer = hosted_host->file_remove(fs->folder, path, length, HOSTED_FILE);
	if (answer && answer != -ENOENT)
		return answer;
	open = data_cp_open(fs, "", HOSTED_READ, &about, false);
	if (open == -ENOENT)
		return 0;
	if (open < 0)
		return open;
	answer = hosted_host->file_sync(open);
	if (!answer) {
		names = kmalloc(PAGE_SIZE, GFP_KERNEL);
		if (!names)
			answer = -ENOMEM;
	}
	while (!answer && (answer = hosted_host->file_list(open, from, names, PAGE_SIZE)) > 0) {
		long at = 0, listed = answer;

		answer = 0;
		while (!answer && at < listed) {
			const struct hosted_name *name = (const void *)(names + at);
			char one[PATH_ROOM];
			int one_length = snprintf(one, sizeof(one), "%s/checkpoint/%.*s",
						  fs->contents, (int)name->length, name->name);

			if (one_length >= sizeof(one))
				answer = -ENAMETOOLONG;
			else
				answer = hosted_host->file_remove(fs->folder, one, one_length,
								  name->kind);
			if (answer == -ENOENT)
				answer = 0;
			from++;
			at += ALIGN(sizeof(*name) + name->length, 8);
		}
	}
	kfree(names);
	hosted_host->file_close(open);
	if (answer)
		return answer;
	length = data_cp_path(fs, "", path, sizeof(path));
	answer = hosted_host->file_remove(fs->folder, path, length, HOSTED_FOLDER);
	return answer == -ENOENT ? 0 : answer;
}

/* Puts the host file that <ino>.whole holds back where the number's host file is. */
static int data_cp_put_whole(struct data_fs *fs, unsigned long ino, u64 id)
{
	char from[PATH_ROOM], to[PATH_ROOM], name[32];
	struct hosted_about about;
	int from_length, to_length;
	long answer;

	snprintf(name, sizeof(name), "%lx.whole", ino);
	from_length = data_cp_path(fs, name, from, sizeof(from));
	to_length = data_path(fs, ino, to, sizeof(to));
	if (from_length >= sizeof(from) || to_length >= sizeof(to))
		return -ENAMETOOLONG;
	answer = hosted_host->file_rename(fs->folder, from, from_length, to, to_length, 1);
	if (answer == -ENOENT) {
		/* The folder of the number's 4096 host files. */
		answer = hosted_host->file_make(fs->folder, to, strrchr(to, '/') - to,
						HOSTED_FOLDER, &about);
		if (answer && answer != -EEXIST)
			return answer;
		answer = hosted_host->file_rename(fs->folder, from, from_length, to, to_length, 1);
	}
	return answer;
}

/* Gives the host file of `ino` back the pages and the length that <ino>.undo kept. */
static int data_cp_put_pages(struct data_fs *fs, unsigned long ino, u64 id)
{
	struct data_kept_head head;
	struct data_kept_tail tail;
	struct hosted_about about;
	struct page *page = NULL;
	unsigned long records;
	long undo, host = 0, answer;
	char name[32];
	loff_t length;

	snprintf(name, sizeof(name), "%lx.undo", ino);
	undo = data_cp_open(fs, name, HOSTED_READ, &about, false);
	if (undo < 0)
		return undo == -ENOENT ? 0 : undo;
	answer = hosted_host->file_read(undo, 0, (char *)&head, sizeof(head));
	/* Cut short as it was made: nothing of the file changed after it. */
	if (answer != sizeof(head) || le64_to_cpu(head.magic) != KEEP_MAGIC ||
	    le64_to_cpu(head.id) != id) {
		answer = answer < 0 ? answer : 0;
		goto out;
	}
	length = le64_to_cpu(head.length);
	records = about.size < KEEP_HEAD ? 0 : (about.size - KEEP_HEAD) / KEEP_RECORD;
	host = data_open_host(fs, ino, &about, true);
	answer = host;
	if (host <= 0)
		goto out;
	page = alloc_page(GFP_KERNEL);
	answer = -ENOMEM;
	if (!page)
		goto out;
	answer = 0;
	while (records--) {
		loff_t at = KEEP_HEAD + (loff_t)records * KEEP_RECORD;
		u64 index;

		answer = hosted_host->file_read(undo, at, page_address(page), PAGE_SIZE);
		if (answer == PAGE_SIZE)
			answer = hosted_host->file_read(undo, at + PAGE_SIZE, (char *)&tail,
							sizeof(tail));
		if (answer < 0)
			goto out;
		index = le64_to_cpu(tail.index);
		/* A record a crash cut short: its page had not changed yet. */
		if (answer != sizeof(tail) || le32_to_cpu(tail.magic) != KEEP_TAIL ||
		    le32_to_cpu(tail.sum) != crc32c(crc32c(~0U, &tail.index, sizeof(tail.index)),
						    page_address(page), PAGE_SIZE) ||
		    (loff_t)(index << PAGE_SHIFT) >= length) {
			answer = 0;
			continue;
		}
		answer = hosted_host->file_write(host, index << PAGE_SHIFT, page_address(page),
						 PAGE_SIZE);
		if (answer < 0)
			goto out;
		if (answer != PAGE_SIZE) {
			answer = -ENOSPC;
			goto out;
		}
		answer = 0;
	}
	answer = hosted_host->file_resize(host, length) ?: hosted_host->file_sync(host);
out:
	if (page)
		__free_page(page);
	if (host > 0)
		hosted_host->file_close(host);
	hosted_host->file_close(undo);
	return answer;
}

/* What was kept of `ino`'s host file: made the first time it is asked for. */
static struct data_kept *data_kept_of(struct data_fs *fs, unsigned long ino)
{
	struct data_kept *kept = xa_load(&fs->cp_files, ino);

	if (kept)
		return kept;
	kept = kzalloc(sizeof(*kept), GFP_KERNEL | __GFP_NOFAIL);
	xa_init(&kept->pages);
	xa_store(&fs->cp_files, ino, kept, GFP_KERNEL | __GFP_NOFAIL);
	return kept;
}

/* Lets go of what is kept in memory: the host's files stay as they are. */
static void data_cp_forget(struct data_fs *fs)
{
	struct data_kept *kept;
	unsigned long ino;

	xa_for_each(&fs->cp_files, ino, kept) {
		if (kept->undo)
			hosted_host->file_close(kept->undo);
		xa_destroy(&kept->pages);
		kfree(kept);
	}
	xa_destroy(&fs->cp_files);
}

/* Makes <ino>.undo for the host file `host`, with the length the file has now. */
static int data_kept_begin(struct data_fs *fs, struct data_kept *kept, unsigned long ino,
			   unsigned long host)
{
	struct data_kept_head head;
	struct hosted_about about;
	char name[32];
	long undo, answer;

	answer = hosted_host->file_about(host, &about);
	if (answer)
		return answer;
	head.magic = cpu_to_le64(KEEP_MAGIC);
	head.id = cpu_to_le64(fs->cp_id);
	head.length = cpu_to_le64(about.size);
	snprintf(name, sizeof(name), "%lx.undo", ino);
	undo = data_cp_open(fs, name, HOSTED_READ | HOSTED_WRITE, &about, true);
	if (undo < 0)
		return undo;
	answer = hosted_host->file_resize(undo, 0);
	if (!answer) {
		answer = hosted_host->file_write(undo, 0, (const char *)&head, sizeof(head));
		answer = answer == sizeof(head) ? 0 : answer < 0 ? answer : -ENOSPC;
	}
	if (answer) {
		hosted_host->file_close(undo);
		return answer;
	}
	kept->undo = undo;
	kept->length = le64_to_cpu(head.length);
	return 0;
}

/*
 * Keeps the pages of `inode`'s host file `host` from byte `from` to byte `to` that the
 * checkpoint has not kept yet, before they change: they are on the host's disk when it
 * returns. The caller holds cp_sem to read.
 */
static int data_keep(struct inode *inode, unsigned long host, loff_t from, loff_t to)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct data_kept_tail tail;
	struct page *page = NULL;
	struct data_kept *kept;
	bool wrote = false;
	pgoff_t index, end;
	long answer;
	int err = 0;

	if (!fs->cp_on || from >= to)
		return 0;
	mutex_lock(&fs->cp_lock);
	kept = data_kept_of(fs, inode->i_ino);
	if (kept->whole)
		goto out;
	if (!kept->undo) {
		err = data_kept_begin(fs, kept, inode->i_ino, host);
		if (err)
			goto out;
		wrote = true;
	}
	/* What lies after the length the file had goes with that length. */
	end = DIV_ROUND_UP(min(to, kept->length), PAGE_SIZE);
	for (index = from >> PAGE_SHIFT; index < end; index++) {
		loff_t at = KEEP_HEAD + (loff_t)kept->records * KEEP_RECORD;

		if (xa_load(&kept->pages, index))
			continue;
		if (!page) {
			page = alloc_page(GFP_KERNEL);
			if (!page) {
				err = -ENOMEM;
				break;
			}
		}
		answer = hosted_host->file_read(host, (loff_t)index << PAGE_SHIFT,
						page_address(page), PAGE_SIZE);
		if (answer < 0) {
			err = answer;
			break;
		}
		/* The end of the host's file: what follows reads as zeros. */
		memset(page_address(page) + answer, 0, PAGE_SIZE - answer);
		tail.index = cpu_to_le64(index);
		tail.sum = cpu_to_le32(crc32c(crc32c(~0U, &tail.index, sizeof(tail.index)),
					      page_address(page), PAGE_SIZE));
		tail.magic = cpu_to_le32(KEEP_TAIL);
		answer = hosted_host->file_write(kept->undo, at, page_address(page), PAGE_SIZE);
		if (answer == PAGE_SIZE)
			answer = hosted_host->file_write(kept->undo, at + PAGE_SIZE,
							 (const char *)&tail, sizeof(tail));
		if (answer != sizeof(tail)) {
			err = answer < 0 ? answer : -ENOSPC;
			break;
		}
		wrote = true;
		/* Unmarked, the page is kept again the next time: its older record still wins. */
		err = xa_err(xa_store(&kept->pages, index, xa_mk_value(1), GFP_KERNEL));
		kept->records++;
		if (err)
			break;
	}
	if (wrote) {
		answer = hosted_host->file_sync(kept->undo);
		if (!err)
			err = answer;
	}
out:
	mutex_unlock(&fs->cp_lock);
	if (page)
		__free_page(page);
	return err;
}

/*
 * A removed file's host file, which is emptied for the number's next file: while a checkpoint
 * lasts it is moved to the checkpoint whole instead, as a rollback gives the file back. Returns
 * true when there is nothing to empty. The caller holds cp_sem to read.
 */
static bool data_keep_whole(struct data_fs *fs, unsigned long ino)
{
	char from[PATH_ROOM], to[PATH_ROOM], name[32];
	struct hosted_about about;
	struct data_kept *kept;
	int from_length, to_length;
	long answer;

	if (!fs->cp_on)
		return false;
	mutex_lock(&fs->cp_lock);
	kept = data_kept_of(fs, ino);
	/* A file the number had after one that was moved: nobody wants it back. */
	if (kept->whole) {
		mutex_unlock(&fs->cp_lock);
		return false;
	}
	snprintf(name, sizeof(name), "%lx.whole", ino);
	from_length = data_path(fs, ino, from, sizeof(from));
	to_length = data_cp_path(fs, name, to, sizeof(to));
	answer = hosted_host->file_rename(fs->folder, from, from_length, to, to_length, 0);
	/* No host file: the file held nothing, which an empty one says as well. */
	if (answer == -ENOENT)
		answer = hosted_host->file_make(fs->folder, to, to_length, HOSTED_FILE, &about);
	if (!answer)
		kept->whole = true;
	else
		pr_warn_ratelimited("hosted_data: moving the host file of %lx for the checkpoint: %ld\n",
				    ino, answer);
	mutex_unlock(&fs->cp_lock);
	/*
	 * Moved or not, it is not emptied here: the number's next file keeps its pages before it
	 * empties it (data_host), as for what a crash left.
	 */
	return true;
}

/* Whether the ext4 is on dm-bow, which Android lays under it only for a checkpoint. */
static bool data_on_bow(struct data_fs *fs)
{
	struct block_device *bdev = fs->lower_sb->s_bdev;
	struct kernfs_node *bow;

	if (!bdev)
		return false;
	bow = kernfs_find_and_get(disk_to_dev(bdev->bd_disk)->kobj.sd, "bow");
	if (!bow)
		return false;
	kernfs_put(bow);
	return true;
}

/* Begins a checkpoint: a new number in "id", on the host's disk before anything changes. */
static int data_cp_begin(struct data_fs *fs)
{
	struct hosted_about about;
	char path[PATH_ROOM];
	__le64 id;
	long open, answer;
	int length;

	do
		fs->cp_id = get_random_u64();
	while (!fs->cp_id);
	id = cpu_to_le64(fs->cp_id);
	length = data_cp_path(fs, "", path, sizeof(path));
	answer = hosted_host->file_make(fs->folder, path, length, HOSTED_FOLDER, &about);
	if (answer && answer != -EEXIST)
		return answer;
	open = data_cp_open(fs, "id", HOSTED_READ | HOSTED_WRITE, &about, true);
	if (open < 0)
		return open;
	answer = hosted_host->file_write(open, 0, (const char *)&id, sizeof(id));
	answer = answer == sizeof(id) ? hosted_host->file_sync(open) :
		 answer < 0 ? answer : -ENOSPC;
	hosted_host->file_close(open);
	if (!answer)
		answer = data_cp_sync_folder(fs);
	if (answer)
		return answer;
	fs->cp_on = true;
	return 0;
}

/* The number of the checkpoint "id" names: -ENOENT when there is none. */
static int data_cp_read_id(struct data_fs *fs, u64 *id)
{
	struct hosted_about about;
	__le64 bytes;
	long open, answer;

	open = data_cp_open(fs, "id", HOSTED_READ, &about, false);
	if (open < 0)
		return open;
	answer = hosted_host->file_read(open, 0, (char *)&bytes, sizeof(bytes));
	hosted_host->file_close(open);
	if (answer < 0)
		return answer;
	/* Cut short as it was made: nothing changed after it. */
	if (answer != sizeof(bytes))
		return -ENOENT;
	*id = le64_to_cpu(bytes);
	return 0;
}

/*
 * At a mount: a checkpoint that a crash, a shutdown or a start that failed left behind is let
 * go of when the ext4 has its mark, and its host files get back what was kept when the ext4
 * lacks it.
 */
static int data_cp_settle(struct data_fs *fs)
{
	struct dentry *root = fs->lower_mnt->mnt_root;
	__le64 mark;
	ssize_t got;
	u64 id;
	int err;

	err = data_cp_read_id(fs, &id);
	if (err == -ENOENT)
		return data_cp_clear(fs);
	if (err)
		return err;
	got = __vfs_getxattr(root, d_inode(root), CHECKPOINT_MARK, &mark, sizeof(mark));
	if (got != sizeof(mark) || le64_to_cpu(mark) != id) {
		pr_info("hosted_data: the ext4 is as it was before checkpoint %llx, and so are the host's files\n",
			id);
		/* Moved files first: what was kept of them is older still. */
		err = data_cp_each(fs, ".whole", data_cp_put_whole, id) ?:
		      data_cp_each(fs, ".undo", data_cp_put_pages, id);
		if (err)
			return err;
	}
	return data_cp_clear(fs);
}

/* checkpoint=mark: the ext4's root gets the checkpoint's number, which dm-bow keeps. */
static int data_cp_mark(struct data_fs *fs)
{
	struct dentry *root = fs->lower_mnt->mnt_root;
	__le64 mark;
	int err = 0;

	down_read(&fs->cp_sem);
	if (!fs->cp_on)
		goto out;
	mark = cpu_to_le64(fs->cp_id);
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		goto out;
	inode_lock(d_inode(root));
	err = __vfs_setxattr_noperm(&nop_mnt_idmap, root, CHECKPOINT_MARK, &mark, sizeof(mark),
				    0);
	inode_unlock(d_inode(root));
	mnt_drop_write(fs->lower_mnt);
	if (err)
		goto out;
	down_read(&fs->lower_sb->s_umount);
	err = sync_filesystem(fs->lower_sb);
	up_read(&fs->lower_sb->s_umount);
out:
	up_read(&fs->cp_sem);
	return err;
}

/* checkpoint=commit: Android keeps the update, and what was kept goes. */
static int data_cp_commit(struct data_fs *fs)
{
	bool was;

	down_write(&fs->cp_sem);
	was = fs->cp_on;
	fs->cp_on = false;
	data_cp_forget(fs);
	up_write(&fs->cp_sem);
	return was ? data_cp_clear(fs) : 0;
}

/*
 * The host's open file of `inode`, which `make` makes when there is none: 0 when there is none
 * and nothing is to be written. The caller holds host_lock.
 */
static long data_host(struct inode *inode, bool make)
{
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	struct hosted_about about;
	long open;

	if (di->host)
		return di->host;
	/* What a removed file of the same number held goes first. */
	wait_event(fs->released, !xa_load(&fs->pending, inode->i_ino));
	open = data_open_host(fs, inode->i_ino, &about, make);
	if (open <= 0)
		return open;
	di->host = open;
	if (di->fresh && about.size) {
		/*
		 * An earlier file's bytes, which a crash left: nothing of this file's. A checkpoint
		 * keeps them all the same, as a rollback may give that file back.
		 */
		long answer;

		down_read(&fs->cp_sem);
		answer = data_keep(inode, open, 0, about.size) ?: hosted_host->file_resize(open, 0);
		up_read(&fs->cp_sem);

		if (answer) {
			hosted_host->file_close(open);
			di->host = 0;
			return answer;
		}
		about.size = 0;
	}
	di->fresh = false;
	if (!di->known) {
		di->known = true;
		di->host_end = about.size;
		di->tail_clean = about.size <= i_size_read(inode);
	}
	return open;
}

/* Closes the host's file when nothing uses it and nothing waits to be done with it. */
static void data_host_idle(struct inode *inode)
{
	struct data_inode *di = DI(inode);

	mutex_lock(&di->host_lock);
	if (di->host && !di->unsynced && di->durable >= i_size_read(inode) &&
	    !atomic_read(&di->opens) && !inode->i_mapping->nrpages) {
		hosted_host->file_close(di->host);
		di->host = 0;
	}
	mutex_unlock(&di->host_lock);
}

static int data_read_pages(struct inode *inode, unsigned long host, pgoff_t index,
			   struct page *page, unsigned int count, bool data);
static int data_put_pages(struct inode *inode, unsigned long host, loff_t pos,
			  struct page *page, unsigned int count, bool locked);

/*
 * The file grows past `size`: what the host's file holds after it is made zeros first, for it
 * may be what a part that was cut away or a write that ext4 never had the length of left
 * there. The caller holds host_lock.
 */
static int data_clear_tail(struct inode *inode, unsigned long host, loff_t size)
{
	struct data_inode *di = DI(inode);
	loff_t end = round_up(size, PAGE_SIZE);
	long answer = 0;

	if (di->tail_clean)
		return 0;
	if (end != size && di->host_end > size) {
		/* The rest of the page of the end. */
		struct page *page = alloc_page(GFP_KERNEL);

		if (!page)
			return -ENOMEM;
		answer = data_read_pages(inode, host, size >> PAGE_SHIFT, page, 1, true);
		if (!answer)
			answer = data_put_pages(inode, host, end - PAGE_SIZE, page, 1, true);
		__free_page(page);
		if (answer)
			return answer;
	}
	if (di->host_end > end) {
		struct data_fs *fs = FS(inode->i_sb);

		down_read(&fs->cp_sem);
		answer = data_keep(inode, host, end, di->host_end) ?:
			 hosted_host->file_clear(host, end, di->host_end - end);
		up_read(&fs->cp_sem);
	}
	if (!answer)
		di->tail_clean = true;
	return answer;
}

/*
 * Gives ext4's file the length `size`. ext4 would make the rest of the block of an end that is
 * not a whole block zeros on its disk when it moves the end there, as if it held the file's
 * bytes: it holds none, so that block is never in its cache or written. A longer file gets its
 * length the way fallocate() gives it, and a shorter one has its last block let go of first and
 * taken back after.
 */
static int data_lower_size(struct inode *inode, loff_t size, const struct cred *cred)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct inode *lower_inode = DI(inode)->lower;
	loff_t now = i_size_read(lower_inode);
	unsigned int block = i_blocksize(lower_inode);
	loff_t edge = round_down(size, block);
	bool part = size & (block - 1);
	const struct cred *old;
	struct dentry *lower;
	struct file *file;
	int err;

	if (size == now)
		return 0;
	lower = data_lower_alias(inode);
	if (!lower)
		return -ENOENT;
	old = override_creds(cred);
	{
		struct path path = { .mnt = fs->lower_mnt, .dentry = lower };

		file = dentry_open(&path, O_WRONLY | O_LARGEFILE |
					  (IS_APPEND(lower_inode) ? O_APPEND : 0),
				   cred);
	}
	err = PTR_ERR_OR_ZERO(file);
	if (err)
		goto out;
	if (size > now) {
		err = vfs_fallocate(file, 0, size - 1, 1);
	} else {
		struct iattr attr = { .ia_valid = ATTR_SIZE, .ia_size = size };

		if (part && edge < now)
			err = vfs_fallocate(file, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, edge,
					    block);
		if (!err) {
			err = mnt_want_write(fs->lower_mnt);
			if (!err) {
				inode_lock(lower_inode);
				err = notify_change(&nop_mnt_idmap, lower, &attr, NULL);
				inode_unlock(lower_inode);
				mnt_drop_write(fs->lower_mnt);
			}
		}
		if (!err && part)
			err = vfs_fallocate(file, FALLOC_FL_KEEP_SIZE, edge, block);
	}
	fput(file);
out:
	revert_creds(old);
	dput(lower);
	return err;
}

/* Has the host's disk have what was written of `inode`, and ext4 its length. */
static int data_commit(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	loff_t size;
	int err = 0;

	mutex_lock(&di->host_lock);
	if (di->host && di->unsynced) {
		err = hosted_host->file_sync(di->host);
		if (!err)
			di->unsynced = false;
	}
	size = i_size_read(inode);
	if (!err && di->durable < size) {
		err = data_lower_size(inode, size, di->writer ?: current_cred());
		if (!err)
			di->durable = size;
	}
	mutex_unlock(&di->host_lock);
	return err;
}

/* -------- what the host's file holds -------- */

/* Whether the `length` bytes from `offset` of `page` are all zeros: never written. */
static bool data_hole(struct page *page, unsigned int offset, unsigned int length)
{
	return !memchr_inv(page_address(page) + offset, 0, length);
}

/* Encrypts or decrypts the page at file position `pos` in place, as ext4 would. */
static int data_crypt(struct inode *inode, fscrypt_direction_t rw, struct page *page, loff_t pos)
{
	struct inode *lower = DI(inode)->lower;
	const struct fscrypt_inode_info *ci;
	unsigned int unit, offset;
	int err;

	if (!IS_ENCRYPTED(lower))
		return 0;
	err = fscrypt_require_key(lower);
	if (err)
		return err;
	ci = fscrypt_get_inode_info(lower);
	unit = 1U << ci->ci_data_unit_bits;
	for (offset = 0; offset < PAGE_SIZE; offset += unit) {
		/* A part nothing was written to reads as zeros, as a hole of ext4's does. */
		if (rw == FS_DECRYPT && data_hole(page, offset, unit))
			continue;
		err = fscrypt_crypt_data_unit(ci, rw, (pos + offset) >> ci->ci_data_unit_bits, page,
					      page, unit, offset);
		if (err)
			return err;
	}
	return 0;
}

/* Has fs-verity check a page of the file that was just read, at page `index`. */
static int data_verify(struct inode *inode, struct page *page, pgoff_t index)
{
	struct fsverity_info *vi = fsverity_get_info(inode);
	struct folio *folio = page_folio(page);
	bool cached = folio->mapping;
	bool good;

	if (!vi)
		return 0;
	/* The check reads where the page is in the file from it, locked as a read leaves it. */
	if (!cached) {
		folio->index = index;
		__folio_set_locked(folio);
	}
	good = fsverity_verify_blocks(vi, folio, PAGE_SIZE, 0);
	if (!cached) {
		__folio_clear_locked(folio);
		folio->index = 0;
	}
	return good ? 0 : -EIO;
}

/*
 * Reads `count` pages of the file from page `index` into the pages from `page`, which lie
 * together, and decrypts them. With `data` they are what the file holds: what is past its end
 * reads as zeros, and fs-verity checks them. Without, they are fs-verity's own, past the end.
 */
static int data_read_pages(struct inode *inode, unsigned long host, pgoff_t index,
			   struct page *page, unsigned int count, bool data)
{
	loff_t pos = (loff_t)index << PAGE_SHIFT;
	loff_t size = i_size_read(inode);
	size_t length = (size_t)count << PAGE_SHIFT;
	unsigned int i;
	long got = 0;
	int err;

	if (host) {
		got = hosted_host->file_read(host, pos, page_address(page), length);
		if (got < 0)
			return got;
		atomic_long_inc(&FS(inode->i_sb)->reads);
	}
	if (got < length)
		memset(page_address(page) + got, 0, length - got);
	for (i = 0; i < count; i++) {
		loff_t at = pos + ((loff_t)i << PAGE_SHIFT);

		if (data && at >= size) {
			clear_page(page_address(page + i));
			continue;
		}
		err = data_crypt(inode, FS_DECRYPT, page + i, at);
		if (err)
			return err;
		if (!data)
			continue;
		if (size - at < PAGE_SIZE)
			memset(page_address(page + i) + (size - at), 0, PAGE_SIZE - (size - at));
		err = data_verify(inode, page + i, index + i);
		if (err)
			return err;
	}
	return 0;
}

/*
 * Encrypts the `count` pages from `page` and writes them to the host's file of `inode` from
 * file position `pos`. Their plain bytes are lost. `locked` says the caller holds host_lock.
 */
static int data_put_pages(struct inode *inode, unsigned long host, loff_t pos,
			  struct page *page, unsigned int count, bool locked)
{
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	size_t length = (size_t)count << PAGE_SHIFT;
	bool first = false;
	unsigned int i;
	long put;
	int err;

	for (i = 0; i < count; i++) {
		err = data_crypt(inode, FS_ENCRYPT, page + i, pos + ((loff_t)i << PAGE_SHIFT));
		if (err)
			return err;
	}
	down_read(&fs->cp_sem);
	put = data_keep(inode, host, pos, pos + length) ?:
	      hosted_host->file_write(host, pos, page_address(page), length);
	up_read(&fs->cp_sem);
	if (put < 0)
		return put;
	if (put != length)
		return -ENOSPC;
	if (!locked)
		mutex_lock(&di->host_lock);
	if (di->host_end < pos + length)
		di->host_end = pos + length;
	if (!di->unsynced)
		first = di->unsynced = true;
	if (!locked)
		mutex_unlock(&di->host_lock);
	/* The inode is written when the file is synced: the host's disk gets the bytes then. */
	if (first)
		__mark_inode_dirty(inode, I_DIRTY_DATASYNC);
	return 0;
}

static int data_write_pages(struct inode *inode, unsigned long host, loff_t pos,
			    struct page *page, unsigned int count)
{
	return data_put_pages(inode, host, pos, page, count, false);
}

/* Pages that lie together for one call, for its time: 64 KiB when there is so much at once. */
static struct page *data_bounce(unsigned int *order)
{
	struct page *pages = alloc_pages(GFP_KERNEL | __GFP_NORETRY | __GFP_NOWARN, DATA_ORDER);

	if (pages) {
		*order = DATA_ORDER;
		return pages;
	}
	*order = 0;
	return alloc_page(GFP_KERNEL);
}

/* The bytes of a page of the file's cache, wherever they are, without moving them. */
static void data_folio_bytes(struct folio *folio, void *to)
{
	void *at = folio_address(folio);

	if (hosted_host->page_owners && hosted_page_elsewhere(at) &&
	    hosted_host->page_reach(__pa(at), to, PAGE_SIZE, 0))
		return;
	hosted_page_here(at);
	memcpy(to, at, PAGE_SIZE);
}

/* Writes bytes to a page of the file's cache, wherever it is, without moving it. */
static void data_folio_put(struct folio *folio, size_t offset, const void *from, size_t length)
{
	void *at = folio_address(folio);

	if (hosted_host->page_owners && hosted_page_elsewhere(at) &&
	    hosted_host->page_reach(__pa(at) + offset, (void *)from, length, 1))
		return;
	hosted_page_here(at);
	memcpy(at + offset, from, length);
}

/* -------- read() and write() -------- */

static ssize_t data_read_iter(struct kiocb *iocb, struct iov_iter *to)
{
	struct file *file = iocb->ki_filp;
	struct inode *inode = file_inode(file);
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	loff_t pos = iocb->ki_pos;
	ssize_t done = 0;
	struct page *pages;
	unsigned int order;
	long host;
	int err = 0;

	if (!iov_iter_count(to))
		return 0;
	if (pos < 0)
		return -EINVAL;
	pages = data_bounce(&order);
	if (!pages)
		return -ENOMEM;
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	if (host < 0) {
		err = host;
		goto out;
	}
	while (iov_iter_count(to)) {
		bool cached[DATA_PAGES] = {};
		loff_t size = i_size_read(inode);
		pgoff_t first = pos >> PAGE_SHIFT;
		size_t from = pos & ~PAGE_MASK, length, copied;
		unsigned int count, i, run;

		if (pos >= size)
			break;
		count = min_t(loff_t, 1U << order,
			      DIV_ROUND_UP(min_t(loff_t, size, pos + iov_iter_count(to)), PAGE_SIZE) -
				      first);
		filemap_invalidate_lock_shared(mapping);
		/* A page a program maps holds the file's last bytes: those are read from there. */
		for (i = 0; mapping->nrpages && i < count; i++) {
			struct folio *folio = filemap_get_folio(mapping, first + i);

			if (IS_ERR(folio))
				continue;
			if (folio_test_uptodate(folio)) {
				data_folio_bytes(folio, page_address(pages + i));
				cached[i] = true;
			} else {
				/* Read from the host's file while the cache still fills it. */
				pr_info_ratelimited("hosted data: read of page %lu of file %lu (%pD) from the host's file while its cached page is not filled yet\n",
						    first + i, inode->i_ino, file);
			}
			folio_put(folio);
		}
		for (i = 0; !err && i < count; i = run) {
			for (run = i; run < count && !cached[run]; run++)
				;
			if (run > i)
				err = data_read_pages(inode, host, first + i, pages + i, run - i, true);
			while (run < count && cached[run])
				run++;
		}
		filemap_invalidate_unlock_shared(mapping);
		if (err)
			break;
		length = min_t(loff_t, ((size_t)count << PAGE_SHIFT) - from, size - pos);
		/* The program's memory may be a mapping of this file, so nothing is held for it. */
		copied = copy_to_iter(page_address(pages) + from, length, to);
		pos += copied;
		done += copied;
		if (copied < length) {
			if (!done)
				err = -EFAULT;
			break;
		}
	}
	iocb->ki_pos = pos;
	file_accessed(file->private_data);
	data_copy_attr(inode);
out:
	__free_pages(pages, order);
	return done ?: err;
}

/*
 * ext4 keeps room for the `length` bytes from `pos` of the file, which a write fills: it counts
 * them for quotas, and refuses them when there is no room, as it does for its own writes.
 */
static int data_allocate(struct inode *inode, struct file *lower, loff_t pos, loff_t length)
{
	struct data_inode *di = DI(inode);
	loff_t end = pos + length;
	int err;

	if (!di->holes && end <= di->allocated)
		return 0;
	if (pos > di->allocated)
		di->holes = true;
	err = vfs_fallocate(lower, FALLOC_FL_KEEP_SIZE, pos, length);
	if (!err && end > di->allocated)
		di->allocated = end;
	return err;
}

/*
 * Writes the `length` bytes at `from` of the pages from `pages`, which are to go to file
 * position `pos`, where `from` is that position within its page. A page a program maps has
 * them written into it; the others go to the host's file, with what the file held around them.
 * With `data` the bytes are the file's own, which may make it longer; without, fs-verity's,
 * past the end. The caller holds the inode's lock.
 */
static int data_write_range(struct inode *inode, struct page *pages, loff_t pos, size_t length,
			    bool data)
{
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	bool cached[DATA_PAGES] = {};
	size_t from = pos & ~PAGE_MASK;
	pgoff_t first = pos >> PAGE_SHIFT;
	unsigned int count = DIV_ROUND_UP(from + length, PAGE_SIZE), i, run;
	loff_t size = i_size_read(inode), end = pos + length;
	struct page *old = NULL;
	long host;
	int err;

	mutex_lock(&di->host_lock);
	host = data_host(inode, true);
	err = host < 0 ? host : 0;
	if (!err && data && end > size)
		err = data_clear_tail(inode, host, size);
	mutex_unlock(&di->host_lock);
	if (err)
		return err;
	filemap_invalidate_lock(mapping);
	for (i = 0; i < count; i++) {
		loff_t at = (loff_t)(first + i) << PAGE_SHIFT;
		size_t start = i ? 0 : from;
		size_t stop = min_t(size_t, PAGE_SIZE, from + length - ((size_t)i << PAGE_SHIFT));

		if (data && mapping->nrpages) {
			struct folio *folio = filemap_lock_folio(mapping, first + i);

			if (!IS_ERR(folio)) {
				if (folio_test_uptodate(folio)) {
					data_folio_put(folio, start, page_address(pages + i) + start,
						       stop - start);
					folio_mark_dirty(folio);
					cached[i] = true;
				}
				folio_unlock(folio);
				folio_put(folio);
				if (cached[i])
					continue;
			}
		}
		if (start == 0 && stop == PAGE_SIZE)
			continue;
		/* A part of a page: the rest of it is what the file holds there. */
		if (!old) {
			old = alloc_page(GFP_KERNEL);
			if (!old) {
				err = -ENOMEM;
				break;
			}
		}
		if (!data || at < size) {
			err = data_read_pages(inode, host, first + i, old, 1, data);
			if (err)
				break;
		} else {
			clear_page(page_address(old));
		}
		memcpy(page_address(pages + i), page_address(old), start);
		memcpy(page_address(pages + i) + stop, page_address(old) + stop, PAGE_SIZE - stop);
	}
	for (i = 0; !err && i < count; i = run) {
		for (run = i; run < count && !cached[run]; run++)
			;
		if (run > i)
			err = data_write_pages(inode, host, (loff_t)(first + i) << PAGE_SHIFT,
					       pages + i, run - i);
		while (run < count && cached[run])
			run++;
	}
	filemap_invalidate_unlock(mapping);
	if (old)
		__free_page(old);
	if (!err && data && end > size) {
		i_size_write(inode, end);
		mark_inode_dirty(inode);
	}
	return err;
}

/* What a change of the file's bytes does to ext4's inode: its times, and set-ids it loses. */
static int data_modified(struct inode *inode, struct file *lower)
{
	int err;

	file_start_write(lower);
	err = file_modified(lower);
	file_end_write(lower);
	data_copy_attr(inode);
	return err;
}

static ssize_t data_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct file *file = iocb->ki_filp;
	struct file *lower = file->private_data;
	struct inode *inode = file_inode(file);
	ssize_t done = 0, err;
	struct page *pages = NULL;
	unsigned int order;

	inode_lock(inode);
	err = generic_write_checks(iocb, from);
	if (err <= 0)
		goto unlock;
	err = data_modified(inode, lower);
	if (err)
		goto unlock;
	pages = data_bounce(&order);
	if (!pages) {
		err = -ENOMEM;
		goto unlock;
	}
	while (iov_iter_count(from)) {
		loff_t pos = iocb->ki_pos;
		size_t offset = pos & ~PAGE_MASK;
		size_t length = min_t(size_t, iov_iter_count(from), (PAGE_SIZE << order) - offset);
		size_t got;

		file_start_write(lower);
		err = data_allocate(inode, lower, pos, length);
		file_end_write(lower);
		if (err)
			break;
		/* Copied before any lock: the program's memory may be a mapping of this file. */
		got = copy_from_iter(page_address(pages) + offset, length, from);
		if (!got) {
			err = -EFAULT;
			break;
		}
		err = data_write_range(inode, pages, pos, got, true);
#ifdef CONFIG_HOSTED_TEST_MAPPED_APK
		/* A test: how apexd writes the decompressed permission APEX. */
		if (!strncmp(file->f_path.dentry->d_name.name, "com.android.permission@", 23)) {
			static atomic_t said = ATOMIC_INIT(0);

			if (atomic_inc_return(&said) <= 400)
				pr_err("hosted data: %pD: write of %zu bytes at byte %lld (asked %zu, %zu left), size %lld, %d\n",
				       file, got, pos, length, iov_iter_count(from),
				       i_size_read(inode), (int)err);
		}
#endif
		if (err)
			break;
		iocb->ki_pos = pos + got;
		done += got;
	}
	__free_pages(pages, order);
unlock:
	inode_unlock(inode);
	if (done)
		return generic_write_sync(iocb, done);
	return err;
}

/* -------- pages a program maps -------- */

/*
 * Puts the bytes of `bytes` into the new page of the file's cache `folio`, which the faulting
 * program is the first to map: in that program's memory when the host can, else the kernel's.
 */
static void data_place(struct vm_area_struct *vma, struct folio *folio, struct page *bytes)
{
	unsigned long thread = current->thread.guest;

	if (hosted_host->page_owners && thread && vma->vm_mm == current->mm &&
	    hosted_host->page_copy(folio_pfn(folio) << PAGE_SHIFT,
				   page_to_pfn(bytes) << PAGE_SHIFT, thread))
		return;
	copy_highpage(folio_page(folio, 0), bytes);
}

/*
 * The pages a fault at page `index` reads, from `*start`, as the kernel's readahead picks them
 * for a mapped file: the page alone where the program said its reads are random, or where most
 * faults found no page read ahead; else as many pages as the file's readahead allows, on from
 * where the last read ended when the fault is there or the program said its reads are in order,
 * and around the page otherwise. Only pages of the mapping and of the file.
 */
static unsigned int data_window(struct vm_fault *vmf, pgoff_t pages, pgoff_t *start)
{
	struct vm_area_struct *vma = vmf->vma;
	struct file_ra_state *ra = &vma->vm_file->f_ra;
	pgoff_t index = vmf->pgoff, first = vma->vm_pgoff;
	pgoff_t end = min_t(pgoff_t, first + vma_pages(vma), pages);
	unsigned int size = ra->ra_pages;

	*start = index;
	if (vma->vm_flags & VM_RAND_READ || size <= 1)
		return 1;
	if (!(vma->vm_flags & VM_SEQ_READ) && index != ra->start + ra->size) {
		if (READ_ONCE(ra->mmap_miss) > DATA_LOTSAMISS)
			return 1;
		*start = index - min_t(pgoff_t, index - first, size / 2);
	}
	ra->start = *start;
	ra->size = min_t(pgoff_t, size, end - *start);
	return ra->size;
}

/*
 * Reads the `count` pages of the file from `start` that its cache does not have into new pages
 * of the cache, each in the memory of the program that faulted. Returns an error when the page
 * of the fault could not be had, else 0.
 */
static int data_read_window(struct vm_fault *vmf, pgoff_t start, unsigned int count)
{
	struct vm_area_struct *vma = vmf->vma;
	struct inode *inode = file_inode(vma->vm_file);
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	struct folio *folios[DATA_PAGES];
	pgoff_t at = start, end = start + count;
	struct page *bytes;
	unsigned int order;
	int err = 0;
	long host;

	/* The bytes are decrypted in pages of the fault's own, and go where the folios' are. */
	bytes = data_bounce(&order);
	if (!bytes)
		return -ENOMEM;
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	if (host < 0) {
		err = host;
		goto out;
	}
	while (at < end) {
		pgoff_t run = at;
		unsigned int n = 0, i;
		int failed = 0;

		for (; run < end && n < (1U << order); run++) {
			gfp_t gfp = run == vmf->pgoff ? mapping_gfp_mask(mapping) :
							readahead_gfp_mask(mapping);
			struct folio *folio = filemap_alloc_folio(gfp, 0);

			if (!folio) {
				failed = -ENOMEM;
				break;
			}
			failed = filemap_add_folio(mapping, folio, run, gfp);
			if (failed) {
				folio_put(folio);
				break;
			}
			folios[n++] = folio;
		}
		if (!n) {
			/* A page the cache has already is passed over; the fault's own is a failure. */
			if (run < end && run == vmf->pgoff && failed != -EEXIST) {
				err = failed;
				break;
			}
			at = run + 1;
			continue;
		}
		failed = data_read_pages(inode, host, at, bytes, n, true);
		for (i = 0; i < n; i++) {
			if (!failed) {
				data_place(vma, folios[i], bytes + i);
				folio_mark_uptodate(folios[i]);
			} else {
				filemap_remove_folio(folios[i]);
			}
			folio_unlock(folios[i]);
			folio_put(folios[i]);
		}
		if (failed && vmf->pgoff >= at && vmf->pgoff < at + n) {
			err = failed;
			break;
		}
		at += n;
	}
out:
	__free_pages(bytes, order);
	return err;
}

static vm_fault_t data_fault(struct vm_fault *vmf)
{
	struct file_ra_state *ra = &vmf->vma->vm_file->f_ra;
	struct inode *inode = file_inode(vmf->vma->vm_file);
	struct address_space *mapping = inode->i_mapping;
	pgoff_t index = vmf->pgoff, pages, start;
	bool read = false;
	struct folio *folio;
	unsigned int count;
	vm_fault_t ret;
	int err;

	filemap_invalidate_lock_shared(mapping);
again:
	pages = DIV_ROUND_UP(i_size_read(inode), PAGE_SIZE);
	if (index >= pages) {
		ret = VM_FAULT_SIGBUS;
		goto out;
	}
	folio = filemap_lock_folio(mapping, index);
	if (!IS_ERR(folio)) {
		if (folio->mapping != mapping || !folio_test_uptodate(folio)) {
			folio_unlock(folio);
			folio_put(folio);
			goto again;
		}
		/*
		 * A page another program mapped first is in that program's memory: one that a
		 * second program maps is in the kernel's, once, for both. It is brought with the
		 * folio unlocked, as the program that has it may be waiting for the folio.
		 */
		if (hosted_page_elsewhere_for(folio_address(folio), vmf->vma->vm_mm)) {
			folio_unlock(folio);
			hosted_page_here(folio_address(folio));
			folio_put(folio);
			goto again;
		}
		/* A page read ahead was used. */
		if (!read && READ_ONCE(ra->mmap_miss))
			WRITE_ONCE(ra->mmap_miss, ra->mmap_miss - 1);
		vmf->page = folio_file_page(folio, index);
		ret = VM_FAULT_LOCKED;
		goto out;
	}
	if (READ_ONCE(ra->mmap_miss) < DATA_LOTSAMISS * 10)
		WRITE_ONCE(ra->mmap_miss, ra->mmap_miss + 1);
	count = data_window(vmf, pages, &start);
	err = data_read_window(vmf, start, count);
	if (err) {
		ret = vmf_error(err);
		goto out;
	}
	read = true;
	goto again;
out:
	filemap_invalidate_unlock_shared(mapping);
	return ret;
}

static vm_fault_t data_page_mkwrite(struct vm_fault *vmf)
{
	struct file *file = vmf->vma->vm_file;
	struct inode *inode = file_inode(file);
	struct folio *folio = page_folio(vmf->page);
	loff_t pos = folio_pos(folio), size = i_size_read(inode);
	vm_fault_t ret;
	int err;

	sb_start_pagefault(inode->i_sb);
	if (pos >= size) {
		ret = VM_FAULT_NOPAGE;
		goto out;
	}
	file_start_write(file->private_data);
	err = data_allocate(inode, file->private_data, pos, min_t(loff_t, PAGE_SIZE, size - pos));
	if (!err)
		err = file_update_time(file->private_data);
	file_end_write(file->private_data);
	data_copy_attr(inode);
	folio_lock(folio);
	if (folio->mapping != inode->i_mapping || folio_pos(folio) >= i_size_read(inode)) {
		folio_unlock(folio);
		ret = VM_FAULT_NOPAGE;
		goto out;
	}
	if (err) {
		folio_unlock(folio);
		ret = vmf_error(err);
		goto out;
	}
	folio_mark_dirty(folio);
	folio_wait_stable(folio);
	ret = VM_FAULT_LOCKED;
out:
	sb_end_pagefault(inode->i_sb);
	return ret;
}

/*
 * A mapping ends. The pages of it that no other mapping has go to the host's file, if they
 * were written, and leave the cache: their bytes are in the memory of the program that had
 * them, which may end next. One that has to stay is brought into the kernel's memory.
 */
static void data_vma_close(struct vm_area_struct *vma)
{
	struct address_space *mapping = vma->vm_file->f_mapping;
	pgoff_t first = vma->vm_pgoff, last = first + vma_pages(vma) - 1, at = first;
	struct folio_batch batch;
	unsigned int i;

	if (!mapping->nrpages)
		return;
	filemap_write_and_wait_range(mapping, (loff_t)first << PAGE_SHIFT,
				     ((loff_t)last << PAGE_SHIFT) + PAGE_SIZE - 1);
	invalidate_mapping_pages(mapping, first, last);
	folio_batch_init(&batch);
	while (filemap_get_folios(mapping, &at, last, &batch)) {
		for (i = 0; i < folio_batch_count(&batch); i++) {
			struct folio *folio = batch.folios[i];

			if (!folio_mapped(folio))
				hosted_page_here(folio_address(folio));
		}
		folio_batch_release(&batch);
		cond_resched();
	}
}

/*
 * Maps the pages of the cache around a fault, as filemap_map_pages() does, unless one of them is
 * in another program's memory: this program would map other bytes than the cache holds. The
 * kernel calls this under rcu_read_lock(), where nothing may be brought, so the fault maps its
 * own page alone then (data_fault(), which brings it), and each other page as it is touched.
 */
static vm_fault_t data_map_pages(struct vm_fault *vmf, pgoff_t start, pgoff_t end)
{
	XA_STATE(xas, &vmf->vma->vm_file->f_mapping->i_pages, start);
	struct folio *folio;

	if (hosted_host->page_owners) {
		xas_for_each(&xas, folio, end) {
			if (xas_retry(&xas, folio) || xa_is_value(folio))
				continue;
			if (hosted_page_elsewhere_for(folio_address(folio), vmf->vma->vm_mm))
				return 0;
		}
	}
	return filemap_map_pages(vmf, start, end);
}

static const struct vm_operations_struct data_vm_ops = {
	.fault		= data_fault,
	.map_pages	= data_map_pages,
	.page_mkwrite	= data_page_mkwrite,
	.close		= data_vma_close,
};

static int data_mmap(struct file *file, struct vm_area_struct *vma)
{
	file_accessed(file->private_data);
	vma->vm_ops = &data_vm_ops;
	return 0;
}

static int data_writepages(struct address_space *mapping, struct writeback_control *wbc)
{
	struct inode *inode = mapping->host;
	struct data_inode *di = DI(inode);
	struct folio *folio = NULL;
	struct page *bytes;
	int error = 0;
	long host;

	bytes = alloc_page(GFP_NOFS);
	if (!bytes)
		return -ENOMEM;
	mutex_lock(&di->host_lock);
	host = data_host(inode, true);
	mutex_unlock(&di->host_lock);
	if (host < 0) {
		__free_page(bytes);
		return host;
	}
	while ((folio = writeback_iter(mapping, wbc, folio, &error))) {
		loff_t pos = folio_pos(folio), size = i_size_read(inode);

		if (pos >= size) {
			folio_unlock(folio);
			continue;
		}
		folio_start_writeback(folio);
		folio_unlock(folio);
		data_folio_bytes(folio, page_address(bytes));
		if (size - pos < PAGE_SIZE)
			memset(page_address(bytes) + (size - pos), 0, PAGE_SIZE - (size - pos));
		error = data_write_pages(inode, host, pos, bytes, 1);
		if (error)
			mapping_set_error(mapping, error);
		folio_end_writeback(folio);
	}
	__free_page(bytes);
	return error;
}

/* A page the kernel reads for itself: fs-verity's tree, or the file for another kernel user. */
static int data_read_folio(struct file *file, struct folio *folio)
{
	struct inode *inode = folio->mapping->host;
	struct data_inode *di = DI(inode);
	bool data = folio->index < DIV_ROUND_UP(i_size_read(inode), PAGE_SIZE) ||
		    !IS_VERITY(inode);
	long host;
	int err;

	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	err = host < 0 ? host :
			 data_read_pages(inode, host, folio->index, folio_page(folio, 0), 1, data);
	if (!err)
		folio_mark_uptodate(folio);
	folio_unlock(folio);
	return err;
}

static const struct address_space_operations data_aops = {
	.read_folio	= data_read_folio,
	.writepages	= data_writepages,
	.dirty_folio	= filemap_dirty_folio,
	.migrate_folio	= filemap_migrate_folio,
};

/* -------- files -------- */

static int data_open(struct inode *inode, struct file *file)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct path path = { .mnt = fs->lower_mnt, .dentry = data_lower(file->f_path.dentry) };
	int flags = file->f_flags & ~(O_CREAT | O_EXCL | O_NOCTTY | O_TRUNC | O_DIRECT);
	struct file *lower;
	int err;

	if (!path.dentry)
		return -ENOENT;
	lower = dentry_open(&path, flags, current_cred());
	if (IS_ERR(lower))
		return PTR_ERR(lower);
	file->private_data = lower;
	if (!S_ISREG(inode->i_mode))
		return 0;
	err = fsverity_file_open(inode, file);
	if (err) {
		fput(lower);
		return err;
	}
	/* Nothing of a regular file is kept in the kernel's cache anyway. */
	file->f_mode |= FMODE_CAN_ODIRECT;
	atomic_inc(&DI(inode)->opens);
	if (file->f_mode & FMODE_WRITE) {
		const struct cred *was;

		mutex_lock(&DI(inode)->host_lock);
		was = DI(inode)->writer;
		DI(inode)->writer = get_cred(current_cred());
		mutex_unlock(&DI(inode)->host_lock);
		if (was)
			put_cred(was);
	}
	return 0;
}

static int data_release(struct inode *inode, struct file *file)
{
	if (S_ISREG(inode->i_mode) && atomic_dec_and_test(&DI(inode)->opens))
		data_host_idle(inode);
	fput(file->private_data);
	return 0;
}

static int data_fsync(struct file *file, loff_t start, loff_t end, int datasync)
{
	struct inode *inode = file_inode(file);
	int err;

	if (S_ISREG(inode->i_mode)) {
		err = file_write_and_wait_range(file, start, end);
		if (!err)
			err = data_commit(inode);
		if (err)
			return err;
	}
	return vfs_fsync_range(file->private_data, start, end, datasync);
}

/*
 * Makes the `length` bytes from `pos` zeros: whole pages on the host as holes, parts of one
 * written. The caller holds the inode's lock and the cache has no page of them.
 */
static int data_zero_range(struct inode *inode, loff_t pos, loff_t length)
{
	struct data_inode *di = DI(inode);
	loff_t size = i_size_read(inode), end = min(pos + length, size);
	loff_t inner = round_up(pos, PAGE_SIZE), outer = round_down(end, PAGE_SIZE);
	struct page *page;
	long host;
	int err = 0;

	if (pos >= end)
		return 0;
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	if (host <= 0)
		return host;
	if (inner < outer) {
		struct data_fs *fs = FS(inode->i_sb);

		down_read(&fs->cp_sem);
		err = data_keep(inode, host, inner, outer) ?:
		      hosted_host->file_clear(host, inner, outer - inner);
		up_read(&fs->cp_sem);
		if (err)
			return err;
	}
	page = alloc_page(GFP_KERNEL);
	if (!page)
		return -ENOMEM;
	if (pos < inner || inner > outer) {
		loff_t at = round_down(pos, PAGE_SIZE);
		size_t start = pos - at, stop = min_t(loff_t, PAGE_SIZE, end - at);

		err = data_read_pages(inode, host, at >> PAGE_SHIFT, page, 1, true);
		if (!err) {
			memset(page_address(page) + start, 0, stop - start);
			err = data_write_pages(inode, host, at, page, 1);
		}
	}
	if (!err && end > outer && outer >= inner && end < size) {
		err = data_read_pages(inode, host, outer >> PAGE_SHIFT, page, 1, true);
		if (!err) {
			memset(page_address(page), 0, end - outer);
			err = data_write_pages(inode, host, outer, page, 1);
		}
	}
	__free_page(page);
	return err;
}

static long data_fallocate(struct file *file, int mode, loff_t offset, loff_t length)
{
	struct inode *inode = file_inode(file);
	struct file *lower = file->private_data;
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	loff_t end = offset + length;
	long host;
	int err = 0;

	if (mode & ~(FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE | FALLOC_FL_ZERO_RANGE))
		return -EOPNOTSUPP;
	inode_lock(inode);
	if (mode & (FALLOC_FL_PUNCH_HOLE | FALLOC_FL_ZERO_RANGE)) {
		filemap_invalidate_lock(mapping);
		err = filemap_write_and_wait_range(mapping, offset, end - 1);
		if (!err) {
			truncate_pagecache_range(inode, offset, end - 1);
			err = data_zero_range(inode, offset, length);
		}
		filemap_invalidate_unlock(mapping);
		if (err)
			goto out;
	}
	if (!(mode & FALLOC_FL_KEEP_SIZE) && end > i_size_read(inode)) {
		mutex_lock(&di->host_lock);
		host = data_host(inode, true);
		err = host < 0 ? host : data_clear_tail(inode, host, i_size_read(inode));
		mutex_unlock(&di->host_lock);
		if (err)
			goto out;
	}
	if (mode & FALLOC_FL_PUNCH_HOLE) {
		/*
		 * ext4 lets go of the room of the whole blocks of a hole. A block at an edge keeps
		 * the rest of what it holds, and its room: ext4 would write zeros into it.
		 */
		unsigned int block = i_blocksize(di->lower);
		loff_t inner = round_up(offset, block), outer = round_down(end, block);

		err = inner < outer ? vfs_fallocate(lower, mode, inner, outer - inner) : 0;
		if (!err && inner < outer)
			di->holes = true;
	} else {
		/* What ext4's longer length is to point at is on the host's disk first. */
		if (!(mode & FALLOC_FL_KEEP_SIZE) && end > di->durable) {
			mutex_lock(&di->host_lock);
			if (di->host && di->unsynced) {
				err = hosted_host->file_sync(di->host);
				if (!err)
					di->unsynced = false;
			}
			mutex_unlock(&di->host_lock);
			if (err)
				goto out;
		}
		/* ext4 keeps room for the rest, which counts for quotas. */
		err = vfs_fallocate(lower, mode & FALLOC_FL_KEEP_SIZE, offset, length);
	}
	if (err)
		goto out;
	if (!(mode & FALLOC_FL_PUNCH_HOLE) && end > di->allocated && !di->holes) {
		if (offset > di->allocated)
			di->holes = true;
		else
			di->allocated = end;
	}
	if (!(mode & FALLOC_FL_KEEP_SIZE)) {
		if (end > i_size_read(inode))
			i_size_write(inode, end);
		mutex_lock(&di->host_lock);
		di->durable = max(di->durable, i_size_read(di->lower));
		mutex_unlock(&di->host_lock);
	}
	data_copy_attr(inode);
out:
	inode_unlock(inode);
	return err;
}

/* What ext4 is asked through a file: the keys and rules of encryption, and its own labels. */
static long data_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	struct file *lower = file->private_data;
	long err;

	switch (cmd) {
	case FS_IOC_ENABLE_VERITY:
		return fsverity_ioctl_enable(file, (const void __user *)arg);
	case FS_IOC_MEASURE_VERITY:
		return fsverity_ioctl_measure(file, (void __user *)arg);
	case FS_IOC_READ_VERITY_METADATA:
		return fsverity_ioctl_read_metadata(file, (const void __user *)arg);
	case FS_IOC_SET_ENCRYPTION_POLICY:
	case FS_IOC_GET_ENCRYPTION_POLICY:
	case FS_IOC_GET_ENCRYPTION_POLICY_EX:
	case FS_IOC_GET_ENCRYPTION_PWSALT:
	case FS_IOC_ADD_ENCRYPTION_KEY:
	case FS_IOC_REMOVE_ENCRYPTION_KEY:
	case FS_IOC_REMOVE_ENCRYPTION_KEY_ALL_USERS:
	case FS_IOC_GET_ENCRYPTION_KEY_STATUS:
	case FS_IOC_GET_ENCRYPTION_NONCE:
	case FS_IOC_GETVERSION:
	case FS_IOC_GETFSLABEL:
		if (!lower->f_op->unlocked_ioctl)
			return -ENOTTY;
		err = lower->f_op->unlocked_ioctl(lower, cmd, arg);
		data_copy_attr(file_inode(file));
		return err;
	}
	return -ENOTTY;
}

static const struct file_operations data_file_fops = {
	.open		= data_open,
	.release	= data_release,
	.llseek		= generic_file_llseek,
	.read_iter	= data_read_iter,
	.write_iter	= data_write_iter,
	.mmap		= data_mmap,
	.fsync		= data_fsync,
	.fallocate	= data_fallocate,
	.unlocked_ioctl	= data_ioctl,
	.splice_read	= copy_splice_read,
	.splice_write	= iter_file_splice_write,
};

static int data_iterate(struct file *file, struct dir_context *ctx)
{
	struct file *lower = file->private_data;
	int err;

	lower->f_pos = ctx->pos;
	err = iterate_dir(lower, ctx);
	data_copy_attr(file_inode(file));
	return err;
}

static loff_t data_dir_llseek(struct file *file, loff_t offset, int whence)
{
	loff_t pos = vfs_llseek(file->private_data, offset, whence);

	if (pos >= 0)
		file->f_pos = pos;
	return pos;
}

static const struct file_operations data_dir_fops = {
	.open		= data_open,
	.release	= data_release,
	.llseek		= data_dir_llseek,
	.read		= generic_read_dir,
	.iterate_shared	= data_iterate,
	.fsync		= data_fsync,
	.unlocked_ioctl	= data_ioctl,
};

/* -------- names -------- */

static struct dentry *data_lookup(struct inode *dir, struct dentry *dentry, unsigned int flags)
{
	struct qstr name = QSTR_LEN(dentry->d_name.name, dentry->d_name.len);
	struct dentry *lower;
	struct inode *inode = NULL;

	lower = lookup_one_unlocked(&nop_mnt_idmap, &name, data_lower(dentry->d_parent));
	if (IS_ERR(lower))
		return ERR_CAST(lower);
	if (d_really_is_positive(lower)) {
		inode = data_inode_get(dir->i_sb, lower);
		if (IS_ERR(inode)) {
			dput(lower);
			return ERR_CAST(inode);
		}
	} else if (IS_CASEFOLDED(dir)) {
		/* As ext4: a name that is not there in another spelling is not kept. */
		dput(lower);
		return NULL;
	}
	dentry->d_fsdata = lower;
	return d_splice_alias(inode, dentry);
}

/* ext4's dentry for the name of `dentry`, in its folder, which is locked: unlock_child ends. */
static struct dentry *data_lock_child(struct dentry *dentry)
{
	struct dentry *parent = data_lower(dentry->d_parent);
	struct qstr name = QSTR_LEN(dentry->d_name.name, dentry->d_name.len);
	struct dentry *lower;

	inode_lock_nested(d_inode(parent), I_MUTEX_PARENT);
	lower = lookup_one(&nop_mnt_idmap, &name, parent);
	if (IS_ERR(lower))
		inode_unlock(d_inode(parent));
	return lower;
}

static void data_unlock_child(struct dentry *lower)
{
	inode_unlock(d_inode(lower->d_parent));
	dput(lower);
}

/* `dentry` names the file that ext4's dentry `lower` does from now on. */
static void data_name(struct dentry *dentry, struct dentry *lower, struct inode *inode)
{
	struct dentry *was = data_lower(dentry);

	WRITE_ONCE(dentry->d_fsdata, dget(lower));
	dput(was);
	d_instantiate(dentry, inode);
}

/* Makes a file, folder, link or special file at `dentry`, as ext4's. */
static int data_make(struct inode *dir, struct dentry *dentry, umode_t mode, dev_t rdev,
		     const char *target, bool excl)
{
	struct data_fs *fs = FS(dir->i_sb);
	struct inode *lower_dir, *inode;
	struct dentry *lower;
	int err;

	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	lower = data_lock_child(dentry);
	err = PTR_ERR_OR_ZERO(lower);
	if (err)
		goto drop;
	lower_dir = d_inode(lower->d_parent);
	switch (mode & S_IFMT) {
	case S_IFREG:
		err = vfs_create(&nop_mnt_idmap, lower_dir, lower, mode, excl);
		break;
	case S_IFDIR: {
		struct dentry *made = vfs_mkdir(&nop_mnt_idmap, lower_dir, dget(lower), mode);

		err = PTR_ERR_OR_ZERO(made);
		if (!err && made != lower) {
			dput(lower);
			lower = made;
		} else if (!err) {
			dput(made);
		}
		break;
	}
	case S_IFLNK:
		err = vfs_symlink(&nop_mnt_idmap, lower_dir, lower, target);
		break;
	default:
		err = vfs_mknod(&nop_mnt_idmap, lower_dir, lower, mode, rdev);
		break;
	}
	if (!err && d_really_is_negative(lower))
		err = -ENOENT;
	if (!err) {
		inode = data_inode_get(dir->i_sb, lower);
		err = PTR_ERR_OR_ZERO(inode);
		if (!err) {
			if (S_ISREG(inode->i_mode))
				DI(inode)->fresh = true;
			data_name(dentry, lower, inode);
		}
	}
	data_copy_attr(dir);
	data_unlock_child(lower);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

static int data_create(struct mnt_idmap *idmap, struct inode *dir, struct dentry *dentry,
		       umode_t mode, bool excl)
{
	return data_make(dir, dentry, mode | S_IFREG, 0, NULL, excl);
}

static struct dentry *data_mkdir(struct mnt_idmap *idmap, struct inode *dir,
				 struct dentry *dentry, umode_t mode)
{
	return ERR_PTR(data_make(dir, dentry, mode | S_IFDIR, 0, NULL, false));
}

static int data_symlink(struct mnt_idmap *idmap, struct inode *dir, struct dentry *dentry,
			const char *target)
{
	return data_make(dir, dentry, S_IFLNK | 0777, 0, target, false);
}

static int data_mknod(struct mnt_idmap *idmap, struct inode *dir, struct dentry *dentry,
		      umode_t mode, dev_t rdev)
{
	return data_make(dir, dentry, mode, rdev, NULL, false);
}

static int data_tmpfile(struct mnt_idmap *idmap, struct inode *dir, struct file *file,
			umode_t mode)
{
	struct data_fs *fs = FS(dir->i_sb);
	struct dentry *dentry = file->f_path.dentry;
	struct path parent = { .mnt = fs->lower_mnt, .dentry = data_lower(dentry->d_parent) };
	struct file *lower;
	struct inode *inode;
	int err;

	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	lower = kernel_tmpfile_open(&nop_mnt_idmap, &parent, mode, O_RDWR, current_cred());
	err = PTR_ERR_OR_ZERO(lower);
	if (err)
		goto drop;
	inode = data_inode_get(dir->i_sb, lower->f_path.dentry);
	err = PTR_ERR_OR_ZERO(inode);
	if (!err) {
		DI(inode)->fresh = true;
		WRITE_ONCE(dentry->d_fsdata, dget(lower->f_path.dentry));
		d_tmpfile(file, inode);
		err = finish_open_simple(file, 0);
	}
	fput(lower);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

static int data_link(struct dentry *old, struct inode *dir, struct dentry *dentry)
{
	struct data_fs *fs = FS(dir->i_sb);
	struct inode *inode = d_inode(old);
	struct dentry *lower;
	int err;

	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	lower = data_lock_child(dentry);
	err = PTR_ERR_OR_ZERO(lower);
	if (err)
		goto drop;
	err = vfs_link(data_lower(old), &nop_mnt_idmap, d_inode(lower->d_parent), lower, NULL);
	if (!err) {
		ihold(inode);
		data_name(dentry, lower, inode);
		data_copy_attr(inode);
	}
	data_copy_attr(dir);
	data_unlock_child(lower);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

/* Takes away the name of `dentry`, a folder's when `folder`. */
static int data_remove(struct inode *dir, struct dentry *dentry, bool folder)
{
	struct data_fs *fs = FS(dir->i_sb);
	struct inode *inode = d_inode(dentry);
	struct dentry *lower;
	int err;

	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	lower = data_lock_child(dentry);
	err = PTR_ERR_OR_ZERO(lower);
	if (err)
		goto drop;
	if (d_inode(lower) != DI(inode)->lower)
		err = -ENOENT;
	else if (folder)
		err = vfs_rmdir(&nop_mnt_idmap, d_inode(lower->d_parent), lower);
	else
		err = vfs_unlink(&nop_mnt_idmap, d_inode(lower->d_parent), lower, NULL);
	data_copy_attr(inode);
	data_copy_attr(dir);
	data_unlock_child(lower);
	/* As ext4: a name in a folder that does not tell large letters from small is not kept. */
	if (!err && IS_CASEFOLDED(dir))
		d_invalidate(dentry);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

static int data_unlink(struct inode *dir, struct dentry *dentry)
{
	return data_remove(dir, dentry, false);
}

static int data_rmdir(struct inode *dir, struct dentry *dentry)
{
	return data_remove(dir, dentry, true);
}

static int data_rename(struct mnt_idmap *idmap, struct inode *old_dir, struct dentry *old,
		       struct inode *new_dir, struct dentry *new, unsigned int flags)
{
	struct data_fs *fs = FS(old_dir->i_sb);
	struct dentry *old_parent = data_lower(old->d_parent);
	struct dentry *new_parent = data_lower(new->d_parent);
	struct qstr old_name = QSTR_LEN(old->d_name.name, old->d_name.len);
	struct qstr new_name = QSTR_LEN(new->d_name.name, new->d_name.len);
	struct dentry *trap, *lower_old, *lower_new;
	struct renamedata rd = {};
	int err;

	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	trap = lock_rename(old_parent, new_parent);
	err = PTR_ERR_OR_ZERO(trap);
	if (err)
		goto drop;
	lower_old = lookup_one(&nop_mnt_idmap, &old_name, old_parent);
	err = PTR_ERR_OR_ZERO(lower_old);
	if (err)
		goto unlock;
	lower_new = lookup_one(&nop_mnt_idmap, &new_name, new_parent);
	err = PTR_ERR_OR_ZERO(lower_new);
	if (err)
		goto put_old;
	err = -ENOENT;
	if (d_inode(lower_old) != DI(d_inode(old))->lower)
		goto put_new;
	if (d_really_is_positive(new) && d_inode(lower_new) != DI(d_inode(new))->lower)
		goto put_new;
	err = -EINVAL;
	if (lower_old == trap)
		goto put_new;
	err = -ENOTEMPTY;
	if (lower_new == trap)
		goto put_new;
	rd.mnt_idmap = &nop_mnt_idmap;
	rd.old_parent = old_parent;
	rd.old_dentry = lower_old;
	rd.new_parent = new_parent;
	rd.new_dentry = lower_new;
	rd.flags = flags;
	err = vfs_rename(&rd);
	data_copy_attr(old_dir);
	data_copy_attr(new_dir);
	data_copy_attr(d_inode(old));
	if (d_really_is_positive(new))
		data_copy_attr(d_inode(new));
put_new:
	dput(lower_new);
put_old:
	dput(lower_old);
unlock:
	unlock_rename(old_parent, new_parent);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

/* -------- what is said of a file -------- */

/* Has the host's file be no longer than the page of the end: a work item does it. */
static void data_queue(struct data_fs *fs, unsigned long ino, struct inode *inode)
{
	struct data_release *one = kmalloc(sizeof(*one), GFP_NOFS | __GFP_NOFAIL);

	one->ino = ino;
	one->inode = inode;
	if (!inode)
		xa_store(&fs->pending, ino, xa_mk_value(1), GFP_NOFS | __GFP_NOFAIL);
	spin_lock(&fs->lock);
	list_add_tail(&one->node, &fs->releases);
	spin_unlock(&fs->lock);
	queue_work(system_unbound_wq, &fs->release_work);
}

static int data_zero_range(struct inode *inode, loff_t pos, loff_t length);

static int data_setattr(struct mnt_idmap *idmap, struct dentry *dentry, struct iattr *attr)
{
	struct inode *inode = d_inode(dentry);
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	struct dentry *lower = data_lower(dentry);
	struct iattr lower_attr = *attr;
	bool size = attr->ia_valid & ATTR_SIZE && S_ISREG(inode->i_mode);
	loff_t old = i_size_read(inode), new = attr->ia_size;
	long host = 0;
	int err;

	if (!lower)
		return -ENOENT;
	err = setattr_prepare(idmap, dentry, attr);
	if (err)
		return err;
	/* ext4 is told what is to change; it works out the rest itself. */
	if (lower_attr.ia_valid & (ATTR_KILL_SUID | ATTR_KILL_SGID))
		lower_attr.ia_valid &= ~ATTR_MODE;
	lower_attr.ia_valid &= ~(ATTR_FILE | ATTR_OPEN);
	if (size)
		lower_attr.ia_valid &= ~ATTR_SIZE;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	if (size) {
		filemap_invalidate_lock(mapping);
		if (new < old) {
			/* What the cut leaves of the last page holds nothing after the end. */
			err = filemap_write_and_wait_range(mapping, new, LLONG_MAX);
			if (!err) {
				truncate_pagecache(inode, new);
				err = data_zero_range(inode, new, round_up(new, PAGE_SIZE) - new);
			}
		}
		mutex_lock(&di->host_lock);
		if (!err) {
			host = data_host(inode, new > old);
			err = host < 0 ? host : 0;
		}
		/* What ext4 is to point at is on the host's disk first. */
		if (!err && host && di->unsynced && new > di->durable) {
			err = hosted_host->file_sync(host);
			if (!err)
				di->unsynced = false;
		}
		if (!err && host && new > old)
			err = data_clear_tail(inode, host, old);
		if (!err)
			err = data_lower_size(inode, new, current_cred());
		if (!err) {
			di->durable = new;
			if (new < old)
				di->tail_clean = false;
			if (new < di->allocated)
				di->allocated = round_up(new, i_blocksize(di->lower));
		}
		mutex_unlock(&di->host_lock);
		if (!err) {
			i_size_write(inode, new);
			/* The host has the room back once ext4's disk has the new length. */
			if (new < old) {
				ihold(inode);
				data_queue(fs, inode->i_ino, inode);
			}
		}
		filemap_invalidate_unlock(mapping);
	}
	if (!err && lower_attr.ia_valid & (ATTR_MODE | ATTR_UID | ATTR_GID | ATTR_ATIME |
					   ATTR_MTIME | ATTR_CTIME | ATTR_SIZE |
					   ATTR_KILL_SUID | ATTR_KILL_SGID)) {
		inode_lock(di->lower);
		err = notify_change(&nop_mnt_idmap, lower, &lower_attr, NULL);
		inode_unlock(di->lower);
	}
	mnt_drop_write(fs->lower_mnt);
	data_copy_attr(inode);
	return err;
}

static int data_getattr(struct mnt_idmap *idmap, const struct path *path, struct kstat *stat,
			u32 mask, unsigned int flags)
{
	struct inode *inode = d_inode(path->dentry);
	struct path lower = { .mnt = FS(inode->i_sb)->lower_mnt,
			      .dentry = data_lower(path->dentry) };
	int err;

	if (!lower.dentry) {
		struct dentry *alias = data_lower_alias(inode);

		if (!alias)
			return -ENOENT;
		lower.dentry = alias;
		err = vfs_getattr_nosec(&lower, stat, mask, flags);
		dput(alias);
	} else {
		err = vfs_getattr_nosec(&lower, stat, mask, flags);
	}
	if (err)
		return err;
	stat->dev = inode->i_sb->s_dev;
	if (S_ISREG(inode->i_mode))
		stat->size = i_size_read(inode);
	stat->attributes_mask |= STATX_ATTR_VERITY;
	if (IS_VERITY(inode))
		stat->attributes |= STATX_ATTR_VERITY;
	return 0;
}

static int data_permission(struct mnt_idmap *idmap, struct inode *inode, int mask)
{
	return inode_permission(&nop_mnt_idmap, DI(inode)->lower, mask);
}

static const char *data_get_link(struct dentry *dentry, struct inode *inode,
				 struct delayed_call *done)
{
	if (!dentry)
		return ERR_PTR(-ECHILD);
	return vfs_get_link(data_lower(dentry), done);
}

static struct posix_acl *data_get_acl(struct mnt_idmap *idmap, struct dentry *dentry, int type)
{
	struct posix_acl *acl;

	acl = vfs_get_acl(&nop_mnt_idmap, data_lower(dentry),
			  type == ACL_TYPE_ACCESS ? XATTR_NAME_POSIX_ACL_ACCESS :
						    XATTR_NAME_POSIX_ACL_DEFAULT);
	if (PTR_ERR(acl) == -ENODATA || PTR_ERR(acl) == -EOPNOTSUPP)
		return NULL;
	return acl;
}

static int data_set_acl(struct mnt_idmap *idmap, struct dentry *dentry, struct posix_acl *acl,
			int type)
{
	const char *name = type == ACL_TYPE_ACCESS ? XATTR_NAME_POSIX_ACL_ACCESS :
						     XATTR_NAME_POSIX_ACL_DEFAULT;
	struct data_fs *fs = FS(dentry->d_sb);
	int err;

	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	if (acl)
		err = vfs_set_acl(&nop_mnt_idmap, data_lower(dentry), name, acl);
	else
		err = vfs_remove_acl(&nop_mnt_idmap, data_lower(dentry), name);
	if (err == -ENODATA)
		err = 0;
	mnt_drop_write(fs->lower_mnt);
	data_copy_attr(d_inode(dentry));
	return err;
}

static ssize_t data_listxattr(struct dentry *dentry, char *list, size_t size)
{
	struct dentry *lower = data_lower(dentry);
	struct inode *lower_inode = d_inode(lower);
	ssize_t length;
	char *name;

	if (!lower_inode->i_op->listxattr)
		return -EOPNOTSUPP;
	length = lower_inode->i_op->listxattr(lower, list, size);
	if (length <= 0 || !size)
		return length;
	/* Where fs-verity's descriptor is, and the checkpoint's mark: this file system's own. */
	for (name = list; name < list + length;) {
		size_t one = strnlen(name, list + length - name) + 1;

		if (!strcmp(name, VERITY_PLACE) || !strcmp(name, CHECKPOINT_MARK)) {
			memmove(name, name + one, list + length - name - one);
			length -= one;
			continue;
		}
		name += one;
	}
	return length;
}

static int data_fileattr_get(struct dentry *dentry, struct file_kattr *fa)
{
	int err = vfs_fileattr_get(data_lower(dentry), fa);

	if (!err && IS_VERITY(d_inode(dentry)))
		fa->flags |= FS_VERITY_FL;
	return err;
}

static int data_fileattr_set(struct mnt_idmap *idmap, struct dentry *dentry,
			     struct file_kattr *fa)
{
	struct data_fs *fs = FS(dentry->d_sb);
	int err;

	fa->flags &= ~FS_VERITY_FL;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	err = vfs_fileattr_set(&nop_mnt_idmap, data_lower(dentry), fa);
	mnt_drop_write(fs->lower_mnt);
	data_copy_attr(d_inode(dentry));
	return err;
}

static const struct inode_operations data_dir_iops = {
	.lookup		= data_lookup,
	.create		= data_create,
	.link		= data_link,
	.unlink		= data_unlink,
	.symlink	= data_symlink,
	.mkdir		= data_mkdir,
	.rmdir		= data_rmdir,
	.mknod		= data_mknod,
	.rename		= data_rename,
	.tmpfile	= data_tmpfile,
	.setattr	= data_setattr,
	.getattr	= data_getattr,
	.permission	= data_permission,
	.listxattr	= data_listxattr,
	.get_acl	= data_get_acl,
	.set_acl	= data_set_acl,
	.fileattr_get	= data_fileattr_get,
	.fileattr_set	= data_fileattr_set,
};

static const struct inode_operations data_file_iops = {
	.setattr	= data_setattr,
	.getattr	= data_getattr,
	.permission	= data_permission,
	.listxattr	= data_listxattr,
	.get_acl	= data_get_acl,
	.set_acl	= data_set_acl,
	.fileattr_get	= data_fileattr_get,
	.fileattr_set	= data_fileattr_set,
};

static const struct inode_operations data_link_iops = {
	.get_link	= data_get_link,
	.setattr	= data_setattr,
	.getattr	= data_getattr,
	.listxattr	= data_listxattr,
};

static const struct inode_operations data_special_iops = {
	.setattr	= data_setattr,
	.getattr	= data_getattr,
	.permission	= data_permission,
	.listxattr	= data_listxattr,
	.get_acl	= data_get_acl,
	.set_acl	= data_set_acl,
};

/* Every extended attribute is ext4's, but the one that says where fs-verity's descriptor is. */
static int data_xattr_get(const struct xattr_handler *handler, struct dentry *dentry,
			  struct inode *inode, const char *name, void *value, size_t size)
{
	struct dentry *lower = dentry ? data_lower(dentry) : NULL;
	int err;

	if (!strcmp(name, VERITY_PLACE) || !strcmp(name, CHECKPOINT_MARK))
		return -ENODATA;
	if (lower)
		return __vfs_getxattr(lower, DI(inode)->lower, name, value, size);
	lower = data_lower_alias(inode);
	if (!lower)
		return -ENODATA;
	err = __vfs_getxattr(lower, DI(inode)->lower, name, value, size);
	dput(lower);
	return err;
}

static int data_xattr_set(const struct xattr_handler *handler, struct mnt_idmap *idmap,
			  struct dentry *dentry, struct inode *inode, const char *name,
			  const void *value, size_t size, int flags)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct dentry *lower = data_lower(dentry);
	int err;

	if (!strcmp(name, VERITY_PLACE) || !strcmp(name, CHECKPOINT_MARK))
		return -EPERM;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	/* What may be set was checked for this inode, which has the same owner and label. */
	inode_lock(DI(inode)->lower);
	if (value)
		err = __vfs_setxattr_noperm(&nop_mnt_idmap, lower, name, value, size, flags);
	else
		err = __vfs_removexattr(&nop_mnt_idmap, lower, name);
	inode_unlock(DI(inode)->lower);
	mnt_drop_write(fs->lower_mnt);
	data_copy_attr(inode);
	return err;
}

static const struct xattr_handler data_xattr_handler = {
	.prefix	= "",
	.get	= data_xattr_get,
	.set	= data_xattr_set,
};

static const struct xattr_handler * const data_xattr_handlers[] = {
	&data_xattr_handler,
	NULL,
};

/* -------- fs-verity -------- */

#ifdef CONFIG_FS_VERITY
struct data_verity_place {
	__le64 pos;
	__le32 size;
	__le32 unused;
};

static loff_t data_verity_pos(struct inode *inode)
{
	return round_up(i_size_read(inode), VERITY_ALIGN);
}

/* Writes `length` bytes of fs-verity's at `pos`, past the end of the file. */
static int data_write_kernel(struct inode *inode, loff_t pos, const void *bytes, size_t length)
{
	struct page *pages;
	unsigned int order;
	int err = 0;

	pages = data_bounce(&order);
	if (!pages)
		return -ENOMEM;
	while (!err && length) {
		size_t offset = pos & ~PAGE_MASK;
		size_t one = min_t(size_t, length, (PAGE_SIZE << order) - offset);

		memcpy(page_address(pages) + offset, bytes, one);
		err = data_write_range(inode, pages, pos, one, false);
		pos += one;
		bytes += one;
		length -= one;
	}
	__free_pages(pages, order);
	return err;
}

/* Reads `length` bytes of fs-verity's at `pos`, past the end of the file. */
static int data_read_kernel(struct inode *inode, loff_t pos, void *bytes, size_t length)
{
	struct data_inode *di = DI(inode);
	struct page *pages;
	unsigned int order;
	long host;
	int err = 0;

	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	if (host < 0)
		return host;
	pages = data_bounce(&order);
	if (!pages)
		return -ENOMEM;
	while (!err && length) {
		size_t offset = pos & ~PAGE_MASK;
		size_t one = min_t(size_t, length, (PAGE_SIZE << order) - offset);

		err = data_read_pages(inode, host, pos >> PAGE_SHIFT, pages,
				      DIV_ROUND_UP(offset + one, PAGE_SIZE), false);
		memcpy(bytes, page_address(pages) + offset, one);
		pos += one;
		bytes += one;
		length -= one;
	}
	__free_pages(pages, order);
	return err;
}

static int data_begin_enable_verity(struct file *filp)
{
	struct inode *inode = file_inode(filp);
	struct data_inode *di = DI(inode);
	long host;
	int err;

	if (di->verity_busy)
		return -EBUSY;
	err = filemap_write_and_wait(inode->i_mapping);
	if (err)
		return err;
	/* The tree goes after the end, where nothing of an earlier length may stay. */
	mutex_lock(&di->host_lock);
	host = data_host(inode, true);
	err = host < 0 ? host : data_clear_tail(inode, host, i_size_read(inode));
	mutex_unlock(&di->host_lock);
	if (!err)
		di->verity_busy = true;
	return err;
}

static int data_end_enable_verity(struct file *filp, const void *desc, size_t desc_size,
				  u64 merkle_tree_size)
{
	struct inode *inode = file_inode(filp);
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	loff_t desc_pos = round_up(data_verity_pos(inode) + merkle_tree_size, PAGE_SIZE);
	struct data_verity_place place = {
		.pos = cpu_to_le64(desc_pos),
		.size = cpu_to_le32(desc_size),
	};
	struct dentry *lower;
	const struct cred *old;
	int err;

	if (!desc) {
		err = 0;
		goto undo;
	}
	err = data_write_kernel(inode, desc_pos, desc, desc_size);
	if (!err)
		err = data_commit(inode);
	if (err)
		goto undo;
	/* The tree is on the host's disk before ext4 says the file has one. */
	lower = data_lower_alias(inode);
	err = lower ? 0 : -ENOENT;
	if (!err) {
		old = override_creds(fs->creds);
		err = mnt_want_write(fs->lower_mnt);
		if (!err) {
			inode_lock(di->lower);
			err = __vfs_setxattr_noperm(&nop_mnt_idmap, lower, VERITY_PLACE, &place,
						    sizeof(place), 0);
			inode_unlock(di->lower);
			mnt_drop_write(fs->lower_mnt);
		}
		revert_creds(old);
		dput(lower);
	}
	if (!err)
		err = vfs_fsync(filp->private_data, 0);
	if (err)
		goto undo;
	inode_set_flags(inode, S_VERITY, S_VERITY);
	di->verity_busy = false;
	/* fs-verity read the file through the kernel's cache to build the tree: none of it stays. */
	invalidate_mapping_pages(inode->i_mapping, 0, -1);
	return 0;
undo:
	truncate_inode_pages_range(inode->i_mapping, data_verity_pos(inode), -1);
	mutex_lock(&di->host_lock);
	di->tail_clean = false;
	mutex_unlock(&di->host_lock);
	di->verity_busy = false;
	return err;
}

static int data_get_verity_descriptor(struct inode *inode, void *buf, size_t bufsize)
{
	struct data_verity_place place;
	struct dentry *lower = data_lower_alias(inode);
	size_t size;
	int got, err;

	if (!lower)
		return -ENOENT;
	got = __vfs_getxattr(lower, DI(inode)->lower, VERITY_PLACE, &place, sizeof(place));
	dput(lower);
	if (got != sizeof(place))
		return got < 0 ? got : -EINVAL;
	size = le32_to_cpu(place.size);
	if (!bufsize)
		return size;
	if (size > bufsize)
		return -ERANGE;
	err = data_read_kernel(inode, le64_to_cpu(place.pos), buf, size);
	return err ?: size;
}

static struct page *data_read_merkle_tree_page(struct inode *inode, pgoff_t index)
{
	return generic_read_merkle_tree_page(inode,
					     index + (data_verity_pos(inode) >> PAGE_SHIFT));
}

static int data_write_merkle_tree_block(struct file *file, const void *buf, u64 pos,
					unsigned int size)
{
	struct inode *inode = file_inode(file);

	return data_write_kernel(inode, data_verity_pos(inode) + pos, buf, size);
}

static const struct fsverity_operations data_verity_ops = {
	.begin_enable_verity		= data_begin_enable_verity,
	.end_enable_verity		= data_end_enable_verity,
	.get_verity_descriptor		= data_get_verity_descriptor,
	.read_merkle_tree_page		= data_read_merkle_tree_page,
	.write_merkle_tree_block	= data_write_merkle_tree_block,
};
#endif

/* -------- dentries -------- */

static int data_d_revalidate(struct inode *dir, const struct qstr *name, struct dentry *dentry,
			     unsigned int flags)
{
	struct dentry *lower = READ_ONCE(dentry->d_fsdata), *parent;
	int valid;

	/* Only a name that was found without the folder's key changes when the key comes. */
	if (!lower || !(READ_ONCE(lower->d_flags) & DCACHE_NOKEY_NAME))
		return 1;
	if (flags & LOOKUP_RCU)
		return -ECHILD;
	parent = dget_parent(lower);
	valid = fscrypt_d_revalidate(d_inode(parent), name, lower, flags);
	dput(parent);
	return valid;
}

/* The file goes before ext4's dentry, which may be the last that holds ext4's file. */
static void data_d_iput(struct dentry *dentry, struct inode *inode)
{
	struct dentry *lower = dentry->d_fsdata;

	WRITE_ONCE(dentry->d_fsdata, NULL);
	iput(inode);
	dput(lower);
}

static void data_d_release(struct dentry *dentry)
{
	dput(dentry->d_fsdata);
}

static const struct dentry_operations data_dentry_ops = {
	.d_revalidate	= data_d_revalidate,
	.d_iput		= data_d_iput,
	.d_release	= data_d_release,
};

#if IS_ENABLED(CONFIG_UNICODE)
static const struct dentry_operations data_ci_dentry_ops = {
	.d_hash		= generic_ci_d_hash,
	.d_compare	= generic_ci_d_compare,
	.d_revalidate	= data_d_revalidate,
	.d_iput		= data_d_iput,
	.d_release	= data_d_release,
};
#endif

/* -------- the file system -------- */

static struct inode *data_alloc_inode(struct super_block *sb)
{
	struct data_inode *di = alloc_inode_sb(sb, data_inodes, GFP_KERNEL);

	if (!di)
		return NULL;
	di->lower = NULL;
	di->host = 0;
	di->host_end = 0;
	di->known = false;
	di->tail_clean = false;
	di->unsynced = false;
	di->fresh = false;
	di->holes = false;
	di->verity_busy = false;
	di->allocated = 0;
	di->durable = 0;
	atomic_set(&di->opens, 0);
	di->writer = NULL;
	return &di->vfs;
}

static void data_free_inode(struct inode *inode)
{
	kmem_cache_free(data_inodes, DI(inode));
}

static int data_write_inode(struct inode *inode, struct writeback_control *wbc)
{
	int err;

	/*
	 * The inode is dirty while the host's file has bytes its disk may not have yet, or ext4 a
	 * shorter length: both go to their disks now, as ext4's own data and inodes would.
	 */
	if (!S_ISREG(inode->i_mode))
		return 0;
	err = data_commit(inode);
	if (!err)
		data_host_idle(inode);
	return err;
}

static void data_evict_inode(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	bool gone = S_ISREG(inode->i_mode) && di->lower && !di->lower->i_nlink;

	truncate_inode_pages_final(&inode->i_data);
	clear_inode(inode);
	if (di->host)
		hosted_host->file_close(di->host);
	di->host = 0;
	iput(di->lower);
	di->lower = NULL;
	if (di->writer)
		put_cred(di->writer);
	di->writer = NULL;
	/* Its host file is emptied for the next file, once ext4's disk has the file gone. */
	if (gone)
		data_queue(FS(inode->i_sb), inode->i_ino, NULL);
}

/* Empties the host file of a removed file, which the next file of the number uses. */
static void data_empty(struct data_fs *fs, unsigned long ino)
{
	struct hosted_about about;
	long open;

	down_read(&fs->cp_sem);
	if (data_keep_whole(fs, ino))
		goto out;
	open = data_open_host(fs, ino, &about, false);
	if (open <= 0)
		goto out;
	if (about.size)
		hosted_host->file_resize(open, 0);
	hosted_host->file_close(open);
out:
	up_read(&fs->cp_sem);
}

/* Cuts the host's file of `inode` at the page of its end. */
static void data_trim(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	loff_t end;
	long host;

	inode_lock(inode);
	mutex_lock(&di->host_lock);
	end = round_up(i_size_read(inode), PAGE_SIZE);
	host = data_host(inode, false);
	if (host > 0 && !IS_VERITY(inode) && di->host_end > end) {
		struct data_fs *fs = FS(inode->i_sb);

		down_read(&fs->cp_sem);
		if (!data_keep(inode, host, end, di->host_end) &&
		    !hosted_host->file_resize(host, end)) {
			di->host_end = end;
			di->tail_clean = true;
		}
		up_read(&fs->cp_sem);
	}
	mutex_unlock(&di->host_lock);
	inode_unlock(inode);
	data_host_idle(inode);
}

static void data_release_work(struct work_struct *work)
{
	struct data_fs *fs = container_of(work, struct data_fs, release_work);
	struct data_release *one, *next;
	LIST_HEAD(list);

	spin_lock(&fs->lock);
	list_splice_init(&fs->releases, &list);
	spin_unlock(&fs->lock);
	if (list_empty(&list))
		return;
	/* What ext4 let go of is on its disk before the host's file lets go of it. */
	down_read(&fs->lower_sb->s_umount);
	fs->lower_sb->s_op->sync_fs(fs->lower_sb, 1);
	up_read(&fs->lower_sb->s_umount);
	list_for_each_entry_safe(one, next, &list, node) {
		if (one->inode) {
			data_trim(one->inode);
			iput(one->inode);
		} else {
			data_empty(fs, one->ino);
			xa_erase(&fs->pending, one->ino);
			wake_up_all(&fs->released);
		}
		kfree(one);
	}
}

static int data_sync_fs(struct super_block *sb, int wait)
{
	struct data_fs *fs = FS(sb);
	int err;

	if (!wait)
		return 0;
	down_read(&fs->lower_sb->s_umount);
	err = sync_filesystem(fs->lower_sb);
	up_read(&fs->lower_sb->s_umount);
	flush_work(&fs->release_work);
	return err;
}

static void data_put_super(struct super_block *sb)
{
	flush_work(&FS(sb)->release_work);
}

/* The size of the host's disk, and what of it is free: that is the room the guest has. */
static int data_statfs(struct dentry *dentry, struct kstatfs *buf)
{
	struct data_fs *fs = FS(dentry->d_sb);
	struct path lower = { .mnt = fs->lower_mnt, .dentry = fs->lower_mnt->mnt_root };
	unsigned long total, free;
	u64 kept;
	long answer;
	int err;

	err = vfs_statfs(&lower, buf);
	if (err)
		return err;
	answer = hosted_host->folder_space(fs->folder, &total, &free);
	if (answer)
		return answer;
	/* ext4 keeps some of its room for those it says; so much is kept of the host's too. */
	kept = buf->f_bfree - buf->f_bavail;
	buf->f_blocks = total / buf->f_bsize;
	buf->f_bfree = free / buf->f_bsize;
	buf->f_bavail = buf->f_bfree > kept ? buf->f_bfree - kept : 0;
	return 0;
}

static int data_show_options(struct seq_file *m, struct dentry *root)
{
	struct data_fs *fs = FS(root->d_sb);

	seq_show_option(m, "contents", NULL);
	seq_printf(m, "=%s", fs->folder_name);
	seq_escape(m, fs->contents, ", \t\n\\");
	return 0;
}

/* ext4's own device, where quotas are asked for. */
/* How many times the host's files were read, for /proc/self/mountstats. */
static int data_show_stats(struct seq_file *m, struct dentry *root)
{
	seq_printf(m, "reads %ld", atomic_long_read(&FS(root->d_sb)->reads));
	return 0;
}

static int data_show_devname(struct seq_file *m, struct dentry *root)
{
	seq_escape(m, FS(root->d_sb)->devname, " \t\n\\");
	return 0;
}

static const struct super_operations data_super_ops = {
	.alloc_inode	= data_alloc_inode,
	.free_inode	= data_free_inode,
	.write_inode	= data_write_inode,
	.evict_inode	= data_evict_inode,
	.sync_fs	= data_sync_fs,
	.put_super	= data_put_super,
	.statfs		= data_statfs,
	.show_options	= data_show_options,
	.show_devname	= data_show_devname,
	.show_stats	= data_show_stats,
};

static void data_fs_free(struct data_fs *fs)
{
	if (!fs)
		return;
	if (fs->lower_mnt)
		kern_unmount(fs->lower_mnt);
	if (fs->creds)
		put_cred(fs->creds);
	/* A checkpoint that lasts past the mount: the next mount settles it. */
	data_cp_forget(fs);
	xa_destroy(&fs->pending);
	kfree(fs->devname);
	kfree(fs->folder_name);
	kfree(fs->contents);
	kfree(fs);
}

static int data_fill_super(struct super_block *sb, struct fs_context *fc)
{
	struct data_fs *fs = FS(sb);
	struct super_block *lower_sb = fs->lower_sb;
	struct dentry *root = fs->lower_mnt->mnt_root;
	struct inode *inode;
	int err;

	sb->s_stack_depth = lower_sb->s_stack_depth + 1;
	if (sb->s_stack_depth > FILESYSTEM_MAX_STACK_DEPTH)
		return invalf(fc, "hosted_data: too many file systems on one another");
	sb->s_magic = EXT4_SUPER_MAGIC;
	sb->s_maxbytes = lower_sb->s_maxbytes;
	sb->s_blocksize = lower_sb->s_blocksize;
	sb->s_blocksize_bits = lower_sb->s_blocksize_bits;
	sb->s_time_gran = lower_sb->s_time_gran;
	sb->s_time_min = lower_sb->s_time_min;
	sb->s_time_max = lower_sb->s_time_max;
	sb->s_flags |= lower_sb->s_flags & SB_POSIXACL;
	sb->s_op = &data_super_ops;
	/* The kernel's writeback calls write_inode() for the inodes and pages this one has. */
	err = super_setup_bdi(sb);
	if (err)
		return err;
	sb->s_xattr = data_xattr_handlers;
#ifdef CONFIG_FS_VERITY
	sb->s_vop = &data_verity_ops;
#endif
	set_default_d_op(sb, &data_dentry_ops);
#if IS_ENABLED(CONFIG_UNICODE)
	if (lower_sb->s_encoding) {
		sb->s_encoding = lower_sb->s_encoding;
		sb->s_encoding_flags = lower_sb->s_encoding_flags;
		set_default_d_op(sb, &data_ci_dentry_ops);
	}
#endif
	inode = data_inode_get(sb, root);
	if (IS_ERR(inode))
		return PTR_ERR(inode);
	sb->s_root = d_make_root(inode);
	if (!sb->s_root)
		return -ENOMEM;
	sb->s_root->d_fsdata = dget(root);
	/* The host's files are as the ext4 says before anything reads them. */
	err = data_cp_settle(fs);
	if (!err && data_on_bow(fs))
		err = data_cp_begin(fs);
	return err;
}

enum { OPT_CONTENTS, OPT_CHECKPOINT };

static const struct fs_parameter_spec data_parameters[] = {
	fsparam_string("contents", OPT_CONTENTS),
	/* For a remount: mark or commit Android's checkpoint. */
	fsparam_string("checkpoint", OPT_CHECKPOINT),
	{}
};

static int data_parse_param(struct fs_context *fc, struct fs_parameter *param)
{
	struct data_fs *fs = fc->s_fs_info;
	struct fs_parse_result result;
	int option = fs_parse(fc, data_parameters, param, &result);
	char *slash;

	if (option < 0)
		return option;
	if (option == OPT_CHECKPOINT) {
		if (!strcmp(param->string, "mark"))
			fs->cp_ask = DATA_CP_MARK;
		else if (!strcmp(param->string, "commit"))
			fs->cp_ask = DATA_CP_COMMIT;
		else
			return invalf(fc, "hosted_data: checkpoint is mark or commit");
		return 0;
	}
	/* <the host's folder>/<the path in it> */
	slash = strchr(param->string, '/');
	if (!slash || slash == param->string)
		return invalf(fc, "hosted_data: contents is <folder>/<path>");
	kfree(fs->folder_name);
	kfree(fs->contents);
	fs->folder_name = kstrndup(param->string, slash - param->string, GFP_KERNEL);
	fs->contents = kstrdup(slash, GFP_KERNEL);
	if (!fs->folder_name || !fs->contents)
		return -ENOMEM;
	if (strlen(fs->contents) > CONTENTS_MAX)
		return invalf(fc, "hosted_data: contents is longer than %d", CONTENTS_MAX);
	/* No '/' at the end: each number's folder follows one. */
	while (strlen(fs->contents) > 1 && fs->contents[strlen(fs->contents) - 1] == '/')
		fs->contents[strlen(fs->contents) - 1] = '\0';
	return 0;
}

static int data_is_same(struct super_block *sb, struct fs_context *fc)
{
	struct data_fs *have = FS(sb), *want = fc->s_fs_info;

	return have->lower_mnt->mnt_root == want->lower_mnt->mnt_root;
}

static int data_get_tree(struct fs_context *fc)
{
	struct data_fs *fs = fc->s_fs_info;
	struct super_block *sb;
	struct path path;
	long answer;
	int err;

	if (!fc->source)
		return invalf(fc, "hosted_data: the folder of an ext4 is missing");
	if (!fs->contents)
		return invalf(fc, "hosted_data: contents=<folder>/<path> is missing");
	if (fs->cp_ask)
		return invalf(fc, "hosted_data: checkpoint= is for a remount");
	answer = hosted_host->folder_find(fs->folder_name, strlen(fs->folder_name));
	if (answer < 0)
		return answer;
	fs->folder = answer;
	err = kern_path(fc->source, LOOKUP_FOLLOW | LOOKUP_DIRECTORY, &path);
	if (err)
		return err;
	err = -EINVAL;
	if (strcmp(path.mnt->mnt_sb->s_type->name, "ext4")) {
		errorf(fc, "hosted_data: %s is not on an ext4", fc->source);
		goto put;
	}
	/* The contents are encrypted here, which a key that the disk keeps would not allow. */
	if (path.mnt->mnt_sb->s_flags & SB_INLINECRYPT) {
		errorf(fc, "hosted_data: the ext4 is mounted with inlinecrypt");
		goto put;
	}
	fs->devname = kstrdup(real_mount(path.mnt)->mnt_devname ?: "none", GFP_KERNEL);
	fs->lower_mnt = clone_private_mount(&path);
	if (IS_ERR(fs->lower_mnt)) {
		err = PTR_ERR(fs->lower_mnt);
		fs->lower_mnt = NULL;
		goto put;
	}
	fs->lower_sb = fs->lower_mnt->mnt_sb;
	fs->creds = prepare_creds();
	err = -ENOMEM;
	if (!fs->devname || !fs->creds)
		goto put;
	path_put(&path);

	sb = sget_fc(fc, data_is_same, set_anon_super_fc);
	if (IS_ERR(sb))
		return PTR_ERR(sb);
	if (!sb->s_root) {
		err = data_fill_super(sb, fc);
		if (err) {
			deactivate_locked_super(sb);
			return err;
		}
		sb->s_flags |= SB_ACTIVE;
	}
	fc->root = dget(sb->s_root);
	return 0;
put:
	path_put(&path);
	return err;
}

static void data_free_context(struct fs_context *fc)
{
	data_fs_free(fc->s_fs_info);
}

/* A remount: what it asks of the checkpoint. */
static int data_reconfigure(struct fs_context *fc)
{
	struct data_fs *fs = FS(fc->root->d_sb);

	switch (((struct data_fs *)fc->s_fs_info)->cp_ask) {
	case DATA_CP_MARK:
		return data_cp_mark(fs);
	case DATA_CP_COMMIT:
		return data_cp_commit(fs);
	}
	return 0;
}

static const struct fs_context_operations data_context_operations = {
	.parse_param	= data_parse_param,
	.get_tree	= data_get_tree,
	.reconfigure	= data_reconfigure,
	.free		= data_free_context,
};

static int data_init_context(struct fs_context *fc)
{
	struct data_fs *fs = kzalloc(sizeof(*fs), GFP_KERNEL);

	if (!fs)
		return -ENOMEM;
	spin_lock_init(&fs->lock);
	INIT_LIST_HEAD(&fs->releases);
	INIT_WORK(&fs->release_work, data_release_work);
	xa_init(&fs->pending);
	init_waitqueue_head(&fs->released);
	init_rwsem(&fs->cp_sem);
	mutex_init(&fs->cp_lock);
	xa_init(&fs->cp_files);
	fc->s_fs_info = fs;
	fc->ops = &data_context_operations;
	return 0;
}

static void data_kill_sb(struct super_block *sb)
{
	struct data_fs *fs = FS(sb);

	kill_anon_super(sb);
	data_fs_free(fs);
}

static struct file_system_type data_type = {
	.name			= "hosted_data",
	.init_fs_context	= data_init_context,
	.parameters		= data_parameters,
	.kill_sb		= data_kill_sb,
};

static void data_inode_once(void *object)
{
	struct data_inode *di = object;

	inode_init_once(&di->vfs);
	mutex_init(&di->host_lock);
}

static int __init data_init(void)
{
	data_inodes = kmem_cache_create("data_inode", sizeof(struct data_inode), 0,
					SLAB_RECLAIM_ACCOUNT | SLAB_ACCOUNT, data_inode_once);
	if (!data_inodes)
		return -ENOMEM;
	return register_filesystem(&data_type);
}
fs_initcall(data_init);
