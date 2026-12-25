// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// A guest app's shader that Intel's Windows driver refuses beside a video sampler.
//
// The driver makes no pipeline (VK_ERROR_INITIALIZATION_FAILED) when one shader stage both
// reads a texture through an immutable YCbCr sampler, by sampling it or asking its size, and
// fetches texels (OpImageFetch) of any other texture that the shader declares as a combined
// image and sampler. Either alone is fine, and so is the fetch from a texture declared as an
// image alone. Seen with driver 32.0.101.9150 on an Arc GPU; NVIDIA's driver takes both.
// Firefox draws a video so: its vertex shader asks the video's size and fetches its own data
// from other textures. GLSL ES has no other way to declare a texture, so the app cannot help it.
//
// A fetch uses no sampler, and Vulkan lets a shader read the image of a combined image sampler
// descriptor through a variable of the image type at the same set and binding. So each fetch
// whose texture comes straight from a variable (or from an element of an array variable) is
// given the image from such a second variable. The app's descriptor layout, its other reads of
// the texture and what the fetch gives stay as they are. A shader without such a fetch, and one
// this does not understand, goes to the driver untouched.
//
// The values are SPIR-V's; the header names them itself so the build machine tests it without
// the SPIR-V headers.

#pragma once

#include <cstddef>
#include <cstdint>
#include <map>
#include <set>
#include <utility>
#include <vector>

