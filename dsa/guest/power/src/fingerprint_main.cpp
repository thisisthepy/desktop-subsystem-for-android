// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// dsa-fingerprint: the guest's fingerprint HAL. Its one finger is the host's owner check
// (Windows Hello, Touch ID or the login password, polkit): an app's biometric prompt succeeds
// when the host says its owner confirmed it is them, with a token KeyMint takes.

#include <android/binder_manager.h>
#include <android/binder_process.h>

#include <csignal>
#include <memory>
#include <string>

#include "channel_client.h"
#include "fingerprint_service.h"
#include "log.h"

using namespace dsa::fingerprint;
using dsa::guest::ChannelClient;

namespace {

// Each user's finger, in the folder dsa-fingerprint.rc makes.
const char* const kDataDir = "/data/vendor/dsa_fingerprint";

bool serve(const ndk::SpAIBinder& binder, const std::string& instance) {
    const binder_status_t status = AServiceManager_addService(binder.get(), instance.c_str());
    if (status != STATUS_OK) {
        POWER_LOGE("cannot register %s with the service manager (status %d)", instance.c_str(), status);
        return false;
    }
    POWER_LOGI("serving %s", instance.c_str());
    return true;
}

}  // namespace

int main() {
    signal(SIGPIPE, SIG_IGN);

    auto hmac = std::make_shared<SharedHmac>();
    auto fingerprint = ndk::SharedRefBase::make<Fingerprint>(hmac, EnrollmentStore(kDataDir));
    auto secret = ndk::SharedRefBase::make<SharedSecret>(hmac);

    // The host's FingerprintTouch is the only frame the HAL acts on.
    ChannelClient channel(
        [&fingerprint](const std::vector<uint8_t>& frame) {
            if (const auto request = decodeFingerprintTouch(frame.data(), frame.size())) {
                fingerprint->touched(*request);
            }
        },
        [] {});

    ABinderProcess_setThreadPoolMaxThreadCount(2);
    ABinderProcess_startThreadPool();

    // The shared secret party first: keystore2 waits for every one the manifest declares, at
    // boot, and the key it agrees is what the fingerprint tokens are signed with.
    if (!serve(secret->asBinder(), std::string(SharedSecret::descriptor) + "/fingerprint") ||
        !serve(fingerprint->asBinder(), std::string(Fingerprint::descriptor) + "/default")) {
        return 1;
    }

    channel.start();
    ABinderProcess_joinThreadPool();
    return 1;
}
