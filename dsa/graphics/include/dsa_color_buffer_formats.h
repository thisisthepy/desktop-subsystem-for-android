// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// How the renderer asks the driver which ColorBuffer formats it can make.
//
// gfxstream asks once for each format, tiling and usage, with the format's create flags
// (mutable format and extended usage for the RGB formats) and the external memory handle type
// a ColorBuffer's memory is shared with (an opaque Win32 handle on Windows). A driver that
// refuses either for a format leaves the format unsupported. Qualcomm's Adreno X1-85 driver
// (31.0.137.0) refused RGBA8 that way: the renderer found no format for its test ColorBuffer,
// stopped itself on a fatal error at start, and was started again and again.
//
// So a refused query is asked again with less: first without the create flags, which keeps
// the ColorBuffer shareable, then without the handle type, which keeps the format usable on
// the renderer's own device, and last without both. The first query the driver takes is the
// one the format is made with, and a format found only without the handle type is made
// without it.

#pragma once

#include <cstdint>

namespace dsa {

struct FormatQuery {
    // Asked with the external memory handle type ColorBuffers are shared with.
    bool external = true;
    // Asked with the format's own create flags.
    bool createFlags = true;
};

// The queries in the order they are tried.
inline constexpr FormatQuery kFormatQueries[] = {
    {true, true},
    {true, false},
    {false, true},
    {false, false},
};
inline constexpr int kFormatQueryCount = sizeof(kFormatQueries) / sizeof(kFormatQueries[0]);

// Whether query `index` is worth asking for a format with `formatFlags` create flags, on an
// instance that can (`externalCaps`) ask about external memory: a query that would ask the
// same as one before it is not, nor one with a handle type the instance cannot name.
inline bool formatQueryAsked(int index, uint32_t formatFlags, bool externalCaps) {
    const FormatQuery& query = kFormatQueries[index];
    if (query.external && !externalCaps) return false;
    if (!query.createFlags && formatFlags == 0) return false;
    // Without external memory capabilities every query is plain, as gfxstream always asked.
    return true;
}

// The first of the queries that the driver took (`taken[i]`) and that was asked, or -1.
inline int firstFormatQuery(const bool* taken, uint32_t formatFlags, bool externalCaps) {
    for (int i = 0; i < kFormatQueryCount; ++i) {
        if (formatQueryAsked(i, formatFlags, externalCaps) && taken[i]) return i;
    }
    return -1;
}

}  // namespace dsa
