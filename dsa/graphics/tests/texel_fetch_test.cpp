// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The shaders Intel's Windows driver refuses beside a video sampler (dsa_texel_fetch.h), run on
// the build machine.

#include "dsa_texel_fetch.h"

#include <cstdio>

static int failures = 0;

#define EXPECT(cond)                                                                \
    do {                                                                            \
        if (!(cond)) {                                                              \
            std::fprintf(stderr, "%s:%d: expected %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                             \
        }                                                                           \
    } while (0)

using namespace dsa::texel_fetch;
using Code = std::vector<uint32_t>;

namespace {

void add(Code& code, uint16_t op, const Code& operands) {
    code.push_back(static_cast<uint32_t>((operands.size() + 1) << 16) | op);
    code.insert(code.end(), operands.begin(), operands.end());
}

size_t count(const Code& code, uint16_t op, const Code& operands) {
    size_t found = 0;
    for (size_t at = spirv::kHeaderWords; at < code.size(); at += code[at] >> 16) {
        if ((code[at] & 0xffff) == op && (code[at] >> 16) == operands.size() + 1 &&
            Code(code.begin() + at + 1, code.begin() + at + (code[at] >> 16)) == operands) {
            found++;
        }
    }
    return found;
}

constexpr uint32_t kImageType = 5, kTextureType = 6, kTexture = 8, kLoaded = 20, kImageOf = 21;
constexpr uint32_t kBound = 40;

/* A shader that fetches a texel of the texture at set 1, binding 2, and samples it too. */
Code shader(uint32_t version, bool array, bool fetches) {
    Code code = {spirv::kMagic, version, 0, kBound, 0};
    add(code, spirv::kEntryPoint, {0, 30, 0x6e69616d, 0});
    add(code, spirv::kDecorate, {kTexture, spirv::kDecorationDescriptorSet, 1});
    add(code, spirv::kDecorate, {kTexture, spirv::kDecorationBinding, 2});
    add(code, spirv::kTypeSampledImage, {kTextureType, kImageType});
    if (array) {
        add(code, spirv::kTypeArray, {9, kTextureType, 10});
        add(code, spirv::kTypePointer, {11, spirv::kUniformConstant, kTextureType});
    }
    add(code, spirv::kTypePointer, {7, spirv::kUniformConstant, array ? 9 : kTextureType});
    add(code, spirv::kVariable, {7, kTexture, spirv::kUniformConstant});
    add(code, spirv::kFunction, {1, 30, 0, 2});
    uint32_t from = kTexture;
    if (array) {
        add(code, spirv::kAccessChain, {11, 19, kTexture, 12});
        from = 19;
    }
    add(code, spirv::kLoad, {kTextureType, kLoaded, from});
    add(code, spirv::kImage, {kImageType, kImageOf, kLoaded});
    if (fetches) {
        add(code, spirv::kImageFetch, {3, 22, kImageOf, 4});
    }
    add(code, 88 /* OpImageSampleExplicitLod */, {3, 23, kLoaded, 4, 2, 13});
    return code;
}

void pr3_a_fetch_reads_the_image_without_its_sampler() {
    const Code before = shader(0x00010300, false, true);
    const Code after = withoutSamplers(before.data(), before.size());
    EXPECT(!after.empty());
    /* A second variable of the image type, at the texture's own set and binding. */
    EXPECT(count(after, spirv::kTypePointer, {kBound, spirv::kUniformConstant, kImageType}) == 1);
    EXPECT(count(after, spirv::kVariable, {kBound, kBound + 1, spirv::kUniformConstant}) == 1);
    EXPECT(count(after, spirv::kDecorate, {kBound + 1, spirv::kDecorationDescriptorSet, 1}) == 1);
    EXPECT(count(after, spirv::kDecorate, {kBound + 1, spirv::kDecorationBinding, 2}) == 1);
    EXPECT(after[spirv::kBoundWord] == kBound + 2);
    /* The image comes from it, under the id the fetch already uses. */
    EXPECT(count(after, spirv::kImage, {kImageType, kImageOf, kLoaded}) == 0);
    EXPECT(count(after, spirv::kLoad, {kImageType, kImageOf, kBound + 1}) == 1);
    EXPECT(count(after, spirv::kImageFetch, {3, 22, kImageOf, 4}) == 1);
    /* Sampling the texture keeps its sampler. */
    EXPECT(count(after, spirv::kLoad, {kTextureType, kLoaded, kTexture}) == 1);
    EXPECT(count(after, 88, {3, 23, kLoaded, 4, 2, 13}) == 1);
    /* Before SPIR-V 1.4 an entry point names only its inputs and outputs. */
    EXPECT(count(after, spirv::kEntryPoint, {0, 30, 0x6e69616d, 0}) == 1);
}

void pr3_an_entry_point_names_the_new_variable_from_spirv_1_4() {
    const Code before = shader(0x00010500, false, true);
    const Code after = withoutSamplers(before.data(), before.size());
    EXPECT(count(after, spirv::kEntryPoint, {0, 30, 0x6e69616d, 0, kBound + 1}) == 1);
}

void pr3_a_fetch_from_an_array_of_textures_keeps_its_index() {
    const Code before = shader(0x00010300, true, true);
    const Code after = withoutSamplers(before.data(), before.size());
    EXPECT(count(after, spirv::kTypeArray, {kBound, kImageType, 10}) == 1);
    EXPECT(count(after, spirv::kVariable, {kBound + 1, kBound + 2, spirv::kUniformConstant}) == 1);
    EXPECT(count(after, spirv::kTypePointer, {kBound + 4, spirv::kUniformConstant, kImageType}) ==
           1);
    EXPECT(count(after, spirv::kAccessChain, {kBound + 4, kBound + 3, kBound + 2, 12}) == 1);
    EXPECT(count(after, spirv::kLoad, {kImageType, kImageOf, kBound + 3}) == 1);
}

void pr3_a_shader_without_a_fetch_is_left_alone() {
    const Code before = shader(0x00010300, false, false);
    EXPECT(withoutSamplers(before.data(), before.size()).empty());
}

void nfr5_broken_shader_code_is_left_alone() {
    EXPECT(withoutSamplers(nullptr, 0).empty());
    Code code = shader(0x00010300, false, true);
    for (size_t words = 0; words < code.size(); words++) {
        /* Cut anywhere, it is read no further than its end. */
        const Code cut(code.begin(), code.begin() + words);
        withoutSamplers(cut.data(), cut.size());
    }
    code[spirv::kHeaderWords] = 0;  // an instruction of no length
    EXPECT(withoutSamplers(code.data(), code.size()).empty());
    code[0] = 1;
    EXPECT(withoutSamplers(code.data(), code.size()).empty());
}

void pr3_only_intels_windows_driver_needs_it() {
    EXPECT(driverNeedsIt(5));
    EXPECT(!driverNeedsIt(4));  // NVIDIA
    EXPECT(!driverNeedsIt(6));  // Intel's Mesa driver on Linux
    EXPECT(!driverNeedsIt(0));
}

}  // namespace

int main() {
    pr3_a_fetch_reads_the_image_without_its_sampler();
    pr3_an_entry_point_names_the_new_variable_from_spirv_1_4();
    pr3_a_fetch_from_an_array_of_textures_keeps_its_index();
    pr3_a_shader_without_a_fetch_is_left_alone();
    nfr5_broken_shader_code_is_left_alone();
    pr3_only_intels_windows_driver_needs_it();
    if (failures == 0) {
        std::printf("texel fetch tests passed\n");
    }
    return failures == 0 ? 0 : 1;
}
