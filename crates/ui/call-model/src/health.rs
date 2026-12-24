use calling::{CallHealth, HealthSample, MediaPath, NetworkLevel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthBanner {
    Network,
    Cpu,
}

#[derive(Debug, Clone)]
pub struct HealthState {
    pub latest: Option<CallHealth>,
    pub incoming_video: bool,
    network_closed: bool,
    cpu_closed: bool,
}

impl Default for HealthState {
    fn default() -> Self {
        HealthState {
            latest: None,
            incoming_video: true,
            network_closed: false,
            cpu_closed: false,
        }
    }
}

impl HealthState {
    pub fn apply(&mut self, health: CallHealth) {
        if health.level == NetworkLevel::Good {
            self.network_closed = false;
        }
        if !health.cpu_limited {
            self.cpu_closed = false;
        }
        self.latest = Some(health);
    }

    pub fn level(&self) -> NetworkLevel {
        self.latest
            .as_ref()
            .map_or(NetworkLevel::Good, |health| health.level)
    }

    pub fn banner(&self, effects_on: bool) -> Option<HealthBanner> {
        let health = self.latest.as_ref()?;
        if health.level != NetworkLevel::Good && self.incoming_video && !self.network_closed {
            Some(HealthBanner::Network)
        } else if health.cpu_limited && effects_on && !self.cpu_closed {
            Some(HealthBanner::Cpu)
        } else {
            None
        }
    }

    pub fn close_banner(&mut self, banner: HealthBanner) {
        match banner {
            HealthBanner::Network => self.network_closed = true,
            HealthBanner::Cpu => self.cpu_closed = true,
        }
    }
}

pub fn level_text(level: NetworkLevel) -> &'static str {
    match level {
        NetworkLevel::Good => crate::i18n::tr_static("calls.model.level_good"),
        NetworkLevel::Poor => crate::i18n::tr_static("calls.model.level_poor"),
        NetworkLevel::Bad => crate::i18n::tr_static("calls.model.level_bad"),
    }
}

fn rate_text(kilobits_per_second: f64) -> String {
    if kilobits_per_second >= 1000. {
        format!(
            "{} Mbps",
            app_base::format::decimal_label(kilobits_per_second / 1000., 1)
        )
    } else {
        format!("{kilobits_per_second:.0} kbps")
    }
}

pub fn network_rows(sample: &HealthSample) -> Vec<(&'static str, String)> {
    vec![
        (
            crate::i18n::tr_static("calls.model.net_loss"),
            format!(
                "{}%",
                app_base::format::decimal_label(sample.loss_percent, 1)
            ),
        ),
        (
            crate::i18n::tr_static("calls.model.net_round_trip"),
            format!("{:.0} ms", sample.round_trip_ms),
        ),
        (
            crate::i18n::tr_static("calls.model.net_jitter"),
            format!("{:.0} ms", sample.jitter_ms),
        ),
        (
            crate::i18n::tr_static("calls.model.net_sent"),
            rate_text(sample.sent_kbps),
        ),
        (
            crate::i18n::tr_static("calls.model.net_received"),
            rate_text(sample.received_kbps),
        ),
    ]
}

/// What the camera or the share sends; empty while neither does.
pub fn video_rows(sample: &HealthSample) -> Vec<(&'static str, String)> {
    let active = sample.video_width > 0 || sample.video_sent_kbps > 0. || sample.video_fps > 0.;
    if !active {
        return Vec::new();
    }
    let mut rows = Vec::new();
    if sample.video_width > 0 && sample.video_height > 0 {
        rows.push((
            crate::i18n::tr_static("calls.health.resolution"),
            format!("{}×{}", sample.video_width, sample.video_height),
        ));
    }
    // Also at 0 fps: that is a stalled picture.
    rows.push((
        crate::i18n::tr_static("calls.health.frame_rate"),
        format!("{:.0} fps", sample.video_fps),
    ));
    rows.push((
        crate::i18n::tr_static("calls.health.bitrate"),
        rate_text(sample.video_sent_kbps),
    ));
    let limit = match sample.limitation {
        calling::Limitation::Cpu => Some("CPU".to_owned()),
        calling::Limitation::Bandwidth => {
            Some(app_base::ui_locale::tr("calls.health.limited_bandwidth"))
        }
        calling::Limitation::None => None,
    };
    rows.extend(limit.map(|limit| (crate::i18n::tr_static("calls.health.limited_by"), limit)));
    rows
}

