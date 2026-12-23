# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
#
# The kernel is built as code of the host's own processor, x86-64 or ARM64, that the host process
# loads and calls (HOSTED_ARM64 in Kconfig says which).
#
# It never runs in an interrupt handler of the processor itself, so nothing below a stack
# pointer is safe from an interrupt the host process delivers: no red zone.
#
# The host process puts the kernel wherever its address space has room, which differs from
# host to host and from run to run, so the kernel is position independent and the host
# process applies its relocations. Every symbol is hidden, so that the compiler reaches the
# kernel's own data relative to the instruction and not through a table.
#
# Only the general registers: a kernel thread then has no vector or floating point state for
# a switch to save.

KBUILD_DEFCONFIG := hosted_defconfig

KBUILD_CFLAGS += -mgeneral-regs-only
KBUILD_CFLAGS += -fPIE -include $(srctree)/include/linux/hidden.h
LDFLAGS_vmlinux := -pie --no-dynamic-linker -z norelro

# UTS_MACHINE is the processor's name that uname tells programs, as Linux has it for that
# processor. Without it they would be told the name of this folder.
ifdef CONFIG_HOSTED_ARM64
UTS_MACHINE := aarch64
# Code every ARM64 processor runs, the first of them included: atomic operations are the
# exclusive loads and stores, inline and not calls into a library.
#
# x18 is the host's: Windows keeps the thread's own block in it, and macOS reserves it. The
# kernel's code runs on the host's threads, so it never uses it. x15 carries the address an
# interrupt of the kernel's code returns to (kernel/interrupt_arm64.S), so no code keeps a value
# there either.
KBUILD_CFLAGS += -march=armv8-a -mno-outline-atomics -ffixed-x18 -ffixed-x15
KBUILD_LDFLAGS += -m aarch64elf
else
UTS_MACHINE := x86_64
KBUILD_CFLAGS += -m64 -mno-red-zone
KBUILD_AFLAGS += -m64
KBUILD_LDFLAGS += -m elf_x86_64
endif

# The host shows the kernel's code and read-only data from the image file in pieces of 64 KiB,
# so each part lies in the file where it lies in the image, counted in such pieces
# (kernel/vmlinux.lds.S).
LDFLAGS_vmlinux += -z max-page-size=0x10000

# Show every symbol that is missing, not the first twenty: one run then names all of them.
LDFLAGS_vmlinux += --error-limit=0

# The kernel answers one question about its addresses without asking the socket's own functions.
# Who calls the one that answers gets ours instead, __wrap_dev_ifconf() in net/network.c.
LDFLAGS_vmlinux += --wrap=dev_ifconf

# The kernel's rtnetlink answers who asks for its links, or for its IPv4 or IPv6 addresses alone,
# in functions of its own. The call that begins such an answer, and the one that goes through what
# a program sent it, come to net/network.c first, which adds the host's networks to the answer.
LDFLAGS_vmlinux += --wrap=__netlink_dump_start --wrap=netlink_rcv_skb

# Reading and writing another process's memory reaches a page that is that process's own where it
# is, in mm/uaccess.c, rather than bringing it into the kernel's memory for good.
LDFLAGS_vmlinux += --wrap=access_remote_vm --wrap=access_process_vm

# A page that the kernel pinned goes back to the process that maps it when the pin ends, in
# mm/own.c, and vmsplice puts copies of a program's pages into a pipe, not the pages.
LDFLAGS_vmlinux += --wrap=unpin_user_page --wrap=unpin_user_pages \
		   --wrap=unpin_user_pages_dirty_lock --wrap=unpin_user_page_range_dirty_lock \
		   --wrap=unpin_user_folio --wrap=unpin_folio --wrap=unpin_folios \
		   --wrap=sys_vmsplice

# What a task that waits in the kernel is doing is asked of the host where its registers are not all
# the kernel's, in kernel/ptrace.c.
LDFLAGS_vmlinux += --wrap=task_current_syscall

# A page that a plain get_user_pages() brought goes home when the task that took it returns to its
# program, in mm/own.c.
LDFLAGS_vmlinux += --wrap=iov_iter_get_pages2 --wrap=iov_iter_get_pages_alloc2

# The memory programs are told of is the host's, which counts the memory of every guest process:
# who asks how much there is and how much is free gets the host's figures, in mm/pressure.c.
LDFLAGS_vmlinux += --wrap=si_meminfo --wrap=si_mem_available

# Free blocks that page reporting takes off the allocator's lists, and puts back, are counted in
# mm/report.c, so that an allocation which finds no memory waits for them.
ifdef CONFIG_PAGE_REPORTING
LDFLAGS_vmlinux += --wrap=__isolate_free_page --wrap=__putback_isolated_page
endif
