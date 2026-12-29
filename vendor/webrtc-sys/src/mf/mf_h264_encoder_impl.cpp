#include "mf_h264_encoder_impl.h"

#include <mferror.h>
#include <objbase.h>
#include <oleauto.h>

#include <algorithm>
#include <chrono>
#include <cstring>
#include <mutex>
#include <string>

#include "api/video/i420_buffer.h"
#include "modules/video_coding/include/video_codec_interface.h"
#include "modules/video_coding/include/video_error_codes.h"
#include "rtc_base/logging.h"
#include "third_party/libyuv/include/libyuv/convert.h"

namespace webrtc {

namespace {

using Microsoft::WRL::ComPtr;

struct NalTypes {
  bool sps = false;
  bool pps = false;
  bool idr = false;
  std::string list;
};

NalTypes ScanNalTypes(const uint8_t* data, size_t size, bool with_list) {
  NalTypes types;
  for (size_t i = 0; i + 4 <= size; ++i) {
    size_t start_len = 0;
    if (data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1) {
      start_len = 3;
    } else if (i + 5 <= size && data[i] == 0 && data[i + 1] == 0 &&
               data[i + 2] == 0 && data[i + 3] == 1) {
      start_len = 4;
    }
    if (start_len > 0) {
      const uint8_t nal_type = data[i + start_len] & 0x1F;
      types.sps |= nal_type == 7;
      types.pps |= nal_type == 8;
      types.idr |= nal_type == 5;
      if (with_list) {
        if (!types.list.empty()) {
          types.list += ",";
        }
        types.list += std::to_string(nal_type);
      }
      i += start_len;
    }
  }
  return types;
}

// Size of the access unit delimiter AMD's encoder puts in front of every frame.
// Teams desktop plays about half a second after a key frame with it and then
// holds the picture until the next one. Browsers do not mind it.
size_t LeadingDelimiterSize(const uint8_t* data, size_t size) {
  constexpr uint8_t kAccessUnitDelimiter = 9;
  const auto start_code_at = [&](size_t i) -> size_t {
    if (i + 3 < size && data[i] == 0 && data[i + 1] == 0) {
      if (data[i + 2] == 1) {
        return 3;
      }
      if (i + 4 < size && data[i + 2] == 0 && data[i + 3] == 1) {
        return 4;
      }
    }
    return 0;
  };
  const size_t start_code = start_code_at(0);
  if (start_code == 0 || (data[start_code] & 0x1F) != kAccessUnitDelimiter) {
    return 0;
  }
  for (size_t i = start_code + 1; i < size; ++i) {
    if (start_code_at(i) > 0) {
      return i;
    }
  }
  return 0;
}

// Hardware encoders (AMD's amdh264enc64) copy the NV12 input in 16-row and
// 16-column blocks and read past a buffer sized to the exact frame.
constexpr uint32_t kEncoderBlock = 16;

// Inputs after which the output timing of an async MFT is logged.
constexpr uint32_t kOutputTimingInputs = 60;

constexpr uint32_t kTimestampSummaryOutputs = 300;
constexpr uint32_t kTimestampProblemLines = 10;
constexpr int32_t kMaxInputRtpGap = 90000;

uint32_t EvenSize(int size) {
  return size > 0 ? static_cast<uint32_t>(size) & ~1u : 0;
}

uint32_t AlignedSize(uint32_t size) {
  return (size + kEncoderBlock - 1) / kEncoderBlock * kEncoderBlock;
}

// Keep COM MTA and Media Foundation alive for the lifetime of the process.
// Hardware async MFTs (NVIDIA/Intel) schedule work on RTWorkQ; dropping the
// process-wide MF refcount back to 0 in MFShutdown() on encoder teardown races
// with in-flight RTWorkQ callbacks and crashes in RtlEnterCriticalSection.
bool EnsureMfInitialized() {
  static std::mutex init_mutex;
  static bool initialized = false;
  std::lock_guard<std::mutex> lock(init_mutex);
  if (initialized) {
    return true;
  }
  CO_MTA_USAGE_COOKIE cookie = nullptr;
  if (FAILED(CoIncrementMTAUsage(&cookie))) {
    RTC_LOG(LS_WARNING) << "MFH264: CoIncrementMTAUsage failed";
    return false;
  }
  if (FAILED(MFStartup(MF_VERSION, MFSTARTUP_LITE))) {
    RTC_LOG(LS_WARNING) << "MFH264: MFStartup failed";
    CoDecrementMTAUsage(cookie);
    return false;
  }
  initialized = true;
  return true;
}

// NVIDIA's async H.264 MFT (nvEncMFTH264x.dll) passes a non-owning raw pointer
// to its MFT object into its RTWorkQ IMFAsyncCallback::Invoke, releasing the
// callback lock before calling EnterCriticalSection(&mft->m_cs). During Drain
// or IMFShutdown::Shutdown, MFCancelWorkItem does not wait for a callback that
// RTWorkQ has already dispatched; that RTWorkQ thread can still be contending
// on mft->m_cs when Shutdown() returns. Calling IMFActivate::ShutdownObject()
// synchronously invokes IMFShutdown::Shutdown() once—freeing the GPU/NVENC
// session and nulling the callback's owner pointer so no new Invoke can
// enter—while deferring the final COM Release (which calls
// DeleteCriticalSection(&mft->m_cs)) via MFScheduleWorkItem gives any already-
// dispatched RTWorkQ thread time to observe m_bShutdown and exit cleanly.
constexpr INT64 kAsyncMftReleaseDelayMs = -250;

class DeferredMftRelease final : public IMFAsyncCallback {
 public:
  DeferredMftRelease(ComPtr<IMFMediaEventGenerator> event_gen,
                     ComPtr<ICodecAPI> codec_api,
                     ComPtr<IMFTransform> mft)
      : event_gen_(std::move(event_gen)),
        codec_api_(std::move(codec_api)),
        mft_(std::move(mft)) {}

  STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
    if (!ppv) {
      return E_POINTER;
    }
    if (riid == __uuidof(IUnknown) || riid == __uuidof(IMFAsyncCallback)) {
      *ppv = static_cast<IMFAsyncCallback*>(this);
      AddRef();
      return S_OK;
    }
    *ppv = nullptr;
    return E_NOINTERFACE;
  }

  STDMETHODIMP_(ULONG) AddRef() override {
    return InterlockedIncrement(&refs_);
  }

  STDMETHODIMP_(ULONG) Release() override {
    ULONG count = InterlockedDecrement(&refs_);
    if (count == 0) {
      delete this;
    }
    return count;
  }

  STDMETHODIMP GetParameters(DWORD* flags, DWORD* queue) override {
    if (flags) {
      *flags = 0;
    }
    if (queue) {
      *queue = MFASYNC_CALLBACK_QUEUE_MULTITHREADED;
    }
    return S_OK;
  }

  STDMETHODIMP Invoke(IMFAsyncResult* /*result*/) override {
    ReleaseObjects();
    return S_OK;
  }

  void ReleaseObjects() {
    event_gen_.Reset();
    codec_api_.Reset();
    mft_.Reset();
  }

 private:
  ~DeferredMftRelease() { ReleaseObjects(); }

  LONG refs_ = 1;
  ComPtr<IMFMediaEventGenerator> event_gen_;
  ComPtr<ICodecAPI> codec_api_;
  ComPtr<IMFTransform> mft_;
};

// Consumes one METransformHaveOutput event during shutdown. Returns true when
// an output sample was discarded, or false on stream-change renegotiation or
// error so callers only count consumed frames.
bool DiscardOneMftOutput(IMFTransform* mft,
                         DWORD out_stream_id,
                         bool& output_provides_samples,
                         uint32_t width,
                         uint32_t height) {
  MFT_OUTPUT_DATA_BUFFER out_buf = {};
  out_buf.dwStreamID = out_stream_id;
  ComPtr<IMFSample> owned_sample;
  if (!output_provides_samples) {
    MFT_OUTPUT_STREAM_INFO info = {};
    if (FAILED(mft->GetOutputStreamInfo(out_stream_id, &info))) {
      return false;
    }
    const uint64_t frame_bytes =
        static_cast<uint64_t>(width) * static_cast<uint64_t>(height) * 3 / 2;
    const uint64_t alloc_size = std::max<uint64_t>(info.cbSize, frame_bytes);
    if (alloc_size == 0 || alloc_size > MAXDWORD) {
      return false;
    }
    ComPtr<IMFMediaBuffer> buf;
    if (FAILED(MFCreateMemoryBuffer(static_cast<DWORD>(alloc_size), &buf)) ||
        FAILED(MFCreateSample(&owned_sample))) {
      return false;
    }
    owned_sample->AddBuffer(buf.Get());
    out_buf.pSample = owned_sample.Get();
  }
  DWORD status = 0;
  HRESULT hr_out = mft->ProcessOutput(0, 1, &out_buf, &status);
  if (out_buf.pEvents) {
    out_buf.pEvents->Release();
  }
  if (hr_out == MF_E_TRANSFORM_STREAM_CHANGE) {
    ComPtr<IMFMediaType> new_type;
    if (SUCCEEDED(mft->GetOutputAvailableType(out_stream_id, 0, &new_type)) &&
        new_type &&
        SUCCEEDED(mft->SetOutputType(out_stream_id, new_type.Get(), 0))) {
      MFT_OUTPUT_STREAM_INFO out_info = {};
      if (SUCCEEDED(mft->GetOutputStreamInfo(out_stream_id, &out_info))) {
        output_provides_samples =
            (out_info.dwFlags &
             (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES |
              MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES)) != 0;
      }
    }
    return false;
  }
  if (SUCCEEDED(hr_out) && output_provides_samples && out_buf.pSample) {
    out_buf.pSample->Release();
  }
  return SUCCEEDED(hr_out);
}

}  // namespace

MFH264EncoderImpl::MFH264EncoderImpl(const Environment& env,
                                     const SdpVideoFormat& format)
    : env_(env),
      format_(format),
      packetization_mode_(
          H264EncoderSettings::Parse(format).packetization_mode) {}

MFH264EncoderImpl::~MFH264EncoderImpl() {
  Release();
}

void MFH264EncoderImpl::SetCodecUint32(const GUID& key, uint32_t value) {
  if (!codec_api_) {
    return;
  }
  VARIANT var;
  VariantInit(&var);
  var.vt = VT_UI4;
  var.ulVal = value;
  codec_api_->SetValue(&key, &var);
  VariantClear(&var);
}

void MFH264EncoderImpl::SetCodecBool(const GUID& key, bool value) {
  if (!codec_api_) {
    return;
  }
  VARIANT var;
  VariantInit(&var);
  var.vt = VT_BOOL;
  var.boolVal = value ? VARIANT_TRUE : VARIANT_FALSE;
  codec_api_->SetValue(&key, &var);
  VariantClear(&var);
}

