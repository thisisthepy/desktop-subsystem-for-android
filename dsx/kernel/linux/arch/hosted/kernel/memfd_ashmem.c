// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The ioctls of Android's old shared memory driver (ashmem), answered on a memfd.
 *
 * Android before 17 takes a memfd for shared memory only when the memfd also answers these
 * calls: its libcutils sizes a test memfd and asks it its size, and when that is refused it uses
 * /dev/ashmem for the rest of the process's life. This kernel has no ashmem driver, so without
 * them such a process cannot share memory at all (system_server stops as it starts). The common
 * kernel answers them in shmem's own ioctl; here the system call answers them before the file's
 * own ioctl is asked, for a memfd alone. Every other file, and every other call, is the
 * kernel's own ioctl, unchanged.
 *
 * A memfd keeps the size and the seals it was given, so the calls that would change a region
 * already shared (its name, its size) are refused as for a region that is mapped, pinning is
 * gone since Android 10 and always says "pinned", and taking away write access is a seal against
 * new writable mappings.
 */

#include <linux/capability.h>
#include <linux/dcache.h>
#include <linux/fcntl.h>
#include <linux/file.h>
#include <linux/hugetlb.h>
#include <linux/ioctl.h>
#include <linux/memfd.h>
#include <linux/mman.h>
#include <linux/security.h>
#include <linux/shmem_fs.h>
#include <linux/string.h>
#include <linux/syscalls.h>
#include <linux/uaccess.h>

/* The driver's numbers, as Android's own headers have them. */
#define ASHMEM_NAME_LEN		256
#define ASHMEM_TYPE		0x77
#define ASHMEM_SET_NAME		_IOW(ASHMEM_TYPE, 1, char[ASHMEM_NAME_LEN])
#define ASHMEM_GET_NAME		_IOR(ASHMEM_TYPE, 2, char[ASHMEM_NAME_LEN])
#define ASHMEM_SET_SIZE		_IOW(ASHMEM_TYPE, 3, size_t)
#define ASHMEM_GET_SIZE		_IO(ASHMEM_TYPE, 4)
#define ASHMEM_SET_PROT_MASK	_IOW(ASHMEM_TYPE, 5, unsigned long)
#define ASHMEM_GET_PROT_MASK	_IO(ASHMEM_TYPE, 6)
#define ASHMEM_PIN		_IOW(ASHMEM_TYPE, 7, u64)
#define ASHMEM_UNPIN		_IOW(ASHMEM_TYPE, 8, u64)
#define ASHMEM_GET_PIN_STATUS	_IO(ASHMEM_TYPE, 9)
#define ASHMEM_PURGE_ALL_CACHES	_IO(ASHMEM_TYPE, 10)
#define ASHMEM_GET_FILE_ID	_IOR(ASHMEM_TYPE, 11, unsigned long)

#define ASHMEM_NOT_PURGED	0
#define ASHMEM_IS_PINNED	1

/* memfd_create() names every memfd's file this, before the name its caller gave. */
#define MEMFD_PREFIX		"memfd:"

static bool memfd_named(struct file *file, char name[ASHMEM_NAME_LEN])
{
	struct name_snapshot snapshot;
	bool memfd;

	if (!shmem_file(file) && !is_file_hugepages(file))
		return false;
	take_dentry_name_snapshot(&snapshot, file->f_path.dentry);
	memfd = str_has_prefix(snapshot.name.name, MEMFD_PREFIX);
	if (memfd && name)
		/* A longer name is cut, and the driver's always ends with a zero. */
		strscpy(name, snapshot.name.name + strlen(MEMFD_PREFIX), ASHMEM_NAME_LEN);
	release_dentry_name_snapshot(&snapshot);
	return memfd;
}

/* Read and run are always allowed: a memfd has no way to forbid them. */
static long prot_mask(struct file *file)
{
	long seals = memfd_fcntl(file, F_GET_SEALS, 0);

	if (seals < 0)
		return seals;
	if (seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE))
		return PROT_READ | PROT_EXEC;
	return PROT_READ | PROT_WRITE | PROT_EXEC;
}

static long memfd_ashmem(struct file *file, unsigned int cmd, unsigned long arg)
{
	char name[ASHMEM_NAME_LEN];
	unsigned long number;
	long now;

	switch (cmd) {
	case ASHMEM_SET_NAME:
	case ASHMEM_SET_SIZE:
		return -EINVAL;
	case ASHMEM_GET_NAME:
		memfd_named(file, name);
		return copy_to_user((void __user *)arg, name, strlen(name) + 1) ? -EFAULT : 0;
	case ASHMEM_GET_SIZE:
		return i_size_read(file_inode(file));
	case ASHMEM_GET_PROT_MASK:
		return prot_mask(file);
	case ASHMEM_SET_PROT_MASK:
		now = prot_mask(file);
		if (now < 0)
			return now;
		arg |= PROT_READ | PROT_EXEC;
		/* Access can only be taken away. */
		if ((now & arg) != arg)
			return -EINVAL;
		/* Mappings that can write already keep doing so; no new one can. */
		if (!(arg & PROT_WRITE))
			return memfd_fcntl(file, F_ADD_SEALS, F_SEAL_FUTURE_WRITE);
		return 0;
	case ASHMEM_PIN:
		return ASHMEM_NOT_PURGED;
	case ASHMEM_UNPIN:
		return 0;
	case ASHMEM_GET_PIN_STATUS:
		return ASHMEM_IS_PINNED;
	case ASHMEM_PURGE_ALL_CACHES:
		return capable(CAP_SYS_ADMIN) ? 0 : -EPERM;
	case ASHMEM_GET_FILE_ID:
		number = file_inode(file)->i_ino;
		return copy_to_user((void __user *)arg, &number, sizeof(number)) ? -EFAULT : 0;
	}
	return -ENOTTY;
}

long hosted_sys_ioctl(unsigned long fd, unsigned long cmd, unsigned long arg, unsigned long unused3,
		      unsigned long unused4, unsigned long unused5);

/*
 * ioctl, the table's entry in place of sys_ioctl. The security module judges the call first, as
 * it judges any ioctl.
 */
long hosted_sys_ioctl(unsigned long fd, unsigned long cmd, unsigned long arg, unsigned long unused3,
		      unsigned long unused4, unsigned long unused5)
{
	long error;

	if (_IOC_TYPE(cmd) == ASHMEM_TYPE) {
		CLASS(fd, f)((unsigned int)fd);

		if (fd_empty(f))
			return -EBADF;
		if (memfd_named(fd_file(f), NULL)) {
			error = security_file_ioctl(fd_file(f), (unsigned int)cmd, arg);
			if (error)
				return error;
			return memfd_ashmem(fd_file(f), (unsigned int)cmd, arg);
		}
	}
	return sys_ioctl((unsigned int)fd, (unsigned int)cmd, arg);
}
