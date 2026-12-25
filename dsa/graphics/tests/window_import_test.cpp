// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// A task window's texture the Vulkan driver refuses is said in the log with the step, the
// driver's result and the memory types, so the reason is not lost, and the renderer switches
// to reading frames back once.

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <string>

#include "dsa_window_import.h"

namespace {

int failures = 0;

void check(bool ok, const char* test, const char* what) {
    if (!ok) {
        std::fprintf(stderr, "%s: %s\n", test, what);
        failures++;
    }
}

bool has(const std::string& line, const char* part) {
    return line.find(part) != std::string::npos;
}

void pr3_a_refused_window_texture_names_the_step_the_result_and_the_memory_types() {
    const char* test = __func__;
    const std::string line = dsa::import_failure(dsa::ImportStep::AllocateMemory, -1000072003,
                                                 1920, 1080, 0x7, 0x18);
    check(has(line, "1920x1080"), test, "the texture's size");
    check(has(line, "vkAllocateMemory"), test, "the step");
    check(has(line, "VK_ERROR_INVALID_EXTERNAL_HANDLE"), test, "the result's name");
    check(has(line, "-1000072003"), test, "the result's value");
    check(has(line, "0x7") && has(line, "0x18"), test, "both memory type masks");
}

void pr3_every_step_and_unnamed_results_still_say_something() {
    const char* test = __func__;
    const dsa::ImportStep steps[] = {
        dsa::ImportStep::NoExtension,    dsa::ImportStep::CreateImage,
        dsa::ImportStep::HandleProperties, dsa::ImportStep::NoMemoryType,
        dsa::ImportStep::AllocateMemory, dsa::ImportStep::BindMemory,
    };
    for (dsa::ImportStep step : steps) {
        check(!has(dsa::import_failure(step, 0, 1, 1, 0, 0), "unknown step"), test,
              "each step is named");
    }
    check(std::string(dsa::vk_result_name(-2)) == "VK_ERROR_OUT_OF_DEVICE_MEMORY", test,
          "a known result");
    check(has(dsa::import_failure(dsa::ImportStep::CreateImage, -12345, 1, 1, 0, 0), "-12345"),
          test, "an unnamed result keeps its value");
}

void pr3_a_refused_window_texture_switches_to_reading_back_once() {
    const char* test = __func__;
    dsa::ImportFallback fallback;
    check(!fallback.reading_back(), test, "frames go to the GPU until a texture is refused");
    check(fallback.refused(), test, "the first refusal switches and is said");
    check(fallback.reading_back(), test, "frames are read back after it");
    check(!fallback.refused(), test, "a later refusal is not said again");
    check(fallback.reading_back(), test, "and nothing switches back");
}

}  // namespace

int main() {
    pr3_a_refused_window_texture_names_the_step_the_result_and_the_memory_types();
    pr3_every_step_and_unnamed_results_still_say_something();
    pr3_a_refused_window_texture_switches_to_reading_back_once();
    if (failures) {
        return EXIT_FAILURE;
    }
    std::puts("window_import_test: ok");
    return EXIT_SUCCESS;
}
