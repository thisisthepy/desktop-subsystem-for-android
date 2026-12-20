# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
always-$(KBUILD_BUILTIN) := vmlinux.lds

obj-y := setup.o process.o time.o irq.o ptrace.o stacktrace.o guest.o syscall.o syscall_table.o \
	 pass.o device.o
obj-$(CONFIG_TTY) += console.o
obj-$(CONFIG_SMP) += smp.o
obj-$(CONFIG_HW_RANDOM) += hwrng.o
obj-$(CONFIG_HOSTED_MEMFD_ASHMEM) += memfd_ashmem.o
obj-$(CONFIG_PERF_EVENTS) += callchain.o

# What the host's processor is: its registers, how a task's stack is switched and an interrupt
# taken, its signal frames, its breakpoints, and what /proc/cpuinfo says of it.
cpu-$(CONFIG_HOSTED_X86_64) := x86_64
cpu-$(CONFIG_HOSTED_ARM64) := arm64
cpu := $(cpu-y)

obj-y += switch_$(cpu).o interrupt_$(cpu).o process_$(cpu).o guest_$(cpu).o signal_$(cpu).o \
	 ptrace_$(cpu).o
obj-$(CONFIG_PROC_FS) += cpuinfo_$(cpu).o
obj-$(CONFIG_PERF_EVENTS) += perf_regs_$(cpu).o
obj-$(CONFIG_HAVE_HW_BREAKPOINT) += hw_breakpoint_$(cpu).o
obj-$(CONFIG_UPROBES) += uprobes.o uprobes_$(cpu).o
obj-$(CONFIG_HOSTED_X86_64) += syscall_x86_64.o
obj-$(CONFIG_HOSTED_ARM64) += cpu_arm64.o abi_arm64.o

ifdef CONFIG_HOSTED_X86_64
obj-$(CONFIG_PROC_FS) += capflags.o
obj-$(CONFIG_UPROBES) += instructions_x86_64.o

# The names /proc/cpuinfo gives the processor's features are x86's: its own script makes them
# from its own list, in the pinned kernel, as x86's build does. Both files take the list's
# numbers (NCAPINTS and the features) from that list.
x86 := $(srctree)/arch/x86
CFLAGS_cpuinfo_x86_64.o := -include $(x86)/include/asm/cpufeatures.h
CFLAGS_capflags.o := -include $(x86)/include/asm/cpufeatures.h

quiet_cmd_mkcapflags = MKCAP   $@
      cmd_mkcapflags = $(CONFIG_SHELL) $(x86)/kernel/cpu/mkcapflags.sh $@ $^

$(obj)/capflags.c: $(x86)/include/asm/cpufeatures.h $(x86)/include/asm/vmxfeatures.h $(x86)/kernel/cpu/mkcapflags.sh FORCE
	$(call if_changed,mkcapflags)
targets += capflags.c

# Which parts an instruction has, x86's reader of them says. Its table is made from its own list
# by its own script, and it finds x86's headers where this architecture has none of that name.
CFLAGS_uprobes_x86_64.o := -I$(x86)/include
CFLAGS_instructions_x86_64.o := -I$(x86)/include -I$(obj)

quiet_cmd_inat_tables = GEN     $@
      cmd_inat_tables = $(AWK) -f $(x86)/tools/gen-insn-attr-x86.awk $(x86)/lib/x86-opcode-map.txt > $@

$(obj)/inat-tables.c: $(x86)/tools/gen-insn-attr-x86.awk $(x86)/lib/x86-opcode-map.txt FORCE
	$(call if_changed,inat_tables)
$(obj)/instructions_x86_64.o: $(obj)/inat-tables.c
targets += inat-tables.c
endif
