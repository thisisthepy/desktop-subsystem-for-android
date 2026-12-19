// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The fingerprint HAL's rules: KeyMint's shared HMAC key and the tokens signed with it, against
// values computed apart from this code (Python's cryptography package, following KeyMint's own
// derivation); the gatekeeper token an enrolment needs; each user's finger on disk; and the
// host's FingerprintTouch. The binder service needs the NDK, so it is not built here.

#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

#include "control.pb.h"
#include "fingerprint_core.h"
#include "test_main.h"

using namespace dsa::fingerprint;

namespace {

std::string hex(const uint8_t* data, size_t size) {
    static const char* digits = "0123456789abcdef";
    std::string out;
    for (size_t i = 0; i < size; ++i) {
        out += digits[data[i] >> 4];
        out += digits[data[i] & 15];
    }
    return out;
}

SecretParameters party(uint8_t fill) {
    SecretParameters parameters;
    parameters.nonce.assign(32, fill);
    return parameters;
}

// A key agreed by this HAL (0x01 nonce) and KeyMint (0x02 nonce).
void agree(SharedHmac& hmac) {
    hmac.compute({party(1), party(2)});
}

Token sample() {
    Token token;
    token.challenge = 0x1122334455667788;
    token.userId = 42;
    token.authenticatorId = -7;
    token.authenticatorType = kAuthenticatorFingerprint;
    token.timestampMs = 123456;
    return token;
}

}  // namespace

TEST(fr36_the_fingerprint_hal_agrees_keymints_shared_hmac_key) {
    SharedHmac hmac(party(1));
    const auto check = hmac.compute({party(1), party(2)});
    EXPECT_TRUE(check.has_value());
    EXPECT_EQ(hex(check->data(), check->size()),
              std::string("1bbd4131d03b38d11db5820fce470df71399c8f41103ede7b9ceca7c7ca4ba93"));
    EXPECT_TRUE(hmac.ready());
}

TEST(fr36_a_shared_secret_without_this_hals_parameters_is_refused) {
    SharedHmac hmac(party(1));
    EXPECT_TRUE(!hmac.compute({party(2), party(3)}).has_value());
    SecretParameters shortNonce;
    shortNonce.nonce.assign(16, 1);
    EXPECT_TRUE(!hmac.compute({party(1), shortNonce}).has_value());
    EXPECT_TRUE(!hmac.ready());
    Token token = sample();
    EXPECT_TRUE(!hmac.sign(token));
}

TEST(fr36_a_fingerprint_token_is_signed_as_keymint_checks_it) {
    const std::vector<uint8_t> input = macInput(sample());
    // The challenge and IDs in the host's byte order (little-endian on every guest), the type
    // and the time big-endian.
    EXPECT_EQ(hex(input.data(), input.size()),
              std::string("0088776655443322112a00000000000000f9ffffffffffffff00000002000000000001e240"));
    SharedHmac hmac(party(1));
    agree(hmac);
    Token token = sample();
    EXPECT_TRUE(hmac.sign(token));
    EXPECT_EQ(hex(token.mac.data(), token.mac.size()),
              std::string("9888912d2dd10308ff84bbe2e7ed8bbb2335867013ced7117517aab8154d4e14"));
    EXPECT_TRUE(hmac.verify(token));
    token.timestampMs += 1;
    EXPECT_TRUE(!hmac.verify(token));
}

TEST(fr36_an_enrolment_needs_the_gatekeepers_token_for_a_challenge_given) {
    SharedHmac hmac(party(1));
    agree(hmac);
    Token token = sample();
    token.authenticatorType = kAuthenticatorPassword;
    token.challenge = 99;
    hmac.sign(token);
    EXPECT_TRUE(enrollTokenAccepted(hmac, token, {5, 99}));
    // A challenge this HAL never gave, or revoked.
    EXPECT_TRUE(!enrollTokenAccepted(hmac, token, {5}));
    // Another authenticator's token.
    Token fingerprint = token;
    fingerprint.authenticatorType = kAuthenticatorFingerprint;
    hmac.sign(fingerprint);
    EXPECT_TRUE(!enrollTokenAccepted(hmac, fingerprint, {99}));
    // A token signed with another key.
    Token forged = token;
    forged.mac.assign(32, 0);
    EXPECT_TRUE(!enrollTokenAccepted(hmac, forged, {99}));
}

TEST(fr36_a_touch_answers_the_authentication_with_the_users_ids) {
    Enrollment enrollment;
    enrollment.enrolled = true;
    enrollment.secureUserId = 1234;
    enrollment.authenticatorId = 5678;
    const Token token = touchToken(enrollment, 77, 1000);
    EXPECT_EQ(token.challenge, 77);
    EXPECT_EQ(token.userId, 1234);
    EXPECT_EQ(token.authenticatorId, 5678);
    EXPECT_EQ(token.authenticatorType, kAuthenticatorFingerprint);
    EXPECT_EQ(token.timestampMs, 1000);
}

TEST(fr36_each_users_finger_outlives_the_hal) {
    char dir[] = "/tmp/dsa-fingerprint-XXXXXX";
    EXPECT_TRUE(mkdtemp(dir) != nullptr);
    EnrollmentStore store(dir);
    EXPECT_TRUE(!store.load(0).enrolled);
    Enrollment enrollment;
    enrollment.enrolled = true;
    enrollment.secureUserId = -3;
    enrollment.authenticatorId = 9;
    EXPECT_TRUE(store.save(0, enrollment));
    const Enrollment loaded = store.load(0);
    EXPECT_TRUE(loaded.enrolled);
    EXPECT_EQ(loaded.secureUserId, -3);
    EXPECT_EQ(loaded.authenticatorId, 9);
    EXPECT_TRUE(!store.load(10).enrolled);
    EXPECT_TRUE(!decodeEnrollment("enrolled 2\nsecure_user_id 1\nauthenticator_id 1\n").has_value());
    EXPECT_TRUE(!decodeEnrollment("enrolled 1\n").has_value());
    if (std::system((std::string("rm -rf ") + dir).c_str()) != 0) {
        std::fprintf(stderr, "  %s was left\n", dir);
    }
}

TEST(fr36_the_hosts_fingerprint_touch_decodes) {
    ::dsa::control::v1::Envelope envelope;
    envelope.mutable_fingerprint_touch()->set_request_id(31);
    const std::string bytes = envelope.SerializeAsString();
    const auto request = decodeFingerprintTouch(reinterpret_cast<const uint8_t*>(bytes.data()), bytes.size());
    EXPECT_TRUE(request.has_value());
    EXPECT_EQ(*request, 31u);
    ::dsa::control::v1::Envelope other;
    other.mutable_power_state()->set_ac_online(true);
    const std::string otherBytes = other.SerializeAsString();
    EXPECT_TRUE(!decodeFingerprintTouch(reinterpret_cast<const uint8_t*>(otherBytes.data()), otherBytes.size())
                     .has_value());
}

int main() {
    return ::dsa::test::runAll();
}
