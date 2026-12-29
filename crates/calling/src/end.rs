#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndKind {
    Normal,
    Cancelled,
    Declined,
    NoAnswer,
    Unavailable,
    AnsweredElsewhere,
    Forwarded,
    MediaError,
    RoomClosed,
    Removed,
    DeniedFromLobby,
    LobbyTimedOut,
    MeetingFull,
    LobbyFull,
    Other,
}

const SUB_CODE_DECLINED: i64 = 10603;
const SUB_CODES_NO_ANSWER: [i64; 2] = [10408, 10486];
const SUB_CODES_ROOM_CLOSED: [i64; 2] = [4097, 5030];
const SUB_CODES_REMOVED: [i64; 2] = [5000, 5300];
const SUB_CODE_DENIED_FROM_LOBBY: i64 = 5854;
const SUB_CODE_LOBBY_TIMED_OUT: i64 = 5855;
const SUB_CODE_LOBBY_FULL: i64 = 5807;

pub fn classify_end(code: i64, sub_code: i64) -> EndKind {
    if SUB_CODES_ROOM_CLOSED.contains(&sub_code) {
        return EndKind::RoomClosed;
    }
    match code {
        0 if SUB_CODES_REMOVED.contains(&sub_code) => EndKind::Removed,
        0 if sub_code == SUB_CODE_DENIED_FROM_LOBBY => EndKind::DeniedFromLobby,
        0 if sub_code == SUB_CODE_LOBBY_TIMED_OUT => EndKind::LobbyTimedOut,
        0 => EndKind::Normal,
        413 if sub_code == SUB_CODE_LOBBY_FULL => EndKind::LobbyFull,
        413 => EndKind::MeetingFull,
        487 => EndKind::Cancelled,
        603 => EndKind::Declined,
        408 => EndKind::NoAnswer,
        480 => EndKind::Unavailable,
        450 => EndKind::AnsweredElsewhere,
        451 | 452 => EndKind::Forwarded,
        410 => EndKind::MediaError,
        _ if sub_code == SUB_CODE_DECLINED => EndKind::Declined,
        _ if SUB_CODES_NO_ANSWER.contains(&sub_code) => EndKind::NoAnswer,
        _ => EndKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_map_to_their_meaning() {
        assert_eq!(classify_end(0, 5001), EndKind::Normal);
        assert_eq!(classify_end(487, 0), EndKind::Cancelled);
        assert_eq!(classify_end(603, 0), EndKind::Declined);
        assert_eq!(classify_end(408, 0), EndKind::NoAnswer);
        assert_eq!(classify_end(480, 0), EndKind::Unavailable);
        assert_eq!(classify_end(450, 0), EndKind::AnsweredElsewhere);
        assert_eq!(classify_end(451, 0), EndKind::Forwarded);
        assert_eq!(classify_end(452, 0), EndKind::Forwarded);
        assert_eq!(classify_end(410, 0), EndKind::MediaError);
    }

    #[test]
    fn a_closed_breakout_room_ends_with_its_own_sub_codes() {
        assert_eq!(classify_end(0, 4097), EndKind::RoomClosed);
        assert_eq!(classify_end(0, 5030), EndKind::RoomClosed);
        assert_eq!(classify_end(0, 5001), EndKind::Normal);
    }

    #[test]
    fn being_removed_ends_with_its_own_sub_codes() {
        assert_eq!(classify_end(0, 5000), EndKind::Removed);
        assert_eq!(classify_end(0, 5300), EndKind::Removed);
        assert_eq!(classify_end(500, 5000), EndKind::Other);
    }

    #[test]
    fn a_join_that_fails_at_the_door_says_why() {
        assert_eq!(classify_end(0, 5854), EndKind::DeniedFromLobby);
        assert_eq!(classify_end(0, 5855), EndKind::LobbyTimedOut);
        assert_eq!(classify_end(413, 5807), EndKind::LobbyFull);
        assert_eq!(classify_end(413, 0), EndKind::MeetingFull);
    }

    #[test]
    fn unknown_codes_fall_back_to_the_sub_code() {
        assert_eq!(classify_end(500, 10603), EndKind::Declined);
        assert_eq!(classify_end(500, 10408), EndKind::NoAnswer);
        assert_eq!(classify_end(500, 10486), EndKind::NoAnswer);
        assert_eq!(classify_end(500, 10600), EndKind::Other);
        assert_eq!(classify_end(500, 0), EndKind::Other);
    }
}
