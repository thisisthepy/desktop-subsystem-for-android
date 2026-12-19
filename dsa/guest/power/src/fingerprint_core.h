// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What the guest's fingerprint HAL (dsa-fingerprint) decides without binder, so the build
// machine tests it:
//
// - KeyMint's shared HMAC key. The HAL is one of the shared secret parties keystore2 negotiates
//   with at boot (ISharedSecret/fingerprint), so it derives the same key KeyMint does, as a
//   secure world's biometric HAL would: CKDF (NIST SP 800-108 in counter mode over AES-256-CMAC)
//   of the key agreement key, under the label "KeymasterSharedMac", over every party's seed and
//   nonce in the order keystore2 gives them. The nonsecure KeyMint's key agreement key is 32
//   zero bytes, so the HAL's is too. Its tokens are signed with that key, so KeyMint takes them:
//   a key bound to biometric authentication is used after the host's owner check.
// - The one finger each user has: enrolled by DSA's agent once Android's lock is the host's
//   sign-in, kept in a small file per user, with the user's secure ID (from the gatekeeper token
//   the enrolment carried) and the authenticator ID keystore binds keys to.
// - The host's word that its owner confirmed it is them (FingerprintTouch).

#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <mutex>
#include <optional>
#include <string>
#include <utility>
#include <vector>

namespace dsa::fingerprint {

using Mac = std::array<uint8_t, 32>;

// HardwareAuthenticatorType's values.
constexpr int32_t kAuthenticatorPassword = 1;
constexpr int32_t kAuthenticatorFingerprint = 2;
// The id of the one finger each user has.
constexpr int32_t kEnrollmentId = 1;

// A HardwareAuthToken's fields.
struct Token {
    int64_t challenge = 0;
    int64_t userId = 0;
    int64_t authenticatorId = 0;
    int32_t authenticatorType = 0;
    int64_t timestampMs = 0;
    std::vector<uint8_t> mac;
};

// The bytes a token's MAC covers, as KeyMint reads them: a zero version byte, the challenge,
// the user and authenticator IDs in the host's byte order, then the authenticator type and the
// timestamp big-endian.
std::vector<uint8_t> macInput(const Token& token);

// SharedSecretParameters' fields.
struct SecretParameters {
    std::vector<uint8_t> seed;
    std::vector<uint8_t> nonce;
    bool operator==(const SecretParameters& other) const {
        return seed == other.seed && nonce == other.nonce;
    }
};

// CKDF of `key` (AES-256) under `label` over `context`, 32 bytes out.
Mac ckdf(const Mac& key, const std::string& label, const std::vector<uint8_t>& context);
// HMAC-SHA256.
Mac hmacSha256(const Mac& key, const uint8_t* data, size_t size);
// `size` cryptographically secure random bytes.
void secureRandom(uint8_t* out, size_t size);
// A random value that is not 0 (0 means "none" for challenges and authenticator IDs).
int64_t randomNonZero();
// Milliseconds since boot, sleep included: the clock KeyMint compares token times with.
int64_t bootMillis();

class SharedHmac {
   public:
    SharedHmac() = default;
    // With parameters of its own already chosen, for tests.
    explicit SharedHmac(SecretParameters own) : mOwn(std::move(own)) {}
    // This party's parameters: no seed and a random 32-byte nonce, the same for the life of
    // the process.
    SecretParameters parameters();
    // Derives the shared key from every party's parameters and returns the sharing check
    // (HMAC of "Keymaster HMAC Verification"), which keystore2 compares across the parties.
    // Nothing when ours are missing or a nonce is not 32 bytes.
    std::optional<Mac> compute(const std::vector<SecretParameters>& all);
    // Fills the token's MAC. False before the key is agreed.
    bool sign(Token& token) const;
    // Whether the token's MAC is the shared key's. False before the key is agreed.
    bool verify(const Token& token) const;
    bool ready() const;

   private:
    mutable std::mutex mMutex;
    std::optional<SecretParameters> mOwn;
    std::optional<Mac> mKey;
};

// One user's finger.
struct Enrollment {
    bool enrolled = false;
    int64_t secureUserId = 0;
    int64_t authenticatorId = 0;
};

std::string encodeEnrollment(const Enrollment& enrollment);
std::optional<Enrollment> decodeEnrollment(const std::string& text);

// One file per user in `dir`, written whole to a new file and renamed over the old one.
class EnrollmentStore {
   public:
    explicit EnrollmentStore(std::string dir);
    Enrollment load(int32_t userId) const;
    bool save(int32_t userId, const Enrollment& enrollment) const;

   private:
    std::string pathOf(int32_t userId) const;
    std::string mDir;
};

// Whether an enrolment's gatekeeper token may enrol: signed with the shared key, from the
// password authenticator, for a challenge this HAL gave and has not revoked.
bool enrollTokenAccepted(const SharedHmac& hmac, const Token& token, const std::vector<int64_t>& challenges);

// The token for a touch while the authentication of `operationId` runs.
Token touchToken(const Enrollment& enrollment, int64_t operationId, int64_t nowMs);

// The UserAuthRequest a FingerprintTouch answers, when `frame` is one.
std::optional<uint64_t> decodeFingerprintTouch(const uint8_t* frame, size_t size);

}  // namespace dsa::fingerprint
