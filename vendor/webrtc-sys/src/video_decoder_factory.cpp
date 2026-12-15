/*
 * Copyright 2025 LiveKit, Inc.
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

#include "livekit/video_decoder_factory.h"

#include <modules/video_coding/codecs/av1/av1_svc_config.h>
#include "api/environment/environment.h"
#include "api/video_codecs/av1_profile.h"
#include "api/video_codecs/sdp_video_format.h"
#include "api/video_codecs/video_decoder_software_fallback_wrapper.h"
#include "livekit/objc_video_factory.h"
#include "media/base/media_constants.h"
#include "modules/video_coding/codecs/h264/include/h264.h"
#include "modules/video_coding/codecs/vp8/include/vp8.h"
#include "modules/video_coding/codecs/vp9/include/vp9.h"
#include "rtc_base/logging.h"

#if defined(RTC_DAV1D_IN_INTERNAL_DECODER_FACTORY)
#include "modules/video_coding/codecs/av1/dav1d_decoder.h"  // nogncheck
#endif

#ifdef WEBRTC_ANDROID
#include "livekit/android.h"
#endif

#if defined(USE_NVIDIA_VIDEO_CODEC)
#include "nvidia/nvidia_decoder_factory.h"
#endif

#if defined(USE_VAAPI_VIDEO_CODEC) && defined(__linux__) && defined(__x86_64__)
#include "vaapi/vaapi_decoder_factory.h"
#endif

namespace livekit_ffi {

namespace {
// H264Decoder::IsSupported() only reflects the WEBRTC_USE_H264 build flag;
// desktop prebuilts link an FFmpeg without the H.264 codec, which only
// surfaces when Configure() fails at runtime ("FFmpeg H.264 decoder not
// found"). Probe once so the SDP does not advertise decode support the
// internal decoder cannot deliver.
bool IsInternalH264DecoderAvailable() {
  if (!webrtc::H264Decoder::IsSupported()) {
    RTC_LOG(LS_WARNING) << "Internal H264 decoder not compiled in "
                           "(WEBRTC_USE_H264 off)";
    return false;
  }
  auto decoder = webrtc::H264Decoder::Create();
  if (!decoder) {
    RTC_LOG(LS_WARNING) << "H264Decoder::Create() returned null";
    return false;
  }
  webrtc::VideoDecoder::Settings settings;
  settings.set_codec_type(webrtc::kVideoCodecH264);
  if (!decoder->Configure(settings)) {
    RTC_LOG(LS_WARNING) << "Internal H264 decoder failed to configure; "
                           "FFmpeg likely lacks the H.264 codec";
    return false;
  }
  return true;
}
}  // namespace

VideoDecoderFactory::VideoDecoderFactory()
    : internal_h264_decoder_works_(IsInternalH264DecoderAvailable()) {
#ifdef __APPLE__
  factories_.push_back(livekit_ffi::CreateObjCVideoDecoderFactory());
#endif

#ifdef WEBRTC_ANDROID
  factories_.push_back(CreateAndroidVideoDecoderFactory());
#endif

#if defined(USE_NVIDIA_VIDEO_CODEC)
  if (webrtc::NvidiaVideoDecoderFactory::IsSupported()) {
    factories_.push_back(std::make_unique<webrtc::NvidiaVideoDecoderFactory>());
  }
#endif

#if defined(USE_VAAPI_VIDEO_CODEC) && defined(__linux__) && defined(__x86_64__)
  // Probe VA-API lazily on first format query or decoder creation so app
  // startup does not open DRM render nodes or load VA/FFmpeg drivers.
  vaapi_factory_ = std::make_unique<webrtc::VAAPIVideoDecoderFactory>(
      internal_h264_decoder_works_);
#endif

  if (!internal_h264_decoder_works_) {
    RTC_LOG(LS_WARNING) << "Internal H264 decoder is unavailable, "
                           "not advertising its formats";
  }
}

std::vector<webrtc::SdpVideoFormat> VideoDecoderFactory::GetSupportedFormats()
    const {
  std::vector<webrtc::SdpVideoFormat> formats;
  auto push_unique = [&formats](const webrtc::SdpVideoFormat& candidate) {
    if (!candidate.IsCodecInList(formats)) {
      formats.push_back(candidate);
    }
  };

  for (const auto& factory : factories_) {
    auto supported_formats = factory->GetSupportedFormats();
    formats.insert(formats.end(), supported_formats.begin(),
                   supported_formats.end());
  }

  formats.push_back(webrtc::SdpVideoFormat(webrtc::kVp8CodecName));
  for (const webrtc::SdpVideoFormat& format :
       webrtc::SupportedVP9DecoderCodecs())
    formats.push_back(format);
  if (internal_h264_decoder_works_) {
    for (const webrtc::SdpVideoFormat& h264_format :
         webrtc::SupportedH264DecoderCodecs()) {
      formats.push_back(h264_format);
    }
  }

  formats.push_back(webrtc::SdpVideoFormat(
      webrtc::SdpVideoFormat::AV1Profile0(),
      webrtc::LibaomAv1EncoderSupportedScalabilityModes()));

  // Append VA-API formats only if not already advertised, preserving SDP
  // payload-type allocation and codec preference ordering.
  if (vaapi_factory_) {
    for (const auto& supported_format : vaapi_factory_->GetSupportedFormats()) {
      push_unique(supported_format);
    }
  }
  return formats;
}

VideoDecoderFactory::CodecSupport VideoDecoderFactory::QueryCodecSupport(
    const webrtc::SdpVideoFormat& format,
    bool reference_scaling) const {
  if (reference_scaling) {
    webrtc::VideoCodecType codec =
        webrtc::PayloadStringToCodecType(format.name);
    if (codec != webrtc::kVideoCodecVP9 && codec != webrtc::kVideoCodecAV1) {
      return {/*is_supported=*/false, /*is_power_efficient=*/false};
    }
  }

  CodecSupport codec_support;
  codec_support.is_supported = format.IsCodecInList(GetSupportedFormats());
  if (codec_support.is_supported && vaapi_factory_) {
    auto vaapi_support =
        vaapi_factory_->QueryCodecSupport(format, reference_scaling);
    if (vaapi_support.is_power_efficient) {
      codec_support.is_power_efficient = true;
    }
  }
  return codec_support;
}

