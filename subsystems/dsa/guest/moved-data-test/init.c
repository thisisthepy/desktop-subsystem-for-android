/*
 * The first program of a guest whose /data came from an earlier version of DSA: it mounts the
 * example data as Android's boot does, and checks every name, attribute and byte in it.
 *
 * It ends with status 7, which the kernel reports as the end of its first program, when all of
 * it is as it should be, and says what is not otherwise.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/sysmacros.h>
#include <sys/xattr.h>
#include <unistd.h>

#define BLOCK 4096
/* The ID of the example's file system, which its maker says. */
#define FILE_SYSTEM 0x4ccfe82443325efaUL

#define CHECK(right, ...)						\
	do {								\
		if (!(right)) {						\
			printf("moved: " __VA_ARGS__);			\
			printf(" (%s)\n", strerror(errno));		\
			exit(1);					\
		}							\
		errno = 0;						\
	} while (0)

/* What block `block` of the example held. */
static unsigned char pattern(int block, int at)
{
	return (block * 7 & 255) ^ (at & 255);
}

static void check_stat(const char *path, mode_t mode, uid_t owner, nlink_t links, off_t size)
{
	struct stat now;

	CHECK(!stat(path, &now), "%s is not there", path);
	CHECK(now.st_mode == mode, "the mode of %s is %o", path, now.st_mode);
	CHECK(now.st_uid == owner && now.st_gid == owner, "%s is %u:%u's", path, now.st_uid,
	      now.st_gid);
	CHECK(now.st_nlink == links, "%s has %lu links", path, (unsigned long)now.st_nlink);
	CHECK(now.st_size == size, "%s has %ld bytes", path, (long)now.st_size);
	CHECK(now.st_mtime == 1700000000, "%s changed at %ld", path, (long)now.st_mtime);
}

/* `blocks` says which block of the example each block of the file is, 0 for one of zeros. */
static void check_bytes(const char *path, const int *blocks, off_t size)
{
	static unsigned char held[8 * BLOCK];
	int fd = open(path, O_RDONLY | O_CLOEXEC);
	ssize_t got, all = 0;

	CHECK(fd >= 0, "%s does not open", path);
	while ((got = read(fd, held + all, sizeof(held) - all)) > 0)
		all += got;
	CHECK(!got && all == size, "%s gave %ld bytes", path, (long)all);
	close(fd);
	for (off_t at = 0; at < size; at++) {
		int block = blocks[at / BLOCK];

		CHECK(held[at] == (block ? pattern(block, at % BLOCK) : 0),
		      "byte %ld of %s is %u", (long)at, path, held[at]);
	}
}

int main(void)
{
	char number[32] = "", value[32];
	unsigned int high, low;
	struct statvfs about;
	struct statx verified;
	char label[64];
	int fd;

	setvbuf(stdout, NULL, _IONBF, 0);
	mkdir("/sys", 0755);
	CHECK(!mount("sysfs", "/sys", "sysfs", 0, NULL), "sysfs does not mount");
	fd = open("/sys/class/block/data3/dev", O_RDONLY | O_CLOEXEC);
	CHECK(fd >= 0, "the disk has no userdata partition");
	CHECK(read(fd, number, sizeof(number) - 1) > 0 && sscanf(number, "%u:%u", &high, &low) == 2,
	      "the partition's number is %s", number);
	close(fd);
	CHECK(!mknod("/userdata", S_IFBLK | 0600, makedev(high, low)), "no node for the partition");

	mkdir("/lower", 0755);
	mkdir("/data", 0755);
	CHECK(!mount("/userdata", "/lower", "ext4", 0, NULL), "the ext4 does not mount");
	CHECK(!mount("/lower", "/data", "hosted_data", 0, "contents=user/contents"),
	      "/data does not mount");
	CHECK(!statvfs("/data", &about), "/data says nothing of itself");
	CHECK(about.f_fsid == FILE_SYSTEM, "/data is the file system %lx", about.f_fsid);

	check_stat("/data", S_IFDIR | 0755, 1000, 3, BLOCK);
	check_stat("/data/app", S_IFDIR | 0700, 10123, 2, BLOCK);
	check_stat("/data/base.apk", S_IFREG | 0644, 1000, 1, 5000);
	check_stat("/data/signed.apk", S_IFREG | 0644, 1000, 1, 100);
	check_stat("/data/app/notes.txt", S_IFREG | 0600, 10123, 1, 10000);
	check_stat("/data/app/gaps", S_IFREG | 0664, 10123, 1, 6 * BLOCK);
	check_stat("/data/app/kept", S_IFREG | 0600, 10123, 1, 2 * BLOCK);
	CHECK(getxattr("/data/app/notes.txt", "user.from", value, sizeof(value)) == 12 &&
	      !memcmp(value, "a VM's disk.", 12), "notes.txt lost its attribute");

	/*
	 * Both APKs have fs-verity: the kernel finds the descriptor as it opens one and checks
	 * every byte it reads against it. base.apk has a tree, signed.apk only a descriptor.
	 */
	for (int i = 0; i < 2; i++) {
		const char *path = i ? "/data/signed.apk" : "/data/base.apk";

		CHECK(!statx(AT_FDCWD, path, 0, STATX_BASIC_STATS, &verified) &&
		      verified.stx_attributes & STATX_ATTR_VERITY, "%s lost its fs-verity", path);
		CHECK(open(path, O_WRONLY | O_CLOEXEC) < 0 && errno == EPERM,
		      "%s opens to be written", path);
	}
	check_bytes("/data/base.apk", (int[]){ 45, 46 }, 5000);
	check_bytes("/data/signed.apk", (int[]){ 50 }, 100);
	CHECK(getxattr("/data/signed.apk", "user.from", label, sizeof(label)) == 48 &&
	      !memcmp(label, "this leaves an inode's attributes no more room..", 48),
	      "signed.apk lost its attribute");
	check_bytes("/data/app/notes.txt", (int[]){ 20, 21, 22 }, 10000);
	check_bytes("/data/app/gaps", (int[]){ 30, 0, 0, 0, 0, 700 }, 6 * BLOCK);
	/* It has room that was never written, and so no file of the host. */
	check_bytes("/data/app/kept", (int[]){ 0, 0 }, 2 * BLOCK);

	/* And Android goes on writing there. */
	fd = open("/data/app/notes.txt", O_WRONLY | O_APPEND | O_CLOEXEC);
	CHECK(fd >= 0 && write(fd, "more", 4) == 4 && !fsync(fd) && !close(fd),
	      "notes.txt cannot be written");
	check_stat("/data/app", S_IFDIR | 0700, 10123, 2, BLOCK);
	CHECK(!stat("/data/app/notes.txt", &(struct stat){ 0 }), "notes.txt went");
	CHECK(!umount("/data") && !umount("/lower"), "/data does not unmount");
	printf("moved: /data is as it was in the VM\n");
	return 7;
}
