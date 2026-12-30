//! Checks of what the server says about live sessions.
//!
//! A ticket opens a connection. Before the app offers one anywhere, it must be
//! for this session and this window, and lead to the server that issued it.

use rspice_cloud_contract::{
    CAPABILITY_TOKEN_LENGTH, JoinedLiveSession, LIVE_SESSION_PROTOCOL,
    LIVE_SESSION_TICKET_PROTOCOL_PREFIX, LiveSession, LiveSessionAdmission,
    LiveSessionTicketProtocol, Uuid, is_canonical_capability_token,
};

use crate::validation::parse_timestamp_text;

/// Crockford base-32 alphabet, matching the service's join-code generator.
const JOIN_CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Join codes display as `XXXXX-XXXXX`: ten alphabet characters and a dash.
const JOIN_CODE_DISPLAY_LENGTH: usize = 11;

/// The ticket's time limit is the server's business. The clock of this computer
/// may be minutes off, and must not keep anybody out of a session.
pub(crate) fn valid_live_session_ticket(
    ticket: &LiveSessionTicketProtocol,
    session_id: Uuid,
    client_instance_id: Uuid,
) -> bool {
    ticket.protocol == LIVE_SESSION_PROTOCOL
        && !session_id.is_nil()
        && !client_instance_id.is_nil()
        && ticket.client_instance_id == client_instance_id
        && ticket.websocket_endpoint == format!("/api/v1/live-sessions/{session_id}/connect")
        && ticket
            .ticket_protocol
            .strip_prefix(LIVE_SESSION_TICKET_PROTOCOL_PREFIX)
            .is_some_and(|token| {
                token.len() == CAPABILITY_TOKEN_LENGTH && is_canonical_capability_token(token)
            })
        && parse_timestamp_text(&ticket.expires_at).is_some()
}

/// A session response is structurally sound when it names itself and its
/// host, and the host is present in the roster the service filtered.
pub(crate) fn valid_live_session(session: &LiveSession) -> bool {
    !session.id.is_nil()
        && !session.host_principal_id.is_nil()
        && session
            .participants
            .iter()
            .any(|participant| participant.principal_id == session.host_principal_id)
}

/// A join response is coherent when the ticket's presence matches the
/// admission: admitted joins carry a ticket, pending joins carry none, and a
/// removed admission is never a successful join.
pub(crate) fn joined_session_is_coherent(joined: &JoinedLiveSession) -> bool {
    match joined.admission {
        LiveSessionAdmission::Admitted => joined.ticket.is_some(),
        LiveSessionAdmission::Pending => joined.ticket.is_none(),
        LiveSessionAdmission::Removed => false,
    }
}

/// A join code is exactly its display form: `XXXXX-XXXXX` over the Crockford
/// alphabet. The code is human-relayable and anything else is a service bug.
pub(crate) fn valid_join_code(code: &str) -> bool {
    code.len() == JOIN_CODE_DISPLAY_LENGTH
        && code.bytes().enumerate().all(|(index, byte)| {
            if index == JOIN_CODE_DISPLAY_LENGTH / 2 {
                byte == b'-'
            } else {
                JOIN_CODE_ALPHABET.contains(&byte)
            }
        })
}

#[cfg(test)]
mod tests {
    use rspice_cloud_contract::{LiveSessionCapability, LiveSessionParticipant, LiveSessionPolicy};

    use super::*;

    fn ticket(session_id: Uuid, client_instance_id: Uuid) -> LiveSessionTicketProtocol {
        LiveSessionTicketProtocol {
            protocol: LIVE_SESSION_PROTOCOL.to_owned(),
            websocket_endpoint: format!("/api/v1/live-sessions/{session_id}/connect"),
            ticket_protocol: format!(
                "{LIVE_SESSION_TICKET_PROTOCOL_PREFIX}{}",
                "A".repeat(CAPABILITY_TOKEN_LENGTH)
            ),
            client_instance_id,
            expires_at: "2026-07-19T00:00:05Z".to_owned(),
        }
    }

