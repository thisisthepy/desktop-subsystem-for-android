// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A page of a guest process that is not there for what was done with it.
 */

#include <linux/mm.h>
#include <linux/sched/signal.h>
#include <linux/uaccess.h>

#include <asm/host.h>
#include <asm/tlbflush.h>

int hosted_user_fault(unsigned long address, unsigned int access, bool own)
{
	struct mm_struct *mm = current->mm;
	unsigned int flags = FAULT_FLAG_ALLOW_RETRY | FAULT_FLAG_KILLABLE;
	vm_flags_t needs = VM_READ | VM_WRITE | VM_EXEC;
	struct vm_area_struct *vma;
	bool unused, attached;
	vm_fault_t fault;
	int error = -EFAULT;

	if (!mm || faulthandler_disabled())
		return -EFAULT;
	/* A tag in the address (ARM64's top byte) is no part of where the memory is. */
	address = untagged_addr(address);
	if (own)
		flags |= FAULT_FLAG_USER | FAULT_FLAG_INTERRUPTIBLE;
	if (access & HOSTED_ACCESS_WRITE) {
		flags |= FAULT_FLAG_WRITE;
		needs = VM_WRITE;
	} else if (access & HOSTED_ACCESS_EXECUTE) {
		flags |= FAULT_FLAG_INSTRUCTION;
		needs = VM_EXEC;
	}
	for (;;) {
		mmap_read_lock(mm);
		vma = find_vma(mm, address);
		if (!vma)
			break;
		if (vma->vm_start > address) {
			if (!(vma->vm_flags & VM_GROWSDOWN))
				break;
			/* On failure this has already let go of the lock. */
			vma = expand_stack(mm, address);
			if (!vma)
				return -EFAULT;
		}
		error = -EACCES;
		if (!(vma->vm_flags & needs))
			break;
		unused = hosted_page_unused(mm, address);
		attached = hosted_page_attached(mm, address, access);
		current->thread.leaves_large = own && vma_is_anonymous(vma) &&
					      hosted_host->page_owners;
		fault = handle_mm_fault(vma, address, flags, NULL);
		current->thread.leaves_large = false;
		if (fault & VM_FAULT_COMPLETED)
			return 0;
		if (fault & VM_FAULT_RETRY) {
			/* The lock is gone; the page is asked for once more. */
			if (fatal_signal_pending(current))
				return -EFAULT;
			if (own && signal_pending(current))
				return 0;
			flags |= FAULT_FLAG_TRIED;
			error = -EFAULT;
			continue;
		}
		if (fault & VM_FAULT_ERROR) {
			if (fault & VM_FAULT_OOM)
				error = -ENOMEM;
			else if (fault & VM_FAULT_SIGSEGV)
				error = -EFAULT;
			else
				error = -EIO;
			break;
		}
		/*
		 * The kernel does nothing more for a page its tables already held, so what is
		 * attached is brought in step here whatever it did.
		 */
		if (unused)
			hosted_space_around(vma, address);
		else
			hosted_space_sync(mm, address, address + PAGE_SIZE);
		hosted_space_check_back(vma, address);
		mmap_read_unlock(mm);
		/*
		 * A page that was attached already is touched in vain when another thread had
		 * it attached just now, and also when the host cannot read it: it is a file's,
		 * and the disk is gone. Then it would be touched in vain for ever.
		 */
		return attached && !hosted_page_readable(address) ? -EIO : 0;
	}
	mmap_read_unlock(mm);
	return error;
}
