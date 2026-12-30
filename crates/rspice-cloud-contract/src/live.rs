//! What goes over the connection of a live session.
//!
//! An app sends a class byte, the app it is for, and the content. The server
//! puts the sender's account and app where the recipient was and passes the
//! message on. It never reads the content: the class alone says who may send
//! a message and who gets it.

use uuid::Uuid;

/// WebSocket protocol of a live session.
pub const LIVE_SESSION_PROTOCOL: &str = "rspice.live.v1";
/// Prefix of the ticket, which an app offers as a second protocol. The server
/// never selects it.
pub const LIVE_SESSION_TICKET_PROTOCOL_PREFIX: &str = "rspice.ticket.";
/// The host's app ended the session or a guest's app left it.
pub const LIVE_CLOSE_LEFT: u16 = 1000;

/// The first byte of a message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum LiveFrameClass {
    /// What a person looks at. For everybody.
    Presence = 0,
    /// Where a person points. For everybody.
    Cursor = 1,
    /// A request to the host. Everybody may send it, and only the host gets it.
    Request = 2,
    /// A changed document. From the host, for everybody or one app; from a
    /// guest who may edit, for the host.
    Change = 3,
    /// Anything else the host says, for everybody or one app.
    Host = 4,
    /// The server says that an app came or went, or may do something else now.
    /// The content is a [`LiveArrival`] byte and a [`LiveRole`] byte, and the
    /// account and app are the ones it is about.
    Arrival = 5,
}

impl LiveFrameClass {
    #[must_use]
    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Presence),
            1 => Some(Self::Cursor),
            2 => Some(Self::Request),
            3 => Some(Self::Change),
            4 => Some(Self::Host),
            5 => Some(Self::Arrival),
            _ => None,
        }
    }

    /// Whether a newer message of this class makes an older one worthless, so
    /// that a slow connection may miss some.
    #[must_use]
    pub const fn passing(self) -> bool {
        matches!(self, Self::Presence | Self::Cursor)
    }
}

/// How an app came or went.
///
/// An app that connects hears of every app already there, and of itself last.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum LiveArrival {
    /// It is connected.
    Here = 0,
    /// Its connection broke. It may come back.
    Dropped = 1,
    /// Its person left or closed the window. It does not come back.
    Left = 2,
    /// It is still there, with another role.
    Role = 3,
}

impl LiveArrival {
    #[must_use]
    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Here),
            1 => Some(Self::Dropped),
            2 => Some(Self::Left),
            3 => Some(Self::Role),
            _ => None,
        }
    }
}

/// What an app may do in the session. The server vouches for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum LiveRole {
    Looks = 0,
    Edits = 1,
    Hosts = 2,
}

impl LiveRole {
    #[must_use]
    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Looks),
            1 => Some(Self::Edits),
            2 => Some(Self::Hosts),
            _ => None,
        }
    }
}

/// A message as an app sends it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SentLiveFrame<'a> {
    pub class: LiveFrameClass,
    /// The one app it is for, or everybody. Only the host can choose.
    pub to: Option<Uuid>,
    pub content: &'a [u8],
}

impl<'a> SentLiveFrame<'a> {
    /// Bytes in front of the content.
    pub const HEADER: usize = 1 + 16;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(Self::HEADER + self.content.len());
        bytes.push(self.class as u8);
        bytes.extend_from_slice(self.to.unwrap_or(Uuid::nil()).as_bytes());
        bytes.extend_from_slice(self.content);
        bytes
    }

    #[must_use]
    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        let (header, content) = bytes.split_at_checked(Self::HEADER)?;
        let to = Uuid::from_slice(&header[1..]).ok()?;
        Some(Self {
            class: LiveFrameClass::from_byte(header[0])?,
            to: (!to.is_nil()).then_some(to),
            content,
        })
    }
}

/// A message as the server passes it on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeliveredLiveFrame<'a> {
    pub class: LiveFrameClass,
    /// Whose app sent it. The server vouches for both.
    pub account: Uuid,
    pub app: Uuid,
    pub content: &'a [u8],
}

impl<'a> DeliveredLiveFrame<'a> {
    /// Bytes in front of the content.
    pub const HEADER: usize = 1 + 16 + 16;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(Self::HEADER + self.content.len());
        bytes.push(self.class as u8);
        bytes.extend_from_slice(self.account.as_bytes());
        bytes.extend_from_slice(self.app.as_bytes());
        bytes.extend_from_slice(self.content);
        bytes
    }

    #[must_use]
    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        let (header, content) = bytes.split_at_checked(Self::HEADER)?;
        Some(Self {
            class: LiveFrameClass::from_byte(header[0])?,
            account: Uuid::from_slice(&header[1..17]).ok()?,
            app: Uuid::from_slice(&header[17..]).ok()?,
            content,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_survive_the_wire_and_cut_ones_do_not_pass() {
        let sent = SentLiveFrame {
            class: LiveFrameClass::Change,
            to: Some(Uuid::from_u128(7)),
            content: b"sheet",
        };
        let bytes = sent.encode();
        assert_eq!(SentLiveFrame::decode(&bytes), Some(sent));
        assert_eq!(SentLiveFrame::decode(&bytes[..16]), None);
        assert_eq!(SentLiveFrame::decode(&[9; 17]), None, "unknown class");
        let everybody = SentLiveFrame { to: None, ..sent };
        assert_eq!(SentLiveFrame::decode(&everybody.encode()), Some(everybody));

        let delivered = DeliveredLiveFrame {
            class: LiveFrameClass::Arrival,
            account: Uuid::from_u128(1),
            app: Uuid::from_u128(2),
            content: &[LiveArrival::Dropped as u8, LiveRole::Looks as u8],
        };
        let bytes = delivered.encode();
        assert_eq!(DeliveredLiveFrame::decode(&bytes), Some(delivered));
        assert_eq!(DeliveredLiveFrame::decode(&bytes[..32]), None);
    }
}
