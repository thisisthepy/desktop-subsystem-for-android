/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * The kernel as the host process loads it: one image that begins at address 0 and is moved
 * to wherever the host process has room, with its relocations kept for the host process to
 * apply.
 *
 * It has three parts. Its code and its read-only data are never written but by the host's
 * relocations, so the host shows them from the image file, as pages of its own cache of the
 * file that it may drop and read again; only a page that is written becomes the process's own.
 * The rest, from the code and data that the kernel frees once it has started (init) to the end,
 * is copied into the kernel's memory. Each part begins at a multiple of 64 KiB, in the image and
 * in the file (-z max-page-size), because the host shows a file in pieces of that size.
 *
 * A host that never lets memory be written and run at once (HOSTED_GRANULE_16K) runs the code
 * freed after the start from a part of its own between the read-only data and the rest, which
 * the kernel has the host make writable before it frees it (free_initmem).
 */

#include <asm-generic/vmlinux.lds.h>
#include <asm/cache.h>
#include <asm/page.h>
#include <asm/thread_info.h>

#ifdef CONFIG_HOSTED_ARM64
OUTPUT_FORMAT("elf64-littleaarch64")
OUTPUT_ARCH(aarch64)
#else
OUTPUT_FORMAT("elf64-x86-64")
OUTPUT_ARCH(i386:x86-64)
#endif
ENTRY(hosted_start)

/* Where a part of the image may begin: the host shows its file in pieces of this size. */
#define HOSTED_PIECE	0x10000

PHDRS {
	text PT_LOAD FLAGS(5);		/* read and run */
	rodata PT_LOAD FLAGS(4);	/* read */
#ifdef CONFIG_HOSTED_GRANULE_16K
	inittext PT_LOAD FLAGS(5);	/* read and run until it is freed */
	data PT_LOAD FLAGS(6);		/* read and write */
#else
	data PT_LOAD FLAGS(7);		/* read, write, and run what is freed after the start */
#endif
	dynamic PT_DYNAMIC FLAGS(6);
	note PT_NOTE FLAGS(4);		/* what the host has to know before it places the image */
}

jiffies = jiffies_64;

SECTIONS
{
	. = 0;
	_text = .;

	.text : {
		_stext = .;
		HEAD_TEXT
		TEXT_TEXT
		SCHED_TEXT
		LOCK_TEXT
		KPROBES_TEXT
		IRQENTRY_TEXT
		SOFTIRQENTRY_TEXT
		_etext = .;
	} :text

	/* The sections the generic macros make follow the part of the one before. */
	. = ALIGN(HOSTED_PIECE);
	.hosted.rodata : {
		__hosted_rodata = .;
	} :rodata
	RO_DATA(PAGE_SIZE)
	EXCEPTION_TABLE(16)
	.hosted.note : {
		KEEP(*(.hosted.note))
	} :rodata :note

	. = ALIGN(HOSTED_PIECE);
#ifdef CONFIG_HOSTED_GRANULE_16K
	.hosted.init : {
		__init_begin = .;
	} :inittext
	INIT_TEXT_SECTION(PAGE_SIZE)
	. = ALIGN(HOSTED_PIECE);
	.hosted.initdata : {
		__hosted_init_text_end = .;
	} :data
#else
	.hosted.init : {
		__init_begin = .;
	} :data
	INIT_TEXT_SECTION(PAGE_SIZE)
#endif
	INIT_DATA_SECTION(16)
	PERCPU_SECTION(L1_CACHE_BYTES)
	. = ALIGN(PAGE_SIZE);
	__init_end = .;

	_sdata = .;
	RW_DATA(L1_CACHE_BYTES, PAGE_SIZE, THREAD_SIZE)

	/* What the host process applies after it has chosen where the kernel goes. */
	.dynamic : { *(.dynamic) } :data :dynamic
	.rela.dyn : {
		__rela_begin = .;
		*(.rela .rela.*)
		__rela_end = .;
	} :data
	_edata = .;

	BSS_SECTION(0, 0, 0)
	_end = .;

	STABS_DEBUG
	DWARF_DEBUG
	ELF_DETAILS

#ifdef CONFIG_HOSTED_GRANULE_16K
	/*
	 * The host makes the code freed after the start the kernel's memory again in whole pages of
	 * its own; a part that began or ended inside one could not be, and its memory would be kept.
	 */
	ASSERT(__init_begin % HOSTED_PIECE == 0, "the code freed after the start begins inside a piece")
	ASSERT(__hosted_init_text_end % HOSTED_PIECE == 0, "the code freed after the start ends inside a piece")
#endif

	DISCARDS
	/DISCARD/ : {
		*(.dynsym .dynstr .hash .gnu.hash .interp .eh_frame)
	}
}
