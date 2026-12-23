// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// dsa-audio: the guest's primary audio module, which plays the guest's sound on the host's
// default output device and records from its default capture device. It serves
// android.hardware.audio.core.IModule/default; the image's own audio service keeps the
// remote submix and Bluetooth modules, the configuration and the effects.
//
// Its outputs play the speakers of the host's output device, up to 7.1. It asks the host for
// them before it serves, and exits when the host says they changed: init starts it again, and
// audioserver with it, which reads the new ports. A module's ports cannot change while
// audioserver holds them, so this is the one way the framework learns new speakers.

#include <android/binder_manager.h>
#include <android/binder_process.h>

#include <cstdlib>
#include <string>
#include <utility>

#include "host_link.h"
#include "layout_watch.h"
#include "log.h"
#include "module.h"
#include "speaker_layout.h"

int main() {
    // A stream's commands are handled on its own thread; binder calls only set it up.
    ABinderProcess_setThreadPoolMaxThreadCount(4);
    ABinderProcess_startThreadPool();

    // The host's speakers, once; stereo when the host is not there yet. The watch below asks
    // again once it is.
    uint32_t layout = dsa::audio::kStereoMask;
    dsa::audio::UniqueFd host(dsa::audio::connectToHost());
    if (host.ok() && !dsa::audio::openLayoutWatch(host.get(), &layout)) {
        host.reset();
        layout = dsa::audio::kStereoMask;
    }
    auto module = ndk::SharedRefBase::make<dsa::audio::Module>(layout);
    const std::string instance = std::string(dsa::audio::Module::descriptor) + "/default";
    const binder_status_t status = AServiceManager_addService(module->asBinder().get(), instance.c_str());
    if (status != STATUS_OK) {
        AUDIO_LOGE("cannot register %s (status %d)", instance.c_str(), status);
        return EXIT_FAILURE;
    }
    AUDIO_LOGI("serving %s; sound goes to the host's audio port, on the speakers %#x", instance.c_str(),
               layout);
    dsa::audio::LayoutWatch watch(layout, std::move(host), dsa::audio::connectToHost,
                                  dsa::device_ports::systemPortNews(), [](uint32_t now) {
                                      AUDIO_LOGI("the host's output device now has the speakers %#x; "
                                                 "restarting so audioserver reads the new ports",
                                                 now);
                                      std::_Exit(EXIT_SUCCESS);
                                  });
    ABinderProcess_joinThreadPool();
    return EXIT_FAILURE;
}
