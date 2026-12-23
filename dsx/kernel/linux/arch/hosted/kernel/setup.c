// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Where the host process enters the kernel, and what the kernel learns from it first.
 */

#include <linux/security.h>
#include <linux/console.h>
#include <linux/cpumask.h>
#include <linux/init.h>
#include <linux/initrd.h>
#include <linux/jump_label.h>
#include <linux/linkage.h>
#include <linux/memblock.h>
#include <linux/panic.h>
#include <linux/pfn.h>
#include <linux/pm.h>
#include <linux/reboot.h>
#include <linux/sizes.h>
#include <linux/mm.h>
#include <linux/mmzone.h>
#include <linux/notifier.h>
#include <linux/panic_notifier.h>
#include <linux/sched.h>
#include <linux/smp.h>
#include <linux/start_kernel.h>
#include <linux/string.h>
#include <linux/uaccess.h>

#include <asm/archrandom.h>
#include <asm/host.h>
#include <asm/pgtable.h>
#include <asm/sections.h>
#include <asm/setup.h>

const struct hosted_host *hosted_host;

unsigned long hosted_memory_base;
unsigned long hosted_vmemmap_start;
unsigned long hosted_vmalloc_start;
unsigned long hosted_vmalloc_end;
unsigned long hosted_user_start;
unsigned long hosted_user_end;

pgd_t swapper_pg_dir[PTRS_PER_PGD] __page_aligned_bss;
unsigned long empty_zero_page[PAGE_SIZE / sizeof(unsigned long)] __page_aligned_bss;

/*
 * What the address of the kernel's memory has to be a multiple of, for the host to read from the
 * image before it chooses one: the largest block of pages the page allocator hands out. The
 * kernel takes a page's place in its block from the page's address alone, as bh_offset() does for
 * a block of a disk, so a block of pages has to begin at a multiple of its size in addresses as it
 * does in page numbers. Otherwise what is written to a disk lands in other places on it.
 */
#define HOSTED_BLOCK	(PAGE_SIZE << MAX_PAGE_ORDER)

/* An ELF note: the sizes of the name and of what it says, its kind, the name, what it says. */
static const struct {
	u32 name_size, said_size, kind;
	char name[4];
	u64 block;
} hosted_note __used __section(".hosted.note") = {
	.name_size = 4, .said_size = 8, .kind = 1, .name = "DSX", .block = HOSTED_BLOCK,
};

void hosted_not_yet(const char *what)
{
	static const char before[] = "hosted: not written yet: ";

	hosted_host->print(before, sizeof(before) - 1);
	hosted_host->print(what, strlen(what));
	hosted_host->print("\n", 1);
	hosted_halt(1);
}

void hosted_halt(int code)
{
	smp_send_stop();
	hosted_host->halt(code);
	for (;;)
		;
}

/* The kernel's messages go to wherever the host process shows them. */
static void hosted_console_write(struct console *console, const char *text, unsigned int length)
{
	hosted_host->print(text, length);
}

static struct console hosted_console = {
	.name	= "host",
	.write	= hosted_console_write,
#ifdef CONFIG_TTY
	.device	= hosted_console_device,
#endif
	.flags	= CON_PRINTBUFFER,
	.index	= -1,
};

/*
 * A kernel that panicked has said why and will never run anything again. It ends, so the host
 * process learns of it, instead of spinning for ever. It is called last, after everyone else
 * who wants to know of a panic.
 */
static int hosted_panic(struct notifier_block *block, unsigned long event, void *message)
{
	hosted_host->halt(HOSTED_HALT_PANIC);
	return NOTIFY_DONE;
}

static struct notifier_block hosted_panic_block = {
	.notifier_call	= hosted_panic,
	.priority	= INT_MIN,
};

size_t hosted_random(unsigned long *words, size_t count)
{
	return hosted_host->random(words, count) ? count : 0;
}