bool MFH264EncoderImpl::ConfigureMft(uint32_t width,
                                     uint32_t height,
                                     uint32_t fps,
                                     uint32_t bitrate_bps) {
  async_inputs_ = 0;
  outputs_ = 0;
  outputs_ready_before_input_ = 0;
  in_stream_id_ = 0;
  out_stream_id_ = 0;
  output_provides_samples_ = false;

  MFT_REGISTER_TYPE_INFO output_filter = {MFMediaType_Video,
                                          MFVideoFormat_H264};
  IMFActivate** activates = nullptr;
  UINT32 count = 0;

  HRESULT hr = MFTEnumEx(
      MFT_CATEGORY_VIDEO_ENCODER,
      MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
      nullptr,
      &output_filter,
      &activates,
      &count);
  if (FAILED(hr) || count == 0 || !activates) {
    RTC_LOG(LS_WARNING) << "MFH264: no hardware H.264 MFT available";
    return false;
  }

  for (UINT32 i = 0; i < count && !mft_; ++i) {
    if (!activates[i]) {
      continue;
    }
    ComPtr<IMFTransform> candidate;
    if (SUCCEEDED(activates[i]->ActivateObject(IID_PPV_ARGS(&candidate))) &&
        candidate) {
      mft_ = candidate;
      activate_ = activates[i];
    }
  }
  for (UINT32 i = 0; i < count; ++i) {
    if (activates[i]) {
      activates[i]->Release();
    }
  }
  CoTaskMemFree(activates);

  if (!mft_) {
    RTC_LOG(LS_WARNING) << "MFH264: failed to activate hardware H.264 MFT";
    return false;
  }

  // Unlock async hardware MFTs (AMD AMF, Intel QSV, NVIDIA MFT).
  ComPtr<IMFAttributes> attrs;
  if (SUCCEEDED(mft_->GetAttributes(&attrs)) && attrs) {
    UINT32 async_flag = 0;
    if (SUCCEEDED(attrs->GetUINT32(MF_TRANSFORM_ASYNC, &async_flag)) &&
        async_flag != 0) {
      hr = attrs->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK, TRUE);
      if (FAILED(hr)) {
        RTC_LOG(LS_WARNING) << "MFH264: failed to unlock async MFT";
        return false;
      }
      hr = mft_.As(&event_gen_);
      if (FAILED(hr) || !event_gen_) {
        RTC_LOG(LS_WARNING) << "MFH264: async MFT missing IMFMediaEventGenerator";
        return false;
      }
      is_async_ = true;
    }
  }

  DWORD in_count = 0;
  DWORD out_count = 0;
  if (SUCCEEDED(mft_->GetStreamCount(&in_count, &out_count)) &&
      in_count > 0 && out_count > 0) {
    std::vector<DWORD> in_ids(in_count, 0);
    std::vector<DWORD> out_ids(out_count, 0);
    if (SUCCEEDED(
            mft_->GetStreamIDs(in_count, in_ids.data(), out_count, out_ids.data()))) {
      in_stream_id_ = in_ids[0];
      out_stream_id_ = out_ids[0];
    } else {
      in_stream_id_ = 0;
      out_stream_id_ = 0;
    }
  }

  // Configure low-latency WebRTC properties before media types.
  mft_.As(&codec_api_);
  SetCodecBool(CODECAPI_AVLowLatencyMode, true);
  SetCodecUint32(CODECAPI_AVEncCommonRateControlMode,
                 eAVEncCommonRateControlMode_CBR);
  SetCodecUint32(CODECAPI_AVEncCommonMeanBitRate, bitrate_bps);
  SetCodecUint32(CODECAPI_AVEncCommonQualityVsSpeed, 33);
  SetCodecBool(CODECAPI_AVEncH264CABACEnable, false);
  SetCodecUint32(CODECAPI_AVEncMPVDefaultBPictureCount, 0);
  SetCodecUint32(CODECAPI_AVEncMPVGOPSize, std::max<uint32_t>(fps * 5, 30));

  ComPtr<IMFMediaType> out_type;
  hr = MFCreateMediaType(&out_type);
  if (FAILED(hr)) {
    return false;
  }
  out_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
  out_type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_H264);
  out_type->SetUINT32(MF_MT_AVG_BITRATE, bitrate_bps);
  out_type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
  out_type->SetUINT32(MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base);
  // Level 3.1 covers 720p30. Anything larger is level 4.0, matching the
  // 42e028 offer so the SPS does not exceed the negotiated level.
  const uint32_t h264_level =
      (height > 720 || fps > 30) ? eAVEncH264VLevel4 : eAVEncH264VLevel3_1;
  out_type->SetUINT32(MF_MT_MPEG2_LEVEL, h264_level);
  SetCodecUint32(CODECAPI_AVEncMPVLevel, h264_level);
  MFSetAttributeSize(out_type.Get(), MF_MT_FRAME_SIZE, width, height);
  MFSetAttributeRatio(out_type.Get(), MF_MT_FRAME_RATE, fps, 1);
  MFSetAttributeRatio(out_type.Get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1);

  hr = mft_->SetOutputType(out_stream_id_, out_type.Get(), 0);
  if (FAILED(hr)) {
    RTC_LOG(LS_WARNING) << "MFH264: SetOutputType failed: 0x" << std::hex << hr;
    return false;
  }

  ComPtr<IMFMediaType> in_type;
  hr = MFCreateMediaType(&in_type);
  if (FAILED(hr)) {
    return false;
  }
  in_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
  in_type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12);
  in_type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
  MFSetAttributeSize(in_type.Get(), MF_MT_FRAME_SIZE, width, height);
  MFSetAttributeRatio(in_type.Get(), MF_MT_FRAME_RATE, fps, 1);
  MFSetAttributeRatio(in_type.Get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1);

  hr = mft_->SetInputType(in_stream_id_, in_type.Get(), 0);
  if (FAILED(hr)) {
    RTC_LOG(LS_WARNING) << "MFH264: SetInputType(NV12) failed: 0x" << std::hex
                        << hr;
    return false;
  }

  MFT_OUTPUT_STREAM_INFO out_info = {};
  if (SUCCEEDED(mft_->GetOutputStreamInfo(out_stream_id_, &out_info))) {
    output_provides_samples_ =
        (out_info.dwFlags &
         (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES |
          MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES)) != 0;
  }

  hr = mft_->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
  if (FAILED(hr)) {
    RTC_LOG(LS_WARNING) << "MFH264: BEGIN_STREAMING failed: 0x" << std::hex
                        << hr;
    return false;
  }
  hr = mft_->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
  if (FAILED(hr)) {
    RTC_LOG(LS_WARNING) << "MFH264: START_OF_STREAM failed: 0x" << std::hex
                        << hr;
    mft_->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
    return false;
  }

  RTC_LOG(LS_INFO) << "MFH264: initialized " << width << "x" << height << " @"
                   << fps << "fps " << (bitrate_bps / 1000) << " kbps (async="
                   << (is_async_ ? "true" : "false") << ")";
  return true;
}

