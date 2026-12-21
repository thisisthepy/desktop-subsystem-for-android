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
#include <linux/binfmts.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/sched.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/task_work.h>
#include <linux/uaccess.h>
#include <trace/events/sched.h>

#define FOLDER		"/apex/com.android.permission/priv-app"
#define NAME		"PermissionController.apk"
/* Where this image's PermissionController.apk has its resources table. */
#define TABLE_AT	11023628UL
/* Pages said one by one in each walk; the rest are only counted. */
#define SAID_MOST	32

enum stage { WAITING, FIRST, FIRST_DONE, SECOND, DONE };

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
	}
}

static int __init mapped_apk_start(void)
{
	return register_trace_sched_process_exec(started, NULL);
}
late_initcall(mapped_apk_start);