namespace dsa {
namespace texel_fetch {

/* VK_DRIVER_ID_INTEL_PROPRIETARY_WINDOWS. */
inline constexpr uint32_t kIntelWindowsDriver = 5;

/* Whether the driver refuses the shaders this rewrites. */
inline constexpr bool driverNeedsIt(uint32_t driver_id) {
    return driver_id == kIntelWindowsDriver;
}

namespace spirv {
inline constexpr uint32_t kMagic = 0x07230203;
inline constexpr size_t kHeaderWords = 5;
inline constexpr size_t kBoundWord = 3;
/* From 1.4 an entry point names every global variable it uses. */
inline constexpr uint32_t kVersion14 = 0x00010400;

inline constexpr uint16_t kEntryPoint = 15;
inline constexpr uint16_t kTypeArray = 28;
inline constexpr uint16_t kTypeRuntimeArray = 29;
inline constexpr uint16_t kTypeSampledImage = 27;
inline constexpr uint16_t kTypePointer = 32;
inline constexpr uint16_t kFunction = 54;
inline constexpr uint16_t kVariable = 59;
inline constexpr uint16_t kLoad = 61;
inline constexpr uint16_t kAccessChain = 65;
inline constexpr uint16_t kInBoundsAccessChain = 66;
inline constexpr uint16_t kDecorate = 71;
inline constexpr uint16_t kImageFetch = 95;
inline constexpr uint16_t kImage = 100;

inline constexpr uint32_t kUniformConstant = 0;
inline constexpr uint32_t kDecorationBinding = 33;
inline constexpr uint32_t kDecorationDescriptorSet = 34;
}  // namespace spirv

/* The shader with its fetches given the image alone, or nothing when it needs no change. */
inline std::vector<uint32_t> withoutSamplers(const uint32_t* code, size_t words) {
    using namespace spirv;
    if (!code || words < kHeaderWords || code[0] != kMagic) {
        return {};
    }

    struct Instruction {
        size_t at = 0;
        uint16_t length = 0;
        uint16_t op = 0;
    };
    std::vector<Instruction> all;
    for (size_t at = kHeaderWords; at < words;) {
        const uint16_t length = static_cast<uint16_t>(code[at] >> 16);
        if (length == 0 || length > words - at) {
            return {};
        }
        all.push_back({at, length, static_cast<uint16_t>(code[at] & 0xffff)});
        at += length;
    }

    /* What each id is, for the ids a fetch's texture can come through. */
    std::map<uint32_t, uint32_t> sampled_images;               // type -> its image type
    std::map<uint32_t, std::pair<uint32_t, uint32_t>> arrays;  // type -> element, length (0: none)
    std::map<uint32_t, uint32_t> pointers;                     // UniformConstant type -> pointee
    std::map<uint32_t, uint32_t> variables;                    // UniformConstant variable -> type
    std::map<uint32_t, const uint32_t*> loads;                 // result -> its instruction
    std::map<uint32_t, const uint32_t*> chains;
    std::set<uint32_t> fetched;  // the images OpImageFetch reads
    for (const Instruction& i : all) {
        const uint32_t* w = code + i.at;
        switch (i.op) {
            case kTypeSampledImage:
                if (i.length >= 3) sampled_images[w[1]] = w[2];
                break;
            case kTypeArray:
                if (i.length >= 4) arrays[w[1]] = {w[2], w[3]};
                break;
            case kTypeRuntimeArray:
                if (i.length >= 3) arrays[w[1]] = {w[2], 0};
                break;
            case kTypePointer:
                if (i.length >= 4 && w[2] == kUniformConstant) pointers[w[1]] = w[3];
                break;
            case kVariable:
                if (i.length >= 4 && w[3] == kUniformConstant) variables[w[2]] = w[1];
                break;
            case kLoad:
                if (i.length >= 4) loads[w[2]] = w;
                break;
            case kAccessChain:
            case kInBoundsAccessChain:
                if (i.length >= 5) chains[w[2]] = w;
                break;
            case kImageFetch:
                if (i.length >= 5) fetched.insert(w[3]);
                break;
            default:
                break;
        }
    }
    if (fetched.empty()) {
        return {};
    }

    uint32_t bound = code[kBoundWord];
    std::vector<uint32_t> declarations;  // new types and variables, before the first function
    std::map<uint32_t, uint32_t> image_pointers;                 // type -> pointer type to it
    std::map<uint32_t, uint32_t> image_variables;                // variable -> its image variable
    std::map<size_t, std::vector<uint32_t>> replaced;            // OpImage's word -> new code
    const auto head = [](uint16_t op, size_t length) {
        return static_cast<uint32_t>(length << 16) | op;
    };
    const auto pointer_to = [&](uint32_t type) {
        const auto [known, made] = image_pointers.try_emplace(type, bound);
        if (made) {
            declarations.insert(declarations.end(),
                                {head(kTypePointer, 4), bound++, kUniformConstant, type});
        }
        return known->second;
    };
    /* The variable of the image type at `variable`'s set and binding. */
    const auto image_variable = [&](uint32_t variable, uint32_t image_type, uint32_t array_type) {
        const auto known = image_variables.find(variable);
        if (known != image_variables.end()) {
            return known->second;
        }
        uint32_t type = image_type;
        if (array_type != 0) {
            const uint32_t length = arrays.at(array_type).second;
            type = bound++;
            if (length != 0) {
                declarations.insert(declarations.end(),
                                    {head(kTypeArray, 4), type, image_type, length});
            } else {
                declarations.insert(declarations.end(),
                                    {head(kTypeRuntimeArray, 3), type, image_type});
            }
        }
        const uint32_t pointer = pointer_to(type);
        const uint32_t made = bound++;
        declarations.insert(declarations.end(),
                            {head(kVariable, 4), pointer, made, kUniformConstant});
        image_variables[variable] = made;
        return made;
    };

    for (const Instruction& i : all) {
        const uint32_t* w = code + i.at;
        if (i.op != kImage || i.length != 4 || fetched.count(w[2]) == 0) {
            continue;
        }
        const uint32_t image_type = w[1];
        const auto load = loads.find(w[3]);
        if (load == loads.end()) {
            continue;
        }
        const uint32_t source = load->second[3];
        const auto chain = chains.find(source);
        const uint32_t variable = chain != chains.end() ? chain->second[3] : source;
        const auto declared = variables.find(variable);
        if (declared == variables.end()) {
            continue;
        }
        const auto pointee = pointers.find(declared->second);
        if (pointee == pointers.end()) {
            continue;
        }
        uint32_t texture = pointee->second;
        uint32_t array_type = 0;
        if (chain != chains.end()) {
            /* One index, into an array of textures. */
            const auto array = arrays.find(texture);
            if (array == arrays.end() || (chain->second[0] >> 16) != 5) {
                continue;
            }
            array_type = texture;
            texture = array->second.first;
        }
        const auto sampled = sampled_images.find(texture);
        if (sampled == sampled_images.end() || sampled->second != image_type) {
            continue;
        }
        uint32_t from = image_variable(variable, image_type, array_type);
        std::vector<uint32_t>& out = replaced[i.at];
        if (array_type != 0) {
            const uint32_t element = bound++;
            out.insert(out.end(), {head(kAccessChain, 5), pointer_to(image_type), element, from,
                                   chain->second[4]});
            from = element;
        }
        out.insert(out.end(), {head(kLoad, 4), image_type, w[2], from});
    }
    if (replaced.empty()) {
        return {};
    }

    std::vector<uint32_t> out(code, code + kHeaderWords);
    out.reserve(words + declarations.size() + 8 * image_variables.size() + 8 * replaced.size());
    bool declared = false;
    for (const Instruction& i : all) {
        const uint32_t* w = code + i.at;
        if (i.op == kFunction && !declared) {
            out.insert(out.end(), declarations.begin(), declarations.end());
            declared = true;
        }
        const auto change = replaced.find(i.at);
        if (change != replaced.end()) {
            out.insert(out.end(), change->second.begin(), change->second.end());
            continue;
        }
        const size_t copied = out.size();
        out.insert(out.end(), w, w + i.length);
        if (i.op == kEntryPoint && code[1] >= kVersion14) {
            for (const auto& [variable, image] : image_variables) {
                out.push_back(image);
            }
            out[copied] = head(kEntryPoint, out.size() - copied);
        }
        if (i.op == kDecorate && i.length == 4 &&
            (w[2] == kDecorationBinding || w[2] == kDecorationDescriptorSet)) {
            const auto image = image_variables.find(w[1]);
            if (image != image_variables.end()) {
                out.insert(out.end(), {w[0], image->second, w[2], w[3]});
            }
        }
    }
    out[kBoundWord] = bound;
    return out;
}

}  // namespace texel_fetch
}  // namespace dsa