int32_t MFH264EncoderImpl::InitEncode(const VideoCodec* inst,
                                      const Settings& /*settings*/) {
  if (!inst || inst->codecType != kVideoCodecH264 || inst->width < 2 ||
      inst->height < 2) {
    return WEBRTC_VIDEO_CODEC_ERR_PARAMETER;
  }

  // Logs every way out, also a slow failure that falls back to software.
  struct InitTimer {
    int width;
    int height;
    std::chrono::steady_clock::time_point started =
        std::chrono::steady_clock::now();
    ~InitTimer() {
      RTC_LOG(LS_INFO) << "MFH264: InitEncode " << width << "x" << height
                       << " took "
                       << std::chrono::duration_cast<std::chrono::milliseconds>(
                              std::chrono::steady_clock::now() - started)
                              .count()
                       << " ms";
    }
  } init_timer{inst->width, inst->height};

  Release();

  if (!EnsureMfInitialized()) {
    return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
  }

  width_ = EvenSize(inst->width);
  height_ = EvenSize(inst->height);
  max_fps_ = std::max<uint32_t>(inst->maxFramerate, 1);
  target_bps_ = std::max<uint32_t>(inst->startBitrate * 1000, 150000);
  frame_index_ = 0;
  last_sample_time_ = -1;
  input_rtp_ticks_ = 0;
  last_input_rtp_timestamp_.reset();
  keyframe_lines_ = 0;
  frames_since_key_request_ = 0;
  last_rtp_timestamp_.reset();
  sending_ = true;
  key_frame_request_ = true;
  async_need_input_ = 0;
  pending_meta_.clear();

  if (!ConfigureMft(width_, height_, max_fps_, target_bps_)) {
    Release();
    return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
  }

  initialized_ = true;
  return WEBRTC_VIDEO_CODEC_OK;
}

int32_t MFH264EncoderImpl::RegisterEncodeCompleteCallback(
    EncodedImageCallback* callback) {
  encoded_image_callback_ = callback;
  return WEBRTC_VIDEO_CODEC_OK;
}

void MFH264EncoderImpl::ShutdownMft() {
  const bool was_async = is_async_;
  if (mft_) {
    if (initialized_) {
      // Let in-flight async frames finish naturally on RTWorkQ before sending
      // DRAIN so the MFT does not have to race MFCancelWorkItem against an
      // already-signaled GPU completion event.
      if (is_async_ && event_gen_ && !pending_meta_.empty()) {
        size_t remaining = pending_meta_.size();
        const auto settle_deadline =
            std::chrono::steady_clock::now() + std::chrono::milliseconds(50);
        while (remaining > 0 &&
               std::chrono::steady_clock::now() < settle_deadline) {
          ComPtr<IMFMediaEvent> event;
          HRESULT hr = event_gen_->GetEvent(MF_EVENT_FLAG_NO_WAIT, &event);
          if (hr == MF_E_NO_EVENTS_AVAILABLE) {
            Sleep(1);
            continue;
          }
          if (FAILED(hr) || !event) {
            break;
          }
          MediaEventType type = MEUnknown;
          event->GetType(&type);
          if (type == METransformHaveOutput &&
              DiscardOneMftOutput(mft_.Get(), out_stream_id_,
                                  output_provides_samples_, width_, height_)) {
            --remaining;
          }
        }
      }

      const ULONG_PTR in_stream = static_cast<ULONG_PTR>(in_stream_id_);
      mft_->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, in_stream);
      bool drained = false;
      if (is_async_ && event_gen_) {
        HRESULT hr_drain =
            mft_->ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, in_stream);
        if (SUCCEEDED(hr_drain)) {
          const auto deadline =
              std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
          while (std::chrono::steady_clock::now() < deadline) {
            ComPtr<IMFMediaEvent> event;
            HRESULT hr = event_gen_->GetEvent(MF_EVENT_FLAG_NO_WAIT, &event);
            if (hr == MF_E_NO_EVENTS_AVAILABLE) {
              Sleep(1);
              continue;
            }
            if (FAILED(hr) || !event) {
              break;
            }
            MediaEventType type = MEUnknown;
            event->GetType(&type);
            if (type == METransformDrainComplete) {
              drained = true;
              break;
            }
            if (type == METransformHaveOutput) {
              DiscardOneMftOutput(mft_.Get(), out_stream_id_,
                                  output_provides_samples_, width_, height_);
            }
          }
        }
        if (!drained) {
          RTC_LOG(LS_WARNING)
              << "MFH264: async drain did not complete (hr=0x" << std::hex
              << hr_drain << std::dec << ", frames=" << frame_index_ << ")";
        }
      } else if (!is_async_) {
        mft_->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
      }
      mft_->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
    }

    // Call ShutdownObject() once synchronously while mft_ is still held so
    // IMFShutdown::Shutdown() runs once (freeing the NVENC session and
    // detaching future RTWorkQ callbacks) without running a second time when
    // deferred COM release runs.
    if (activate_) {
      activate_->ShutdownObject();
      activate_.Reset();
    } else {
      ComPtr<IMFShutdown> shutdown;
      if (SUCCEEDED(mft_.As(&shutdown)) && shutdown) {
        shutdown->Shutdown();
      }
    }
  } else if (activate_) {
    activate_->ShutdownObject();
    activate_.Reset();
  }

  if (was_async && mft_) {
    ComPtr<DeferredMftRelease> releaser;
    releaser.Attach(new DeferredMftRelease(
        std::move(event_gen_), std::move(codec_api_), std::move(mft_)));
    MFWORKITEM_KEY work_item_key = 0;
    if (FAILED(MFScheduleWorkItem(releaser.Get(), nullptr,
                                  kAsyncMftReleaseDelayMs, &work_item_key))) {
      Sleep(50);
      releaser->ReleaseObjects();
    }
  } else {
    event_gen_.Reset();
    codec_api_.Reset();
    mft_.Reset();
  }
  pending_meta_.clear();
  initialized_ = false;
  is_async_ = false;
  output_provides_samples_ = false;
  async_need_input_ = 0;
}

