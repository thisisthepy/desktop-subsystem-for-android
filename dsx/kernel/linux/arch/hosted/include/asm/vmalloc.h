/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_VMALLOC_H
#define _ASM_HOSTED_VMALLOC_H

#ifdef CONFIG_HOSTED_GRANULE_16K
/*
 * The host maps the kernel's memory in pages of 16 KiB, four of the kernel's (Apple silicon).
 * The kernel's own mappings (vmalloc, vmap, the records of its pages) are made of whole blocks
 * of that size, each physically contiguous and aligned to it, so the host can show each one.
 * The guest's processes keep pages of 4 KiB: only these mappings change.
 */
#define HOSTED_GRANULE_SHIFT	14
#define HOSTED_GRANULE		(1UL << HOSTED_GRANULE_SHIFT)
#define HOSTED_GRANULE_MASK	(~(HOSTED_GRANULE - 1))
#define HOSTED_GRANULE_ALIGN(x)	ALIGN(x, HOSTED_GRANULE)

#define ARCH_VMAP_MIN_SHIFT	HOSTED_GRANULE_SHIFT

/* A mapping of the kernel's is never made of smaller units, whatever its size. */
#define arch_vmap_pte_supported_shift arch_vmap_pte_supported_shift
static inline int arch_vmap_pte_supported_shift(unsigned long size)
{
	return HOSTED_GRANULE_SHIFT;
}
#else
#define HOSTED_GRANULE_MASK	PAGE_MASK
#define HOSTED_GRANULE_ALIGN(x)	PAGE_ALIGN(x)
#endif

#endif