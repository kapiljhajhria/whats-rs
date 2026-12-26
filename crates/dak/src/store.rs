//! Everything the app shows lives here, so it opens with full chats before the
//! network is up.
use crate::protocol::{Event, LinkCard, Mention as MentionRef, Origin};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub type Result<T> = rusqlite::Result<T>;

const SCHEMA: &str = "
CREATE TABLE chats (
  id TEXT PRIMARY KEY, name TEXT, ts INTEGER NOT NULL DEFAULT 0, unread INTEGER NOT NULL DEFAULT 0,
  pinned INTEGER NOT NULL DEFAULT 0, muted_until INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0,
  draft TEXT NOT NULL DEFAULT '', disappearing INTEGER NOT NULL DEFAULT 0, blocked INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE contacts (id TEXT PRIMARY KEY, name TEXT, notify TEXT) WITHOUT ROWID;
CREATE TABLE messages (
  n INTEGER PRIMARY KEY, chat TEXT NOT NULL, id TEXT NOT NULL, sender TEXT, from_me INTEGER NOT NULL, ts INTEGER NOT NULL,
  kind TEXT NOT NULL, text TEXT NOT NULL, status INTEGER NOT NULL, quote_id TEXT, quote_sender TEXT, quote_text TEXT,
  mime TEXT, file_name TEXT, size INTEGER, width INTEGER, height INTEGER, seconds INTEGER,
  path TEXT, edited INTEGER NOT NULL DEFAULT 0, starred INTEGER NOT NULL DEFAULT 0, pinned INTEGER NOT NULL DEFAULT 0,
  forwarded INTEGER NOT NULL DEFAULT 0, album TEXT, link_url TEXT, link_title TEXT, link_text TEXT,
  waveform BLOB, people INTEGER NOT NULL DEFAULT 0, UNIQUE (chat, id)
);
CREATE INDEX messages_time ON messages (chat, ts, n);
CREATE INDEX messages_waiting ON messages (status) WHERE status = 1;
CREATE TABLE reactions (chat TEXT NOT NULL, id TEXT NOT NULL, sender TEXT NOT NULL, emoji TEXT NOT NULL, PRIMARY KEY (chat, id, sender)) WITHOUT ROWID;
CREATE TABLE receipts (chat TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY (chat, id)) WITHOUT ROWID;
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
";

/// Added in version 5, message mentions in version 6, and who saw our messages in version 7.
const EXTRAS: &str = "
CREATE TABLE IF NOT EXISTS thumbs (chat TEXT NOT NULL, id TEXT NOT NULL, jpeg BLOB NOT NULL, PRIMARY KEY (chat, id));
CREATE TABLE IF NOT EXISTS members (chat TEXT NOT NULL, person TEXT NOT NULL, PRIMARY KEY (chat, person)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS members_person ON members (person);
CREATE TABLE IF NOT EXISTS message_mentions (
  chat TEXT NOT NULL, id TEXT NOT NULL, person TEXT NOT NULL, user TEXT NOT NULL, n INTEGER NOT NULL,
  PRIMARY KEY (chat, id, user)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS seen_by (
  chat TEXT NOT NULL, id TEXT NOT NULL, person TEXT NOT NULL, delivered INTEGER, read INTEGER, played INTEGER,
  PRIMARY KEY (chat, id, person)
) WITHOUT ROWID;
";

/// Tables with rows for single messages.
const PER_MESSAGE: [&str; 6] = ["messages", "reactions", "receipts", "thumbs", "message_mentions", "seen_by"];

pub struct Store {
    db: Connection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatRow {
    pub id: String,
    pub name: String,
    pub ts: i64,
    /// -1 is a manual reminder, never a receipt count.
    pub unread: i64,
    pub pinned: bool,
    pub muted: bool,
    pub archived: bool,
    pub draft: String,
    pub last: Option<Last>,
    /// Seconds until new messages vanish, 0 for never.
    pub disappearing: i64,
    pub blocked: bool,
}

impl ChatRow {
    pub fn is_group(&self) -> bool {
        self.id.ends_with("@g.us")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Last {
    pub from_me: bool,
    pub kind: String,
    pub text: String,
    pub status: u8,
    pub sender: Option<String>,
}

/// A person mentioned in a message, with the name to show in place of the raw @number.
#[derive(Debug, Clone, PartialEq)]
pub struct Mention {
    pub id: String,
    pub user: String,
    pub name: String,
}

/// A currently pinned message, for the bar under the conversation header.
#[derive(Debug, Clone, PartialEq)]
pub struct Pinned {
    pub id: String,
    pub ts: i64,
    pub kind: String,
    pub text: String,
    pub sender: String,
    pub mentions: Vec<Mention>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageRow {
    pub n: i64,
    pub id: String,
    pub sender: Option<String>,
    pub sender_name: String,
    pub from_me: bool,
    pub ts: i64,
    pub kind: String,
    pub text: String,
    pub status: u8,
    pub quote: Option<(String, Option<String>, String, String)>,
    pub mime: Option<String>,
    pub file_name: Option<String>,
    pub size: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub seconds: Option<i64>,
    pub path: Option<String>,
    pub edited: bool,
    pub starred: bool,
    pub pinned: bool,
    pub reactions: String,
    /// How often it was passed on, 0 for never.
    pub forwarded: i64,
    /// The album message this was sent in.
    pub album: Option<String>,
    pub link: Option<LinkCard>,
    /// People mentioned in `text`, resolved to their display names.
    pub mentions: Vec<Mention>,
    /// The emoji we reacted with, empty for none.
    pub mine: String,
    /// The loudness of a voice message over time, 0 to 100. Empty when not known.
    pub waveform: Vec<u8>,
}

/// Someone who got one of our messages, and when they did what.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub id: String,
    pub name: String,
    pub delivered: Option<i64>,
    pub read: Option<i64>,
    pub played: Option<i64>,
}

impl MessageRow {
    /// Shown as a picture, which is what an album is made of.
    pub fn pictured(&self) -> bool { matches!(self.kind.as_str(), "image" | "video" | "gif") }
}

/// A message that matches a search in its chat.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub id: String,
    pub ts: i64,
    pub text: String,
}

/// A message in any chat, found by its text or its star.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub chat: String,
    pub id: String,
    pub ts: i64,
    pub text: String,
    pub kind: String,
    pub from_me: bool,
    pub status: u8,
    pub sender: String,
}

/// What a search finds besides chats.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hits {
    /// (id, name) of people we have no chat with.
    pub people: Vec<(String, String)>,
    /// (group, name of the member that matches).
    pub groups: Vec<(String, String)>,
    pub messages: Vec<Hit>,
}

/// How many people one of our group messages went to: as many as were in the
/// group when it was sent, or else as many as are in it now.
const AUDIENCE: &str = "SELECT iif(people > 0, people, (SELECT count(*) FROM members WHERE chat = ?1 AND person <> coalesce((SELECT value FROM meta WHERE key = 'me'), '')))
     FROM messages WHERE chat = ?1 AND id = ?2";

/// Remembers how many people are in the group a message of ours goes to.
fn count_audience(tx: &Transaction, chat: &str, id: &str) -> Result<()> {
    if chat.ends_with("@g.us") {
        tx.prepare_cached("UPDATE messages SET people = (SELECT count(*) FROM members WHERE chat = ?1 AND person <> coalesce((SELECT value FROM meta WHERE key = 'me'), '')) WHERE chat = ?1 AND id = ?2 AND from_me AND people = 0")?.execute([chat, id])?;
    }
    Ok(())
}

const HIT: &str = "SELECT m.chat, m.id, m.ts, m.text, m.kind, m.from_me, m.status, coalesce(m.sender, ''), k.name, c.name, k.notify, (SELECT value FROM meta WHERE key = 'me')
     FROM messages m LEFT JOIN contacts k ON k.id = m.sender LEFT JOIN chats c ON c.id = m.sender";

fn hit(r: &Row) -> Result<Hit> {
    let who: String = r.get(7)?;
    let (saved, chat, notify, me): (Option<String>, Option<String>, Option<String>, Option<String>) = (r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?);
    let id: String = r.get(0)?;
    let own = me.as_deref() == Some(id.as_str());
    Ok(Hit { ts: r.get(2)?, text: r.get(3)?, kind: r.get(4)?, from_me: r.get(5)?, status: seen(own, r.get(6)?), sender: person(&who, saved.as_deref(), chat.as_deref(), notify.as_deref(), me.as_deref()), id: r.get(1)?, chat: id })
}

fn like(text: &str) -> String { format!("%{}%", text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")) }

/// Looks through everything, away from the store so that nothing waits for it.
pub fn search(path: &Path, text: &str) -> Result<Hits> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("PRAGMA busy_timeout = 5000;")?;
    let find = like(text);
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    let number_like = if digits.len() > 3 { like(&digits) } else { "-".into() };
    let people = db
        .prepare(
            "SELECT k.id, k.name FROM contacts k LEFT JOIN chats c ON c.id = k.id
             WHERE k.id LIKE '%@s.whatsapp.net' AND trim(coalesce(k.name, '')) <> '' AND (k.name LIKE ?1 ESCAPE '\\' OR k.id LIKE ?2)
               AND NOT (c.id IS NOT NULL AND (c.ts > 0 OR c.pinned OR EXISTS (SELECT 1 FROM messages m WHERE m.chat = c.id)))
             ORDER BY k.name COLLATE NOCASE LIMIT 30",
        )?
        .query_map([&find, &number_like], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    let groups = db
        .prepare(
            "SELECT m.chat, m.person, k.name, k.notify FROM members m JOIN contacts k ON k.id = m.person JOIN chats c ON c.id = m.chat
             WHERE m.person <> coalesce((SELECT value FROM meta WHERE key = 'me'), '')
               AND coalesce(nullif(trim(k.name), ''), k.notify) LIKE ?1 ESCAPE '\\'
             GROUP BY m.chat ORDER BY max(c.ts) DESC LIMIT 30",
        )?
        .query_map([&find], |r| {
            let (who, saved, notify): (String, Option<String>, Option<String>) = (r.get(1)?, r.get(2)?, r.get(3)?);
            Ok((r.get(0)?, person(&who, saved.as_deref(), None, notify.as_deref(), None)))
        })?
        .collect::<Result<_>>()?;
    let messages = db
        .prepare(&format!("{HIT} WHERE m.kind NOT IN ('deleted', 'system') AND m.text LIKE ?1 ESCAPE '\\' ORDER BY m.ts DESC, m.n DESC LIMIT 100"))?
        .query_map([&find], hit)?
        .collect::<Result<_>>()?;
    Ok(Hits { people, groups, messages })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub mentions: Vec<String>,
    pub voice: bool,
    pub chat: String,
    pub id: String,
    pub text: String,
    pub quote: Option<String>,
    pub path: Option<String>,
    /// The first message of a chat between two people.
    pub fresh: bool,
}

/// What changed, for the interface and for notifications.
#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    pub chats: bool,
    pub in_chats: Vec<String>,
    pub merged: Vec<(String, String)>,
    /// (chat, message) for new incoming live messages in chats that are not muted.
    pub notify: Vec<(String, String)>,
    pub arrivals: Vec<(String, String, Option<String>)>,
}

impl Changes {
    fn touch(&mut self, chat: &str) {
        self.chats = true;
        if !self.in_chats.iter().any(|c| c == chat) {
            self.in_chats.push(chat.to_owned());
        }
    }
    pub fn absorb(&mut self, other: Changes) {
        self.chats |= other.chats;
        for c in other.in_chats {
            self.touch(&c);
        }
        self.merged.extend(other.merged);
        self.notify.extend(other.notify);
        self.arrivals.extend(other.arrivals);
    }
}

/// +91 98765 43210 for a person nobody has named yet.
pub fn number(id: &str) -> String {
    let (user, server) = id.split_once('@').unwrap_or((id, ""));
    match server {
        "s.whatsapp.net" if user.len() == 12 && user.starts_with("91") => format!("+91 {} {}", &user[2..7], &user[7..]),
        "s.whatsapp.net" => format!("+{user}"),
        "g.us" => "Group".into(),
        _ => "Unknown contact".into(),
    }
}

/// A non-blank name, without surrounding whitespace.
fn named(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// A person's name in messages and previews: "You", the saved name, a business
/// name, then the name they chose themselves, marked "~" as WhatsApp does.
/// Groups never resolve to a personal name.
fn person(id: &str, contact: Option<&str>, chat: Option<&str>, notify: Option<&str>, me: Option<&str>) -> String {
    if me.is_some_and(|me| me == id) {
        return "You".into();
    }
    if id.is_empty() || id.ends_with("@g.us") {
        return if id.is_empty() { String::new() } else { number(id) };
    }
    named(contact).or(named(chat)).map(str::to_owned).or_else(|| named(notify).map(|n| format!("~{n}"))).unwrap_or_else(|| number(id))
}

/// Nobody else reads our own chat, so what was sent there is read.
fn seen(own: bool, status: u8) -> u8 {
    if own && status >= 2 { 4 } else { status }
}

/// Chat-list title. Groups are titled only by their subject, never by a
/// member's name or by our own name. A person who is not saved is titled by
/// number; the name they chose themselves stands in only when it is hidden.
fn title(id: &str, contact: Option<&str>, chat: Option<&str>, notify: Option<&str>, me: Option<&str>, handle: Option<&str>) -> String {
    if id.ends_with("@g.us") {
        return named(chat).map(str::to_owned).unwrap_or_else(|| number(id));
    }
    if me.is_some_and(|me| me == id) {
        return format!("{} (You)", named(handle).map_or_else(|| number(id), |h| format!("@{h}")));
    }
    let known = named(contact).or(named(chat)).map(str::to_owned);
    known.or_else(|| if id.ends_with("@s.whatsapp.net") { None } else { named(notify).map(|n| format!("~{n}")) }).unwrap_or_else(|| number(id))
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000; PRAGMA cache_size = -2048; PRAGMA temp_store = MEMORY;")?;
        let mut store = Self { db };
        let tx = store.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version == 0 {
            tx.execute_batch(SCHEMA)?;
            tx.execute_batch(EXTRAS)?;
            tx.execute_batch("PRAGMA user_version = 7")?;
        }
        if version == 1 {
            // Also drops masked numbers (+91∙∙∙∙∙∙∙∙18) that were saved as names;
            // the bridge then fetches the real names again.
            tx.execute_batch(
                "ALTER TABLE messages ADD COLUMN starred INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE messages ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
                 UPDATE contacts SET name = NULL WHERE name LIKE '%∙∙∙%';
                 UPDATE contacts SET notify = NULL WHERE notify LIKE '%∙∙∙%';
                 PRAGMA user_version = 2;",
            )?;
        }
        if version == 1 || version == 2 {
            // One-to-one messages could be stored with an empty author, which
            // left the name out of replies to them.
            tx.execute_batch(
                "ALTER TABLE messages ADD COLUMN forwarded INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE chats ADD COLUMN disappearing INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE chats ADD COLUMN blocked INTEGER NOT NULL DEFAULT 0;
                 UPDATE messages SET sender = chat WHERE coalesce(sender, '') = '' AND NOT from_me AND chat NOT LIKE '%@g.us';
                 UPDATE messages SET quote_sender = coalesce((SELECT q.sender FROM messages q WHERE q.chat = messages.chat AND q.id = messages.quote_id), quote_sender)
                   WHERE quote_id IS NOT NULL AND coalesce(quote_sender, '') = '';
                 PRAGMA user_version = 3;",
            )?;
        }
        if (1..=3).contains(&version) {
            tx.execute_batch("ALTER TABLE messages ADD COLUMN album TEXT; PRAGMA user_version = 4;")?;
        }
        if (1..=4).contains(&version) {
            tx.execute_batch("ALTER TABLE messages ADD COLUMN link_url TEXT; ALTER TABLE messages ADD COLUMN link_title TEXT; ALTER TABLE messages ADD COLUMN link_text TEXT;")?;
            tx.execute_batch(EXTRAS)?;
            tx.execute_batch("PRAGMA user_version = 5;")?;
        }
        if (1..=5).contains(&version) {
            tx.execute_batch(EXTRAS)?;
            tx.execute_batch("PRAGMA user_version = 6;")?;
        }
        if (1..=6).contains(&version) {
            tx.execute_batch(EXTRAS)?;
            tx.execute_batch("ALTER TABLE messages ADD COLUMN waveform BLOB; ALTER TABLE messages ADD COLUMN people INTEGER NOT NULL DEFAULT 0; PRAGMA user_version = 7;")?;
        }
        tx.commit()?;
        Ok(store)
    }

    /// Opens the same store read-only for background reads without migrations.
    pub fn read_only(path: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.execute_batch("PRAGMA busy_timeout = 5000;")?;
        Ok(Self { db })
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        self.db.query_row("SELECT value FROM meta WHERE key = ?", [key], |r| r.get(0)).optional()
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT INTO meta VALUES (?, ?) ON CONFLICT DO UPDATE SET value = excluded.value", [key, value]).map(drop)
    }

    /// Event numbers only mean something within one bridge store.
    pub fn bind_bridge(&self, store: &str) -> Result<()> {
        if self.meta("bridge")?.as_deref() != Some(store) {
            self.set_meta("seq", "0")?;
            self.set_meta("bridge", store)?;
        }
        Ok(())
    }

    /// Applies one event exactly once: its number is saved with its effects.
    pub fn apply(&mut self, seq: i64, event: &Event, now: i64) -> Result<Changes> {
        let mut changes = Changes::default();
        let tx = self.db.transaction()?;
        let done: i64 = tx.query_row("SELECT value FROM meta WHERE key = 'seq'", [], |r| r.get::<_, String>(0)).optional()?.and_then(|s| s.parse().ok()).unwrap_or(0);
        if seq <= done {
            return Ok(changes);
        }
        let removed = match event {
            Event::Delete { chat, id } | Event::Mark { chat, id, gone: true, .. } => message_paths(&tx, chat, Some(id))?,
            Event::ChatGone { chat } | Event::ChatCleared { chat } => message_paths(&tx, chat, None)?,
            _ => Vec::new(),
        };
        effects(&tx, event, now, &mut changes)?;
        tx.execute("INSERT INTO meta VALUES ('seq', ?) ON CONFLICT DO UPDATE SET value = excluded.value", [seq.to_string()])?;
        tx.commit()?;
        if !removed.is_empty() && let Some(root) = self.path().and_then(|db| db.parent().map(Path::to_path_buf)) {
            // The same file can have been sent twice.
            let kept: HashSet<String> = self.db.prepare("SELECT path FROM messages WHERE path IS NOT NULL")?.query_map([], |r| r.get(0))?.collect::<Result<_>>()?;
            for path in removed.iter().filter(|p| !kept.contains(*p)) {
                remove_owned_file(&root, Path::new(path));
            }
        }
        Ok(changes)
    }

    pub fn chats(&self, now: i64) -> Result<Vec<ChatRow>> {
        // One query for the whole list: names and the latest sender are joined,
        // never looked up per chat.
        let mut q = self.db.prepare_cached(
            "SELECT c.id, k.name, c.name, k.notify, c.ts, c.unread, c.pinned, c.muted_until > ?1, c.archived, c.draft,
                    m.from_me, m.kind, substr(m.text, 1, 160), m.status,
                    s.name, s.notify, m.sender, (SELECT value FROM meta WHERE key = 'me'), sc.name, (SELECT value FROM meta WHERE key = 'me_username'), c.disappearing, c.blocked
             FROM chats c LEFT JOIN contacts k ON k.id = c.id
             LEFT JOIN messages m ON m.n = (SELECT n FROM messages WHERE chat = c.id ORDER BY ts DESC, n DESC LIMIT 1)
             LEFT JOIN contacts s ON s.id = m.sender
             LEFT JOIN chats sc ON sc.id = m.sender
             WHERE c.ts > 0 OR m.n IS NOT NULL OR c.pinned
             ORDER BY c.pinned DESC, max(c.ts, coalesce(m.ts, 0)) DESC, c.id",
        )?;
        q.query_map([now], |r| {
            let id: String = r.get(0)?;
            let group = id.ends_with("@g.us");
            let contact: Option<String> = r.get(1)?;
            let chat: Option<String> = r.get(2)?;
            let notify: Option<String> = r.get(3)?;
            let me: Option<String> = r.get(17)?;
            let handle: Option<String> = r.get(19)?;
            let own = me.as_deref() == Some(id.as_str());
            let name = title(&id, contact.as_deref(), chat.as_deref(), notify.as_deref(), me.as_deref(), handle.as_deref());
            let last = match r.get::<_, Option<bool>>(10)? {
                Some(from_me) => {
                    let sender = if group && !from_me {
                        match r.get::<_, Option<String>>(16)? {
                            Some(sender) if Some(sender.as_str()) != me.as_deref() && !sender.ends_with("@g.us") => {
                                let saved: Option<String> = r.get(14)?;
                                let pushed: Option<String> = r.get(15)?;
                                let available: Option<String> = r.get(18)?;
                                Some(person(&sender, saved.as_deref(), available.as_deref(), pushed.as_deref(), me.as_deref()))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    Some(Last { from_me, kind: r.get(11)?, text: r.get(12)?, status: seen(own, r.get(13)?), sender })
                }
                None => None,
            };
            Ok(ChatRow { id, name, ts: r.get(4)?, unread: r.get(5)?, pinned: r.get(6)?, muted: r.get(7)?, archived: r.get(8)?, draft: r.get(9)?, last, disappearing: r.get(20)?, blocked: r.get(21)? })
        })?
        .collect()
    }

    /// The newest `limit` messages, oldest first.
    pub fn messages(&self, chat: &str, limit: usize) -> Result<Vec<MessageRow>> {
        let mut q = self.db.prepare_cached(
            "SELECT m.n, m.id, m.sender, k.name, k.notify, sc.name, m.from_me, m.ts, m.kind, m.text, m.status,
                    m.quote_id, m.quote_sender, q.name, q.notify, qc.name, m.quote_text,
                    m.mime, m.file_name, m.size, m.width, m.height, m.seconds, m.path, m.edited,
                    (SELECT group_concat(emoji || CASE WHEN n > 1 THEN ' ' || n ELSE '' END, ' ' ORDER BY n DESC, emoji)
                     FROM (SELECT emoji, count(*) AS n FROM reactions r WHERE r.chat = m.chat AND r.id = m.id GROUP BY emoji ORDER BY n DESC, emoji LIMIT 4)),
                    (SELECT value FROM meta WHERE key = 'me'), m.starred, m.pinned, m.forwarded, m.album, m.link_url, m.link_title, m.link_text,
                    (SELECT emoji FROM reactions r WHERE r.chat = m.chat AND r.id = m.id AND r.sender = (SELECT value FROM meta WHERE key = 'me')),
                    m.waveform
             FROM messages m
             LEFT JOIN contacts k ON k.id = m.sender
             LEFT JOIN chats sc ON sc.id = m.sender
             LEFT JOIN contacts q ON q.id = m.quote_sender
             LEFT JOIN chats qc ON qc.id = m.quote_sender
             WHERE m.chat = ? ORDER BY m.ts DESC, m.n DESC LIMIT ?",
        )?;
        let mut rows: Vec<MessageRow> = q.query_map(params![chat, limit as i64], message_row)?.collect::<Result<_>>()?;
        rows.reverse();
        let ids: HashSet<String> = rows.iter().map(|m| m.id.clone()).collect();
        if !ids.is_empty() {
            let mut mentions = self.mention_map(chat, &ids)?;
            for row in &mut rows {
                if let Some(list) = mentions.remove(&row.id) {
                    row.mentions = list;
                }
            }
        }
        if self.meta("me")?.as_deref() == Some(chat) {
            rows.iter_mut().filter(|m| m.from_me).for_each(|m| m.status = seen(true, m.status));
        }
        Ok(rows)
    }

    /// Mentions for the selected messages, resolved to the names the app shows.
    fn mention_map(&self, chat: &str, ids: &HashSet<String>) -> Result<HashMap<String, Vec<Mention>>> {
        let me = self.meta("me")?;
        let mut q = self.db.prepare_cached(
            "SELECT mm.id, mm.person, mm.user, k.name, c.name, k.notify
             FROM message_mentions mm
             LEFT JOIN contacts k ON k.id = mm.person
             LEFT JOIN chats c ON c.id = mm.person
             WHERE mm.chat = ?1
             ORDER BY mm.id, mm.n",
        )?;
        let mut rows = q.query(params![chat])?;
        let mut out: HashMap<String, Vec<Mention>> = HashMap::new();
        while let Some(r) = rows.next()? {
            let message: String = r.get(0)?;
            if !ids.contains(&message) {
                continue;
            }
            let id: String = r.get(1)?;
            let user: String = r.get(2)?;
            let saved: Option<String> = r.get(3)?;
            let chat_name: Option<String> = r.get(4)?;
            let notify: Option<String> = r.get(5)?;
            let name = person(&id, saved.as_deref(), chat_name.as_deref(), notify.as_deref(), me.as_deref());
            let list = out.entry(message).or_default();
            if !list.iter().any(|m| m.user == user && m.id == id) {
                list.push(Mention { id, user, name });
            }
        }
        Ok(out)
    }

    /// Messages pinned in this chat, oldest first, with resolved author names.
    pub fn pinned(&self, chat: &str) -> Result<Vec<Pinned>> {
        let me = self.meta("me")?;
        let me_ref = me.as_deref();
        let mut q = self.db.prepare_cached(
            "SELECT m.id, m.ts, m.kind, m.text, m.sender, k.name, sc.name, k.notify, m.from_me
             FROM messages m
             LEFT JOIN contacts k ON k.id = m.sender
             LEFT JOIN chats sc ON sc.id = m.sender
             WHERE m.chat = ?1 AND m.pinned = 1 AND m.kind <> 'deleted'
             ORDER BY m.ts ASC, m.n ASC",
        )?;
        let mut rows: Vec<Pinned> = q
            .query_map([chat], |r| {
                let from_me: bool = r.get(8)?;
                let sender_id: Option<String> = r.get(4)?;
                let saved: Option<String> = r.get(5)?;
                let chat_name: Option<String> = r.get(6)?;
                let notify: Option<String> = r.get(7)?;
                let sender = if from_me {
                    "You".to_owned()
                } else {
                    person(sender_id.as_deref().unwrap_or(""), saved.as_deref(), chat_name.as_deref(), notify.as_deref(), me_ref)
                };
                Ok(Pinned { id: r.get(0)?, ts: r.get(1)?, kind: r.get(2)?, text: r.get(3)?, sender, mentions: vec![] })
            })?
            .collect::<Result<_>>()?;
        let ids: HashSet<String> = rows.iter().map(|m| m.id.clone()).collect();
        if !ids.is_empty() {
            let mut mentions = self.mention_map(chat, &ids)?;
            for row in &mut rows {
                if let Some(list) = mentions.remove(&row.id) {
                    row.mentions = list;
                }
            }
        }
        Ok(rows)
    }

    /// The newest messages in a chat that contain `text`.
    pub fn access_text(&self, chat: &str, query: &str) -> Result<Vec<serde_json::Value>> {
        self.db.prepare_cached("SELECT m.ts,m.from_me,substr(m.text,1,2000) FROM messages m JOIN chats c ON c.id=m.chat
            WHERE m.chat=?1 AND m.kind='text' AND m.status>=2 AND c.disappearing=0 AND c.blocked=0
            AND m.text LIKE ?2 ESCAPE '\\' ORDER BY m.ts DESC,m.n DESC LIMIT 20")?
            .query_map(params![chat, like(query)], |r| Ok(serde_json::json!({
                "timestamp":r.get::<_,i64>(0)?, "fromMe":r.get::<_,bool>(1)?, "text":r.get::<_,String>(2)?
            })))?.collect()
    }

    pub fn find(&self, chat: &str, text: &str, limit: usize) -> Result<Vec<Found>> {
        let like = like(text);
        self.db
            .prepare_cached("SELECT id, ts, text FROM messages WHERE chat = ?1 AND kind <> 'system' AND text LIKE ?2 ESCAPE '\\' ORDER BY ts DESC, n DESC LIMIT ?3")?
            .query_map(params![chat, like, limit as i64], |r| Ok(Found { id: r.get(0)?, ts: r.get(1)?, text: r.get(2)? }))?
            .collect()
    }

    /// Where the file is, for searches on another connection.
    pub fn path(&self) -> Option<std::path::PathBuf> { self.db.path().filter(|p| !p.is_empty()).map(Into::into) }

    /// Messages with a star, newest first.
    pub fn starred(&self) -> Result<Vec<Hit>> {
        self.db.prepare_cached(&format!("{HIT} WHERE m.starred ORDER BY m.ts DESC, m.n DESC LIMIT 300"))?.query_map([], hit)?.collect()
    }

    /// Current group participants, including people outside the address book.
    pub fn group_people(&self, chat: &str) -> Result<Vec<(String, String)>> {
        self.db.prepare_cached("SELECT m.person,k.name,k.notify FROM members m LEFT JOIN contacts k ON k.id=m.person
            WHERE m.chat=? ORDER BY coalesce(k.name,k.notify,m.person) COLLATE NOCASE,m.person")?
            .query_map([chat], |r| {
                let id: String = r.get(0)?;
                let name = person(&id, r.get::<_,Option<String>>(1)?.as_deref(), None, r.get::<_,Option<String>>(2)?.as_deref(), None);
                Ok((id, name))
            })?.collect()
    }

    pub fn people(&self, text: &str) -> Result<Vec<(String, String)>> {
        self.db
            .prepare_cached(
                "SELECT id, name FROM contacts WHERE id LIKE '%@s.whatsapp.net' AND trim(coalesce(name, '')) <> '' AND name LIKE ?1 ESCAPE '\\'
                   AND id <> coalesce((SELECT value FROM meta WHERE key = 'me'), '') ORDER BY name COLLATE NOCASE LIMIT 60",
            )?
            .query_map([like(text)], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    /// Everyone we blocked, as (id, name).
    pub fn blocked(&self) -> Result<Vec<(String, String)>> {
        self.db
            .prepare_cached("SELECT c.id, k.name, c.name, k.notify FROM chats c LEFT JOIN contacts k ON k.id = c.id WHERE c.blocked ORDER BY coalesce(k.name, k.notify, c.id) COLLATE NOCASE")?
            .query_map([], |r| {
                let (id, saved, chat, notify): (String, Option<String>, Option<String>, Option<String>) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                let name = person(&id, saved.as_deref(), chat.as_deref(), notify.as_deref(), None);
                Ok((id, name))
            })?
            .collect()
    }

    /// Which messages of a chat have a small picture stored.
    pub fn thumbed(&self, chat: &str) -> Result<Vec<String>> {
        self.db.prepare_cached("SELECT id FROM thumbs WHERE chat = ?")?.query_map([chat], |r| r.get(0))?.collect()
    }

    pub fn thumb(&self, chat: &str, id: &str) -> Result<Option<Vec<u8>>> {
        self.db.prepare_cached("SELECT jpeg FROM thumbs WHERE chat = ? AND id = ?")?.query_row([chat, id], |r| r.get(0)).optional()
    }

    /// Who reacted to a message and with what: (person, name, emoji), us first.
    pub fn reactors(&self, chat: &str, id: &str) -> Result<Vec<(String, String, String)>> {
        self.db
            .prepare_cached(
                "SELECT r.sender, k.name, c.name, k.notify, (SELECT value FROM meta WHERE key = 'me') AS me, r.emoji
                 FROM reactions r LEFT JOIN contacts k ON k.id = r.sender LEFT JOIN chats c ON c.id = r.sender
                 WHERE r.chat = ? AND r.id = ? ORDER BY r.sender = me DESC, coalesce(k.name, k.notify, r.sender)",
            )?
            .query_map([chat, id], |r| {
                let who: String = r.get(0)?;
                let (saved, chat, notify, me): (Option<String>, Option<String>, Option<String>, Option<String>) = (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
                let name = person(&who, saved.as_deref(), chat.as_deref(), notify.as_deref(), me.as_deref());
                Ok((who, name, r.get(5)?))
            })?
            .collect()
    }

    /// Who got, read or played one of our messages, saved names first, and how
    /// many people it was sent to.
    pub fn seen_by(&self, chat: &str, id: &str) -> Result<(Vec<Seen>, usize)> {
        let mut all: Vec<Seen> = self
            .db
            .prepare_cached(
                "SELECT s.person, k.name, c.name, k.notify, s.delivered, s.read, s.played
                 FROM seen_by s LEFT JOIN contacts k ON k.id = s.person LEFT JOIN chats c ON c.id = s.person WHERE s.chat = ? AND s.id = ?",
            )?
            .query_map([chat, id], |r| {
                let who: String = r.get(0)?;
                let (saved, chat, notify): (Option<String>, Option<String>, Option<String>) = (r.get(1)?, r.get(2)?, r.get(3)?);
                let name = person(&who, saved.as_deref(), chat.as_deref(), notify.as_deref(), None);
                Ok(Seen { id: who, name, delivered: r.get(4)?, read: r.get(5)?, played: r.get(6)? })
            })?
            .collect::<Result<_>>()?;
        all.sort_by_cached_key(|s| (!s.name.starts_with(char::is_alphabetic), s.name.starts_with('+'), s.name.to_lowercase()));
        let total: i64 = self.db.query_row(AUDIENCE, [chat, id], |r| r.get(0)).optional()?.unwrap_or(0);
        Ok((all, total as usize))
    }

    /// How many messages must be loaded to reach this one, 0 when it is not stored.
    pub fn depth(&self, chat: &str, id: &str) -> Result<usize> {
        self.db.query_row(
            "SELECT count(*) FROM messages WHERE chat = ?1 AND (ts, n) >= (SELECT ts, n FROM messages WHERE chat = ?1 AND id = ?2)",
            [chat, id],
            |r| r.get::<_, i64>(0).map(|n| n as usize),
        )
    }

    /// Who sent a message, as shown in groups.
    pub fn message_sender(&self, chat: &str, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row(&format!("{HIT} WHERE m.chat = ? AND m.id = ?"), [chat, id], hit).optional()?.map(|h| h.sender).filter(|s| !s.is_empty()))
    }

    /// The jid of the person who wrote a received message, for their profile photo.
    pub fn message_author(&self, chat: &str, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT sender FROM messages WHERE chat = ? AND id = ? AND from_me = 0", [chat, id], |r| r.get::<_, Option<String>>(0))
            .optional()?
            .flatten()
            .filter(|s| !s.is_empty()))
    }

    pub fn message_text(&self, chat: &str, id: &str) -> Result<Option<(String, String, String)>> {
        self.db
            .query_row(
                "SELECT m.kind, m.text, c.id, k.name, c.name, k.notify, (SELECT value FROM meta WHERE key = 'me'), (SELECT value FROM meta WHERE key = 'me_username')
                 FROM messages m JOIN chats c ON c.id = m.chat LEFT JOIN contacts k ON k.id = c.id
                 WHERE m.chat = ? AND m.id = ?",
                [chat, id],
                |r| {
                    let kind: String = r.get(0)?;
                    let text: String = r.get(1)?;
                    let id: String = r.get(2)?;
                    let contact: Option<String> = r.get(3)?;
                    let chat: Option<String> = r.get(4)?;
                    let notify: Option<String> = r.get(5)?;
                    let me: Option<String> = r.get(6)?;
                    let handle: Option<String> = r.get(7)?;
                    let name = title(&id, contact.as_deref(), chat.as_deref(), notify.as_deref(), me.as_deref(), handle.as_deref());
                    Ok((kind, text, name))
                },
            )
            .optional()
    }

    /// Saves a message before it is sent, so quitting or losing the network cannot lose it.
    pub fn queue(&mut self, w: &Waiting, kind: &str, now: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        let me: Option<String> = tx.query_row("SELECT value FROM meta WHERE key = 'me'", [], |r| r.get(0)).optional()?;
        let quote: Option<(Option<String>, String, String)> = match &w.quote {
            Some(q) => tx.query_row("SELECT sender, text, kind FROM messages WHERE chat = ? AND id = ?", [&w.chat, q], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?,
            None => None,
        };
        let (quote_sender, quote_text) = match quote {
            Some((s, t, k)) => (s, Some(if t.is_empty() { label(&k).to_owned() } else { t })),
            None => (None, None),
        };
        let file = w.path.as_ref().map(|p| Path::new(p).file_name().unwrap_or_default().to_string_lossy().into_owned());
        let size = w.path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len() as i64);
        // Clocks differ between phones; a new message still belongs at the end.
        let ts: i64 = tx.query_row("SELECT max(?1, coalesce((SELECT max(ts) FROM messages WHERE chat = ?2), 0))", params![now, w.chat], |r| r.get(0))?;
        tx.execute(
            "INSERT INTO messages (chat, id, sender, from_me, ts, kind, text, status, quote_id, quote_sender, quote_text, file_name, size, path) VALUES (?, ?, ?, 1, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?)",
            params![w.chat, w.id, me, ts, kind, w.text, w.quote, quote_sender, quote_text, file, size, w.path],
        )?;
        if !w.mentions.is_empty() {
            let refs = w.mentions.iter().map(|id| MentionRef {
                id: id.clone(), user: id.split('@').next().unwrap_or_default().to_string()
            }).collect::<Vec<_>>();
            set_mentions(&tx, &w.chat, &w.id, &refs)?;
        }
        count_audience(&tx, &w.chat, &w.id)?;
        tx.execute("INSERT INTO chats (id, ts) VALUES (?, ?) ON CONFLICT DO UPDATE SET ts = excluded.ts, draft = '', archived = 0", params![w.chat, ts])?;
        tx.commit()
    }

    pub fn waiting(&self) -> Result<Vec<Waiting>> {
        self.db
            .prepare_cached("SELECT m.chat, m.id, m.text, m.quote_id, m.path, m.chat NOT LIKE '%@g.us' AND NOT EXISTS (SELECT 1 FROM messages o WHERE o.chat = m.chat AND o.id <> m.id), m.kind='voice',
                 (SELECT group_concat(person, ',') FROM message_mentions WHERE chat=m.chat AND id=m.id)
                 FROM messages m WHERE m.status = 1 AND m.from_me ORDER BY m.n")?
            .query_map([], |r| Ok(Waiting { chat: r.get(0)?, id: r.get(1)?, text: r.get(2)?, quote: r.get(3)?, path: r.get(4)?, fresh: r.get(5)?, voice: r.get(6)?,
                mentions: r.get::<_, Option<String>>(7)?.unwrap_or_default().split_terminator(',').map(str::to_owned).collect() }))?
            .collect()
    }

    pub fn set_status(&self, chat: &str, id: &str, status: u8) -> Result<()> {
        self.db.execute("UPDATE messages SET status = ?3 WHERE chat = ?1 AND id = ?2 AND (status < ?3 OR (status = 1 AND ?3 = 0))", params![chat, id, status]).map(drop)
    }

    pub fn set_path(&self, chat: &str, id: &str, path: &str) -> Result<()> {
        self.db.execute("UPDATE messages SET path = ? WHERE chat = ? AND id = ? AND kind <> 'deleted'", [path, chat, id]).map(drop)
    }

    pub fn set_draft(&self, chat: &str, draft: &str) -> Result<()> {
        self.db.execute("UPDATE chats SET draft = ? WHERE id = ?", [draft, chat]).map(drop)
    }

    /// What `flag` would change, as it is now.
    pub fn flag(&self, chat: &str, flag: Flag) -> Result<Flag> {
        if matches!(flag, Flag::Reminder(_)) {
            let reminder: Option<bool> = self.db.query_row("SELECT unread = -1 FROM chats WHERE id = ?", [chat], |r| r.get(0)).optional()?;
            return Ok(Flag::Reminder(reminder.unwrap_or(false)));
        }
        let row = self.db.query_row("SELECT pinned, archived, muted_until FROM chats WHERE id = ?", [chat], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let (pinned, archived, until) = row.unwrap_or_default();
        Ok(match flag {
            Flag::Pinned(_) => Flag::Pinned(pinned),
            Flag::Archived(_) => Flag::Archived(archived),
            Flag::MutedUntil(_) => Flag::MutedUntil(until),
            Flag::Reminder(_) => unreachable!(),
        })
    }

    pub fn set_flag(&self, chat: &str, flag: Flag) -> Result<()> {
        let (column, value) = match flag {
            Flag::Pinned(v) => ("pinned", v as i64),
            Flag::Archived(v) => ("archived", v as i64),
            Flag::MutedUntil(v) => ("muted_until", v),
            Flag::Reminder(v) => {
                // A late rollback must never erase new incoming messages.
                return self.db.execute("UPDATE chats SET unread = ? WHERE id = ? AND unread <= 0", params![if v { -1 } else { 0 }, chat]).map(drop);
            }
        };
        self.db.execute(&format!("UPDATE chats SET {column} = ? WHERE id = ?"), params![value, chat]).map(drop)
    }

    /// Return the previous count so the engine can clear a reminder separately.
    pub fn mark_read(&mut self, chat: &str) -> Result<i64> {
        let tx = self.db.transaction()?;
        let unread: i64 = tx.query_row("SELECT unread FROM chats WHERE id = ?", [chat], |r| r.get(0)).optional()?.unwrap_or(0);
        if unread == 0 {
            return Ok(0);
        }
        if unread > 0 {
            tx.execute("INSERT OR IGNORE INTO receipts SELECT chat, id FROM messages WHERE chat = ? AND NOT from_me ORDER BY ts DESC, n DESC LIMIT ?", params![chat, unread])?;
        }
        tx.execute("UPDATE chats SET unread = 0 WHERE id = ?", [chat])?;
        tx.commit()?;
        Ok(unread)
    }

    pub fn receipts(&self) -> Result<Vec<(String, Vec<String>)>> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        let mut q = self.db.prepare_cached("SELECT chat, id FROM receipts ORDER BY chat")?;
        for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (chat, id) = row?;
            match out.last_mut() {
                Some((c, ids)) if *c == chat => ids.push(id),
                _ => out.push((chat, vec![id])),
            }
        }
        Ok(out)
    }

    pub fn receipts_sent(&self, chat: &str, ids: &[String]) -> Result<()> {
        let mut q = self.db.prepare_cached("DELETE FROM receipts WHERE chat = ? AND id = ?")?;
        ids.iter().try_for_each(|id| q.execute([chat, id]).map(drop))
    }

    /// After unlinking: the account's data goes, preferences stay.
    pub fn wipe(&self) -> Result<()> {
        self.db.execute_batch("BEGIN; DELETE FROM chats; DELETE FROM contacts; DELETE FROM messages; DELETE FROM message_mentions; DELETE FROM seen_by; DELETE FROM reactions; DELETE FROM receipts; DELETE FROM thumbs; DELETE FROM members; DELETE FROM meta WHERE key IN ('me', 'me_name', 'me_username', 'emoji_recent', 'lock'); COMMIT; VACUUM;")
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Flag {
    Reminder(bool),
    Pinned(bool),
    Archived(bool),
    MutedUntil(i64),
}

fn message_row(r: &Row) -> Result<MessageRow> {
    let sender: Option<String> = r.get(2)?;
    let contact: Option<String> = r.get(3)?;
    let notify: Option<String> = r.get(4)?;
    let sender_chat: Option<String> = r.get(5)?;
    let me: Option<String> = r.get(26)?;
    let quote_sender: Option<String> = r.get(12)?;
    let quote_contact: Option<String> = r.get(13)?;
    let quote_notify: Option<String> = r.get(14)?;
    let quote_chat: Option<String> = r.get(15)?;
    let quote = match r.get::<_, Option<String>>(11)? {
        Some(id) => {
            let name = person(
                quote_sender.as_deref().unwrap_or(""),
                quote_contact.as_deref(),
                quote_chat.as_deref(),
                quote_notify.as_deref(),
                me.as_deref(),
            );
            Some((id, quote_sender, name, r.get::<_, Option<String>>(16)?.unwrap_or_default()))
        }
        None => None,
    };
    let sender_name = person(
        sender.as_deref().unwrap_or(""),
        contact.as_deref(),
        sender_chat.as_deref(),
        notify.as_deref(),
        me.as_deref(),
    );
    Ok(MessageRow {
        n: r.get(0)?,
        id: r.get(1)?,
        sender_name,
        sender,
        from_me: r.get(6)?,
        ts: r.get(7)?,
        kind: r.get(8)?,
        text: r.get(9)?,
        status: r.get(10)?,
        quote,
        mime: r.get(17)?,
        file_name: r.get(18)?,
        size: r.get(19)?,
        width: r.get(20)?,
        height: r.get(21)?,
        seconds: r.get(22)?,
        path: r.get(23)?,
        edited: r.get(24)?,
        starred: r.get(27)?,
        pinned: r.get(28)?,
        reactions: r.get::<_, Option<String>>(25)?.unwrap_or_default(),
        forwarded: r.get(29)?, album: r.get(30)?,
        link: match (r.get(31)?, r.get(32)?) { (Some(url), Some(title)) => Some(LinkCard { url, title, text: r.get(33)? }), _ => None },
        mentions: vec![],
        mine: r.get::<_, Option<String>>(34)?.unwrap_or_default(),
        waveform: r.get::<_, Option<Vec<u8>>>(35)?.unwrap_or_default(),
    })
}

pub fn label(kind: &str) -> &'static str {
    match kind {
        "image" => "Photo",
        "video" => "Video",
        "audio" => "Audio",
        "voice" => "Voice message",
        "document" => "Document",
        "sticker" => "Sticker",
        "location" => "Location",
        "contact" => "Contact",
        "poll" => "Poll",
        "deleted" => "This message was deleted",
        "viewOnce" => "View once message",
        "album" => "Album",
        _ => "Open WhatsApp on your phone to see this message",
    }
}

fn jpeg(base64: &Option<String>) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(base64.as_ref()?).ok()
}

/// The loudness of a voice message, when it is one.
fn wave(base64: &str) -> Option<Vec<u8>> {
    jpeg(&Some(base64.to_owned())).filter(|w| (1..=256).contains(&w.len()) && w.iter().any(|v| *v > 0))
}

fn set_mentions(tx: &Transaction, chat: &str, id: &str, list: &[MentionRef]) -> Result<()> {
    tx.execute("DELETE FROM message_mentions WHERE chat = ? AND id = ?", [chat, id])?;
    if list.is_empty() {
        return Ok(());
    }
    let mut insert = tx.prepare_cached("INSERT OR REPLACE INTO message_mentions (chat, id, person, user, n) VALUES (?1, ?2, ?3, ?4, ?5)")?;
    for (n, m) in list.iter().enumerate() {
        insert.execute(params![chat, id, m.id, m.user, n as i64])?;
    }
    Ok(())
}

fn message_paths(tx: &Transaction, chat: &str, id: Option<&str>) -> Result<Vec<String>> {
    if let Some(id) = id {
        return Ok(tx.query_row("SELECT path FROM messages WHERE chat=? AND id=? AND path IS NOT NULL", [chat, id], |r| r.get(0)).optional()?.into_iter().collect());
    }
    tx.prepare("SELECT path FROM messages WHERE chat=? AND path IS NOT NULL")?.query_map([chat], |r| r.get(0))?.collect()
}

/// Removes cached media only when its canonical parent is this profile's media or voice directory.
fn remove_owned_file(root: &Path, path: &Path) {
    let Some(name) = path.file_name() else { return };
    let Some(parent) = path.parent() else { return };
    let Ok(parent) = parent.canonicalize() else { return };
    if ["media", "voice"].iter().any(|dir| root.join(dir).canonicalize().is_ok_and(|dir| dir == parent)) {
        let _ = std::fs::remove_file(parent.join(name));
    }
}

fn effects(tx: &Transaction, event: &Event, now: i64, out: &mut Changes) -> Result<()> {
    match event {
        Event::Chats { chats } => {
            let mut q = tx.prepare_cached(
                "INSERT INTO chats (id, name, ts, unread, pinned, muted_until, archived, disappearing, blocked)
                 VALUES (?1, nullif(trim(?2), ''), coalesce(?3, 0), coalesce(?4, 0), coalesce(?5, 0), coalesce(?6, 0), coalesce(?7, 0), coalesce(?8, 0), coalesce(?9, 0))
                 ON CONFLICT DO UPDATE SET name = coalesce(nullif(trim(?2), ''), name), ts = max(ts, coalesce(?3, 0)), unread = CASE WHEN ?4 = -1 AND unread > 0 THEN unread ELSE coalesce(?4, unread) END,
                   pinned = coalesce(?5, pinned), muted_until = coalesce(?6, muted_until), archived = coalesce(?7, archived),
                   disappearing = coalesce(?8, disappearing), blocked = coalesce(?9, blocked)",
            )?;
            for c in chats {
                q.execute(params![c.id, c.name, c.ts, c.unread, c.pinned, c.muted_until, c.archived, c.disappearing, c.blocked])?;
            }
            out.chats = true;
        }
        Event::Contacts { contacts } => {
            let mut q = tx.prepare_cached(
                "INSERT INTO contacts (id, name, notify) VALUES (?1, nullif(trim(?2), ''), nullif(trim(?3), ''))
                 ON CONFLICT(id) DO UPDATE SET name = coalesce(excluded.name, name), notify = coalesce(excluded.notify, notify)",
            )?;
            for c in contacts {
                // Groups are titled by their subject in `chats`, never by a contact row.
                if c.id.ends_with("@g.us") {
                    continue;
                }
                q.execute([Some(&c.id), c.name.as_ref(), c.notify.as_ref()])?;
            }
            out.chats = true;
        }
        Event::Messages { messages, origin } => {
            let mut insert = tx.prepare_cached(
                "INSERT INTO messages (chat, id, sender, from_me, ts, kind, text, status, quote_id, quote_sender, quote_text, mime, file_name, size, width, height, seconds, forwarded, album)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            )?;
            let mut refresh = tx.prepare_cached(
                "UPDATE messages SET status = max(status, ?3), mime = coalesce(mime, ?4), width = coalesce(width, ?5), height = coalesce(height, ?6), size = coalesce(size, ?7), forwarded = max(forwarded, ?10), album = coalesce(album, ?11),
                   kind = iif(kind = 'unsupported', ?8, kind), text = iif(kind = 'unsupported', ?9, text) WHERE chat = ?1 AND id = ?2 AND kind <> 'deleted'",
            )?;
            let mut chat = tx.prepare_cached(
                "INSERT INTO chats (id, ts, unread) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO UPDATE SET ts = max(ts, ?2), unread = CASE WHEN ?3 > 0 THEN max(0, unread) + ?3 ELSE unread END
                 RETURNING (muted_until > ?4 OR archived) != 0",
            )?;
            let mut notify = tx.prepare_cached(
                "INSERT INTO contacts (id, notify) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET notify = excluded.notify",
            )?;
            // Older history messages arrive in reverse chronological chunks, so
            // they may only fill a missing push name, never replace a fresher one.
            let mut fill_notify = tx.prepare_cached(
                "INSERT INTO contacts (id, notify) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET notify = excluded.notify
                 WHERE contacts.notify IS NULL OR trim(contacts.notify) = ''",
            )?;
            let me: Option<String> = tx.query_row("SELECT value FROM meta WHERE key = 'me'", [], |r| r.get(0)).optional()?;
            let mut thumb = tx.prepare_cached("INSERT INTO thumbs VALUES (?, ?, ?) ON CONFLICT DO NOTHING")?;
            let mut card = tx.prepare_cached("UPDATE messages SET link_url = ?3, link_title = ?4, link_text = ?5 WHERE chat = ?1 AND id = ?2")?;
            for m in messages {
                let q = m.quote.as_ref();
                let f = m.media.clone().unwrap_or_default();
                let new = insert.execute(params![
                    m.chat, m.id, m.sender, m.from_me, m.ts, m.kind, m.text, m.status, q.map(|q| &q.id), q.and_then(|q| q.sender.as_ref()), q.map(|q| &q.text),
                    f.mime, f.name, f.size, f.width, f.height, f.seconds, m.forwarded.unwrap_or(0), m.album
                ])? > 0;
                if !new {
                    refresh.execute(params![m.chat, m.id, m.status, f.mime, f.width, f.height, f.size, m.kind, m.text, m.forwarded.unwrap_or(0), m.album])?;
                }
                if let Some(wave) = f.waveform.as_deref().and_then(wave) {
                    tx.prepare_cached("UPDATE messages SET waveform = ?3, seconds = coalesce(seconds, ?4) WHERE chat = ?1 AND id = ?2")?.execute(params![m.chat, m.id, wave, f.seconds])?;
                }
                if new && m.from_me && *origin != Origin::History { count_audience(tx, &m.chat, &m.id)?; }
                if let Some(jpeg) = jpeg(&m.thumb) { thumb.execute(params![m.chat, m.id, jpeg])?; }
                if let Some(l) = &m.link { card.execute(params![m.chat, m.id, l.url, l.title, l.text])?; }
                if let Some(list) = &m.mentions && !list.is_empty() { set_mentions(tx, &m.chat, &m.id, list)?; }
                let counts = new && !m.from_me && *origin != Origin::History && !matches!(m.kind.as_str(), "deleted" | "album" | "system");
                let muted: bool = chat.query_row(params![m.chat, m.ts, counts as i64, now], |r| r.get(0))?;
                // Only a direct/group peer's incoming push name is learned. Our own
                // name and group ids never become a title.
                if !m.from_me
                    && let (Some(sender), Some(name)) = (&m.sender, &m.sender_name)
                {
                    let name = name.trim();
                    if !name.is_empty() && !sender.ends_with("@g.us") && me.as_deref() != Some(sender.as_str()) {
                        if *origin == Origin::History {
                            fill_notify.execute(params![sender, name])?;
                        } else {
                            notify.execute(params![sender, name])?;
                        }
                    }
                }
                out.touch(&m.chat);
                if counts && *origin == Origin::Live {
                    out.arrivals.push((m.chat.clone(), m.id.clone(), m.sender.clone()));
                }
                if counts && *origin == Origin::Live && !muted {
                    out.notify.push((m.chat.clone(), m.id.clone()));
                }
            }
        }
        Event::Status { updates } => {
            // Ticks only move forward; a late "delivered" must not undo "read".
            // The server can still refuse a message that left this computer.
            let mut q = tx.prepare_cached("UPDATE messages SET status = ?3 WHERE chat = ?1 AND id = ?2 AND from_me AND ((?3 = 0 AND status <= 2) OR ?3 > status)")?;
            for u in updates {
                if q.execute(params![u.chat, u.id, u.status])? > 0 {
                    out.touch(&u.chat);
                }
            }
        }
        Event::Receipts { updates } => {
            let mut add = tx.prepare_cached(
                "INSERT INTO seen_by VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO UPDATE SET
                   delivered = coalesce(min(delivered, excluded.delivered), delivered, excluded.delivered),
                   read = coalesce(min(read, excluded.read), read, excluded.read),
                   played = coalesce(min(played, excluded.played), played, excluded.played)",
            )?;
            let mut groups = HashSet::new();
            for u in updates {
                add.execute(params![u.chat, u.id, u.person, u.delivered, u.read, u.played])?;
                if u.chat.ends_with("@g.us") { groups.insert((&u.chat, &u.id)); }
                if !out.in_chats.contains(&u.chat) { out.in_chats.push(u.chat.clone()); }
            }
            // In a group the ticks double when everyone has it, and turn blue when everyone read it.
            for (chat, id) in groups {
                let total: i64 = tx.prepare_cached(AUDIENCE)?.query_row([chat, id], |r| r.get(0)).optional()?.unwrap_or(0);
                let (got, read): (i64, i64) = tx.prepare_cached("SELECT count(*), count(coalesce(read, played)) FROM seen_by WHERE chat = ? AND id = ?")?.query_row([chat, id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                let status = if total == 0 { continue } else if read >= total { 4 } else if got >= total { 3 } else { continue };
                if tx.prepare_cached("UPDATE messages SET status = ?3 WHERE chat = ?1 AND id = ?2 AND from_me AND status < ?3")?.execute(params![chat, id, status])? > 0 {
                    out.touch(chat);
                }
            }
        }
        Event::Edit { chat, id, text, mentions } => {
            if tx.execute("UPDATE messages SET text = ?, edited = 1, link_url = NULL, link_title = NULL, link_text = NULL WHERE chat = ? AND id = ? AND kind != 'deleted'", [text, chat, id])? == 0 {
                return Ok(());
            }
            if let Some(list) = mentions {
                set_mentions(tx, chat, id, list)?;
            }
            out.touch(chat);
        }
        Event::Delete { chat, id } => {
            tx.execute("UPDATE messages SET kind = 'deleted', text = '', quote_id = NULL, quote_text = NULL, quote_sender = NULL, path = NULL, mime = NULL, file_name = NULL, link_url = NULL, link_title = NULL, link_text = NULL, pinned = 0, starred = 0 WHERE chat = ? AND id = ?", [chat, id])?;
            tx.execute("UPDATE messages SET quote_text = NULL, quote_id = NULL, quote_sender = NULL WHERE chat = ? AND quote_id = ?", [chat, id])?;
            tx.execute("DELETE FROM thumbs WHERE chat = ? AND id = ?", [chat, id])?;
            tx.execute("DELETE FROM reactions WHERE chat = ? AND id = ?", [chat, id])?;
            tx.execute("DELETE FROM message_mentions WHERE chat = ? AND id = ?", [chat, id])?;
            out.touch(chat);
        }
        Event::Reaction { chat, id, sender, emoji } => {
            let emoji = emoji.trim();
            if emoji.is_empty() {
                tx.execute("DELETE FROM reactions WHERE chat = ? AND id = ? AND sender = ?", [chat, id, sender])?;
            } else {
                tx.execute(
                    "INSERT INTO reactions (chat, id, sender, emoji)
                     SELECT ?1, ?2, ?3, ?4
                     WHERE NOT EXISTS (SELECT 1 FROM messages WHERE chat = ?1 AND id = ?2 AND kind = 'deleted')
                     ON CONFLICT DO UPDATE SET emoji = excluded.emoji",
                    params![chat, id, sender, emoji],
                )?;
            }
            out.touch(chat);
        }
        Event::Mark { chat, id, starred, pinned, gone } => {
            if *gone {
                for table in PER_MESSAGE {
                    tx.execute(&format!("DELETE FROM {table} WHERE chat = ? AND id = ?"), [chat, id])?;
                }
            } else {
                tx.execute("UPDATE messages SET starred = coalesce(?3, starred), pinned = coalesce(?4, pinned) WHERE chat = ?1 AND id = ?2", params![chat, id, starred, pinned])?;
            }
            out.touch(chat);
        }
        Event::ChatGone { chat } => {
            for table in PER_MESSAGE {
                tx.execute(&format!("DELETE FROM {table} WHERE chat = ?"), [chat])?;
            }
            tx.execute("DELETE FROM members WHERE chat = ?", [chat])?;
            tx.execute("DELETE FROM chats WHERE id = ?", [chat])?;
            out.touch(chat);
        }
        Event::ChatCleared { chat } => {
            for table in PER_MESSAGE {
                tx.execute(&format!("DELETE FROM {table} WHERE chat = ?"), [chat])?;
            }
            tx.execute("UPDATE chats SET unread = 0 WHERE id = ?", [chat])?;
            out.touch(chat);
        }
        Event::Blocklist { chats } => {
            tx.execute("UPDATE chats SET blocked = 0 WHERE blocked", [])?;
            let mut q = tx.prepare_cached("INSERT INTO chats (id, blocked) VALUES (?, 1) ON CONFLICT DO UPDATE SET blocked = 1")?;
            chats.iter().try_for_each(|c| q.execute([c]).map(drop))?;
            out.chats = true;
        }
        Event::Members { chat, people } => {
            tx.execute("DELETE FROM members WHERE chat = ?", [chat])?;
            let mut q = tx.prepare_cached("INSERT INTO members VALUES (?, ?) ON CONFLICT DO NOTHING")?;
            people.iter().try_for_each(|who| q.execute([chat, who]).map(drop))?;
        }
        Event::Forwarded { messages, view_once, albums, previews, mentions, waveforms } => {
            for w in waveforms {
                if let Some(wave) = wave(&w.waveform) {
                    tx.prepare_cached("UPDATE messages SET waveform = ? WHERE chat = ? AND id = ?")?.execute(params![wave, w.chat, w.id])?;
                    out.touch(&w.chat);
                }
            }
            for m in mentions {
                set_mentions(tx, &m.chat, &m.id, &m.mentions)?;
                out.touch(&m.chat);
            }
            for m in previews {
                if let Some(jpeg) = jpeg(&m.thumb) {
                    tx.prepare_cached("INSERT INTO thumbs SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM messages WHERE chat = ?1 AND id = ?2 AND kind <> 'deleted') ON CONFLICT DO NOTHING")?.execute(params![m.chat, m.id, jpeg])?;
                }
                if let Some(l) = &m.link {
                    tx.prepare_cached("UPDATE messages SET link_url = ?3, link_title = ?4, link_text = ?5 WHERE chat = ?1 AND id = ?2 AND kind <> 'deleted'")?.execute(params![m.chat, m.id, l.url, l.title, l.text])?;
                }
                out.touch(&m.chat);
            }
            for m in albums {
                let sql = match m.album {
                    Some(_) => "UPDATE messages SET album = ?3 WHERE chat = ?1 AND id = ?2",
                    None => "UPDATE messages SET kind = 'album', text = '', album = ?3 WHERE chat = ?1 AND id = ?2 AND kind <> 'deleted'",
                };
                if tx.execute(sql, params![m.chat, m.id, m.album])? > 0 {
                    out.touch(&m.chat);
                }
            }
            for m in view_once {
                tx.execute("UPDATE messages SET kind = 'viewOnce', text = '', path = NULL, mime = NULL, file_name = NULL WHERE chat = ? AND id = ? AND kind <> 'deleted'", [&m.chat, &m.id])?;
                out.touch(&m.chat);
            }
            let mut q = tx.prepare_cached("UPDATE messages SET forwarded = max(forwarded, ?3) WHERE chat = ?1 AND id = ?2")?;
            for m in messages {
                if q.execute(params![m.chat, m.id, m.count])? > 0 {
                    out.touch(&m.chat);
                }
            }
        }
        Event::Merge { from, to } => {
            tx.execute(
                "INSERT INTO chats (id, name, ts, unread, pinned, muted_until, archived, draft, disappearing, blocked)
                 SELECT ?2, nullif(trim(name), ''), ts, unread, pinned, muted_until, archived, draft, disappearing, blocked FROM chats WHERE id = ?1
                 ON CONFLICT DO UPDATE SET name = coalesce(nullif(trim(name), ''), excluded.name), ts = max(ts, excluded.ts),
                   unread = CASE WHEN unread > 0 OR excluded.unread > 0 THEN max(0, unread) + max(0, excluded.unread) ELSE min(unread, excluded.unread) END,
                   pinned = max(pinned, excluded.pinned), muted_until = max(muted_until, excluded.muted_until), draft = iif(draft = '', excluded.draft, draft),
                   disappearing = max(disappearing, excluded.disappearing), blocked = max(blocked, excluded.blocked)",
                [from, to],
            )?;
            tx.execute("DELETE FROM chats WHERE id = ?", [from])?;
            tx.execute(
                "INSERT INTO contacts SELECT ?2, nullif(trim(name), ''), nullif(trim(notify), '') FROM contacts WHERE id = ?1 ON CONFLICT DO UPDATE SET name = coalesce(nullif(trim(name), ''), excluded.name), notify = coalesce(nullif(trim(notify), ''), excluded.notify)",
                [from, to],
            )?;
            tx.execute("DELETE FROM contacts WHERE id = ?", [from])?;
            for table in PER_MESSAGE {
                tx.execute(&format!("UPDATE OR REPLACE {table} SET chat = ?2 WHERE chat = ?1"), [from, to])?;
            }
            tx.execute("UPDATE messages SET sender = ?2 WHERE sender = ?1", [from, to])?;
            tx.execute("UPDATE messages SET quote_sender = ?2 WHERE quote_sender = ?1", [from, to])?;
            tx.execute("UPDATE OR REPLACE members SET person = ?2 WHERE person = ?1", [from, to])?;
            tx.execute("UPDATE OR REPLACE reactions SET sender = ?2 WHERE sender = ?1", [from, to])?;
            tx.execute("UPDATE OR REPLACE seen_by SET person = ?2 WHERE person = ?1", [from, to])?;
            tx.execute("UPDATE OR REPLACE message_mentions SET person = ?2 WHERE person = ?1", [from, to])?;
            out.merged.push((from.clone(), to.clone()));
            out.touch(to);
        }
        Event::Connection { .. } | Event::History { .. } | Event::PhotoChanged { .. } | Event::Presence { .. } | Event::Call { .. } | Event::CallVideo { .. } | Event::CallProblem { .. } | Event::Unknown => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Line, parse};

    const A: &str = "919876543210@s.whatsapp.net";
    const G: &str = "1203@g.us";

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("t.db")).unwrap();
        (dir, s)
    }
    fn event(json: &str) -> Event {
        match parse(json).unwrap() {
            Line::Event { event, .. } => event,
            l => panic!("{l:?}"),
        }
    }
    fn msg(id: &str, ts: i64, origin: &str, rest: &str) -> Event {
        event(&format!(r#"{{"event":"messages","origin":"{origin}","messages":[{{"id":"{id}","chat":"{A}","sender":"{A}","senderName":"Meera","fromMe":false,"ts":{ts},"kind":"text","text":"t{id}","status":3{rest}}}]}}"#))
    }
    fn only(s: &Store) -> ChatRow {
        let mut c = s.chats(0).unwrap();
        assert_eq!(c.len(), 1, "{c:?}");
        c.remove(0)
    }
    fn chat(s: &Store, id: &str) -> ChatRow {
        s.chats(0).unwrap().into_iter().find(|c| c.id == id).unwrap_or_else(|| panic!("no chat {id}"))
    }
    fn message(id: &str, chat: &str, sender: &str, name: Option<&str>, from_me: bool, ts: i64) -> Event {
        let name = name.map(|n| format!(r#","senderName":"{n}""#)).unwrap_or_default();
        event(&format!(
            r#"{{"event":"messages","origin":"live","messages":[{{"id":"{id}","chat":"{chat}","sender":"{sender}"{name},"fromMe":{from_me},"ts":{ts},"kind":"text","text":"hi","status":3}}]}}"#
        ))
    }
    fn reaction(chat: &str, id: &str, sender: &str, emoji: &str) -> Event {
        event(&format!(r#"{{"event":"reaction","chat":"{chat}","id":"{id}","sender":"{sender}","emoji":"{emoji}"}}"#))
    }
    fn reactions(s: &Store, chat: &str, id: &str) -> String {
        s.messages(chat, 100).unwrap().into_iter().find(|m| m.id == id).unwrap_or_else(|| panic!("no message {id}")).reactions
    }
    fn reaction_rows(s: &Store) -> i64 {
        s.db.query_row("SELECT count(*) FROM reactions", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn an_event_is_applied_once_even_if_repeated() {
        let (_d, mut s) = store();
        let m = msg("1", 10, "live", "");
        assert_eq!(s.apply(5, &m, 0).unwrap().notify, [(A.to_owned(), "1".to_owned())]);
        assert_eq!(s.apply(5, &m, 0).unwrap(), Changes::default());
        assert_eq!(only(&s).unread, 1);
        // The same message in a later event is not counted or announced again either.
        assert!(s.apply(6, &m, 0).unwrap().notify.is_empty());
        assert_eq!(only(&s).unread, 1);
    }

    #[test]
    fn numbering_restarts_with_a_new_bridge_store() {
        let (_d, mut s) = store();
        s.bind_bridge("one").unwrap();
        s.apply(900, &msg("1", 10, "live", ""), 0).unwrap();
        s.bind_bridge("one").unwrap();
        s.apply(1, &msg("2", 11, "live", ""), 0).unwrap();
        assert_eq!(s.messages(A, 9).unwrap().len(), 1);
        s.bind_bridge("two").unwrap();
        s.apply(1, &msg("2", 11, "live", ""), 0).unwrap();
        assert_eq!(s.messages(A, 9).unwrap().len(), 2);
    }

    #[test]
    fn only_new_live_messages_notify_and_history_is_not_unread() {
        let (_d, mut s) = store();
        assert!(s.apply(1, &msg("1", 10, "history", ""), 0).unwrap().notify.is_empty());
        assert_eq!(only(&s).unread, 0);
        assert!(s.apply(2, &msg("2", 11, "offline", ""), 0).unwrap().notify.is_empty());
        assert_eq!(only(&s).unread, 1);
        s.set_flag(A, Flag::MutedUntil(100)).unwrap();
        assert!(s.apply(3, &msg("3", 12, "live", ""), 50).unwrap().notify.is_empty());
        assert_eq!(s.apply(4, &msg("4", 13, "live", ""), 150).unwrap().notify.len(), 1);
    }

    #[test]
    fn reminder_never_queues_old_receipts_or_hides_a_new_message() {
        let (dir, mut s) = store();
        s.apply(1, &msg("1", 10, "history", ""), 0).unwrap();
        s.set_flag(A, Flag::Reminder(true)).unwrap();
        drop(s);
        let mut s = Store::open(&dir.path().join("t.db")).unwrap();
        assert_eq!(only(&s).unread, -1);
        assert_eq!(s.mark_read(A).unwrap(), -1);
        assert!(s.receipts().unwrap().is_empty());
        s.set_flag(A, Flag::Reminder(true)).unwrap();
        s.apply(2, &msg("2", 11, "live", ""), 0).unwrap();
        s.set_flag(A, Flag::Reminder(false)).unwrap();
        assert_eq!(s.mark_read(A).unwrap(), 1);
        assert_eq!(s.receipts().unwrap()[0].1, ["2"]);
    }

    #[test]
    fn reminder_flag_on_missing_chat_is_false() {
        let (_d, s) = store();
        assert_eq!(s.flag(A, Flag::Reminder(true)).unwrap(), Flag::Reminder(false));
        assert_eq!(s.flag(A, Flag::Reminder(false)).unwrap(), Flag::Reminder(false));
    }

    #[test]
    fn search_waits_for_a_busy_database() {
        use std::time::Duration;
        let (dir, s) = store();
        let path = dir.path().join("t.db");
        drop(s);
        let blocker = Connection::open(&path).unwrap();
        blocker.execute_batch("PRAGMA journal_mode = DELETE; BEGIN EXCLUSIVE;").unwrap();
        let search_path = path.clone();
        let searching = std::thread::spawn(move || search(&search_path, "hello"));
        std::thread::sleep(Duration::from_millis(200));
        blocker.execute_batch("COMMIT;").unwrap();
        assert!(searching.join().unwrap().is_ok());
    }

    #[test]
    fn removing_chats_and_messages_deletes_only_owned_media_files() {
        let (dir, mut s) = store();
        let root = dir.path();
        let make = |rel: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"synthetic").unwrap();
            path
        };
        let insert = |chat: &str, id: &str, path: &Path| {
            s.db.execute(
                "INSERT INTO messages (chat, id, from_me, ts, kind, text, status, path) VALUES (?1, ?2, 0, 1, 'image', '', 3, ?3)",
                rusqlite::params![chat, id, path.to_string_lossy()],
            ).unwrap();
        };
        let cleared_media = make("media/cleared.jpg");
        let cleared_voice = make("voice/cleared.ogg");
        let gone_media = make("media/gone.jpg");
        let chat_gone_voice = make("voice/group.ogg");
        let deleted_media = make("media/deleted.jpg");
        let shared = make("media/shared.jpg");
        insert(A, "m7", &shared);
        insert(G, "g2", &shared);
        let outside = make("selected.jpg");
        let escaped = root.join("media").join("..").join("selected.jpg");
        insert(A, "m1", &gone_media);
        insert(A, "m2", &cleared_media);
        insert(A, "m3", &cleared_voice);
        insert(A, "m4", &outside);
        insert(A, "m5", &escaped);
        insert(A, "m6", &deleted_media);
        insert(G, "g1", &chat_gone_voice);

        s.apply(1, &event(&format!(r#"{{"event":"mark","chat":"{A}","id":"m1","gone":true}}"#)), 0).unwrap();
        assert!(!gone_media.exists());
        s.apply(2, &event(&format!(r#"{{"event":"delete","chat":"{A}","id":"m6"}}"#)), 0).unwrap();
        assert!(!deleted_media.exists());
        s.apply(3, &event(&format!(r#"{{"event":"chatCleared","chat":"{A}"}}"#)), 0).unwrap();
        assert!(!cleared_media.exists());
        assert!(!cleared_voice.exists());
        assert!(shared.exists(), "another message still shows this file");
        assert!(outside.exists(), "the original attachment selected by the user is kept");
        s.apply(4, &event(&format!(r#"{{"event":"chatGone","chat":"{G}"}}"#)), 0).unwrap();
        assert!(!chat_gone_voice.exists());
        assert!(!shared.exists());
    }

    #[test]
    fn reading_owes_a_receipt_until_it_is_sent() {
        let (_d, mut s) = store();
        for i in 1..=3 {
            s.apply(i, &msg(&i.to_string(), i, if i == 1 { "history" } else { "live" }, ""), 0).unwrap();
        }
        assert!(s.mark_read(A).unwrap() > 0);
        assert_eq!(s.mark_read(A).unwrap(), 0);
        let owed = s.receipts().unwrap();
        assert_eq!(owed, [(A.to_owned(), vec!["2".to_owned(), "3".to_owned()])]);
        s.receipts_sent(A, &owed[0].1).unwrap();
        assert!(s.receipts().unwrap().is_empty());
    }

    #[test]
    fn a_queued_message_waits_then_ticks_only_move_forward() {
        let (_d, mut s) = store();
        s.apply(1, &msg("1", 1000, "live", ""), 0).unwrap();
        let w = Waiting { chat: A.into(), id: "OUT".into(), text: "yo".into(), quote: Some("1".into()), path: None, fresh: false, voice: false, mentions: vec![] };
        s.queue(&w, "text", 500).unwrap();
        assert_eq!(s.waiting().unwrap(), [w]);
        let last = s.messages(A, 1).unwrap().remove(0);
        assert_eq!((last.id.as_str(), last.ts, last.quote.unwrap().3.as_str()), ("OUT", 1000, "t1"));
        let tick = |n: u8| event(&format!(r#"{{"event":"status","updates":[{{"chat":"{A}","id":"OUT","status":{n}}}]}}"#));
        s.set_status(A, "OUT", 2).unwrap();
        assert!(s.waiting().unwrap().is_empty());
        s.apply(2, &tick(4), 0).unwrap();
        s.apply(3, &tick(3), 0).unwrap();
        s.apply(4, &tick(0), 0).unwrap();
        s.set_status(A, "OUT", 0).unwrap();
        s.set_status(A, "OUT", 1).unwrap();
        assert!(s.waiting().unwrap().is_empty());
        assert_eq!(s.messages(A, 1).unwrap()[0].status, 4);
    }

    #[test]
    fn merging_ids_keeps_messages_names_and_counts() {
        let (_d, mut s) = store();
        let lid = msg("1", 10, "live", "");
        let Event::Messages { mut messages, origin } = lid else { unreachable!() };
        messages[0].chat = "9@lid".into();
        messages[0].sender = Some("9@lid".into());
        s.apply(1, &Event::Messages { messages, origin }, 0).unwrap();
        s.apply(2, &msg("2", 11, "live", ""), 0).unwrap();
        s.apply(3, &event(&format!(r#"{{"event":"merge","from":"9@lid","to":"{A}"}}"#)), 0).unwrap();
        let c = only(&s);
        assert_eq!((c.id.as_str(), c.unread, c.name.as_str()), (A, 2, "+91 98765 43210"));
        assert_eq!(s.messages(A, 9).unwrap().len(), 2);
    }

    #[test]
    fn edits_deletes_and_reactions() {
        let (_d, mut s) = store();
        s.apply(1, &msg("1", 10, "live", ""), 0).unwrap();
        s.apply(2, &event(&format!(r#"{{"event":"edit","chat":"{A}","id":"1","text":"new"}}"#)), 0).unwrap();
        let react = |e: &str| event(&format!(r#"{{"event":"reaction","chat":"{A}","id":"1","sender":"x","emoji":"{e}"}}"#));
        s.apply(3, &react("👍"), 0).unwrap();
        s.apply(4, &react("❤️"), 0).unwrap();
        let m = s.messages(A, 1).unwrap().remove(0);
        assert_eq!((m.text.as_str(), m.edited, m.reactions.as_str()), ("new", true, "❤️"));
        s.apply(5, &react(""), 0).unwrap();
        assert_eq!(s.messages(A, 1).unwrap()[0].reactions, "");
        s.apply(6, &event(&format!(r#"{{"event":"delete","chat":"{A}","id":"1"}}"#)), 0).unwrap();
        let m = s.messages(A, 1).unwrap().remove(0);
        assert_eq!((m.kind.as_str(), m.text.as_str()), ("deleted", ""));
    }

    #[test]
    fn names_fall_back_sensibly_and_pins_come_first() {
        let (_d, mut s) = store();
        s.apply(1, &event(&format!(r#"{{"event":"chats","chats":[{{"id":"{A}","ts":9}},{{"id":"{G}","ts":5,"name":"Football","pinned":true}}]}}"#)), 0).unwrap();
        let c = s.chats(0).unwrap();
        assert_eq!([c[0].name.as_str(), c[1].name.as_str()], ["Football", "+91 98765 43210"]);
        s.apply(2, &event(&format!(r#"{{"event":"contacts","contacts":[{{"id":"{A}","notify":"mk"}}]}}"#)), 0).unwrap();
        s.apply(3, &event(&format!(r#"{{"event":"contacts","contacts":[{{"id":"{A}","name":"Meera K"}}]}}"#)), 0).unwrap();
        assert_eq!(s.chats(0).unwrap()[1].name, "Meera K");
    }

    #[test]
    fn an_unreadable_message_is_filled_in_when_it_arrives() {
        let (_d, mut s) = store();
        let Event::Messages { mut messages, origin } = msg("1", 10, "live", "") else { unreachable!() };
        messages[0].kind = "unsupported".into();
        messages[0].text = String::new();
        s.apply(1, &Event::Messages { messages, origin }, 0).unwrap();
        s.apply(2, &msg("1", 10, "offline", ""), 0).unwrap();
        let m = s.messages(A, 1).unwrap().remove(0);
        assert_eq!((m.kind.as_str(), m.text.as_str(), only(&s).unread), ("text", "t1", 1));
    }

    #[test]
    fn group_ticks_wait_for_everyone_and_receipts_are_kept() {
        let (_d, mut s) = store();
        s.set_meta("me", "me@s.whatsapp.net").unwrap();
        let g = "7@g.us";
        let (b, c) = ("2@s.whatsapp.net", "3@s.whatsapp.net");
        s.apply(1, &event(&format!(r#"{{"event":"members","chat":"{g}","people":["me@s.whatsapp.net","{b}","{c}"]}}"#)), 0).unwrap();
        s.apply(2, &event(&format!(r#"{{"event":"contacts","contacts":[{{"id":"{b}","name":"Zoya"}},{{"id":"{c}","notify":"Abe"}}]}}"#)), 0).unwrap();
        s.apply(3, &event(&format!(r#"{{"event":"messages","origin":"live","messages":[{{"id":"m","chat":"{g}","sender":"me@s.whatsapp.net","fromMe":true,"ts":10,"kind":"text","text":"hi","status":2}}]}}"#)), 0).unwrap();
        let mut n = 3;
        let mut got = |s: &mut Store, who: &str, what: &str| {
            n += 1;
            s.apply(n, &event(&format!(r#"{{"event":"receipts","updates":[{{"chat":"{g}","id":"m","person":"{who}",{what}}}]}}"#)), 0).unwrap();
            s.messages(g, 9).unwrap()[0].status
        };
        assert_eq!(got(&mut s, b, r#""delivered":11"#), 2);
        assert_eq!(got(&mut s, b, r#""read":12"#), 2, "one reader is not everyone");
        assert_eq!(got(&mut s, c, r#""delivered":13"#), 3);
        assert_eq!(got(&mut s, c, r#""read":14"#), 4);
        got(&mut s, c, r#""read":99"#);
        let (seen, total) = s.seen_by(g, "m").unwrap();
        assert_eq!(total, 2);
        assert_eq!(seen.iter().map(|p| (p.name.as_str(), p.delivered, p.read)).collect::<Vec<_>>(), [("Zoya", Some(11), Some(12)), ("~Abe", Some(13), Some(14))], "saved names first, first times kept");
        // People who join later were not sent this message.
        s.apply(50, &event(&format!(r#"{{"event":"members","chat":"{g}","people":["me@s.whatsapp.net","{b}","{c}","4@s.whatsapp.net"]}}"#)), 0).unwrap();
        assert_eq!(s.seen_by(g, "m").unwrap().1, 2);
        s.apply(51, &event(&format!(r#"{{"event":"merge","from":"{c}","to":"5@s.whatsapp.net"}}"#)), 0).unwrap();
        assert!(s.seen_by(g, "m").unwrap().0.iter().any(|p| p.id == "5@s.whatsapp.net"));
    }

    #[test]
    fn events_from_a_newer_bridge_are_skipped_but_counted() {
        let (_d, mut s) = store();
        assert_eq!(s.apply(7, &event(r#"{"event":"hologram","seq":7,"x":1}"#), 0).unwrap(), Changes::default());
        assert_eq!(s.meta("seq").unwrap().as_deref(), Some("7"));
    }

    #[test]
    fn unlinking_removes_everything_personal() {
        let (_d, mut s) = store();
        s.set_meta("theme", "dark").unwrap();
        s.apply(1, &msg("1", 10, "live", ""), 0).unwrap();
        s.wipe().unwrap();
        assert!(s.chats(0).unwrap().is_empty() && s.messages(A, 9).unwrap().is_empty());
        assert_eq!(s.meta("theme").unwrap().as_deref(), Some("dark"));
    }

    #[test]
    fn names_are_safe_for_direct_chats_groups_and_ourselves() {
        let (_d, mut s) = store();
        let b = "919811111111@s.whatsapp.net";
        let c = "919822222222@s.whatsapp.net";
        let sender = "919833333333@s.whatsapp.net";
        let me = "919800000000@s.whatsapp.net";
        let g2 = "1204@g.us";
        s.set_meta("me", me).unwrap();
        s.apply(1, &event(&format!(
            r#"{{"event":"chats","chats":[{{"id":"{A}","ts":10}},{{"id":"{b}","ts":11,"name":"Cafe Business"}},{{"id":"{c}","ts":12}},{{"id":"{G}","ts":13,"name":"Football"}},{{"id":"{g2}","ts":14}},{{"id":"{me}","ts":15,"name":"Myself"}}]}}"#
        )), 0).unwrap();
        assert_eq!(chat(&s, A).name, number(A));
        assert_eq!(chat(&s, b).name, "Cafe Business");
        assert_eq!(chat(&s, c).name, number(c));
        assert_eq!(chat(&s, G).name, "Football");
        assert_eq!(chat(&s, g2).name, "Group");
        assert_eq!(chat(&s, me).name, format!("{} (You)", number(me)));

        // Push names never title a chat whose number is known; group contact rows and our own name never title.
        s.apply(2, &event(&format!(
            r#"{{"event":"contacts","contacts":[{{"id":"{A}","notify":"Meera Push"}},{{"id":"{b}","notify":"Bea Push"}},{{"id":"{G}","name":"Leaked Sender","notify":"Leaked Push"}},{{"id":"{g2}","name":"Leaked Member"}},{{"id":"{me}","name":"My Own Name","notify":"Me Push"}}]}}"#
        )), 0).unwrap();
        assert_eq!(chat(&s, A).name, number(A));
        assert_eq!(chat(&s, b).name, "Cafe Business");
        assert_eq!(chat(&s, c).name, number(c));
        assert_eq!(chat(&s, G).name, "Football");
        assert_eq!(chat(&s, g2).name, "Group");
        assert_eq!(chat(&s, me).name, format!("{} (You)", number(me)));

        // A direct incoming message may supply a push name for that direct chat;
        // a group sender's push name is shown as the preview sender, never as title.
        s.apply(3, &message("c1", c, c, Some("Chai Push"), false, 16), 0).unwrap();
        s.apply(4, &message("g1", G, sender, Some("Group Push"), false, 17), 0).unwrap();
        s.apply(5, &message("g2", g2, sender, Some("Group Push"), false, 18), 0).unwrap();
        assert_eq!(chat(&s, c).name, number(c));
        assert_eq!(chat(&s, G).name, "Football");
        assert_eq!(chat(&s, G).last.unwrap().sender.as_deref(), Some("~Group Push"));
        assert_eq!(chat(&s, g2).name, "Group");
        assert_eq!(chat(&s, g2).last.unwrap().sender.as_deref(), Some("~Group Push"));

        // Saved names come first for previews too, and blank updates cannot erase them.
        s.apply(6, &event(&format!(r#"{{"event":"contacts","contacts":[{{"id":"{sender}","name":"Saved Sender"}},{{"id":"{A}","name":"Meera Saved"}}]}}"#)), 0).unwrap();
        assert_eq!(chat(&s, G).last.unwrap().sender.as_deref(), Some("Saved Sender"));
        assert_eq!(chat(&s, g2).last.unwrap().sender.as_deref(), Some("Saved Sender"));
        assert_eq!(chat(&s, A).name, "Meera Saved");
        s.apply(7, &event(&format!(
            r#"{{"event":"contacts","contacts":[{{"id":"{A}","name":"   ","notify":"Meera Push 2"}},{{"id":"{b}","name":"   "}}]}}"#
        )), 0).unwrap();
        assert_eq!(chat(&s, A).name, "Meera Saved");
        assert_eq!(chat(&s, b).name, "Cafe Business");
        s.apply(8, &event(&format!(r#"{{"event":"chats","chats":[{{"id":"{A}","name":"Chat Business"}},{{"id":"{b}","name":"   "}}]}}"#)), 0).unwrap();
        assert_eq!(chat(&s, A).name, "Meera Saved");
        assert_eq!(chat(&s, b).name, "Cafe Business");

        // Our own outgoing messages never become a preview sender or title.
        s.apply(9, &message("m1", me, me, Some("My Own Name"), true, 19), 0).unwrap();
        s.apply(10, &message("m2", G, me, Some("My Own Name"), true, 20), 0).unwrap();
        s.apply(11, &message("m3", c, me, Some("My Own Name"), true, 21), 0).unwrap();
        assert_eq!(chat(&s, me).name, format!("{} (You)", number(me)));
        assert_eq!(chat(&s, G).name, "Football");
        assert!(chat(&s, G).last.unwrap().sender.is_none());
        assert_eq!(chat(&s, c).name, number(c));

        // Notifications use the same resolution as the chat list.
        s.apply(12, &message("a1", A, A, Some("Meera Push 3"), false, 22), 0).unwrap();
        assert_eq!(chat(&s, A).name, "Meera Saved");
        assert_eq!(s.message_text(G, "g1").unwrap().unwrap().2, "Football");
        assert_eq!(s.message_text(A, "a1").unwrap().unwrap().2, "Meera Saved");
        assert_eq!(s.message_text(c, "c1").unwrap().unwrap().2, number(c));
    }

    #[test]
    fn reactions_replace_and_remove_per_sender_with_counts() {
        let (_d, mut s) = store();
        s.apply(1, &msg("1", 10, "live", ""), 0).unwrap();
        s.apply(2, &reaction(A, "1", "a", "👍"), 0).unwrap();
        s.apply(3, &reaction(A, "1", "b", "👍"), 0).unwrap();
        s.apply(4, &reaction(A, "1", "c", "❤️"), 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "👍 2 ❤️");
        // A new reaction from the same sender replaces their old one.
        s.apply(5, &reaction(A, "1", "a", "❤️"), 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "❤️ 2 👍");
        // Removing one sender leaves the others untouched.
        s.apply(6, &reaction(A, "1", "b", ""), 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "❤️ 2");
        s.apply(7, &reaction(A, "1", "a", ""), 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "❤️");
    }

    #[test]
    fn repeated_reactions_are_idempotent_and_deletes_clean_them_up() {
        let (_d, mut s) = store();
        s.apply(1, &msg("1", 10, "live", ""), 0).unwrap();
        let thumbs = reaction(A, "1", "x", "👍");
        s.apply(2, &thumbs, 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "👍");
        assert_eq!(s.apply(2, &thumbs, 0).unwrap(), Changes::default());
        // The same reaction delivered again in a new event is still one row.
        s.apply(3, &reaction(A, "1", "x", "👍"), 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "👍");
        assert_eq!(reaction_rows(&s), 1);
        s.apply(4, &reaction(A, "1", "y", "👍"), 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "👍 2");

        s.apply(5, &event(&format!(r#"{{"event":"delete","chat":"{A}","id":"1"}}"#)), 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "");
        assert_eq!(reaction_rows(&s), 0);
        // A late reaction cannot bring reactions back on a deleted message.
        s.apply(6, &reaction(A, "1", "z", "❤️"), 0).unwrap();
        assert_eq!(reactions(&s, A, "1"), "");
        assert_eq!(reaction_rows(&s), 0);

        // Leaving a chat removes its reactions as well.
        s.apply(7, &msg("2", 11, "live", ""), 0).unwrap();
        s.apply(8, &reaction(A, "2", "x", "👍"), 0).unwrap();
        assert_eq!(reaction_rows(&s), 1);
        s.apply(9, &event(&format!(r#"{{"event":"chatGone","chat":"{A}"}}"#)), 0).unwrap();
        assert_eq!(reaction_rows(&s), 0);
    }

    #[test]
    fn existing_rows_keep_names_trimmed_and_safe_without_a_rewrite() {
        let (_d, s) = store();
        let b = "919811111111@s.whatsapp.net";
        let c = "919822222222@s.whatsapp.net";
        let d = "919844444444@s.whatsapp.net";
        let me = "919800000000@s.whatsapp.net";
        s.set_meta("me", me).unwrap();
        s.db.execute_batch(&format!(
            "INSERT INTO chats (id, name, ts) VALUES
               ('{A}', '   ', 10), ('{b}', 'Cafe Business', 11), ('{c}', '   ', 12),
               ('{G}', '  ', 13), ('{me}', 'Myself', 14), ('{d}', NULL, 15);
             INSERT INTO contacts (id, name, notify) VALUES
               ('{A}', '  Saved A  ', 'Push A'), ('{b}', '   ', 'Push B'),
               ('{c}', '', ' Push C '), ('{G}', 'Leaked Group', 'Leak Push'),
               ('{me}', 'My Own Name', 'Me Push');"
        )).unwrap();
        assert_eq!(chat(&s, A).name, "Saved A");
        assert_eq!(chat(&s, b).name, "Cafe Business");
        assert_eq!(chat(&s, c).name, number(c));
        assert_eq!(chat(&s, G).name, "Group");
        assert_eq!(chat(&s, me).name, format!("{} (You)", number(me)));
        assert_eq!(chat(&s, d).name, number(d));
    }

    #[test]
    fn chat_names_and_push_names_resolve_without_letting_history_erase_newer_names() {
        let (_d, mut s) = store();
        let b = "919811111111@s.whatsapp.net";
        let c = "919822222222@s.whatsapp.net";
        let d = "919844444444@s.whatsapp.net";
        let sender = "919833333333@s.whatsapp.net";
        let other = "919855555555@s.whatsapp.net";
        let me = "919800000000@s.whatsapp.net";
        let g = "1204@g.us";
        s.set_meta("me", me).unwrap();
        s.apply(1, &event(&format!(
            r#"{{"event":"chats","chats":[{{"id":"{b}","ts":10,"name":"Cafe Business"}},{{"id":"{g}","ts":11,"name":"Football"}},{{"id":"{sender}","ts":12,"name":"Sender Business"}}]}}"#
        )), 0).unwrap();
        let live = |id: &str, chat: &str, sender: &str, name: &str, from_me: bool, ts: i64| event(&format!(
            r#"{{"event":"messages","origin":"live","messages":[{{"id":"{id}","chat":"{chat}","sender":"{sender}","senderName":"{name}","fromMe":{from_me},"ts":{ts},"kind":"text","text":"hi","status":3}}]}}"#
        ));
        let hist = |id: &str, chat: &str, sender: &str, name: &str, ts: i64| event(&format!(
            r#"{{"event":"messages","origin":"history","messages":[{{"id":"{id}","chat":"{chat}","sender":"{sender}","senderName":"{name}","fromMe":false,"ts":{ts},"kind":"text","text":"old","status":3}}]}}"#
        ));

        // A chat's own/business name fills direct sender names before the push name.
        s.apply(2, &live("b1", b, b, "Cafe Push", false, 13), 0).unwrap();
        assert_eq!(chat(&s, b).name, "Cafe Business");
        assert_eq!(s.messages(b, 10).unwrap()[0].sender_name, "Cafe Business");
        assert_eq!(s.message_text(b, "b1").unwrap().unwrap().2, "Cafe Business");

        // History push names only fill a missing notify; newer push names stay.
        s.apply(3, &live("c1", c, c, "Live Push", false, 14), 0).unwrap();
        s.apply(4, &hist("c0", c, c, "Stale Push", 1), 0).unwrap();
        let c1 = s.messages(c, 10).unwrap().into_iter().find(|m| m.id == "c1").unwrap();
        assert_eq!(c1.sender_name, "~Live Push");
        assert_eq!(s.messages(c, 10).unwrap().into_iter().find(|m| m.id == "c0").unwrap().sender_name, "~Live Push");
        s.apply(5, &hist("d0", d, d, "First Push", 2), 0).unwrap();
        assert_eq!(s.messages(d, 1).unwrap()[0].sender_name, "~First Push");

        // A group sender's own available name beats their push name in previews,
        // message rows and quotes; history still does not replace the push name.
        s.apply(6, &live("g1", g, sender, "Old Push", false, 15), 0).unwrap();
        assert_eq!(chat(&s, g).last.unwrap().sender.as_deref(), Some("Sender Business"));
        s.apply(7, &event(&format!(
            r#"{{"event":"messages","origin":"live","messages":[{{"id":"gq","chat":"{g}","sender":"{other}","fromMe":false,"ts":16,"kind":"text","text":"reply","status":3,"quote":{{"id":"g1","sender":"{sender}","text":"hi"}}}}]}}"#
        )), 0).unwrap();
        let g1 = s.messages(g, 10).unwrap().into_iter().find(|m| m.id == "g1").unwrap();
        assert_eq!(g1.sender_name, "Sender Business");
        let gq = s.messages(g, 10).unwrap().into_iter().find(|m| m.id == "gq").unwrap();
        assert_eq!(gq.quote.unwrap().2, "Sender Business");
        s.apply(8, &hist("g0", g, sender, "Stale Push", 14), 0).unwrap();
        let (notify,): (String,) = s.db.query_row("SELECT notify FROM contacts WHERE id = ?", [sender], |r| Ok((r.get(0)?,))).unwrap();
        assert_eq!(notify, "Old Push");

        // Our own account never shows a contact name from stored contact rows.
        s.apply(9, &event(&format!(
            r#"{{"event":"contacts","contacts":[{{"id":"{me}","name":"My Own Name","notify":"Me Push"}}]}}"#
        )), 0).unwrap();
        s.apply(10, &live("own", g, me, "My Own Name", true, 17), 0).unwrap();
        let own = s.messages(g, 10).unwrap().into_iter().find(|m| m.id == "own").unwrap();
        assert_eq!(own.sender_name, "You");
    }

    #[test]
    fn merges_keep_retained_names_and_reused_aliases_leave_old_rows_alone() {
        let (_d, mut s) = store();
        let p1 = "919811111111@s.whatsapp.net";
        let p2 = "919822222222@s.whatsapp.net";
        let lid = "9@lid";
        let other_lid = "10@lid";
        s.apply(1, &event(&format!(
            r#"{{"event":"chats","chats":[{{"id":"{p1}","name":"   ","ts":10}},{{"id":"{lid}","name":"LID Subject","ts":11}}]}}"#
        )), 0).unwrap();
        s.apply(2, &event(&format!(
            r#"{{"event":"contacts","contacts":[{{"id":"{p1}","notify":"Target Push"}},{{"id":"{lid}","name":"Source Saved","notify":"Source Push"}}]}}"#
        )), 0).unwrap();
        let merged = s.apply(3, &event(&format!(r#"{{"event":"merge","from":"{lid}","to":"{p1}"}}"#)), 0).unwrap();
        assert_eq!(merged.merged, [(lid.to_owned(), p1.to_owned())]);
        assert_eq!(chat(&s, p1).name, "Source Saved");
        let stored_chat_name: Option<String> = s.db.query_row("SELECT name FROM chats WHERE id = ?", [p1], |r| r.get(0)).unwrap();
        assert_eq!(stored_chat_name.as_deref(), Some("LID Subject"));
        let row = |id: &str| -> (Option<String>, Option<String>) {
            s.db.query_row("SELECT name, notify FROM contacts WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
        };
        assert_eq!(row(p1), (Some("Source Saved".into()), Some("Target Push".into())));
        let left: i64 = s.db.query_row("SELECT count(*) FROM contacts WHERE id = ?", [lid], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);

        // An existing target name is kept when another LID with a name merges in.
        s.apply(4, &event(&format!(r#"{{"event":"merge","from":"{other_lid}","to":"{p1}"}}"#)), 0).unwrap();
        s.apply(5, &message("old", p1, p1, Some("Old Push"), false, 20), 0).unwrap();

        // The same LID later maps to a different PN (reused alias): old rows under
        // p1 and their names stay, while new messages go only to p2.
        let merged = s.apply(6, &event(&format!(r#"{{"event":"merge","from":"{lid}","to":"{p2}"}}"#)), 0).unwrap();
        assert_eq!(merged.merged, [(lid.to_owned(), p2.to_owned())]);
        s.apply(7, &message("new", p2, p2, Some("New Push"), false, 21), 0).unwrap();
        assert_eq!(chat(&s, p1).name, "Source Saved");
        assert_eq!(s.messages(p1, 10).unwrap().len(), 1);
        assert_eq!(s.messages(p1, 10).unwrap()[0].id, "old");
        assert_eq!(chat(&s, p2).name, number(p2));
        assert_eq!(s.messages(p2, 10).unwrap().len(), 1);
        assert_eq!(s.messages(p2, 10).unwrap()[0].id, "new");
    }

    #[test]
    fn stars_pins_and_removals_follow_the_phone() {
        let (_d, mut s) = store();
        s.apply(1, &msg("1", 10, "live", ""), 0).unwrap();
        s.apply(2, &msg("2", 11, "live", ""), 0).unwrap();
        let mark = |rest: &str| event(&format!(r#"{{"event":"mark","chat":"{A}","id":"1",{rest}}}"#));
        s.apply(3, &mark(r#""starred":true"#), 0).unwrap();
        s.apply(4, &mark(r#""pinned":true"#), 0).unwrap();
        let m = s.messages(A, 9).unwrap().remove(0);
        assert!(m.starred && m.pinned);
        s.apply(5, &mark(r#""gone":true"#), 0).unwrap();
        assert_eq!(s.messages(A, 9).unwrap().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["2"]);
    }

    #[test]
    fn an_older_store_is_upgraded_and_loses_masked_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(SCHEMA).unwrap();
        old.execute_batch("ALTER TABLE messages DROP COLUMN starred; ALTER TABLE messages DROP COLUMN pinned; ALTER TABLE messages DROP COLUMN forwarded; ALTER TABLE messages DROP COLUMN album; ALTER TABLE messages DROP COLUMN link_url; ALTER TABLE messages DROP COLUMN link_title; ALTER TABLE messages DROP COLUMN link_text; ALTER TABLE messages DROP COLUMN waveform; ALTER TABLE messages DROP COLUMN people; ALTER TABLE chats DROP COLUMN disappearing; ALTER TABLE chats DROP COLUMN blocked;").unwrap();
        old.execute_batch(&format!("PRAGMA user_version = 1; INSERT INTO chats (id, ts) VALUES ('{A}', 1), ('9@lid', 2);
            INSERT INTO contacts VALUES ('{A}', '+91∙∙∙∙∙∙∙∙18', 'Asha'), ('9@lid', '+91∙∙∙∙∙∙∙∙07', 'Neil'), ('x', 'Meera', NULL);")).unwrap();
        drop(old);
        for _ in 0..2 {
            let s = Store::open(&path).unwrap();
            assert_eq!((chat(&s, A).name, chat(&s, "9@lid").name), (number(A), "~Neil".into()));
            assert_eq!(s.db.query_row("SELECT count(name) FROM contacts", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        }
    }

    #[test]
    fn our_own_chat_is_ours_and_read() {
        let (_d, mut s) = store();
        s.set_meta("me", A).unwrap();
        s.set_meta("me_username", "meera").unwrap();
        s.apply(1, &message("1", A, A, None, true, 5), 0).unwrap();
        let c = only(&s);
        assert_eq!((c.name.as_str(), c.last.unwrap().status, s.messages(A, 1).unwrap()[0].status), ("@meera (You)", 4, 4));
    }

    #[test]
    fn reactions_aggregate_repeats_with_counts_and_keep_the_top_four() {
        let (_d, mut s) = store();
        s.apply(1, &msg("1", 10, "live", ""), 0).unwrap();
        let all = [("a", "😂"), ("b", "😂"), ("c", "😂"), ("d", "😀"), ("e", "😀"), ("f", "😁"), ("g", "😃"), ("h", "😄")];
        for (i, (sender, emoji)) in all.into_iter().enumerate() {
            s.apply(2 + i as i64, &reaction(A, "1", sender, emoji), 0).unwrap();
        }
        assert_eq!(reactions(&s, A, "1"), "😂 3 😀 2 😁 😃");
    }

    #[test]
    fn an_older_database_gains_authors_and_keeps_its_messages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(SCHEMA).unwrap();
        old.execute_batch(
            "ALTER TABLE messages DROP COLUMN forwarded; ALTER TABLE messages DROP COLUMN album; ALTER TABLE messages DROP COLUMN link_url; ALTER TABLE messages DROP COLUMN link_title; ALTER TABLE messages DROP COLUMN link_text; ALTER TABLE messages DROP COLUMN waveform; ALTER TABLE messages DROP COLUMN people; ALTER TABLE chats DROP COLUMN disappearing; ALTER TABLE chats DROP COLUMN blocked;
             INSERT INTO chats (id, name, ts) VALUES ('1@s.whatsapp.net', 'Asha', 5);
             INSERT INTO messages (chat, id, sender, from_me, ts, kind, text, status) VALUES ('1@s.whatsapp.net', 'a', '', 0, 4, 'text', 'mood 100%', 4);
             INSERT INTO messages (chat, id, sender, from_me, ts, kind, text, status, quote_id, quote_sender, quote_text) VALUES ('1@s.whatsapp.net', 'b', 'me', 1, 5, 'text', 'why', 4, 'a', '', 'mood 100%');
             PRAGMA user_version = 2;",
        )
        .unwrap();
        drop(old);
        let mut s = Store::open(&path).unwrap();
        let m = s.messages("1@s.whatsapp.net", 10).unwrap();
        assert_eq!((m[0].sender_name.as_str(), m[1].quote.as_ref().unwrap().2.as_str()), ("Asha", "Asha"));
        assert_eq!(s.find("1@s.whatsapp.net", "100%", 9).unwrap().len(), 1);
        assert_eq!(s.find("1@s.whatsapp.net", "1_0", 9).unwrap().len(), 0, "wildcards are plain text");
        assert_eq!((s.depth("1@s.whatsapp.net", "a").unwrap(), s.depth("1@s.whatsapp.net", "zz").unwrap()), (2, 0));
        for (n, e) in [
            r#"{"event":"forwarded","messages":[{"chat":"1@s.whatsapp.net","id":"a","count":6}]}"#,
            r#"{"event":"blocklist","chats":["1@s.whatsapp.net"]}"#,
            r#"{"event":"chats","chats":[{"id":"1@s.whatsapp.net","disappearing":86400}]}"#,
        ].iter().enumerate() {
            s.apply(n as i64 + 1, &serde_json::from_str(e).unwrap(), 0).unwrap();
        }
        assert_eq!(s.messages("1@s.whatsapp.net", 10).unwrap()[0].forwarded, 6);
        let c = only(&s);
        assert_eq!((c.disappearing, c.blocked), (86400, true));
        s.apply(9, &serde_json::from_str(r#"{"event":"chatCleared","chat":"1@s.whatsapp.net"}"#).unwrap(), 0).unwrap();
        assert!(s.messages("1@s.whatsapp.net", 10).unwrap().is_empty());
        assert_eq!(only(&s).name, "Asha", "the chat itself stays");
    }

    #[test]
    fn mentions_resolve_names_and_follow_contacts_edits_and_merges() {
        let (_d, mut s) = store();
        let lid = "123456789012345@lid";
        s.apply(1, &event(&format!(
            r#"{{"event":"contacts","contacts":[{{"id":"{A}","name":"Asha"}},{{"id":"{lid}","notify":"M"}}]}}"#
        )), 0).unwrap();
        s.apply(2, &event(&format!(
            r#"{{"event":"messages","origin":"live","messages":[{{"id":"m1","chat":"{G}","sender":"{A}","fromMe":false,"ts":10,"kind":"text","text":"@123456789012345 @919876543210 hi","status":3,"mentions":[{{"id":"{lid}","user":"123456789012345"}},{{"id":"{A}","user":"919876543210"}}]}}]}}"#
        )), 0).unwrap();
        let m = &s.messages(G, 10).unwrap()[0];
        assert_eq!(
            m.mentions.iter().map(|m| (m.user.as_str(), m.name.as_str())).collect::<Vec<_>>(),
            [("123456789012345", "~M"), ("919876543210", "Asha")]
        );

        // Contact name changes are reflected without touching the message.
        s.apply(3, &event(&format!(r#"{{"event":"contacts","contacts":[{{"id":"{A}","name":"Asha Rao"}}]}}"#)), 0).unwrap();
        assert_eq!(s.messages(G, 10).unwrap()[0].mentions[1].name, "Asha Rao");

        // A learned alias rekeys the mention's person id.
        s.apply(4, &event(&format!(r#"{{"event":"merge","from":"{lid}","to":"{A}"}}"#)), 0).unwrap();
        let m = &s.messages(G, 10).unwrap()[0];
        assert_eq!((m.mentions[0].id.as_str(), m.mentions[0].name.as_str()), (A, "Asha Rao"));

        // Editing replaces the mentions (including clearing them).
        s.apply(5, &event(&format!(
            r#"{{"event":"edit","chat":"{G}","id":"m1","text":"@333 renamed","mentions":[{{"id":"{A}","user":"333"}}]}}"#
        )), 0).unwrap();
        let m = &s.messages(G, 10).unwrap()[0];
        assert_eq!((m.text.as_str(), m.mentions.len(), m.mentions[0].user.as_str()), ("@333 renamed", 1, "333"));
        s.apply(6, &event(&format!(r#"{{"event":"edit","chat":"{G}","id":"m1","text":"plain","mentions":[]}}"#)), 0).unwrap();
        assert!(s.messages(G, 10).unwrap()[0].mentions.is_empty());

        // Older messages get mentions through the forwarded backfill event.
        s.apply(7, &event(&format!(
            r#"{{"event":"messages","origin":"history","messages":[{{"id":"old","chat":"{G}","sender":"{A}","fromMe":false,"ts":9,"kind":"text","text":"@444 old","status":3}}]}}"#
        )), 0).unwrap();
        s.apply(8, &event(&format!(
            r#"{{"event":"forwarded","messages":[],"mentions":[{{"chat":"{G}","id":"old","mentions":[{{"id":"{A}","user":"444"}}]}}]}}"#
        )), 0).unwrap();
        let old = s.messages(G, 10).unwrap().into_iter().find(|m| m.id == "old").unwrap();
        assert_eq!((old.mentions[0].user.as_str(), old.mentions[0].name.as_str()), ("444", "Asha Rao"));
    }

    #[test]
    fn pinned_messages_are_listed_in_order_and_system_notices_do_not_count_as_unread() {
        let (_d, mut s) = store();
        s.apply(1, &event(&format!(r#"{{"event":"contacts","contacts":[{{"id":"{A}","name":"Asha"}}]}}"#)), 0).unwrap();
        s.apply(2, &msg("1", 10, "live", ""), 0).unwrap();
        s.apply(3, &msg("2", 11, "live", ""), 0).unwrap();
        s.apply(4, &event(&format!(r#"{{"event":"mark","chat":"{A}","id":"2","pinned":true}}"#)), 0).unwrap();
        s.apply(5, &event(&format!(r#"{{"event":"mark","chat":"{A}","id":"1","pinned":true}}"#)), 0).unwrap();
        let pins = s.pinned(A).unwrap();
        assert_eq!(pins.iter().map(|p| (p.id.as_str(), p.sender.as_str())).collect::<Vec<_>>(), [("1", "Asha"), ("2", "Asha")]);

        // A live pin notice is shown in the thread but never adds unread or notifies.
        let changes = s.apply(6, &event(&format!(
            r#"{{"event":"messages","origin":"live","messages":[{{"id":"p1","chat":"{A}","sender":"{A}","senderName":"Asha","fromMe":false,"ts":12,"kind":"system","text":"pinned a message.","status":3}}]}}"#
        )), 0).unwrap();
        assert!(changes.notify.is_empty());
        assert_eq!(only(&s).unread, 2);
        assert_eq!(s.messages(A, 10).unwrap().last().unwrap().kind, "system");
        assert_eq!(s.find(A, "pinned", 10).unwrap().len(), 0, "notices are not search hits");

        s.apply(7, &event(&format!(r#"{{"event":"mark","chat":"{A}","id":"2","pinned":false}}"#)), 0).unwrap();
        assert_eq!(s.pinned(A).unwrap().iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["1"]);
    }

    #[test]
    fn albums_link_new_and_stored_photos_and_count_once() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::open(&d.path().join("t.db")).unwrap();
        let mut seq = 0;
        let mut ev = |s: &mut Store, j: &str| { seq += 1; s.apply(seq, &serde_json::from_str(j).unwrap(), 0).unwrap() };
        let new = ev(&mut s, r#"{"event":"messages","origin":"live","messages":[
            {"id":"A","chat":"1@s.whatsapp.net","fromMe":false,"ts":1,"text":"","status":3,"kind":"album"},
            {"id":"B","chat":"1@s.whatsapp.net","fromMe":false,"ts":2,"text":"","status":3,"kind":"image","album":"A"},
            {"id":"C","chat":"1@s.whatsapp.net","fromMe":false,"ts":3,"text":"","status":3,"kind":"image"},
            {"id":"D","chat":"1@s.whatsapp.net","fromMe":false,"ts":4,"text":"Media album","status":3,"kind":"text"}]}"#);
        assert_eq!(new.notify.len(), 3, "the album itself is not news");
        ev(&mut s, r#"{"event":"forwarded","messages":[],"viewOnce":[],"albums":[{"chat":"1@s.whatsapp.net","id":"C","album":"D"},{"chat":"1@s.whatsapp.net","id":"D"}]}"#);
        let m = s.messages("1@s.whatsapp.net", 9).unwrap();
        assert_eq!(m.iter().map(|m| m.album.as_deref()).collect::<Vec<_>>(), [None, Some("A"), Some("D"), None]);
        assert_eq!((m[3].kind.as_str(), m[3].text.as_str()), ("album", ""));
    }
}