int32_t MFH264EncoderImpl::Release() {
  LogTimestampSummary();
  ShutdownMft();
  return WEBRTC_VIDEO_CODEC_OK;
}

void MFH264EncoderImpl::EmitEncodedBuffer(const uint8_t* data,
                                          size_t size,
                                          bool clean_point,
                                          LONGLONG sample_time) {
  if (!encoded_image_callback_ || !data || size == 0) {
    return;
  }

  PendingFrameMeta meta = {0, 0, std::nullopt};
  auto matched = pending_meta_.find(sample_time);
  if (matched != pending_meta_.end()) {
    meta = matched->second;
    if (last_rtp_timestamp_ &&
        static_cast<int32_t>(meta.rtp_timestamp - *last_rtp_timestamp_) <= 0) {
      ++rtp_timestamps_backwards_;
      NoteTimestampProblem(rtp_problem_lines_,
                           "RTP timestamp not after the previous output",
                           static_cast<int32_t>(meta.rtp_timestamp -
                                                *last_rtp_timestamp_));
    }
    last_rtp_timestamp_ = meta.rtp_timestamp;
  } else {
    ++outputs_without_input_;
    NoteTimestampProblem(
        output_problem_lines_,
        "output without a matching input, sent with RTP timestamp 0, sample "
        "time",
        sample_time);
  }
  NoteOutputTimestamps();
  // Drop this sample and any older unmatched input. A dropped MFT frame must
  // not shift the RTP timestamp of every later frame.
  if (sample_time >= 0) {
    auto end = pending_meta_.upper_bound(sample_time);
    pending_meta_.erase(pending_meta_.begin(), end);
  }

  ++outputs_;
  const bool log_key = keyframe_lines_ < kTimestampProblemLines;
  const NalTypes nal_types = ScanNalTypes(data, size, log_key);
  const bool is_key = clean_point || nal_types.idr;
  if (is_key) {
    ++keyframes_out_;
    const bool complete = nal_types.sps && nal_types.pps && nal_types.idr;
    if (!complete) {
      ++incomplete_keyframes_;
    }
    if (log_key) {
      ++keyframe_lines_;
      RTC_LOG(LS_INFO) << "MFH264: " << width_ << "x" << height_
                       << " key output, clean point " << clean_point
                       << ", NAL types [" << nal_types.list << "], " << size
                       << " bytes, " << frames_since_key_request_
                       << " inputs since the last key request";
    }
  }

  const size_t delimiter = LeadingDelimiterSize(data, size);
  encoded_image_.SetEncodedData(
      EncodedImageBuffer::Create(data + delimiter, size - delimiter));
  h264_bitstream_parser_.ParseBitstream(encoded_image_);
  encoded_image_.qp_ = h264_bitstream_parser_.GetLastSliceQp().value_or(-1);
  encoded_image_._encodedWidth = width_;
  encoded_image_._encodedHeight = height_;
  encoded_image_.SetRtpTimestamp(meta.rtp_timestamp);
  encoded_image_.capture_time_ms_ = meta.capture_time_ms;
  encoded_image_.SetColorSpace(meta.color_space);
  encoded_image_._frameType =
      is_key ? VideoFrameType::kVideoFrameKey : VideoFrameType::kVideoFrameDelta;

  CodecSpecificInfo codec_specific;
  codec_specific.codecType = kVideoCodecH264;
  codec_specific.codecSpecific.H264.packetization_mode = packetization_mode_;
  codec_specific.codecSpecific.H264.temporal_idx = kNoTemporalIdx;
  codec_specific.codecSpecific.H264.base_layer_sync = false;
  codec_specific.codecSpecific.H264.idr_frame = is_key;

  encoded_image_callback_->OnEncodedImage(encoded_image_, &codec_specific);
}