pub fn transport_text(health: &CallHealth) -> String {
    match health.transport.srtp_cipher.as_str() {
        "" => app_base::ui_locale::tr("calls.model.transport"),
        cipher => {
            app_base::ui_locale::tr_with("calls.model.transport_cipher", &[("cipher", cipher)])
        }
    }
}

pub fn media_text(health: &CallHealth, peer_name: &str) -> Option<String> {
    match health.path {
        MediaPath::Direct => Some(app_base::ui_locale::tr_with(
            "calls.model.media_direct",
            &[("name", peer_name)],
        )),
        MediaPath::Mixer => Some(app_base::ui_locale::tr("calls.model.media_mixer")),
        MediaPath::Pending => None,
    }
}

#[cfg(test)]
mod tests {
    use calling::TransportDetails;

    use super::*;

    fn health(level: NetworkLevel, cpu_limited: bool) -> CallHealth {
        CallHealth {
            level,
            cpu_limited,
            sample: HealthSample::default(),
            transport: TransportDetails {
                srtp_cipher: "AEAD_AES_128_GCM".into(),
                ..TransportDetails::default()
            },
            path: MediaPath::Direct,
        }
    }

    #[test]
    fn the_network_banner_shows_while_unstable_and_stays_closed_until_the_level_recovers() {
        let mut state = HealthState::default();
        assert_eq!(state.banner(true), None);
        state.apply(health(NetworkLevel::Poor, false));
        assert_eq!(state.banner(true), Some(HealthBanner::Network));
        state.close_banner(HealthBanner::Network);
        state.apply(health(NetworkLevel::Bad, false));
        assert_eq!(state.banner(true), None);
        state.apply(health(NetworkLevel::Good, false));
        state.apply(health(NetworkLevel::Poor, false));
        assert_eq!(state.banner(true), Some(HealthBanner::Network));
    }

    #[test]
    fn the_network_banner_is_pointless_once_incoming_video_is_off() {
        let mut state = HealthState::default();
        state.apply(health(NetworkLevel::Poor, false));
        state.incoming_video = false;
        assert_eq!(state.banner(true), None);
    }

    #[test]
    fn the_cpu_banner_needs_effects_to_turn_off_and_has_its_own_close() {
        let mut state = HealthState::default();
        state.apply(health(NetworkLevel::Good, true));
        assert_eq!(state.banner(false), None);
        assert_eq!(state.banner(true), Some(HealthBanner::Cpu));
        state.close_banner(HealthBanner::Cpu);
        state.apply(health(NetworkLevel::Good, true));
        assert_eq!(state.banner(true), None);
        state.apply(health(NetworkLevel::Good, false));
        state.apply(health(NetworkLevel::Good, true));
        assert_eq!(state.banner(true), Some(HealthBanner::Cpu));
    }

    #[test]
    fn the_popover_names_the_transport_and_the_media_path_without_claiming_end_to_end() {
        let mut found = health(NetworkLevel::Good, false);
        assert_eq!(
            transport_text(&found),
            "Transport: DTLS-SRTP (AEAD_AES_128_GCM)"
        );
        assert_eq!(
            media_text(&found, "Mara").as_deref(),
            Some("Media: direct to Mara")
        );
        found.path = MediaPath::Mixer;
        assert_eq!(
            media_text(&found, "Mara").as_deref(),
            Some("Media: via Microsoft media server")
        );
        found.path = MediaPath::Pending;
        assert_eq!(media_text(&found, "Mara"), None);
    }

    #[test]
    fn rates_switch_to_megabits_from_a_thousand() {
        let sample = HealthSample {
            sent_kbps: 420.4,
            received_kbps: 1180.,
            ..HealthSample::default()
        };
        let rows = network_rows(&sample);
        assert_eq!(rows[3].1, "420 kbps");
        assert_eq!(rows[4].1, "1.2 Mbps");
    }

    #[test]
    fn a_stalled_picture_keeps_its_rows_and_no_picture_has_none() {
        assert!(video_rows(&HealthSample::default()).is_empty());
        let stalled = HealthSample {
            video_width: 1280,
            video_height: 720,
            limitation: calling::Limitation::Cpu,
            ..HealthSample::default()
        };
        let values: Vec<String> = video_rows(&stalled).into_iter().map(|row| row.1).collect();
        assert_eq!(values, ["1280×720", "0 fps", "0 kbps", "CPU"]);
    }
}
