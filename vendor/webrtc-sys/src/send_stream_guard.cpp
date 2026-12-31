#include "livekit/send_stream_guard.h"

#include <algorithm>
#include <memory>
#include <optional>
#include <utility>
#include <vector>

#include "api/peer_connection_interface.h"
#include "audio/audio_state.h"
#include "call/call.h"
#include "media/base/media_engine.h"

namespace livekit_ffi {
namespace {

class GuardedSendStream final : public webrtc::AudioSendStream {
 public:
  explicit GuardedSendStream(webrtc::AudioSendStream* inner) : inner_(inner) {}

  webrtc::AudioSendStream* inner() const { return inner_; }
  bool listed() const { return listed_; }

  void Start() override {
    // Without an external source, `Start()` adds the stream to `AudioState`.
    if (!inner_->GetConfig().external_source) {
      listed_ = true;
    }
    inner_->Start();
  }

  void Stop() override {
    inner_->Stop();
    if (!inner_->GetConfig().external_source) {
      listed_ = false;
    }
  }

  const Config& GetConfig() const override { return inner_->GetConfig(); }
  void Reconfigure(const Config& config,
                   webrtc::SetParametersCallback callback) override {
    inner_->Reconfigure(config, std::move(callback));
  }
  void SendAudioData(std::unique_ptr<webrtc::AudioFrame> frame) override {
    inner_->SendAudioData(std::move(frame));
  }
  bool SendTelephoneEvent(int payload_type,
                          int payload_frequency,
                          int event,
                          int duration_ms) override {
    return inner_->SendTelephoneEvent(payload_type, payload_frequency, event,
                                      duration_ms);
  }
  void SetMuted(bool muted) override { inner_->SetMuted(muted); }
  Stats GetStats() const override { return inner_->GetStats(); }
  Stats GetStats(bool has_remote_tracks) const override {
    return inner_->GetStats(has_remote_tracks);
  }

 private:
  webrtc::AudioSendStream* const inner_;
  bool listed_ = false;
};

class GuardedCall final : public webrtc::Call {
 public:
  GuardedCall(webrtc::scoped_refptr<webrtc::AudioState> audio_state,
              std::unique_ptr<webrtc::Call> inner)
      : audio_state_(std::move(audio_state)), inner_(std::move(inner)) {}

  webrtc::AudioSendStream* CreateAudioSendStream(
      const webrtc::AudioSendStream::Config& config) override {
    send_streams_.push_back(std::make_unique<GuardedSendStream>(
        inner_->CreateAudioSendStream(config)));
    return send_streams_.back().get();
  }

  void DestroyAudioSendStream(webrtc::AudioSendStream* send_stream) override {
    auto found = std::find_if(
        send_streams_.begin(), send_streams_.end(),
        [&](const auto& stream) { return stream.get() == send_stream; });
    RTC_CHECK(found != send_streams_.end());
    webrtc::AudioSendStream* inner = (*found)->inner();
    inner->Stop();
    if ((*found)->listed() && inner->GetConfig().external_source) {
      static_cast<webrtc::internal::AudioState*>(audio_state_.get())
          ->RemoveSendingStream(inner);
    }
    inner_->DestroyAudioSendStream(inner);
    send_streams_.erase(found);
  }

  webrtc::AudioReceiveStreamInterface* CreateAudioReceiveStream(
      const webrtc::AudioReceiveStreamInterface::Config& config) override {
    return inner_->CreateAudioReceiveStream(config);
  }
  void DestroyAudioReceiveStream(
      webrtc::AudioReceiveStreamInterface* receive_stream) override {
    inner_->DestroyAudioReceiveStream(receive_stream);
  }

  webrtc::VideoSendStream* CreateVideoSendStream(
      webrtc::VideoSendStream::Config config,
      webrtc::VideoEncoderConfig encoder_config,
      webrtc::EncoderSwitchRequestCallback callback) override {
    return inner_->CreateVideoSendStream(
        std::move(config), std::move(encoder_config), std::move(callback));
  }
  webrtc::VideoSendStream* CreateVideoSendStream(
      webrtc::VideoSendStream::Config config,
      webrtc::VideoEncoderConfig encoder_config,
      webrtc::EncoderSwitchRequestCallback callback,
      std::unique_ptr<webrtc::FecController> fec_controller) override {
    return inner_->CreateVideoSendStream(
        std::move(config), std::move(encoder_config), std::move(callback),
        std::move(fec_controller));
  }
  void DestroyVideoSendStream(webrtc::VideoSendStream* send_stream) override {
    inner_->DestroyVideoSendStream(send_stream);
  }

