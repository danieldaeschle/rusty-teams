/*
 * Copyright 2026 LiveKit, Inc.
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

#include "livekit/mac_output_format_watcher.h"

#include <Block.h>
#include <dispatch/dispatch.h>

#include <utility>

#include "rtc_base/logging.h"

namespace livekit_ffi {

namespace {

constexpr AudioObjectPropertyAddress kDefaultOutputDevice = {
    kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyElementMain};

// AudioDeviceMac listens to the stream format; the nominal rate can change on its own, and the
// stream format follows it, so both are watched. A duplicate is filtered by the format compare.
constexpr AudioObjectPropertyAddress kFormatAddresses[] = {
    {kAudioDevicePropertyStreamFormat, kAudioDevicePropertyScopeOutput,
     kAudioObjectPropertyElementMain},
    {kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal,
     kAudioObjectPropertyElementMain},
};

// What the playout depends on. The nominal rate can be reported before the stream format follows.
struct Format {
  Float64 rate = 0;
  UInt32 channels = 0;
  Float64 nominal_rate = 0;

  bool operator==(const Format& other) const {
    return rate == other.rate && channels == other.channels &&
           nominal_rate == other.nominal_rate;
  }
};

AudioObjectID DefaultOutputDevice() {
  AudioObjectID device = kAudioObjectUnknown;
  UInt32 size = sizeof(device);
  if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &kDefaultOutputDevice, 0, nullptr,
                                 &size, &device) != noErr) {
    return kAudioObjectUnknown;
  }
  return device;
}

}  // namespace

// Everything but on_change and the queue is touched on the queue only.
struct MacOutputFormatWatcher::State {
  explicit State(std::function<void()> callback) : on_change(std::move(callback)) {
    queue = dispatch_queue_create("livekit.mac_output_format_watcher", DISPATCH_QUEUE_SERIAL);
    State* self = this;
    // This file is built without ARC: the listener blocks are copied to the heap here and
    // released in the destructor, so Remove gets the same block pointer as Add.
    format_block = Block_copy(^(UInt32, const AudioObjectPropertyAddress*) {
      self->OnFormatChanged();
    });
    default_block = Block_copy(^(UInt32, const AudioObjectPropertyAddress*) {
      self->OnDefaultDeviceChanged();
    });
  }

  ~State() {
    dispatch_sync(queue, ^{
      Unwatch();
    });
    // A listener call the HAL queued before the removal runs here, while the state still exists.
    // This relies on the HAL queueing no call after AudioObjectRemovePropertyListenerBlock has
    // returned, which CoreAudio does not document but which its listener model implies.
    dispatch_sync(queue, ^{});
    Block_release(format_block);
    Block_release(default_block);
    dispatch_release(queue);
  }

  void Watch(std::optional<AudioObjectID> requested) {
    // The same target again (InitPlayout, then StartPlayout) keeps the reference format: a
    // change between the two calls still counts.
    const bool same_target = requested.has_value()
                                 ? (!follow_default && device != kAudioObjectUnknown &&
                                    device == *requested)
                                 : follow_default;
    if (same_target) {
      return;
    }
    Unwatch();
    follow_default = !requested.has_value();
    if (follow_default) {
      OSStatus err = AudioObjectAddPropertyListenerBlock(
          kAudioObjectSystemObject, &kDefaultOutputDevice, queue, default_block);
      if (err != noErr) {
        RTC_LOG(LS_WARNING) << "MacOutputFormatWatcher: default device listener failed: " << err;
      }
    }
    WatchDevice(follow_default ? DefaultOutputDevice() : *requested);
  }

  void Unwatch() {
    UnwatchDevice();
    if (follow_default) {
      OSStatus err = AudioObjectRemovePropertyListenerBlock(
          kAudioObjectSystemObject, &kDefaultOutputDevice, queue, default_block);
      if (err != noErr) {
        RTC_LOG(LS_WARNING) << "MacOutputFormatWatcher: removing the default device listener "
                               "failed: "
                            << err;
      }
      follow_default = false;
    }
  }

  void WatchDevice(AudioObjectID new_device) {
    device = new_device;
    if (device == kAudioObjectUnknown) {
      return;
    }
    format = ReadFormat().value_or(Format{});
    for (const auto& address : kFormatAddresses) {
      OSStatus err = AudioObjectAddPropertyListenerBlock(device, &address, queue, format_block);
      if (err != noErr) {
        RTC_LOG(LS_WARNING) << "MacOutputFormatWatcher: format listener on device " << device
                            << " failed: " << err;
      }
    }
    RTC_LOG(LS_INFO) << "MacOutputFormatWatcher: watching output device " << device << " ("
                     << format.rate << " Hz, " << format.channels << " ch)";
  }

  void UnwatchDevice() {
    if (device == kAudioObjectUnknown) {
      return;
    }
    for (const auto& address : kFormatAddresses) {
      // Fails when the device is gone, and then it calls nothing any more either.
      OSStatus err = AudioObjectRemovePropertyListenerBlock(device, &address, queue, format_block);
      if (err != noErr) {
        RTC_LOG(LS_VERBOSE) << "MacOutputFormatWatcher: removing a listener from device "
                            << device << " failed: " << err;
      }
    }
    device = kAudioObjectUnknown;
  }

  // nullopt while the device cannot be read, for example in the middle of a profile switch.
  std::optional<Format> ReadFormat() const {
    AudioStreamBasicDescription description = {};
    UInt32 size = sizeof(description);
    if (AudioObjectGetPropertyData(device, &kFormatAddresses[0], 0, nullptr, &size,
                                   &description) != noErr) {
      return std::nullopt;
    }
    Float64 nominal_rate = 0;
    size = sizeof(nominal_rate);
    if (AudioObjectGetPropertyData(device, &kFormatAddresses[1], 0, nullptr, &size,
                                   &nominal_rate) != noErr) {
      return std::nullopt;
    }
    return Format{description.mSampleRate, description.mChannelsPerFrame, nominal_rate};
  }

  void OnFormatChanged() {
    if (device == kAudioObjectUnknown) {
      return;  // Queued before Stop or a device change.
    }
    std::optional<Format> current = ReadFormat();
    if (!current.has_value() || *current == format) {
      return;  // Unreadable now: the next notification of the switch reads it again.
    }
    RTC_LOG(LS_INFO) << "MacOutputFormatWatcher: output device " << device << " changed from "
                     << format.rate << " Hz, " << format.channels << " ch (nominal "
                     << format.nominal_rate << ") to " << current->rate << " Hz, "
                     << current->channels << " ch (nominal " << current->nominal_rate << ")";
    format = *current;
    on_change();
  }

  // AudioDeviceMac restarts the playout on the new default device itself
  // (HandleDefaultOutputDeviceChange); only the watched device moves along.
  void OnDefaultDeviceChanged() {
    if (!follow_default) {
      return;
    }
    UnwatchDevice();
    WatchDevice(DefaultOutputDevice());
  }

  const std::function<void()> on_change;
  dispatch_queue_t queue = nullptr;
  AudioObjectPropertyListenerBlock format_block = nullptr;
  AudioObjectPropertyListenerBlock default_block = nullptr;

  bool follow_default = false;
  AudioObjectID device = kAudioObjectUnknown;
  Format format;
};

MacOutputFormatWatcher::MacOutputFormatWatcher(std::function<void()> on_change)
    : state_(std::make_unique<State>(std::move(on_change))) {}

MacOutputFormatWatcher::~MacOutputFormatWatcher() = default;

void MacOutputFormatWatcher::Watch(std::optional<AudioObjectID> device) {
  State* state = state_.get();
  dispatch_sync(state->queue, ^{
    state->Watch(device);
  });
}

void MacOutputFormatWatcher::Stop() {
  State* state = state_.get();
  dispatch_sync(state->queue, ^{
    state->Unwatch();
  });
}

}  // namespace livekit_ffi
