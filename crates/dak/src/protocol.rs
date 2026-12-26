//! The Rust side of bridge/src/protocol.ts. Unknown fields are ignored and
//! unknown events are skipped, so a newer bridge keeps working with this app.
use serde::Deserialize;

pub const VERSION: u32 = 1;

#[derive(Debug, Clone, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub store: String,
    pub baileys: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Media {
    pub mime: Option<String>,
    pub name: Option<String>,
    pub size: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub seconds: Option<i64>,
    /// The loudness of a voice message, base64.
    pub waveform: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Quote {
    pub id: String,
    pub sender: Option<String>,
    pub text: String,
}

/// A person mentioned in a message: the raw @user placeholder and their id.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Mention {
    pub id: String,
    pub user: String,
}

/// Mentions recovered for a message stored before the app understood them.
#[derive(Debug, Clone, Deserialize)]
pub struct MentionUpdate {
    pub chat: String,
    pub id: String,
    pub mentions: Vec<Mention>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub chat: String,
    pub sender: Option<String>,
    pub sender_name: Option<String>,
    pub from_me: bool,
    pub ts: i64,
    pub kind: String,
    pub text: String,
    pub status: u8,
    pub quote: Option<Quote>,
    pub media: Option<Media>,
    pub forwarded: Option<i64>,
    pub album: Option<String>,
    pub thumb: Option<String>,
    pub link: Option<LinkCard>,
    /// People mentioned in `text`, whose raw @number placeholders are shown as names.
    #[serde(default)]
    pub mentions: Option<Vec<Mention>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LinkCard {
    pub url: String,
    pub title: String,
    pub text: Option<String>,
}

/// What a stored message shows before its file or page is here.
#[derive(Debug, Clone, Deserialize)]
pub struct Preview {
    pub chat: String,
    pub id: String,
    pub thumb: Option<String>,
    pub link: Option<LinkCard>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chat {
    pub id: String,
    pub name: Option<String>,
    pub ts: Option<i64>,
    pub unread: Option<i64>,
    pub pinned: Option<bool>,
    pub muted_until: Option<i64>,
    pub archived: Option<bool>,
    pub disappearing: Option<i64>,
    pub blocked: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessageId {
    pub chat: String,
    pub id: String,
}

/// A stored message that belongs to an album, or is one.
#[derive(Debug, Clone, Deserialize)]
pub struct AlbumLink {
    pub chat: String,
    pub id: String,
    pub album: Option<String>,
}

/// How often a message that is already stored was forwarded.
#[derive(Debug, Clone, Deserialize)]
pub struct Forwarded {
    pub chat: String,
    pub id: String,
    pub count: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Contact {
    pub id: String,
    pub name: Option<String>,
    pub notify: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StatusUpdate {
    pub chat: String,
    pub id: String,
    pub status: u8,
}

/// When someone got, read or played one of our messages, in Unix seconds.
#[derive(Debug, Clone, Deserialize)]
pub struct Receipt {
    pub chat: String,
    pub id: String,
    pub person: String,
    pub delivered: Option<i64>,
    pub read: Option<i64>,
    pub played: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Waveform {
    pub chat: String,
    pub id: String,
    pub waveform: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    History,
    Offline,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Link {
    Connecting,
    Pairing,
    Open,
    Offline,
    Unlinked,
    Replaced,
}

#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub id: String,
    pub name: Option<String>,
    pub username: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CallPhase {
    Offering,
    Ringing,
    Waiting,
    Connecting,
    Active,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

/// A WhatsApp call. Live event; never stored.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallInfo {
    pub id: String,
    pub chat: Option<String>,
    pub direction: CallDirection,
    #[serde(default)]
    pub group: bool,
    #[serde(default)]
    pub video: bool,
    #[serde(default)]
    pub video_on: bool,
    #[serde(default)]
    pub muted: bool,
    pub phase: CallPhase,
    pub name: Option<String>,
    pub since: Option<i64>,
    #[serde(default)]
    pub upgrade: bool,
    pub reason: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum Event {
    Chats { chats: Vec<Chat> },
    Contacts { contacts: Vec<Contact> },
    Messages { messages: Vec<Message>, origin: Origin },
    Status { updates: Vec<StatusUpdate> },
    Receipts { updates: Vec<Receipt> },
    Edit { chat: String, id: String, text: String, #[serde(default)] mentions: Option<Vec<Mention>> },
    Delete { chat: String, id: String },
    Reaction { chat: String, id: String, sender: String, emoji: String },
    ChatGone { chat: String },
    ChatCleared { chat: String },
    Blocklist { chats: Vec<String> },
    Forwarded {
        messages: Vec<Forwarded>,
        #[serde(default, rename = "viewOnce")]
        view_once: Vec<MessageId>,
        #[serde(default)]
        albums: Vec<AlbumLink>,
        #[serde(default)]
        previews: Vec<Preview>,
        #[serde(default)]
        mentions: Vec<MentionUpdate>,
        #[serde(default)]
        waveforms: Vec<Waveform>,
    },
    Members { chat: String, people: Vec<String> },
    Mark { chat: String, id: String, starred: Option<bool>, pinned: Option<bool>, #[serde(default)] gone: bool },
    Merge { from: String, to: String },
    Connection { state: Link, qr: Option<String>, user: Option<User> },
    History { progress: f64 },
    PhotoChanged { chat: String, removed: bool },
    /// Someone in the chat is online, typing, or both, plus when they were last
    /// seen (Unix seconds, when WhatsApp shares it). Live only; never stored.
    Presence {
        chat: String,
        online: bool,
        #[serde(default)]
        typing: bool,
        #[serde(default, rename = "lastSeen")]
        last_seen: Option<i64>,
        #[serde(default)]
        recording: bool,
        participant: Option<String>,
    },
    Call { call: CallInfo },
    /// `stream` is "local" for our camera's self-view, otherwise the other side's video.
    CallVideo { id: String, jpeg: String, #[serde(default)] stream: String },
    /// Something in a running call stopped working; `text` is for the user.
    CallProblem { text: String },
    #[serde(other)]
    Unknown,
}

/// One line from the bridge.
#[derive(Debug)]
pub enum Line {
    Reply { id: u64, result: Result<serde_json::Value, String> },
    Event { seq: Option<i64>, event: Event },
}

pub fn parse(line: &str) -> Result<Line, serde_json::Error> {
    #[derive(Deserialize)]
    struct Head {
        id: Option<serde_json::Value>,
        seq: Option<i64>,
        ok: Option<serde_json::Value>,
        error: Option<String>,
        event: Option<serde::de::IgnoredAny>,
    }
    let head: Head = serde_json::from_str(line)?;
    // Some events carry an `id` of their own, so `event` decides.
    if head.event.is_some() {
        return Ok(Line::Event { seq: head.seq, event: serde_json::from_str(line)? });
    }
    let result = match head.error {
        Some(e) => Err(e),
        None => Ok(head.ok.unwrap_or_default()),
    };
    Ok(Line::Reply { id: head.id.and_then(|v| v.as_u64()).unwrap_or(0), result })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_events_parse_with_their_optional_fields() {
        let line = r#"{"event":"call","call":{"id":"C1","chat":"1@s.whatsapp.net","direction":"incoming","group":false,"video":true,"videoOn":false,"muted":false,"phase":"ringing","name":"Meera"}}"#;
        let Ok(Line::Event { event: Event::Call { call }, .. }) = parse(line) else { panic!("call event must parse") };
        assert_eq!(call.id, "C1");
        assert_eq!(call.chat.as_deref(), Some("1@s.whatsapp.net"));
        assert_eq!(call.direction, CallDirection::Incoming);
        assert!(call.video && !call.video_on && !call.upgrade);
        assert_eq!(call.phase, CallPhase::Ringing);
        assert_eq!(call.name.as_deref(), Some("Meera"));

        let ended = r#"{"event":"call","call":{"id":"C1","direction":"outgoing","phase":"ended","upgrade":true,"reason":"remote_declined","detail":"x","since":12}}"#;
        let Ok(Line::Event { event: Event::Call { call }, .. }) = parse(ended) else { panic!("ended call event must parse") };
        assert_eq!(call.phase, CallPhase::Ended);
        assert!(call.upgrade);
        assert_eq!(call.reason.as_deref(), Some("remote_declined"));
        assert_eq!(call.since, Some(12));
    }

    #[test]
    fn call_video_events_and_unknown_events_are_separated() {
        let frame = r#"{"event":"callVideo","id":"C1","jpeg":"AQID"}"#;
        let Ok(Line::Event { event: Event::CallVideo { id, jpeg, stream }, .. }) = parse(frame) else { panic!("frame must parse") };
        assert_eq!((id.as_str(), jpeg.as_str(), stream.as_str()), ("C1", "AQID", ""));
        let problem = r#"{"event":"callProblem","id":"C1","text":"Your camera could not be used."}"#;
        assert!(matches!(parse(problem), Ok(Line::Event { event: Event::CallProblem { text }, .. }) if text == "Your camera could not be used."));
        let local = r#"{"event":"callVideo","id":"C1","stream":"local","jpeg":"AQID"}"#;
        assert!(matches!(parse(local), Ok(Line::Event { event: Event::CallVideo { stream, .. }, .. }) if stream == "local"));
        let waiting = r#"{"event":"call","call":{"id":"L1","direction":"outgoing","phase":"waiting"}}"#;
        assert!(matches!(parse(waiting), Ok(Line::Event { event: Event::Call { call }, .. }) if call.phase == CallPhase::Waiting));
        let unknown = r#"{"event":"callSomethingNew","id":"C1"}"#;
        assert!(matches!(parse(unknown), Ok(Line::Event { event: Event::Unknown, .. })));
    }

    #[test]
    fn mentions_and_system_notices_parse_with_their_optional_fields() {
        let line = r#"{"event":"messages","origin":"live","messages":[{"id":"m","chat":"1@s.whatsapp.net","fromMe":false,"ts":1,"kind":"system","text":"pinned a message.","status":3,"mentions":[{"id":"2@s.whatsapp.net","user":"2"}]}]}"#;
        let Ok(Line::Event { event: Event::Messages { messages, .. }, .. }) = parse(line) else { panic!("message event must parse") };
        assert_eq!(messages[0].kind, "system");
        assert_eq!(messages[0].mentions.as_deref(), Some(&[Mention { id: "2@s.whatsapp.net".into(), user: "2".into() }][..]));
        let old = r#"{"event":"messages","origin":"live","messages":[{"id":"m","chat":"1@s.whatsapp.net","fromMe":false,"ts":1,"kind":"text","text":"hi","status":3}]}"#;
        assert!(matches!(parse(old), Ok(Line::Event { event: Event::Messages { messages, .. }, .. }) if messages[0].mentions.is_none()));

        let backfill = r#"{"event":"forwarded","messages":[],"mentions":[{"chat":"1@s.whatsapp.net","id":"m","mentions":[{"id":"2@s.whatsapp.net","user":"2"}]}]}"#;
        let Ok(Line::Event { event: Event::Forwarded { mentions, .. }, .. }) = parse(backfill) else { panic!("forwarded event must parse") };
        assert_eq!(mentions[0].id, "m");
        assert_eq!(mentions[0].mentions[0].user, "2");
        let edit = r#"{"event":"edit","chat":"1@s.whatsapp.net","id":"m","text":"new","mentions":[]}"#;
        assert!(matches!(parse(edit), Ok(Line::Event { event: Event::Edit { mentions: Some(mentions), .. }, .. }) if mentions.is_empty()));
        let old_edit = r#"{"event":"edit","chat":"1@s.whatsapp.net","id":"m","text":"new"}"#;
        assert!(matches!(parse(old_edit), Ok(Line::Event { event: Event::Edit { mentions: None, .. }, .. })));
    }

    #[test]
    fn presence_events_parse_online_typing_and_last_seen() {
        let line = r#"{"event":"presence","chat":"1@s.whatsapp.net","online":true,"typing":true}"#;
        let Ok(Line::Event { event: Event::Presence { chat, online, typing, last_seen, .. }, .. }) = parse(line) else { panic!("presence event must parse") };
        assert_eq!(chat, "1@s.whatsapp.net");
        assert!(online && typing && last_seen.is_none());
        let online_only = r#"{"event":"presence","chat":"1@s.whatsapp.net","online":true}"#;
        assert!(matches!(parse(online_only), Ok(Line::Event { event: Event::Presence { online: true, typing: false, .. }, .. })));
        let away = r#"{"event":"presence","chat":"1@s.whatsapp.net","online":false,"lastSeen":1700000000}"#;
        assert!(matches!(parse(away), Ok(Line::Event { event: Event::Presence { online: false, typing: false, last_seen: Some(1700000000), .. }, .. })));
    }
}
