# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
obj-$(CONFIG_NET) += link.o graphics_memory.o
# Only with af_unix built in: the interrupt calls it.
ifeq ($(CONFIG_UNIX),y)
obj-y += reach.o
endif
obj-$(CONFIG_INET) += socket.o datagram.o echo.o groups.o names.o network.o packet.o
obj-$(CONFIG_INET_DIAG) += diag.o
obj-$(CONFIG_HOSTED_TEST_BPF) += bpf_test.o
# BPF's programs as code of the host's processor.
ifdef CONFIG_BPF_JIT
obj-y += bpf_jit.o
obj-$(CONFIG_HOSTED_X86_64) += bpf_jit_x86_64.o
obj-$(CONFIG_HOSTED_ARM64) += bpf_jit_arm64.o
endif