    fn session(session_id: Uuid, host_principal_id: Uuid) -> LiveSession {
        LiveSession {
            id: session_id,
            host_principal_id,
            circuit_id: None,
            policy: LiveSessionPolicy {
                default_capability: LiveSessionCapability::Edit,
                approve_joins: false,
                allow_save_copy: false,
            },
            created_at: "2026-07-19T00:00:00Z".to_owned(),
            participants: vec![LiveSessionParticipant {
                principal_id: host_principal_id,
                display_name: "Host".to_owned(),
                capability: LiveSessionCapability::Edit,
                admission: LiveSessionAdmission::Admitted,
                joined_at: "2026-07-19T00:00:00Z".to_owned(),
            }],
        }
    }

    #[test]
    fn a_ticket_is_for_one_session_and_one_window() {
        let (session_id, window) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let good = ticket(session_id, window);
        assert!(valid_live_session_ticket(&good, session_id, window));
        let refused = |change: fn(&mut LiveSessionTicketProtocol)| {
            let mut ticket = ticket(session_id, window);
            change(&mut ticket);
            !valid_live_session_ticket(&ticket, session_id, window)
        };
        assert!(refused(|it| it.expires_at = "not a time".to_owned()));
        assert!(refused(|it| it.protocol = "rspice.live.v0".to_owned()));
        assert!(refused(|it| it.client_instance_id = Uuid::from_u128(9)));
        assert!(refused(|it| {
            let other = Uuid::from_u128(4);
            it.websocket_endpoint = format!("/api/v1/live-sessions/{other}/connect");
        }));
        assert!(refused(|it| {
            let garbage = "!".repeat(CAPABILITY_TOKEN_LENGTH);
            it.ticket_protocol = format!("{LIVE_SESSION_TICKET_PROTOCOL_PREFIX}{garbage}");
        }));
    }

    #[test]
    fn sessions_must_name_their_host_in_the_roster() {
        let session_id = Uuid::from_u128(1);
        let host = Uuid::from_u128(2);
        assert!(valid_live_session(&session(session_id, host)));

        let mut missing_host = session(session_id, host);
        missing_host.participants.clear();
        assert!(!valid_live_session(&missing_host));

        let mut nil_id = session(session_id, host);
        nil_id.id = Uuid::nil();
        assert!(!valid_live_session(&nil_id));
    }

    #[test]
    fn join_coherence_matches_ticket_presence_to_admission() {
        let base = session(Uuid::from_u128(1), Uuid::from_u128(2));
        let admitted_with_ticket = JoinedLiveSession {
            session: base.clone(),
            admission: LiveSessionAdmission::Admitted,
            capability: LiveSessionCapability::Edit,
            ticket: Some(ticket(Uuid::from_u128(1), Uuid::from_u128(3))),
        };
        assert!(joined_session_is_coherent(&admitted_with_ticket));

        let admitted_without_ticket = JoinedLiveSession {
            ticket: None,
            ..admitted_with_ticket
        };
        assert!(!joined_session_is_coherent(&admitted_without_ticket));

        let pending_without_ticket = JoinedLiveSession {
            session: base.clone(),
            admission: LiveSessionAdmission::Pending,
            capability: LiveSessionCapability::View,
            ticket: None,
        };
        assert!(joined_session_is_coherent(&pending_without_ticket));

        let pending_with_ticket = JoinedLiveSession {
            ticket: Some(ticket(Uuid::from_u128(1), Uuid::from_u128(3))),
            ..pending_without_ticket
        };
        assert!(!joined_session_is_coherent(&pending_with_ticket));

        let removed = JoinedLiveSession {
            session: base,
            admission: LiveSessionAdmission::Removed,
            capability: LiveSessionCapability::View,
            ticket: None,
        };
        assert!(!joined_session_is_coherent(&removed));
    }

    #[test]
    fn join_codes_are_exactly_their_display_form() {
        assert!(valid_join_code("ABCDE-FGHJK"));
        assert!(valid_join_code("01234-56789"));
        assert!(!valid_join_code("abcde-fghjk"), "lowercase is not display");
        assert!(!valid_join_code("ABCDEFGHJK"), "the dash is required");
        assert!(!valid_join_code("ABCDE-FGHU!"), "bad charset");
        assert!(!valid_join_code("ABCDE-FGHJKX"), "too long");
        assert!(!valid_join_code("ABCDU-FGHJK"), "U is not Crockford");
    }
}
