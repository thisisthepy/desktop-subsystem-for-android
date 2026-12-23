# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
obj-y := init.o fault.o host.o own.o pressure.o records.o space.o uaccess.o vmap.o
obj-$(CONFIG_HOSTED_X86_64) += maccess_x86_64.o
obj-$(CONFIG_HOSTED_ARM64) += maccess_arm64.o code_arm64.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += folio_test.o records_test.o report_test.o
obj-$(CONFIG_PAGE_REPORTING) += report.o
obj-$(CONFIG_HOSTED_TEST_MAPPED_APK) += mapped_apk_test.o
