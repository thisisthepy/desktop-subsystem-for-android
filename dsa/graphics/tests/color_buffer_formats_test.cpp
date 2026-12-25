// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which query a ColorBuffer format is made with when the driver refuses the one gfxstream asks
// (patch 0056): Qualcomm's Adreno X1-85 refused RGBA8 with its create flags and handle type,
// and the renderer stopped itself at start for want of any format.

#include <cstdint>
#include <cstdio>

#include "dsa_color_buffer_formats.h"

namespace {

int failures = 0;

void check(bool ok, const char* test, const char* what) {
    if (!ok) {
        std::fprintf(stderr, "%s: %s\n", test, what);
        failures++;
    }
}

constexpr uint32_t kMutableAndExtended = 0x8 | 0x100;

void pr3_a_driver_that_takes_the_first_query_keeps_it() {
    const char* test = __func__;
    const bool taken[] = {true, true, true, true};
    check(dsa::firstFormatQuery(taken, kMutableAndExtended, true) == 0, test, "first query");
}

void pr3_a_format_refused_with_its_flags_is_made_shareable_without_them() {
    const char* test = __func__;
    const bool taken[] = {false, true, true, true};
    const int at = dsa::firstFormatQuery(taken, kMutableAndExtended, true);
    check(at == 1, test, "the query without create flags");
    check(dsa::kFormatQueries[at].external, test, "still shareable");
}

void pr3_adreno_rgba8_refused_for_export_is_made_without_the_handle_type() {
    const char* test = __func__;
    // Refused with the opaque Win32 handle type however it is asked.
    const bool taken[] = {false, false, true, true};
    const int at = dsa::firstFormatQuery(taken, kMutableAndExtended, true);
    check(at == 2, test, "plain with the create flags");
    check(!dsa::kFormatQueries[at].external, test, "without the handle type");
    check(dsa::kFormatQueries[at].createFlags, test, "with the create flags");
}

void pr3_a_format_without_create_flags_is_not_asked_twice() {
    const char* test = __func__;
    check(!dsa::formatQueryAsked(1, 0, true), test, "the same as the first");
    check(!dsa::formatQueryAsked(3, 0, true), test, "the same as the third");
    const bool taken[] = {false, true, false, true};
    check(dsa::firstFormatQuery(taken, 0, true) == -1, test, "only the asked ones count");
}

void pr3_an_instance_without_external_memory_asks_only_plain() {
    const char* test = __func__;
    check(!dsa::formatQueryAsked(0, kMutableAndExtended, false), test, "no handle type");
    check(dsa::formatQueryAsked(2, kMutableAndExtended, false), test, "plain is asked");
    const bool taken[] = {true, true, false, true};
    check(dsa::firstFormatQuery(taken, kMutableAndExtended, false) == 3, test,
          "plain without the flags");
}

void pr3_a_format_the_driver_never_takes_stays_unsupported() {
    const char* test = __func__;
    const bool taken[] = {false, false, false, false};
    check(dsa::firstFormatQuery(taken, kMutableAndExtended, true) == -1, test, "none");
}

}  // namespace

int main() {
    pr3_a_driver_that_takes_the_first_query_keeps_it();
    pr3_a_format_refused_with_its_flags_is_made_shareable_without_them();
    pr3_adreno_rgba8_refused_for_export_is_made_without_the_handle_type();
    pr3_a_format_without_create_flags_is_not_asked_twice();
    pr3_an_instance_without_external_memory_asks_only_plain();
    pr3_a_format_the_driver_never_takes_stays_unsupported();
    if (failures) {
        std::fprintf(stderr, "%d failures\n", failures);
        return 1;
    }
    std::puts("color_buffer_formats_test: ok");
    return 0;
}
