// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "fingerprint_service.h"

#include <algorithm>
#include <utility>

#include "log.h"

namespace dsa::fingerprint {

namespace {

constexpr int32_t kSensorId = 0;

Token tokenOf(const keymaster::HardwareAuthToken& hat) {
    Token token;
    token.challenge = hat.challenge;
    token.userId = hat.userId;
    token.authenticatorId = hat.authenticatorId;
    token.authenticatorType = static_cast<int32_t>(hat.authenticatorType);
    token.timestampMs = hat.timestamp.milliSeconds;
    token.mac = hat.mac;
    return token;
}

keymaster::HardwareAuthToken hatOf(const Token& token) {
    keymaster::HardwareAuthToken hat;
    hat.challenge = token.challenge;
    hat.userId = token.userId;
    hat.authenticatorId = token.authenticatorId;
    hat.authenticatorType = static_cast<keymaster::HardwareAuthenticatorType>(token.authenticatorType);
    hat.timestamp.milliSeconds = token.timestampMs;
    hat.mac = token.mac;
    return hat;
}

// Ends an authentication when the framework cancels it.
class CancellationSignal : public common::BnCancellationSignal {
   public:
    CancellationSignal(std::weak_ptr<Session> session, uint64_t generation)
        : mSession(std::move(session)), mGeneration(generation) {}
    ndk::ScopedAStatus cancel() override {
        if (auto session = mSession.lock()) {
            session->cancelled(mGeneration);
        }
        return ndk::ScopedAStatus::ok();
    }