  webrtc::VideoReceiveStreamInterface* CreateVideoReceiveStream(
      webrtc::VideoReceiveStreamInterface::Config configuration) override {
    return inner_->CreateVideoReceiveStream(std::move(configuration));
  }
  void DestroyVideoReceiveStream(
      webrtc::VideoReceiveStreamInterface* receive_stream) override {
    inner_->DestroyVideoReceiveStream(receive_stream);
  }

  webrtc::FlexfecReceiveStream* CreateFlexfecReceiveStream(
      const webrtc::FlexfecReceiveStream::Config config) override {
    return inner_->CreateFlexfecReceiveStream(config);
  }
  void DestroyFlexfecReceiveStream(
      webrtc::FlexfecReceiveStream* receive_stream) override {
    inner_->DestroyFlexfecReceiveStream(receive_stream);
  }

  void AddAdaptationResource(
      webrtc::scoped_refptr<webrtc::Resource> resource) override {
    inner_->AddAdaptationResource(std::move(resource));
  }
  webrtc::PacketReceiver* Receiver() override { return inner_->Receiver(); }
  webrtc::RtpTransportControllerSendInterface* GetTransportControllerSend()
      override {
    return inner_->GetTransportControllerSend();
  }
  Stats GetStats() const override { return inner_->GetStats(); }
  void SignalChannelNetworkState(webrtc::MediaType media,
                                 webrtc::NetworkState state) override {
    inner_->SignalChannelNetworkState(media, state);
  }
  void OnAudioTransportOverheadChanged(int overhead_per_packet) override {
    inner_->OnAudioTransportOverheadChanged(overhead_per_packet);
  }
  void OnUpdateSyncGroup(webrtc::AudioReceiveStreamInterface& stream,
                         absl::string_view sync_group) override {
    inner_->OnUpdateSyncGroup(stream, sync_group);
  }
  void OnSentPacket(const webrtc::SentPacketInfo& sent_packet) override {
    inner_->OnSentPacket(sent_packet);
  }
  void SetClientBitratePreferences(
      const webrtc::BitrateSettings& preferences) override {
    inner_->SetClientBitratePreferences(preferences);
  }
  void SetPreferredRtcpCcAckType(webrtc::RtcpFeedbackType type) override {
    inner_->SetPreferredRtcpCcAckType(type);
  }
  std::optional<int> FeedbackAccordingToRfc8888Count() override {
    return inner_->FeedbackAccordingToRfc8888Count();
  }
  std::optional<int> FeedbackAccordingToTransportCcCount() override {
    return inner_->FeedbackAccordingToTransportCcCount();
  }
  void DisconnectFromNetworkThread() override {
    inner_->DisconnectFromNetworkThread();
  }
  webrtc::TaskQueueBase* network_thread() const override {
    return inner_->network_thread();
  }
  webrtc::TaskQueueBase* worker_thread() const override {
    return inner_->worker_thread();
  }

 private:
  const webrtc::scoped_refptr<webrtc::AudioState> audio_state_;
  const std::unique_ptr<webrtc::Call> inner_;
  std::vector<std::unique_ptr<GuardedSendStream>> send_streams_;
};

class SendStreamGuard final : public webrtc::MediaFactory {
 public:
  explicit SendStreamGuard(std::unique_ptr<webrtc::MediaFactory> inner)
      : inner_(std::move(inner)) {}

  std::unique_ptr<webrtc::Call> CreateCall(webrtc::CallConfig config) override {
    auto audio_state = config.audio_state;
    return std::make_unique<GuardedCall>(std::move(audio_state),
                                         inner_->CreateCall(std::move(config)));
  }

  std::unique_ptr<webrtc::MediaEngineInterface> CreateMediaEngine(
      const webrtc::Environment& env,
      webrtc::PeerConnectionFactoryDependencies& dependencies) override {
    return inner_->CreateMediaEngine(env, dependencies);
  }

 private:
  const std::unique_ptr<webrtc::MediaFactory> inner_;
};

}  // namespace

std::unique_ptr<webrtc::MediaFactory> create_send_stream_guard(
    std::unique_ptr<webrtc::MediaFactory> media_factory) {
  return std::make_unique<SendStreamGuard>(std::move(media_factory));
}

}  // namespace livekit_ffi
