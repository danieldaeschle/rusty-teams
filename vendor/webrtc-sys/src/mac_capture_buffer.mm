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

// WebRTC's AudioDeviceMac::CaptureWorkerThread (prebuilt) records stereo into a buffer of 1920
// bytes and tells the converter it has 3840. The converter touches the last byte it was told
// about, on the heap behind the buffer: a crash when nothing is mapped there (#1862).
//
// This definition takes the place of AudioToolbox's for all code linked into the app. It passes
// the call on with no more room announced than the packets asked for need.

#include "livekit/mac_capture_buffer.h"

#include <AudioToolbox/AudioToolbox.h>
#include <dlfcn.h>

#include <algorithm>

namespace livekit_ffi {

void LinkMacCaptureBufferFix() {}

}  // namespace livekit_ffi

extern "C" OSStatus AudioConverterFillComplexBuffer(
    AudioConverterRef converter,
    AudioConverterComplexInputDataProc input_proc,
    void* input_proc_user_data,
    UInt32* io_packets,
    AudioBufferList* output,
    AudioStreamPacketDescription* packet_descriptions) {
  using Fill = decltype(&AudioConverterFillComplexBuffer);
  static const Fill system_fill =
      reinterpret_cast<Fill>(dlsym(RTLD_NEXT, "AudioConverterFillComplexBuffer"));
  if (!system_fill) {
    return kAudioConverterErr_UnspecifiedError;
  }

  AudioStreamBasicDescription format = {};
  UInt32 size = sizeof(format);
  if (io_packets && output &&
      AudioConverterGetProperty(converter, kAudioConverterCurrentOutputStreamDescription, &size,
                                &format) == noErr &&
      format.mFormatID == kAudioFormatLinearPCM && format.mBytesPerPacket > 0) {
    const UInt64 needed = static_cast<UInt64>(*io_packets) * format.mBytesPerPacket;
    for (UInt32 i = 0; i < output->mNumberBuffers; ++i) {
      AudioBuffer& buffer = output->mBuffers[i];
      buffer.mDataByteSize =
          static_cast<UInt32>(std::min<UInt64>(buffer.mDataByteSize, needed));
    }
  }
  return system_fill(converter, input_proc, input_proc_user_data, io_packets, output,
                     packet_descriptions);
}
