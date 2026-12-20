// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The system calls of a guest process by number: x86-64's table, read from the kernel's own
 * list (Makefile.syscalls). A call's function is given the six argument registers whatever
 * it takes of them.
 */

typedef long (*hosted_syscall_t)(unsigned long, unsigned long, unsigned long,
				 unsigned long, unsigned long, unsigned long);

#define __SYSCALL_NORETURN __SYSCALL
/* A memfd answers the ashmem driver's ioctls too (memfd_ashmem.c). */
#ifdef CONFIG_HOSTED_MEMFD_ASHMEM
#define sys_ioctl hosted_sys_ioctl
#endif
/* A guest process runs the 64-bit programs alone: a call's 32-bit form is not this kernel's. */
#define __SYSCALL_WITH_COMPAT(nr, native, compat) __SYSCALL(nr, native)

#define __SYSCALL(nr, sym) \
	extern long sym(unsigned long, unsigned long, unsigned long, \
			unsigned long, unsigned long, unsigned long);
#include <asm/syscall_table_64.h>
#undef __SYSCALL

#define __SYSCALL(nr, sym) [nr] = sym,
const hosted_syscall_t hosted_syscalls[] = {
#include <asm/syscall_table_64.h>
};
#undef __SYSCALL

const unsigned long hosted_syscall_count = sizeof(hosted_syscalls) / sizeof(hosted_syscalls[0]);
