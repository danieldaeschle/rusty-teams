#include "livekit/win_converted_playout.h"

#if defined(WEBRTC_WIN)

#include <avrt.h>

#include "rtc_base/logging.h"
#include "rtc_base/string_utils.h"

namespace livekit_ffi {

namespace {

constexpr DWORD kSampleRate = 48000;
constexpr WORD kChannels = 2;
constexpr WORD kBytesPerFrame = kChannels * sizeof(int16_t);
constexpr UINT32 kFramesPer10Ms = kSampleRate / 100;
constexpr DWORD kEventTimeoutMs = 500;
constexpr REFERENCE_TIME kHnsPerMs = 10000;

}  // namespace

WinConvertedPlayout::~WinConvertedPlayout() {
  Stop();
}

void WinConvertedPlayout::SetTransport(webrtc::AudioTransport* transport) {
  webrtc::MutexLock lock(&transport_mutex_);
  transport_ = transport;
}

bool WinConvertedPlayout::Init(const std::optional<std::string>& endpoint_id) {
  if (initialized()) {
    return true;
  }
  const HRESULT hr = Open(endpoint_id);
  if (FAILED(hr)) {
    RTC_LOG(LS_ERROR) << "WinConvertedPlayout: opening the output failed, hr=0x"
                      << webrtc::ToHex(hr);
    Stop();
    return false;
  }
  return true;
}

HRESULT WinConvertedPlayout::Open(const std::optional<std::string>& endpoint_id) {
  Microsoft::WRL::ComPtr<IMMDeviceEnumerator> enumerator;
  HRESULT hr = CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                                IID_PPV_ARGS(&enumerator));
  if (FAILED(hr)) return hr;

  Microsoft::WRL::ComPtr<IMMDevice> device;
  hr = endpoint_id.has_value()
           ? enumerator->GetDevice(webrtc::ToUtf16(*endpoint_id).c_str(), &device)
           : enumerator->GetDefaultAudioEndpoint(eRender, eConsole, &device);
  if (FAILED(hr)) return hr;

  hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                        reinterpret_cast<void**>(client_.ReleaseAndGetAddressOf()));
  if (FAILED(hr)) return hr;

  WAVEFORMATEX format = {};
  format.wFormatTag = WAVE_FORMAT_PCM;
  format.nChannels = kChannels;
  format.nSamplesPerSec = kSampleRate;
  format.wBitsPerSample = 16;
  format.nBlockAlign = kBytesPerFrame;
  format.nAvgBytesPerSec = kSampleRate * kBytesPerFrame;
  // Without AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY Windows uses its higher-quality resampler,
  // as for our microphone (mic_windows.rs).
  hr = client_->Initialize(
      AUDCLNT_SHAREMODE_SHARED,
      AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, 0, 0, &format,
      nullptr);
  if (FAILED(hr)) return hr;

  hr = client_->GetBufferSize(&buffer_frames_);
  if (FAILED(hr)) return hr;
  // Render() writes whole 10 ms blocks; a smaller buffer would stay silent.
  if (buffer_frames_ < kFramesPer10Ms) return AUDCLNT_E_BUFFER_SIZE_ERROR;
  hr = client_->GetService(IID_PPV_ARGS(render_.ReleaseAndGetAddressOf()));
  if (FAILED(hr)) return hr;

  ready_event_ = CreateEventW(nullptr, FALSE, FALSE, nullptr);
  if (!ready_event_) return HRESULT_FROM_WIN32(GetLastError());
  stop_event_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (!stop_event_) return HRESULT_FROM_WIN32(GetLastError());
  hr = client_->SetEventHandle(ready_event_);
  if (FAILED(hr)) return hr;

  REFERENCE_TIME latency = 0;
  client_->GetStreamLatency(&latency);
  latency_ms_ = static_cast<int>(latency / kHnsPerMs);
  return S_OK;
}