std::unique_ptr<webrtc::VideoDecoder> VideoDecoderFactory::Create(
    const webrtc::Environment& env, const webrtc::SdpVideoFormat& format) {
  auto create_software = [&](const webrtc::SdpVideoFormat& fmt)
      -> std::unique_ptr<webrtc::VideoDecoder> {
    if (absl::EqualsIgnoreCase(fmt.name, webrtc::kVp8CodecName))
      return webrtc::CreateVp8Decoder(env);
    if (absl::EqualsIgnoreCase(fmt.name, webrtc::kVp9CodecName))
      return webrtc::VP9Decoder::Create();
    if (absl::EqualsIgnoreCase(fmt.name, webrtc::kH264CodecName) &&
        internal_h264_decoder_works_)
      return webrtc::H264Decoder::Create();
#if defined(RTC_DAV1D_IN_INTERNAL_DECODER_FACTORY)
    if (absl::EqualsIgnoreCase(fmt.name, webrtc::kAv1CodecName)) {
      return webrtc::CreateDav1dDecoder();
    }
#endif
    return nullptr;
  };

  for (const auto& factory : factories_) {
    for (const auto& supported_format : factory->GetSupportedFormats()) {
      if (supported_format.IsSameCodec(format))
        return factory->Create(env, format);
    }
  }

  // IsSameCodec treats H.264 packetization-modes as distinct codecs, so when
  // the SFU sends mode=0 but the platform factory only advertises mode=1 the
  // strict match above fails. Retry with the factory's packetization-mode so
  // only that parameter is relaxed while the profile-level-id check is kept.
  if (absl::EqualsIgnoreCase(format.name, webrtc::kH264CodecName)) {
    for (const auto& factory : factories_) {
      for (const auto& sf : factory->GetSupportedFormats()) {
        if (!absl::EqualsIgnoreCase(sf.name, webrtc::kH264CodecName))
          continue;
        auto adjusted = format;
        auto it = sf.parameters.find("packetization-mode");
        if (it != sf.parameters.end())
          adjusted.parameters["packetization-mode"] = it->second;
        else
          adjusted.parameters.erase("packetization-mode");
        if (sf.IsSameCodec(adjusted))
          return factory->Create(env, adjusted);
      }
    }
  }

  if (vaapi_factory_) {
    auto wrap_vaapi = [&](std::unique_ptr<webrtc::VideoDecoder> hw)
        -> std::unique_ptr<webrtc::VideoDecoder> {
      if (!hw) {
        return nullptr;
      }
      if (auto sw = create_software(format)) {
        return webrtc::CreateVideoDecoderSoftwareFallbackWrapper(
            env, std::move(sw), std::move(hw));
      }
      return hw;
    };

    for (const auto& supported_format : vaapi_factory_->GetSupportedFormats()) {
      if (supported_format.IsSameCodec(format)) {
        if (auto hw = vaapi_factory_->Create(env, format)) {
          return wrap_vaapi(std::move(hw));
        }
        break;
      }
    }
  }

  if (auto sw = create_software(format)) {
    return sw;
  }

  RTC_LOG(LS_ERROR) << "No VideoDecoder found for " << format.name;
  return nullptr;
}

}  // namespace livekit_ffi
