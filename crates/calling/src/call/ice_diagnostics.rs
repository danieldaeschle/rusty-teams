use libwebrtc::stats::RtcStats;

pub(crate) fn format_ice_failure_diagnostics(gathered: &[String], stats: &[RtcStats]) -> String {
    let describe_candidate = |candidate_id: &str| {
        stats
            .iter()
            .find_map(|entry| match entry {
                RtcStats::LocalCandidate(local) if local.rtc.id == candidate_id => {
                    Some(&local.local_candidate)
                }
                RtcStats::RemoteCandidate(remote) if remote.rtc.id == candidate_id => {
                    Some(&remote.remote_candidate)
                }
                _ => None,
            })
            .map(|candidate| {
                let kind = candidate
                    .candidate_type
                    .map(|kind| format!("{kind:?}"))
                    .unwrap_or_default();
                let relay = candidate
                    .relay_protocol
                    .map(|relay| format!(" via {relay:?}"))
                    .unwrap_or_default();
                format!("{kind}/{}{relay}", candidate.protocol)
            })
            .unwrap_or_else(|| "?".into())
    };
    let pairs: Vec<String> = stats
        .iter()
        .filter_map(|entry| match entry {
            RtcStats::CandidatePair(entry) => {
                let pair = &entry.candidate_pair;
                let state = pair
                    .state
                    .map(|value| format!("{value:?}"))
                    .unwrap_or_else(|| "Unknown".into());
                Some(format!(
                    "{} <-> {} [{state}{}, req={}/{}, pkt={}/{}]",
                    describe_candidate(&pair.local_candidate_id),
                    describe_candidate(&pair.remote_candidate_id),
                    if pair.nominated { ", nominated" } else { "" },
                    pair.requests_sent,
                    pair.responses_received,
                    pair.packets_sent,
                    pair.packets_received,
                ))
            }
            _ => None,
        })
        .collect();
    let local_items: Vec<String> = gathered
        .iter()
        .filter_map(|candidate| {
            let parsed = crate::candidates::teams_candidate(candidate)?;
            let tokens: Vec<&str> = parsed.split_whitespace().collect();
            let transport = tokens.get(2)?;
            let port = tokens.get(5)?;
            let kind = tokens.get(7)?;
            Some(format!("{kind}/{transport}:{port}"))
        })
        .collect();
    let local_summary = if local_items.is_empty() {
        "none".to_owned()
    } else {
        local_items.join("; ")
    };
    format!(
        "local=[{local_summary}] pairs=[{}]",
        if pairs.is_empty() {
            "none".to_owned()
        } else {
            pairs.join("; ")
        }
    )
}

#[cfg(test)]
mod tests {
    use libwebrtc::stats::dictionaries::{
        CandidatePairStats, IceCandidateStats, RtcStats as RtcStatsBase,
    };
    use libwebrtc::stats::{
        CandidatePairStats as PairEntry, IceCandidatePairState, IceCandidateType,
        IceServerTransportProtocol, LocalCandidateStats, RemoteCandidateStats, RtcStats,
    };

    use super::format_ice_failure_diagnostics;

    #[test]
    fn ice_failure_diagnostics_lists_local_candidates_and_pairs() {
        let gathered = vec![
            "candidate:1 1 udp 2122260223 10.0.0.2 50000 typ host generation 0".to_owned(),
            "candidate:2 1 tcp 41885439 203.0.113.7 443 typ relay raddr 10.0.0.2 rport 50001"
                .to_owned(),
        ];
        let stats = vec![
            RtcStats::LocalCandidate(LocalCandidateStats {
                rtc: RtcStatsBase {
                    id: "LC1".into(),
                    ..Default::default()
                },
                local_candidate: IceCandidateStats {
                    protocol: "tcp".into(),
                    candidate_type: Some(IceCandidateType::Relay),
                    relay_protocol: Some(IceServerTransportProtocol::Tls),
                    ..Default::default()
                },
            }),
            RtcStats::RemoteCandidate(RemoteCandidateStats {
                rtc: RtcStatsBase {
                    id: "RC1".into(),
                    ..Default::default()
                },
                remote_candidate: IceCandidateStats {
                    protocol: "tcp".into(),
                    candidate_type: Some(IceCandidateType::Relay),
                    ..Default::default()
                },
            }),
            RtcStats::CandidatePair(PairEntry {
                rtc: RtcStatsBase {
                    id: "CP1".into(),
                    ..Default::default()
                },
                candidate_pair: CandidatePairStats {
                    local_candidate_id: "LC1".into(),
                    remote_candidate_id: "RC1".into(),
                    state: Some(IceCandidatePairState::Failed),
                    nominated: true,
                    requests_sent: 3,
                    responses_received: 0,
                    packets_sent: 0,
                    packets_received: 0,
                    ..Default::default()
                },
            }),
        ];
        let text = format_ice_failure_diagnostics(&gathered, &stats);
        assert!(text.contains("host/UDP:50000"));
        assert!(text.contains("relay/TCP-PASS:443"));
        assert!(!text.contains("203.0.113.7"));
        assert!(!text.contains("10.0.0.2"));
        assert!(
            text.contains("Relay/tcp via Tls <-> Relay/tcp [Failed, nominated, req=3/0, pkt=0/0]")
        );

        let filtered_only =
            vec!["candidate:9 1 udp 2122260223 abcd.local 50000 typ host generation 0".to_owned()];
        assert_eq!(
            format_ice_failure_diagnostics(&filtered_only, &[]),
            "local=[none] pairs=[none]"
        );
    }
}
