// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// dsa-fingerprint's binder services: the fingerprint HAL (IFingerprint/default, one strong
// sensor whose one finger is the host's owner check) and its party in KeyMint's shared secret
// (ISharedSecret/fingerprint). The sensor touches nothing on its own: an authentication waits
// until the host says its owner confirmed it is them (touched()), and nothing else ends it but
// the framework cancelling it.

#pragma once

#include <aidl/android/hardware/biometrics/common/BnCancellationSignal.h>
#include <aidl/android/hardware/biometrics/fingerprint/BnFingerprint.h>
#include <aidl/android/hardware/biometrics/fingerprint/BnSession.h>
#include <aidl/android/hardware/biometrics/fingerprint/ISessionCallback.h>
#include <aidl/android/hardware/security/sharedsecret/BnSharedSecret.h>

#include <memory>
#include <mutex>
#include <optional>
#include <vector>

#include "fingerprint_core.h"

namespace dsa::fingerprint {

namespace common = ::aidl::android::hardware::biometrics::common;
namespace fp = ::aidl::android::hardware::biometrics::fingerprint;
namespace keymaster = ::aidl::android::hardware::keymaster;
namespace sharedsecret = ::aidl::android::hardware::security::sharedsecret;

class SharedSecret : public sharedsecret::BnSharedSecret {
   public:
    explicit SharedSecret(std::shared_ptr<SharedHmac> hmac);
    ndk::ScopedAStatus getSharedSecretParameters(sharedsecret::SharedSecretParameters* out) override;
    ndk::ScopedAStatus computeSharedSecret(const std::vector<sharedsecret::SharedSecretParameters>& params,
                                           std::vector<uint8_t>* out) override;

   private:
    std::shared_ptr<SharedHmac> mHmac;
};

class Session;

class Fingerprint : public fp::BnFingerprint {
   public:
    Fingerprint(std::shared_ptr<SharedHmac> hmac, EnrollmentStore store);
    ndk::ScopedAStatus getSensorProps(std::vector<fp::SensorProps>* out) override;
    ndk::ScopedAStatus createSession(int32_t sensorId, int32_t userId,
                                     const std::shared_ptr<fp::ISessionCallback>& callback,
                                     std::shared_ptr<fp::ISession>* out) override;

    // The host's owner confirmed it is them for request `requestId`: the authentication that
    // runs, if one does, succeeds.
    void touched(uint64_t requestId);

   private:
    std::shared_ptr<SharedHmac> mHmac;
    EnrollmentStore mStore;
    std::mutex mMutex;
    // The framework keeps one session open at a time.
    std::weak_ptr<Session> mSession;
};

class Session : public fp::BnSession {
   public:
    Session(int32_t userId, std::shared_ptr<fp::ISessionCallback> callback, std::shared_ptr<SharedHmac> hmac,
            const EnrollmentStore& store);

    ndk::ScopedAStatus generateChallenge() override;
    ndk::ScopedAStatus revokeChallenge(int64_t challenge) override;
    ndk::ScopedAStatus enroll(const keymaster::HardwareAuthToken& hat,
                              std::shared_ptr<common::ICancellationSignal>* out) override;
    ndk::ScopedAStatus authenticate(int64_t operationId, std::shared_ptr<common::ICancellationSignal>* out) override;
    ndk::ScopedAStatus detectInteraction(std::shared_ptr<common::ICancellationSignal>* out) override;
    ndk::ScopedAStatus enumerateEnrollments() override;
    ndk::ScopedAStatus removeEnrollments(const std::vector<int32_t>& enrollmentIds) override;
    ndk::ScopedAStatus getAuthenticatorId() override;
    ndk::ScopedAStatus invalidateAuthenticatorId() override;
    ndk::ScopedAStatus resetLockout(const keymaster::HardwareAuthToken& hat) override;
    ndk::ScopedAStatus close() override;
    ndk::ScopedAStatus onPointerDown(int32_t pointerId, int32_t x, int32_t y, float minor, float major) override;
    ndk::ScopedAStatus onPointerUp(int32_t pointerId) override;
    ndk::ScopedAStatus onUiReady() override;
    ndk::ScopedAStatus authenticateWithContext(int64_t operationId, const common::OperationContext& context,
                                               std::shared_ptr<common::ICancellationSignal>* out) override;
    ndk::ScopedAStatus enrollWithContext(const keymaster::HardwareAuthToken& hat,
                                         const common::OperationContext& context,
                                         std::shared_ptr<common::ICancellationSignal>* out) override;
    ndk::ScopedAStatus detectInteractionWithContext(const common::OperationContext& context,
                                                    std::shared_ptr<common::ICancellationSignal>* out) override;
    ndk::ScopedAStatus onPointerDownWithContext(const fp::PointerContext& context) override;
    ndk::ScopedAStatus onPointerUpWithContext(const fp::PointerContext& context) override;
    ndk::ScopedAStatus onContextChanged(const common::OperationContext& context) override;
    ndk::ScopedAStatus onPointerCancelWithContext(const fp::PointerContext& context) override;
    ndk::ScopedAStatus setIgnoreDisplayTouches(bool shouldIgnore) override;

    void touched(uint64_t requestId);
    // The framework cancelled the authentication `generation` started.
    void cancelled(uint64_t generation);

   private:
    std::shared_ptr<common::ICancellationSignal> signalFor(uint64_t generation);

    const int32_t mUserId;
    const std::shared_ptr<fp::ISessionCallback> mCallback;
    const std::shared_ptr<SharedHmac> mHmac;
    const EnrollmentStore mStore;
    std::mutex mMutex;
    std::vector<int64_t> mChallenges;
    // The authentication that runs, and which one: a cancel for an older one does nothing.
    std::optional<int64_t> mOperation;
    uint64_t mGeneration = 0;
};

}  // namespace dsa::fingerprint
