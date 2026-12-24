#pragma once

#if defined(WEBRTC_WIN)

#include <windows.h>

#include <audioclient.h>
#include <mmdeviceapi.h>
#include <wrl/client.h>

#include <atomic>
#include <cstdint>
#include <optional>
#include <string>
#include <thread>

#include "modules/audio_device/include/audio_device_defines.h"
#include "rtc_base/synchronization/mutex.h"
#include "rtc_base/thread_annotations.h"

namespace livekit_ffi {

// Plays the call through a shared-mode stream that Windows converts to the device's own format.
// AdmProxy uses it only when the platform ADM cannot open the device (ADR 0078).
//
// Init, Start, Stop and the destructor belong to one thread, which must be in the COM
// multithreaded apartment. SetTransport may run at any time.
class WinConvertedPlayout {
 public:
  WinConvertedPlayout() = default;
  ~WinConvertedPlayout();

  WinConvertedPlayout(const WinConvertedPlayout&) = delete;
  WinConvertedPlayout& operator=(const WinConvertedPlayout&) = delete;

  // The source of the call audio. Once this returns, the old transport is no longer called.
  void SetTransport(webrtc::AudioTransport* transport);

  // Opens the endpoint with this ID, or the default output device when it is nullopt.
  bool Init(const std::optional<std::string>& endpoint_id);
  bool Start();
  void Stop();

  bool initialized() const { return client_ != nullptr; }
  // False once the render thread ended by itself, so that the caller starts it again.
  bool playing() const { return running_; }
  uint16_t delay_ms() const { return delay_ms_; }

 private:
  HRESULT Open(const std::optional<std::string>& endpoint_id);
  void Run();
  // Fills all free space in the endpoint buffer, in 10 ms blocks.
  HRESULT Render();

  webrtc::Mutex transport_mutex_;
  webrtc::AudioTransport* transport_ RTC_GUARDED_BY(transport_mutex_) = nullptr;

  // Set by Init, released by Stop once the render thread is gone.
  Microsoft::WRL::ComPtr<IAudioClient> client_;
  Microsoft::WRL::ComPtr<IAudioRenderClient> render_;
  HANDLE ready_event_ = nullptr;
  HANDLE stop_event_ = nullptr;
  UINT32 buffer_frames_ = 0;
  int latency_ms_ = 0;

  std::thread thread_;
  std::atomic<bool> running_{false};
  std::atomic<uint16_t> delay_ms_{0};
};

}  // namespace livekit_ffi

#endif  // defined(WEBRTC_WIN)