   private:
    std::weak_ptr<Session> mSession;
    uint64_t mGeneration;
};

}  // namespace

SharedSecret::SharedSecret(std::shared_ptr<SharedHmac> hmac) : mHmac(std::move(hmac)) {}

ndk::ScopedAStatus SharedSecret::getSharedSecretParameters(sharedsecret::SharedSecretParameters* out) {
    const SecretParameters own = mHmac->parameters();
    out->seed = own.seed;
    out->nonce = own.nonce;
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus SharedSecret::computeSharedSecret(const std::vector<sharedsecret::SharedSecretParameters>& params,
                                                     std::vector<uint8_t>* out) {
    std::vector<SecretParameters> all;
    for (const auto& party : params) {
        all.push_back(SecretParameters{party.seed, party.nonce});
    }
    const std::optional<Mac> check = mHmac->compute(all);
    if (!check) {
        POWER_LOGE("the shared secret parameters do not hold this HAL's, or a nonce is not 32 bytes");
        return ndk::ScopedAStatus::fromServiceSpecificError(-38 /* KeyMint's INVALID_ARGUMENT */);
    }
    out->assign(check->begin(), check->end());
    POWER_LOGI("agreed KeyMint's shared HMAC key with %zu parties", params.size());
    return ndk::ScopedAStatus::ok();
}

Fingerprint::Fingerprint(std::shared_ptr<SharedHmac> hmac, EnrollmentStore store)
    : mHmac(std::move(hmac)), mStore(std::move(store)) {}

ndk::ScopedAStatus Fingerprint::getSensorProps(std::vector<fp::SensorProps>* out) {
    fp::SensorProps props;
    props.commonProps.sensorId = kSensorId;
    props.commonProps.sensorStrength = common::SensorStrength::STRONG;
    props.commonProps.maxEnrollmentsPerUser = 1;
    common::ComponentInfo component;
    component.componentId = "dsa-host-owner-check";
    component.hardwareVersion = "";
    component.firmwareVersion = "";
    component.serialNumber = "";
    component.softwareVersion = "1";
    props.commonProps.componentInfo = {component};
    props.sensorType = fp::FingerprintSensorType::REAR;
    props.supportsNavigationGestures = false;
    props.supportsDetectInteraction = false;
    props.halHandlesDisplayTouches = false;
    props.halControlsIllumination = false;
    out->assign(1, props);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Fingerprint::createSession(int32_t sensorId, int32_t userId,
                                              const std::shared_ptr<fp::ISessionCallback>& callback,
                                              std::shared_ptr<fp::ISession>* out) {
    if (sensorId != kSensorId || callback == nullptr) {
        return ndk::ScopedAStatus::fromExceptionCode(EX_ILLEGAL_ARGUMENT);
    }
    auto session = ndk::SharedRefBase::make<Session>(userId, callback, mHmac, mStore);
    {
        std::lock_guard<std::mutex> lock(mMutex);
        mSession = session;
    }
    *out = session;
    return ndk::ScopedAStatus::ok();
}

void Fingerprint::touched(uint64_t requestId) {
    std::shared_ptr<Session> session;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        session = mSession.lock();
    }
    if (session == nullptr) {
        POWER_LOGW("the host's owner check %llu came with no session open",
                   static_cast<unsigned long long>(requestId));
        return;
    }
    session->touched(requestId);
}

Session::Session(int32_t userId, std::shared_ptr<fp::ISessionCallback> callback, std::shared_ptr<SharedHmac> hmac,
                 const EnrollmentStore& store)
    : mUserId(userId), mCallback(std::move(callback)), mHmac(std::move(hmac)), mStore(store) {}

std::shared_ptr<common::ICancellationSignal> Session::signalFor(uint64_t generation) {
    // The signal holds the session weakly: a session the framework closed is not kept for it.
    return ndk::SharedRefBase::make<CancellationSignal>(std::weak_ptr<Session>(ref<Session>()), generation);
}

ndk::ScopedAStatus Session::generateChallenge() {
    const int64_t challenge = randomNonZero();
    {
        std::lock_guard<std::mutex> lock(mMutex);
        mChallenges.push_back(challenge);
    }
    mCallback->onChallengeGenerated(challenge);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::revokeChallenge(int64_t challenge) {
    {
        std::lock_guard<std::mutex> lock(mMutex);
        mChallenges.erase(std::remove(mChallenges.begin(), mChallenges.end(), challenge), mChallenges.end());
    }
    mCallback->onChallengeRevoked(challenge);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::enroll(const keymaster::HardwareAuthToken& hat,
                                   std::shared_ptr<common::ICancellationSignal>* out) {
    uint64_t generation;
    bool accepted;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        generation = ++mGeneration;
        accepted = enrollTokenAccepted(*mHmac, tokenOf(hat), mChallenges);
    }
    *out = signalFor(generation);
    Enrollment enrollment = mStore.load(mUserId);
    if (!accepted) {
        POWER_LOGE("refused an enrolment for user %d: its token is not the gatekeeper's for a challenge given here",
                   mUserId);
        mCallback->onError(fp::Error::UNABLE_TO_PROCESS, 0);
        return ndk::ScopedAStatus::ok();
    }
    if (enrollment.enrolled) {
        // The one finger is the host's sign-in; there is no second.
        mCallback->onError(fp::Error::NO_SPACE, 0);
        return ndk::ScopedAStatus::ok();
    }
    enrollment.enrolled = true;
    enrollment.secureUserId = hat.userId;
    enrollment.authenticatorId = randomNonZero();
    if (!mStore.save(mUserId, enrollment)) {
        POWER_LOGE("cannot keep user %d's finger", mUserId);
        mCallback->onError(fp::Error::UNABLE_TO_PROCESS, 0);
        return ndk::ScopedAStatus::ok();
    }
    POWER_LOGI("enrolled user %d: the host's sign-in is their finger", mUserId);
    mCallback->onEnrollmentProgress(kEnrollmentId, 0);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::authenticate(int64_t operationId, std::shared_ptr<common::ICancellationSignal>* out) {
    const Enrollment enrollment = mStore.load(mUserId);
    uint64_t generation;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        generation = ++mGeneration;
        mOperation = enrollment.enrolled ? std::optional<int64_t>(operationId) : std::nullopt;
    }
    *out = signalFor(generation);
    if (!enrollment.enrolled) {
        mCallback->onError(fp::Error::UNABLE_TO_PROCESS, 0);
        return ndk::ScopedAStatus::ok();
    }
    // Nothing more until the host's owner check answers (touched) or the framework cancels.
    POWER_LOGI("authenticating user %d: waiting for the host's owner check", mUserId);
    return ndk::ScopedAStatus::ok();
}

void Session::touched(uint64_t requestId) {
    std::optional<int64_t> operation;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        operation = mOperation;
        mOperation.reset();
    }
    if (!operation) {
        POWER_LOGW("the host's owner check %llu came while no authentication runs",
                   static_cast<unsigned long long>(requestId));
        return;
    }
    const Enrollment enrollment = mStore.load(mUserId);
    Token token = touchToken(enrollment, *operation, bootMillis());
    if (!enrollment.enrolled || !mHmac->sign(token)) {
        POWER_LOGE("cannot answer the host's owner check %llu: %s", static_cast<unsigned long long>(requestId),
                   enrollment.enrolled ? "KeyMint's shared HMAC key was never agreed" : "the user has no finger");
        mCallback->onError(fp::Error::HW_UNAVAILABLE, 0);
        return;
    }
    mCallback->onAcquired(fp::AcquiredInfo::GOOD, 0);
    mCallback->onAuthenticationSucceeded(kEnrollmentId, hatOf(token));
}

void Session::cancelled(uint64_t generation) {
    {
        std::lock_guard<std::mutex> lock(mMutex);
        if (generation != mGeneration) {
            return;
        }
        mOperation.reset();
    }
    mCallback->onError(fp::Error::CANCELED, 0);
}

ndk::ScopedAStatus Session::detectInteraction(std::shared_ptr<common::ICancellationSignal>* out) {
    uint64_t generation;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        generation = ++mGeneration;
    }
    *out = signalFor(generation);
    // The sensor reports no touch without the owner check (supportsDetectInteraction is false).
    mCallback->onError(fp::Error::UNABLE_TO_PROCESS, 0);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::enumerateEnrollments() {
    const Enrollment enrollment = mStore.load(mUserId);
    mCallback->onEnrollmentsEnumerated(enrollment.enrolled ? std::vector<int32_t>{kEnrollmentId}
                                                           : std::vector<int32_t>{});
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::removeEnrollments(const std::vector<int32_t>& enrollmentIds) {
    Enrollment enrollment = mStore.load(mUserId);
    std::vector<int32_t> removed;
    if (enrollment.enrolled &&
        std::find(enrollmentIds.begin(), enrollmentIds.end(), kEnrollmentId) != enrollmentIds.end()) {
        enrollment.enrolled = false;
        if (!mStore.save(mUserId, enrollment)) {
            mCallback->onError(fp::Error::UNABLE_TO_REMOVE, 0);
            return ndk::ScopedAStatus::ok();
        }
        removed.push_back(kEnrollmentId);
    }
    mCallback->onEnrollmentsRemoved(removed);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::getAuthenticatorId() {
    const Enrollment enrollment = mStore.load(mUserId);
    mCallback->onAuthenticatorIdRetrieved(enrollment.enrolled ? enrollment.authenticatorId : 0);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::invalidateAuthenticatorId() {
    Enrollment enrollment = mStore.load(mUserId);
    enrollment.authenticatorId = randomNonZero();
    if (!mStore.save(mUserId, enrollment)) {
        POWER_LOGE("cannot keep user %d's new authenticator ID", mUserId);
    }
    mCallback->onAuthenticatorIdInvalidated(enrollment.authenticatorId);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::resetLockout(const keymaster::HardwareAuthToken& hat) {
    // The HAL never locks out: the host's own sign-in counts the failed attempts.
    if (!mHmac->verify(tokenOf(hat))) {
        mCallback->onError(fp::Error::UNABLE_TO_PROCESS, 0);
        return ndk::ScopedAStatus::ok();
    }
    mCallback->onLockoutCleared();
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::close() {
    {
        std::lock_guard<std::mutex> lock(mMutex);
        mOperation.reset();
        mChallenges.clear();
    }
    mCallback->onSessionClosed();
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::onPointerDown(int32_t, int32_t, int32_t, float, float) {
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::onPointerUp(int32_t) {
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::onUiReady() {
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::authenticateWithContext(int64_t operationId, const common::OperationContext&,
                                                    std::shared_ptr<common::ICancellationSignal>* out) {
    return authenticate(operationId, out);
}

ndk::ScopedAStatus Session::enrollWithContext(const keymaster::HardwareAuthToken& hat, const common::OperationContext&,
                                              std::shared_ptr<common::ICancellationSignal>* out) {
    return enroll(hat, out);
}

ndk::ScopedAStatus Session::detectInteractionWithContext(const common::OperationContext&,
                                                         std::shared_ptr<common::ICancellationSignal>* out) {
    return detectInteraction(out);
}

ndk::ScopedAStatus Session::onPointerDownWithContext(const fp::PointerContext&) {
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::onPointerUpWithContext(const fp::PointerContext&) {
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::onContextChanged(const common::OperationContext&) {
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::onPointerCancelWithContext(const fp::PointerContext&) {
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Session::setIgnoreDisplayTouches(bool) {
    return ndk::ScopedAStatus::ok();
}

}  // namespace dsa::fingerprint
