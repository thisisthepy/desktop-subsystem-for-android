// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "fingerprint_core.h"

#include <openssl/cmac.h>
#include <openssl/crypto.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>
#include <openssl/rand.h>

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <fstream>
#include <sstream>

#include "control.pb.h"

namespace dsa::fingerprint {

namespace {

const char* const kKeyAgreementLabel = "KeymasterSharedMac";
const char* const kKeyCheckLabel = "Keymaster HMAC Verification";

template <typename T>
void appendHost(std::vector<uint8_t>& out, T value) {
    uint8_t bytes[sizeof(T)];
    std::memcpy(bytes, &value, sizeof(T));
    out.insert(out.end(), bytes, bytes + sizeof(T));
}

template <typename T>
void appendBigEndian(std::vector<uint8_t>& out, T value) {
    const uint64_t bits = static_cast<uint64_t>(value);
    for (int shift = 8 * (static_cast<int>(sizeof(T)) - 1); shift >= 0; shift -= 8) {
        out.push_back(static_cast<uint8_t>(bits >> shift));
    }
}

// One AES-256-CMAC.
bool cmac(const Mac& key, const std::vector<uint8_t>& data, uint8_t out[16]) {
    CMAC_CTX* context = CMAC_CTX_new();
    if (context == nullptr) {
        return false;
    }
    size_t size = 16;
    const bool done = CMAC_Init(context, key.data(), key.size(), EVP_aes_256_cbc(), nullptr) == 1 &&
                      CMAC_Update(context, data.data(), data.size()) == 1 &&
                      CMAC_Final(context, out, &size) == 1 && size == 16;
    CMAC_CTX_free(context);
    return done;
}

}  // namespace

std::vector<uint8_t> macInput(const Token& token) {
    std::vector<uint8_t> out;
    out.push_back(0);
    appendHost(out, token.challenge);
    appendHost(out, token.userId);
    appendHost(out, token.authenticatorId);
    appendBigEndian(out, token.authenticatorType);
    appendBigEndian(out, token.timestampMs);
    return out;
}

Mac ckdf(const Mac& key, const std::string& label, const std::vector<uint8_t>& context) {
    Mac out{};
    const uint32_t bits = static_cast<uint32_t>(out.size() * 8);
    for (uint32_t i = 1; i <= out.size() / 16; ++i) {
        // i || label || 0x00 || context || L, the integers big-endian.
        std::vector<uint8_t> data;
        appendBigEndian(data, i);
        data.insert(data.end(), label.begin(), label.end());
        data.push_back(0);
        data.insert(data.end(), context.begin(), context.end());
        appendBigEndian(data, bits);
        uint8_t block[16];
        if (!cmac(key, data, block)) {
            return Mac{};
        }
        std::copy(block, block + 16, out.begin() + 16 * (i - 1));
    }
    return out;
}

Mac hmacSha256(const Mac& key, const uint8_t* data, size_t size) {
    Mac out{};
    unsigned int length = 0;
    if (HMAC(EVP_sha256(), key.data(), key.size(), data, size, out.data(), &length) == nullptr ||
        length != out.size()) {
        return Mac{};
    }
    return out;
}

void secureRandom(uint8_t* out, size_t size) {
    if (RAND_bytes(out, size) != 1) {
        // The platform's generator does not fail; were it to, nothing random may stand in.
        std::abort();
    }
}

int64_t randomNonZero() {
    int64_t value = 0;
    while (value == 0) {
        secureRandom(reinterpret_cast<uint8_t*>(&value), sizeof(value));
    }
    return value;
}

int64_t bootMillis() {
    timespec now{};
    clock_gettime(CLOCK_BOOTTIME, &now);
    return static_cast<int64_t>(now.tv_sec) * 1000 + now.tv_nsec / 1000000;
}

SecretParameters SharedHmac::parameters() {
    std::lock_guard<std::mutex> lock(mMutex);
    if (!mOwn) {
        SecretParameters own;
        own.nonce.resize(32);
        secureRandom(own.nonce.data(), own.nonce.size());
        mOwn = own;
    }
    return *mOwn;
}

std::optional<Mac> SharedHmac::compute(const std::vector<SecretParameters>& all) {
    std::lock_guard<std::mutex> lock(mMutex);
    if (!mOwn) {
        return std::nullopt;
    }
    std::vector<uint8_t> context;
    bool ours = false;
    for (const SecretParameters& party : all) {
        if (party.nonce.size() != 32) {
            return std::nullopt;
        }
        context.insert(context.end(), party.seed.begin(), party.seed.end());
        context.insert(context.end(), party.nonce.begin(), party.nonce.end());
        ours |= party == *mOwn;
    }
    if (!ours) {
        return std::nullopt;
    }
    // The nonsecure KeyMint's key agreement key.
    const Mac agreementKey{};
    mKey = ckdf(agreementKey, kKeyAgreementLabel, context);
    const std::string check = kKeyCheckLabel;
    return hmacSha256(*mKey, reinterpret_cast<const uint8_t*>(check.data()), check.size());
}

bool SharedHmac::sign(Token& token) const {
    std::lock_guard<std::mutex> lock(mMutex);
    if (!mKey) {
        return false;
    }
    const std::vector<uint8_t> input = macInput(token);
    const Mac mac = hmacSha256(*mKey, input.data(), input.size());
    token.mac.assign(mac.begin(), mac.end());
    return true;
}

bool SharedHmac::verify(const Token& token) const {
    std::lock_guard<std::mutex> lock(mMutex);
    if (!mKey || token.mac.size() != 32) {
        return false;
    }
    const std::vector<uint8_t> input = macInput(token);
    const Mac mac = hmacSha256(*mKey, input.data(), input.size());
    return CRYPTO_memcmp(mac.data(), token.mac.data(), mac.size()) == 0;
}

bool SharedHmac::ready() const {
    std::lock_guard<std::mutex> lock(mMutex);
    return mKey.has_value();
}

std::string encodeEnrollment(const Enrollment& enrollment) {
    std::ostringstream out;
    out << "enrolled " << (enrollment.enrolled ? 1 : 0) << "\n"
        << "secure_user_id " << enrollment.secureUserId << "\n"
        << "authenticator_id " << enrollment.authenticatorId << "\n";
    return out.str();
}

std::optional<Enrollment> decodeEnrollment(const std::string& text) {
    std::istringstream in(text);
    Enrollment enrollment;
    int seen = 0;
    std::string name;
    while (in >> name) {
        if (name == "enrolled") {
            int value = 0;
            if (!(in >> value) || (value != 0 && value != 1)) {
                return std::nullopt;
            }
            enrollment.enrolled = value == 1;
        } else if (name == "secure_user_id") {
            if (!(in >> enrollment.secureUserId)) {
                return std::nullopt;
            }
        } else if (name == "authenticator_id") {
            if (!(in >> enrollment.authenticatorId)) {
                return std::nullopt;
            }
        } else {
            return std::nullopt;
        }
        ++seen;
    }
    if (seen != 3) {
        return std::nullopt;
    }
    return enrollment;
}

EnrollmentStore::EnrollmentStore(std::string dir) : mDir(std::move(dir)) {}

std::string EnrollmentStore::pathOf(int32_t userId) const {
    return mDir + "/user_" + std::to_string(userId);
}

Enrollment EnrollmentStore::load(int32_t userId) const {
    std::ifstream file(pathOf(userId));
    if (!file) {
        return Enrollment{};
    }
    std::stringstream text;
    text << file.rdbuf();
    // A file that does not read as one is no finger: the user enrols again.
    return decodeEnrollment(text.str()).value_or(Enrollment{});
}

bool EnrollmentStore::save(int32_t userId, const Enrollment& enrollment) const {
    const std::string path = pathOf(userId);
    const std::string temporary = path + ".new";
    {
        std::ofstream file(temporary, std::ios::trunc);
        file << encodeEnrollment(enrollment);
        file.flush();
        if (!file) {
            return false;
        }
    }
    return std::rename(temporary.c_str(), path.c_str()) == 0;
}

bool enrollTokenAccepted(const SharedHmac& hmac, const Token& token, const std::vector<int64_t>& challenges) {
    return token.authenticatorType == kAuthenticatorPassword && token.userId != 0 &&
           std::find(challenges.begin(), challenges.end(), token.challenge) != challenges.end() &&
           hmac.verify(token);
}

Token touchToken(const Enrollment& enrollment, int64_t operationId, int64_t nowMs) {
    Token token;
    token.challenge = operationId;
    token.userId = enrollment.secureUserId;
    token.authenticatorId = enrollment.authenticatorId;
    token.authenticatorType = kAuthenticatorFingerprint;
    token.timestampMs = nowMs;
    return token;
}

std::optional<uint64_t> decodeFingerprintTouch(const uint8_t* frame, size_t size) {
    ::dsa::control::v1::Envelope envelope;
    if (!envelope.ParseFromArray(frame, static_cast<int>(size)) ||
        envelope.body_case() != ::dsa::control::v1::Envelope::kFingerprintTouch) {
        return std::nullopt;
    }
    return envelope.fingerprint_touch().request_id();
}

}  // namespace dsa::fingerprint