bool WinConvertedPlayout::Start() {
  if (!initialized()) {
    return false;
  }
  if (playing()) {
    return true;
  }
  HRESULT hr = S_OK;
  if (thread_.joinable()) {
    // The last render thread ended early. Empty the stream before it starts again.
    thread_.join();
    client_->Stop();
    hr = client_->Reset();
  }
  // The engine needs a filled buffer at the start, or it plays a glitch first.
  BYTE* data = nullptr;
  if (SUCCEEDED(hr)) {
    hr = render_->GetBuffer(buffer_frames_, &data);
  }
  if (SUCCEEDED(hr)) {
    hr = render_->ReleaseBuffer(buffer_frames_, AUDCLNT_BUFFERFLAGS_SILENT);
  }
  if (SUCCEEDED(hr)) {
    hr = client_->Start();
  }
  if (FAILED(hr)) {
    RTC_LOG(LS_ERROR) << "WinConvertedPlayout: start failed, hr=0x" << webrtc::ToHex(hr);
    return false;
  }
  running_ = true;
  thread_ = std::thread([this] { Run(); });
  return true;
}

void WinConvertedPlayout::Stop() {
  if (thread_.joinable()) {
    SetEvent(stop_event_);
    thread_.join();
  }
  if (client_) {
    client_->Stop();
  }
  render_.Reset();
  client_.Reset();
  if (ready_event_) {
    CloseHandle(ready_event_);
    ready_event_ = nullptr;
  }
  if (stop_event_) {
    CloseHandle(stop_event_);
    stop_event_ = nullptr;
  }
  delay_ms_ = 0;
}

void WinConvertedPlayout::Run() {
  const HRESULT com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  SetThreadDescription(GetCurrentThread(), L"win_converted_playout");
  SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
  DWORD task_index = 0;
  const HANDLE mmcss = AvSetMmThreadCharacteristicsW(L"Pro Audio", &task_index);

  const HANDLE events[] = {stop_event_, ready_event_};
  while (true) {
    const DWORD wait = WaitForMultipleObjects(2, events, FALSE, kEventTimeoutMs);
    if (wait == WAIT_OBJECT_0) {
      break;
    }
    // A device that went away signals nothing any more. The app selects the next one.
    const HRESULT hr = wait == WAIT_OBJECT_0 + 1 ? Render()
                       : wait == WAIT_FAILED     ? HRESULT_FROM_WIN32(GetLastError())
                                                 : HRESULT_FROM_WIN32(WAIT_TIMEOUT);
    if (FAILED(hr)) {
      RTC_LOG(LS_ERROR) << "WinConvertedPlayout: playout ended early, hr=0x" << webrtc::ToHex(hr);
      break;
    }
  }

  running_ = false;
  if (mmcss) {
    AvRevertMmThreadCharacteristics(mmcss);
  }
  if (SUCCEEDED(com)) {
    CoUninitialize();
  }
}

HRESULT WinConvertedPlayout::Render() {
  UINT32 padding = 0;
  HRESULT hr = client_->GetCurrentPadding(&padding);
  if (FAILED(hr)) return hr;

  for (; buffer_frames_ - padding >= kFramesPer10Ms; padding += kFramesPer10Ms) {
    BYTE* data = nullptr;
    hr = render_->GetBuffer(kFramesPer10Ms, &data);
    if (FAILED(hr)) return hr;

    size_t samples_out = 0;
    {
      webrtc::MutexLock lock(&transport_mutex_);
      int64_t elapsed_time_ms = -1;
      int64_t ntp_time_ms = -1;
      if (!transport_ ||
          transport_->NeedMorePlayData(kFramesPer10Ms, kBytesPerFrame, kChannels, kSampleRate,
                                       data, samples_out, &elapsed_time_ms, &ntp_time_ms) != 0) {
        samples_out = 0;
      }
    }
    hr = render_->ReleaseBuffer(kFramesPer10Ms,
                                samples_out == 0 ? AUDCLNT_BUFFERFLAGS_SILENT : 0);
    if (FAILED(hr)) return hr;
  }
  delay_ms_ = static_cast<uint16_t>(padding * 1000 / kSampleRate + latency_ms_);
  return S_OK;
}

}  // namespace livekit_ffi

#endif  // defined(WEBRTC_WIN)
