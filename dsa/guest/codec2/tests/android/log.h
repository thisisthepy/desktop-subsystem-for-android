// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Android's log, for the codec HAL's tests on the build machine: each line goes to stderr.

#pragma once

#include <cstdarg>
#include <cstdio>

enum {
    ANDROID_LOG_VERBOSE = 2,
    ANDROID_LOG_DEBUG = 3,
    ANDROID_LOG_INFO = 4,
    ANDROID_LOG_WARN = 5,
    ANDROID_LOG_ERROR = 6,
    ANDROID_LOG_FATAL = 7
};

// The lines written, and the lowest priority a tag is asked to log: what a test sets and reads.
inline int gLogLinesWritten = 0;
inline int gLoggablePriority = ANDROID_LOG_INFO;

inline int __android_log_is_loggable(int priority, const char*, int) { return priority >= gLoggablePriority; }

inline int __android_log_write(int priority, const char* tag, const char* text) {
    ++gLogLinesWritten;
    return std::fprintf(stderr, "%d %s: %s\n", priority, tag, text);
}

inline int __android_log_print(int priority, const char* tag, const char* format, ...) {
    std::fprintf(stderr, "%d %s: ", priority, tag);
    va_list args;
    va_start(args, format);
    const int written = std::vfprintf(stderr, format, args);
    va_end(args);
    std::fputc('\n', stderr);
    return written;
}