bool MFH264EncoderImpl::ProcessOneOutputSample() {
  MFT_OUTPUT_DATA_BUFFER out_buf = {};
  out_buf.dwStreamID = out_stream_id_;
  ComPtr<IMFSample> owned_sample;

  if (!output_provides_samples_) {
    MFT_OUTPUT_STREAM_INFO info = {};
    if (FAILED(mft_->GetOutputStreamInfo(out_stream_id_, &info))) {
      return false;
    }
    DWORD alloc_size = std::max<DWORD>(info.cbSize, width_ * height_ * 3 / 2);
    ComPtr<IMFMediaBuffer> buf;
    if (FAILED(MFCreateMemoryBuffer(alloc_size, &buf)) ||
        FAILED(MFCreateSample(&owned_sample))) {
      return false;
    }
    owned_sample->AddBuffer(buf.Get());
    out_buf.pSample = owned_sample.Get();
  }

  DWORD status = 0;
  HRESULT hr = mft_->ProcessOutput(0, 1, &out_buf, &status);

  if (out_buf.pEvents) {
    out_buf.pEvents->Release();
    out_buf.pEvents = nullptr;
  }

  if (hr == MF_E_TRANSFORM_STREAM_CHANGE) {
    ComPtr<IMFMediaType> new_type;
    if (SUCCEEDED(mft_->GetOutputAvailableType(out_stream_id_, 0, &new_type))) {
      mft_->SetOutputType(out_stream_id_, new_type.Get(), 0);
    }
    return true;
  }

  if (FAILED(hr) || !out_buf.pSample) {
    return false;
  }

  ComPtr<IMFSample> sample;
  if (output_provides_samples_) {
    sample.Attach(out_buf.pSample);
  } else {
    sample = owned_sample;
  }

  UINT32 clean_point = 0;
  sample->GetUINT32(MFSampleExtension_CleanPoint, &clean_point);
  LONGLONG sample_time = -1;
  sample->GetSampleTime(&sample_time);

  ComPtr<IMFMediaBuffer> contiguous;
  if (SUCCEEDED(sample->ConvertToContiguousBuffer(&contiguous)) && contiguous) {
    BYTE* ptr = nullptr;
    DWORD cur_len = 0;
    if (SUCCEEDED(contiguous->Lock(&ptr, nullptr, &cur_len)) && ptr &&
        cur_len > 0) {
      EmitEncodedBuffer(ptr, cur_len, clean_point != 0, sample_time);
      contiguous->Unlock();
    }
  }
  return true;
}

bool MFH264EncoderImpl::DrainSyncOutput() {
  for (;;) {
    MFT_OUTPUT_DATA_BUFFER out_buf = {};
    out_buf.dwStreamID = out_stream_id_;
    ComPtr<IMFSample> owned_sample;

    if (!output_provides_samples_) {
      MFT_OUTPUT_STREAM_INFO info = {};
      if (FAILED(mft_->GetOutputStreamInfo(out_stream_id_, &info))) {
        return false;
      }
      DWORD alloc_size = std::max<DWORD>(info.cbSize, width_ * height_ * 3 / 2);
      ComPtr<IMFMediaBuffer> buf;
      if (FAILED(MFCreateMemoryBuffer(alloc_size, &buf)) ||
          FAILED(MFCreateSample(&owned_sample))) {
        return false;
      }
      owned_sample->AddBuffer(buf.Get());
      out_buf.pSample = owned_sample.Get();
    }

    DWORD status = 0;
    HRESULT hr = mft_->ProcessOutput(0, 1, &out_buf, &status);
    if (out_buf.pEvents) {
      out_buf.pEvents->Release();
      out_buf.pEvents = nullptr;
    }
    if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT) {
      return true;
    }
    if (hr == MF_E_TRANSFORM_STREAM_CHANGE) {
      ComPtr<IMFMediaType> new_type;
      if (SUCCEEDED(
              mft_->GetOutputAvailableType(out_stream_id_, 0, &new_type))) {
        mft_->SetOutputType(out_stream_id_, new_type.Get(), 0);
      }
      continue;
    }
    if (FAILED(hr) || !out_buf.pSample) {
      return false;
    }

    ComPtr<IMFSample> sample;
    if (output_provides_samples_) {
      sample.Attach(out_buf.pSample);
    } else {
      sample = owned_sample;
    }

    UINT32 clean_point = 0;
    sample->GetUINT32(MFSampleExtension_CleanPoint, &clean_point);
    LONGLONG sample_time = -1;
    sample->GetSampleTime(&sample_time);

    ComPtr<IMFMediaBuffer> contiguous;
    if (SUCCEEDED(sample->ConvertToContiguousBuffer(&contiguous)) &&
        contiguous) {
      BYTE* ptr = nullptr;
      DWORD cur_len = 0;
      if (SUCCEEDED(contiguous->Lock(&ptr, nullptr, &cur_len)) && ptr &&
          cur_len > 0) {
        EmitEncodedBuffer(ptr, cur_len, clean_point != 0, sample_time);
        contiguous->Unlock();
      }
    }
  }
}

bool MFH264EncoderImpl::PumpAsyncUntilInputNeeded() {
  const auto deadline =
      std::chrono::steady_clock::now() + std::chrono::milliseconds(200);
  while (async_need_input_ <= 0) {
    if (std::chrono::steady_clock::now() >= deadline) {
      RTC_LOG(LS_WARNING)
          << "MFH264: async MFT sent no input event within 200 ms";
      return false;
    }
    ComPtr<IMFMediaEvent> event;
    HRESULT hr = event_gen_->GetEvent(MF_EVENT_FLAG_NO_WAIT, &event);
    if (hr == MF_E_NO_EVENTS_AVAILABLE) {
      Sleep(1);
      continue;
    }
    if (FAILED(hr) || !event) {
      return false;
    }
    MediaEventType type = MEUnknown;
    event->GetType(&type);
    if (type == METransformNeedInput) {
      ++async_need_input_;
    } else if (type == METransformHaveOutput) {
      if (!ProcessOneOutputSample()) {
        return false;
      }
    }
  }
  return async_need_input_ > 0;
}