void __init setup_arch(char **command_line)
{
	unsigned long max_zone_pfn[MAX_NR_ZONES] = { 0 };
	unsigned long memory = hosted_host->memory_size;
	unsigned long processors;
	unsigned int cpu;

	*command_line = boot_command_line;

	/* First, so that everything the kernel has said and says from here on is seen. */
	register_console(&hosted_console);
	atomic_notifier_chain_register(&panic_notifier_list, &hosted_panic_block);

	/* The kernel only halts for a program that asks for power off where nothing says it can. */
	pm_power_off = machine_power_off;

	/* A process is given no address below the first one its compartment has. */
	if (dac_mmap_min_addr < hosted_user_start)
		dac_mmap_min_addr = hosted_user_start;

	/*
	 * Physical memory is the one range the host process gave, from address 0, all of it from
	 * the start. It is addresses: the host gives a page memory only while the kernel uses it.
	 * It is one zone, so the kernel's own data and programs' pages may each use all of it: no
	 * split of fixed size runs out for one while the other has memory to spare. The page
	 * allocator keeps the two apart all the same, in blocks of 4 MiB by how their pages move
	 * (pageblocks), and takes a block of the other kind only when its own are used up. So a
	 * piece of 64 KiB that the host makes holds one kind, and the pieces of the kernel's data
	 * are given to no guest process.
	 */
	high_memory = (void *)(hosted_memory_base + memory);
	memblock_add(0, memory);
	min_low_pfn = 0;
	max_low_pfn = PFN_DOWN(memory);
	max_pfn = max_low_pfn;

	/*
	 * The host process put the kernel's image at the start of that range, so the kernel's
	 * own code and data are pages of the memory it manages and must never be handed out.
	 */
	memblock_reserve(0, PAGE_ALIGN((unsigned long)_end - hosted_memory_base));

	/* The guest's first files are in memory as well, until the kernel has unpacked them. */
	phys_initrd_start = hosted_host->first_files;
	phys_initrd_size = hosted_host->first_files_size;
	reserve_initrd_mem();

	/*
	 * What is allocated before the page allocator runs comes from right after the image, where
	 * the host makes enough ready for it: the records of the pages, which are a 64th of the
	 * memory, the tables that grow with it, which are less than a 256th, and what every kernel
	 * has. arch_alloc_page() does it for everything after that.
	 */
	memblock_set_bottom_up(true);
	if (hosted_host->memory_ready) {
		unsigned long image = PAGE_ALIGN((unsigned long)_end - hosted_memory_base);

		hosted_host->memory_commit(image, min(memory - image,
						      memory / 64 + memory / 256 + SZ_8M));
	}

	/*
	 * What the command line says about the start, which some of what follows depends on. A
	 * parameter may turn a static key on, so the keys are ready first.
	 */
	jump_label_init();
	parse_early_param();

	/*
	 * The processors the host gives, each a thread of it that the kernel starts, as far as the
	 * command line lets the kernel have them (nr_cpus=). Its tables have room for no more.
	 */
	processors = min_t(unsigned long, hosted_host->processors, nr_cpu_ids);
	for (cpu = 0; cpu < processors; cpu++) {
		set_cpu_possible(cpu, true);
		set_cpu_present(cpu, true);
	}

	if (hosted_vmalloc_start >= hosted_vmalloc_end)
		panic("hosted: the host's range for the kernel's mappings is too small");

	/* The records of the pages, before anything looks at one. */
	sparse_init();

	/* One zone: no device here needs its memory below some address. */
	max_zone_pfn[ZONE_NORMAL] = max_low_pfn;
	free_area_init(max_zone_pfn);
}

void machine_restart(char *command)
{
	hosted_halt(0);
}

void machine_halt(void)
{
	hosted_halt(0);
}

void machine_power_off(void)
{
	hosted_halt(0);
}

/*
 * The first C code of the kernel, called by hosted_start (switch_<cpu>.S) on the first task's own
 * stack, with the table the host process gave.
 */
asmlinkage __visible void __init hosted_begin(const struct hosted_host *host)
{
	static const char here[] = "hosted: the kernel is in the host process\n";
	static const char cut[] = "hosted: the command line is too long, and its end is lost\n";
	static const char astray[] =
		"hosted: the kernel's memory does not begin at a multiple of its largest block\n";

	hosted_host = host;
	hosted_memory_base = host->memory_base;
	hosted_vmemmap_start = host->vmalloc_start;
	/* Records for all of physical memory and for the pages of files that follow it. */
	hosted_vmalloc_start = host->vmalloc_start +
			       ALIGN(PHYS_PFN(ALIGN(host->memory_size + host->file_room,
						    1UL << SECTION_SIZE_BITS)) *
				     sizeof(struct page), PMD_SIZE);
	hosted_vmalloc_end = host->vmalloc_end;
	hosted_irq_pending = host->pending;
	hosted_user_start = host->user_start;
	hosted_user_end = host->user_end;

	/* The first sign of life, before anything of the kernel proper has run. */
	host->print(here, sizeof(here) - 1);

	/* A host that does not read the note must not get as far as a disk. */
	if (!IS_ALIGNED(host->memory_base, HOSTED_BLOCK)) {
		host->print(astray, sizeof(astray) - 1);
		host->halt(1);
	}

	host->fault_continue((unsigned long)hosted_try_begin, (unsigned long)hosted_try_end,
			     (unsigned long)hosted_try_failed);

	if (strscpy(boot_command_line, host->command_line, COMMAND_LINE_SIZE) < 0)
		host->print(cut, sizeof(cut) - 1);

	start_kernel();
}
