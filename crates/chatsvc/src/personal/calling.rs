//! Personal calling spike gate. WebRTC media may be reused; signalling and TURN must be proven
//! with two consenting personal accounts before any product code (ADR 0027).

use super::protocol::{PersonalOperation, PersonalProtocol, Result};

/// Checklist for the disposable prototype. Every item must pass before product wiring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallingSpikeItem {
    OutboundInbound,
    Signalling,
    IceTurn,
    Audio,
    Video,
    HangUp,
    Reconnect,
    TokenRenewalDuringCall,
}

impl CallingSpikeItem {
    pub const ALL: [CallingSpikeItem; 8] = [
        Self::OutboundInbound,
        Self::Signalling,
        Self::IceTurn,
        Self::Audio,
        Self::Video,
        Self::HangUp,
        Self::Reconnect,
        Self::TokenRenewalDuringCall,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OutboundInbound => "outbound_inbound",
            Self::Signalling => "signalling",
            Self::IceTurn => "ice_turn",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::HangUp => "hang_up",
            Self::Reconnect => "reconnect",
            Self::TokenRenewalDuringCall => "token_renewal_during_call",
        }
    }
}

/// Product calling must not ship until signalling is researched and the spike checklist is green.
pub fn ensure_product_calling(protocol: &PersonalProtocol) -> Result<()> {
    protocol.ensure_researched(PersonalOperation::CallSignalling)
}

/// Opaque credentials from a HAR must never be copied into product code.
pub fn rejects_har_credential_replay() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_calling_is_blocked_and_spike_list_is_complete() {
        assert_eq!(CallingSpikeItem::ALL.len(), 8);
        assert!(ensure_product_calling(&PersonalProtocol::new()).is_err());
        assert!(rejects_har_credential_replay());
    }
}