bool MFH264EncoderImpl::DrainAsyncReadyOutputs() {
  for (int attempts = 0; attempts < 16; ++attempts) {
    ComPtr<IMFMediaEvent> event;
    HRESULT hr = event_gen_->GetEvent(MF_EVENT_FLAG_NO_WAIT, &event);
    if (hr == MF_E_NO_EVENTS_AVAILABLE) {
      return true;
    }
    if (FAILED(hr) || !event) {
      return false;
    }
    MediaEventType type = MEUnknown;
    event->GetType(&type);
    if (type == METransformNeedInput) {
      ++async_need_input_;
    } else if (type == METransformHaveOutput) {
      if (!ProcessOneOutputSample()) {
        return false;
      }
    }
  }
  return true;
}

void MFH264EncoderImpl::NoteTimestampProblem(uint32_t& lines,
                                             const char* what,
                                             int64_t detail) {
  if (lines >= kTimestampProblemLines) {
    return;
  }
  ++lines;
  RTC_LOG(LS_WARNING) << "MFH264: " << what << " " << detail << " (frame "
                      << frame_index_ << ", " << max_fps_ << " fps, "
                      << pending_meta_.size() << " inputs pending)";
}

void MFH264EncoderImpl::NoteOutputTimestamps() {
  if (++timestamp_outputs_ >= kTimestampSummaryOutputs) {
    LogTimestampSummary();
  }
}

void MFH264EncoderImpl::LogTimestampSummary() {
  if (keyframes_requested_ || incomplete_keyframes_) {
    RTC_LOG(LS_INFO) << "MFH264: " << width_ << "x" << height_ << " last "
                     << timestamp_outputs_ << " outputs: "
                     << keyframes_requested_ << " key frames requested, "
                     << keyframes_out_ << " sent, " << incomplete_keyframes_
                     << " of them without SPS, PPS or IDR";
  }
  keyframes_requested_ = 0;
  keyframes_out_ = 0;
  incomplete_keyframes_ = 0;
  if (outputs_without_input_ || rtp_timestamps_backwards_ ||
      sample_times_backwards_ || frame_rate_changes_) {
    RTC_LOG(LS_WARNING) << "MFH264: " << width_ << "x" << height_ << " last "
                        << timestamp_outputs_ << " outputs: "
                        << outputs_without_input_ << " without input, "
                        << rtp_timestamps_backwards_
                        << " RTP timestamps backwards, "
                        << sample_times_backwards_
                        << " sample times backwards, " << frame_rate_changes_
                        << " frame rate changes";
  }
  timestamp_outputs_ = 0;
  outputs_without_input_ = 0;
  rtp_timestamps_backwards_ = 0;
  sample_times_backwards_ = 0;
  frame_rate_changes_ = 0;
}

// The reported encode time of an async MFT runs until its output is fetched,
// and outputs are fetched only during Encode. An output that is ready before
// the next input waited for that fetch for part of its time. This runs right
// after an input, so one output less than inputs means the encoder kept no
// frame. Two or more less means it held, delayed or dropped frames.
void MFH264EncoderImpl::NoteAsyncInput(uint32_t outputs_ready) {
  outputs_ready_before_input_ += outputs_ready;
  if (++async_inputs_ == kOutputTimingInputs) {
    RTC_LOG(LS_INFO) << "MFH264: " << width_ << "x" << height_ << " after "
                     << async_inputs_ << " inputs: " << outputs_
                     << " outputs, " << outputs_ready_before_input_
                     << " of them already waiting at the next Encode";
  }
}

int32_t MFH264EncoderImpl::Encode(
    const VideoFrame& input_frame,
    const std::vector<VideoFrameType>* frame_types) {
  if (!initialized_ || !mft_ || !encoded_image_callback_) {
    return WEBRTC_VIDEO_CODEC_UNINITIALIZED;
  }
  if (!sending_) {
    return WEBRTC_VIDEO_CODEC_NO_OUTPUT;
  }
  if (frame_types && !frame_types->empty() &&
      (*frame_types)[0] == VideoFrameType::kEmptyFrame) {
    return WEBRTC_VIDEO_CODEC_NO_OUTPUT;
  }

  webrtc::scoped_refptr<I420BufferInterface> i420 =
      input_frame.video_frame_buffer()->ToI420();
  if (!i420) {
    return WEBRTC_VIDEO_CODEC_ENCODER_FAILURE;
  }

  const uint32_t frame_width = EvenSize(i420->width());
  const uint32_t frame_height = EvenSize(i420->height());
  if (frame_width < 2 || frame_height < 2) {
    return WEBRTC_VIDEO_CODEC_NO_OUTPUT;
  }
  if (frame_width != width_ || frame_height != height_) {
    // Resolution changed dynamically: drain/shut down the old MFT first, then
    // re-init for the new dimensions or fall back cleanly.
    RTC_LOG(LS_INFO) << "MFH264: input size changed to " << frame_width << "x"
                     << frame_height;
    ShutdownMft();
    width_ = frame_width;
    height_ = frame_height;
    if (!ConfigureMft(width_, height_, max_fps_, target_bps_)) {
      ShutdownMft();
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }
    initialized_ = true;
    key_frame_request_ = true;
  }

  const bool send_key_frame =
      key_frame_request_ ||
      (frame_types && !frame_types->empty() &&
       (*frame_types)[0] == VideoFrameType::kVideoFrameKey);
  ++frames_since_key_request_;
  if (send_key_frame) {
    ++keyframes_requested_;
    frames_since_key_request_ = 0;
    key_frame_request_ = false;
    SetCodecUint32(CODECAPI_AVEncVideoForceKeyFrame, 1);
  }

  const uint32_t nv12_size = width_ * height_ * 3 / 2;
  const uint32_t padded_size =
      AlignedSize(width_) * AlignedSize(height_) * 3 / 2;
  ComPtr<IMFMediaBuffer> in_buffer;
  ComPtr<IMFSample> in_sample;
  if (FAILED(MFCreateMemoryBuffer(padded_size, &in_buffer)) ||
      FAILED(MFCreateSample(&in_sample))) {
    return WEBRTC_VIDEO_CODEC_ENCODER_FAILURE;
  }

  BYTE* dst = nullptr;
  if (FAILED(in_buffer->Lock(&dst, nullptr, nullptr)) || !dst) {
    return WEBRTC_VIDEO_CODEC_ENCODER_FAILURE;
  }
  std::memset(dst + nv12_size, 0, padded_size - nv12_size);
  uint8_t* dst_y = dst;
  uint8_t* dst_uv = dst + width_ * height_;
  libyuv::I420ToNV12(i420->DataY(), i420->StrideY(), i420->DataU(),
                     i420->StrideU(), i420->DataV(), i420->StrideV(), dst_y,
                     static_cast<int>(width_), dst_uv,
                     static_cast<int>(width_), static_cast<int>(width_),
                     static_cast<int>(height_));
  in_buffer->Unlock();
  in_buffer->SetCurrentLength(nv12_size);
  in_sample->AddBuffer(in_buffer.Get());

  const LONGLONG duration_100ns = 10000000LL / std::max<uint32_t>(max_fps_, 1);
  const uint32_t input_rtp_timestamp = input_frame.rtp_timestamp();
  if (last_input_rtp_timestamp_) {
    const int32_t rtp_delta =
        static_cast<int32_t>(input_rtp_timestamp - *last_input_rtp_timestamp_);
    // A pause (sending_ false) must not reach CBR rate control as elapsed time.
    input_rtp_ticks_ += rtp_delta > kMaxInputRtpGap ? duration_100ns * 9 / 1000
                                                    : rtp_delta;
  }
  last_input_rtp_timestamp_ = input_rtp_timestamp;
  LONGLONG sample_time = input_rtp_ticks_ * 1000 / 9;
  if (sample_time <= last_sample_time_) {
    ++sample_times_backwards_;
    NoteTimestampProblem(sample_time_problem_lines_,
                         "input sample time went back by",
                         last_sample_time_ - sample_time);
    sample_time = last_sample_time_ + duration_100ns;
    input_rtp_ticks_ = sample_time * 9 / 1000;
  }
  const LONGLONG sample_duration =
      last_sample_time_ >= 0 ? sample_time - last_sample_time_ : duration_100ns;
  last_sample_time_ = sample_time;
  in_sample->SetSampleTime(sample_time);
  in_sample->SetSampleDuration(sample_duration);
  ++frame_index_;

  uint32_t outputs_ready = 0;
  if (is_async_) {
    const uint32_t outputs_before = outputs_;
    if (!DrainAsyncReadyOutputs()) {
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }
    outputs_ready = outputs_ - outputs_before;
    if (!PumpAsyncUntilInputNeeded()) {
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }
  }

  // Only now: an output fetched above erases every timing up to its own time,
  // which can include this frame's after a frame rate change.
  pending_meta_[sample_time] = PendingFrameMeta{
      input_frame.rtp_timestamp(),
      input_frame.render_time_ms(),
      input_frame.color_space(),
  };

  if (is_async_) {
    --async_need_input_;
    HRESULT hr = mft_->ProcessInput(in_stream_id_, in_sample.Get(), 0);
    if (FAILED(hr)) {
      pending_meta_.erase(sample_time);
      RTC_LOG(LS_WARNING) << "MFH264: async ProcessInput failed: 0x" << std::hex
                          << hr;
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }
    NoteAsyncInput(outputs_ready);
    if (!DrainAsyncReadyOutputs()) {
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }
  } else {
    HRESULT hr = mft_->ProcessInput(in_stream_id_, in_sample.Get(), 0);
    if (FAILED(hr)) {
      pending_meta_.erase(sample_time);
      RTC_LOG(LS_WARNING) << "MFH264: sync ProcessInput failed: 0x" << std::hex
                          << hr;
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }
    if (!DrainSyncOutput()) {
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }
  }

  return WEBRTC_VIDEO_CODEC_OK;
}

void MFH264EncoderImpl::SetRates(const RateControlParameters& parameters) {
  if (!initialized_) {
    return;
  }
  if (parameters.bitrate.get_sum_bps() == 0) {
    sending_ = false;
    return;
  }
  const uint32_t new_bps =
      std::max<uint32_t>(parameters.bitrate.GetSpatialLayerSum(0), 100000);
  if (!sending_) {
    sending_ = true;
    key_frame_request_ = true;
  }
  if (parameters.framerate_fps >= 1.0) {
    const uint32_t fps = static_cast<uint32_t>(parameters.framerate_fps);
    if (fps != max_fps_) {
      ++frame_rate_changes_;
    }
    max_fps_ = fps;
  }
  if (new_bps != target_bps_) {
    target_bps_ = new_bps;
    SetCodecUint32(CODECAPI_AVEncCommonMeanBitRate, target_bps_);
  }
}

VideoEncoder::EncoderInfo MFH264EncoderImpl::GetEncoderInfo() const {
  EncoderInfo info;
  info.supports_native_handle = false;
  info.implementation_name = "MediaFoundation H264";
  info.scaling_settings = VideoEncoder::ScalingSettings::kOff;
  info.is_hardware_accelerated = true;
  info.supports_simulcast = false;
  info.preferred_pixel_formats = {VideoFrameBuffer::Type::kI420};
  return info;
}

}  // namespace webrtc
