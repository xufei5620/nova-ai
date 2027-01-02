use std::{path::Path, sync::mpsc, thread};

use futures_channel::oneshot;
use nova_core::{
    Attachment, AttachmentContent, Document, ImageKind, Message, MessageStatus, Note, Role,
};
use rusqlite::{Connection, OptionalExtension as _, Row, params};

pub type Error = rusqlite::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// 数据库句柄。所有读写按调用顺序在一个后台线程上执行，不阻塞界面。
#[derive(Clone)]
pub struct Store {
    jobs: mpsc::Sender<Job>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        Self::with_connection(connection)
    }

    pub fn in_memory() -> Result<Self, Error> {
        Self::with_connection(Connection::open_in_memory()?)
    }

    fn with_connection(mut connection: Connection) -> Result<Self, Error> {
        migrate(&mut connection)?;
        let (jobs, queue) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("nova-store".into())
            .spawn(move || {
                for job in queue {
                    job(&mut connection);
                }
            })
            .expect("无法启动存储线程");
        Ok(Self { jobs })
    }

    /// 结果从返回的通道取。不关心结果时可以直接丢弃，写入仍会执行。
    pub(crate) fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Connection) -> Result<T, Error> + Send + 'static,
    ) -> oneshot::Receiver<Result<T, Error>> {
        let (tx, rx) = oneshot::channel();
        let _ = self.jobs.send(Box::new(move |connection| {
            let _ = tx.send(job(connection));
        }));
        rx
    }

    pub fn sessions(&self) -> oneshot::Receiver<Result<Vec<SessionSummary>, Error>> {
        self.run(|db| {
            db.prepare("SELECT id, title FROM sessions WHERE parent IS NULL ORDER BY updated DESC")?
                .query_map([], |row| {
                    Ok(SessionSummary {
                        id: row.get(0)?,
                        title: row.get(1)?,
                    })
                })?
                .collect()
        })
    }

    /// 新建一个属于 `parent` 的会话。它不单独列出来，和 `parent` 一起删除。
    pub fn create_member(
        &self,
        parent: &str,
        session: SessionSummary,
    ) -> oneshot::Receiver<Result<(), Error>> {
        let parent = parent.to_string();
        self.run(move |db| {
            db.execute(
                "INSERT OR IGNORE INTO sessions (id, title, updated, parent) VALUES (?1, ?2, 0, ?3)",
                params![session.id, session.title, parent],
            )?;
            Ok(())
        })
    }

    pub fn create_session(&self, session: SessionSummary) -> oneshot::Receiver<Result<(), Error>> {
        self.run(move |db| {
            db.execute(
                "INSERT OR IGNORE INTO sessions (id, title, updated, used)
                 VALUES (?1, ?2, (SELECT COALESCE(MAX(updated), 0) + 1 FROM sessions),
                         unixepoch())",
                params![session.id, session.title],
            )?;
            Ok(())
        })
    }

    /// 写入会话中的第 `index` 条消息，已存在则覆盖。
    pub fn save_message(
        &self,
        session: &str,
        index: usize,
        message: &Message,
    ) -> oneshot::Receiver<Result<(), Error>> {
        let (session, message) = (session.to_string(), message.clone());
        self.run(move |db| {
            let tx = db.transaction()?;
            let (status, error) = encode_status(&message.status);
            tx.execute(
                "INSERT OR REPLACE INTO messages
                 (session, idx, role, text, reasoning, status, error, model, notes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    session,
                    index as i64,
                    encode_role(message.role),
                    message.text,
                    message.reasoning,
                    status,
                    error,
                    message.model,
                    encode_notes(&message.notes)
                ],
            )?;
            tx.execute(
                "DELETE FROM attachments WHERE session = ?1 AND idx = ?2",
                params![session, index as i64],
            )?;
            for (pos, attachment) in message.attachments.iter().enumerate() {
                let encoded;
                let (kind, data): (_, &[u8]) = match &attachment.content {
                    AttachmentContent::Text(text) => (TEXT, text.as_bytes()),
                    AttachmentContent::Figure(svg) => (FIGURE, svg.as_bytes()),
                    AttachmentContent::Image(kind, data) => (kind.mime(), data),
                    AttachmentContent::Document(document) => {
                        encoded = document.encode();
                        (DOCUMENT, &encoded)
                    }
                };
                tx.execute(
                    "INSERT INTO attachments (session, idx, pos, name, kind, data)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        session,
                        index as i64,
                        pos as i64,
                        attachment.name,
                        kind,
                        data
                    ],
                )?;
            }
            tx.execute(
                "UPDATE sessions SET updated = (SELECT MAX(updated) + 1 FROM sessions),
                     used = unixepoch() WHERE id = ?1",
                params![session],
            )?;
            tx.commit()
        })
    }

    /// 删除第 `from` 条及之后的消息。
    pub fn truncate_messages(
        &self,
        session: &str,
        from: usize,
    ) -> oneshot::Receiver<Result<(), Error>> {
        let session = session.to_string();
        self.run(move |db| {
            let tx = db.transaction()?;
            for table in ["messages", "attachments"] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE session = ?1 AND idx >= ?2"),
                    params![session, from as i64],
                )?;
            }
            tx.commit()
        })
    }

    pub fn rename_session(
        &self,
        session: &str,
        title: String,
    ) -> oneshot::Receiver<Result<(), Error>> {
        let session = session.to_string();
        self.run(move |db| {
            db.execute(
                "UPDATE sessions SET title = ?2 WHERE id = ?1",
                params![session, title],
            )?;
            Ok(())
        })
    }

    pub fn delete_session(&self, session: &str) -> oneshot::Receiver<Result<(), Error>> {
        let session = session.to_string();
        self.run(move |db| {
            let tx = db.transaction()?;
            for table in ["messages", "attachments", "agent_entries", "agent_sessions"] {
                tx.execute(
                    &format!(
                        "DELETE FROM {table} WHERE session = ?1
                         OR session IN (SELECT id FROM sessions WHERE parent = ?1)"
                    ),
                    params![session],
                )?;
            }
            // 右侧栏的样子和没发出去的文字存在设置里。
            tx.execute(
                "DELETE FROM settings WHERE key IN ('panel-' || ?1, 'draft-' || ?1)
                 OR key IN (SELECT 'panel-' || id FROM sessions WHERE parent = ?1)",
                params![session],
            )?;
            tx.execute(
                "DELETE FROM sessions WHERE id = ?1 OR parent = ?1",
                params![session],
            )?;
            tx.commit()
        })
    }

    /// 在标题和消息正文里查找，不区分英文大小写。
    pub fn search(&self, query: &str) -> oneshot::Receiver<Result<Vec<SessionSummary>, Error>> {
        let escaped = query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        self.run(move |db| {
            db.prepare(
                "SELECT id, title FROM sessions
                 WHERE parent IS NULL AND (title LIKE ?1 ESCAPE '\\' OR id IN
                     (SELECT COALESCE(s.parent, s.id) FROM sessions s WHERE s.id IN
                         (SELECT session FROM messages WHERE text LIKE ?1 ESCAPE '\\'
                          UNION SELECT session FROM agent_entries
                          WHERE text LIKE ?1 ESCAPE '\\')))
                 ORDER BY updated DESC",
            )?
            .query_map(params![pattern], |row| {
                Ok(SessionSummary {
                    id: row.get(0)?,
                    title: row.get(1)?,
                })
            })?
            .collect()
        })
    }

    /// 上次退出时还在生成的回复，读出来是“已停止”。
    pub fn messages(&self, session: &str) -> oneshot::Receiver<Result<Vec<Message>, Error>> {
        let session = session.to_string();
        self.run(move |db| {
            let mut attachments = db.prepare(
                "SELECT name, kind, data FROM attachments
                 WHERE session = ?1 AND idx = ?2 ORDER BY pos",
            )?;
            db.prepare(
                "SELECT role, text, reasoning, status, error, idx, model, notes FROM messages
                 WHERE session = ?1 ORDER BY idx",
            )?
            .query_map(params![session], |row| {
                Ok(Message {
                    role: decode_role(&row.get::<_, String>(0)?),
                    text: row.get(1)?,
                    reasoning: row.get(2)?,
                    status: decode_status(&row.get::<_, String>(3)?, row.get(4)?),
                    model: row.get(6)?,
                    notes: decode_notes(row.get(7)?),
                    attachments: attachments
                        .query_map(params![session, row.get::<_, i64>(5)?], decode_attachment)?
                        .collect::<Result<_, _>>()?,
                })
            })?
            .collect()
        })
    }

    pub fn setting(&self, key: &str) -> oneshot::Receiver<Result<Option<String>, Error>> {
        let key = key.to_string();
        self.run(move |db| {
            db.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
        })
    }

    pub fn set_setting(&self, key: &str, value: String) -> oneshot::Receiver<Result<(), Error>> {
        let key = key.to_string();
        self.run(move |db| {
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
            Ok(())
        })
    }

    /// 之前提交的写入全部完成后返回。退出前调用。
    pub fn flush(&self) -> oneshot::Receiver<Result<(), Error>> {
        self.run(|_| Ok(()))
    }
}

fn migrate(db: &mut Connection) -> Result<(), Error> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 1 {
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE sessions (
                 id TEXT PRIMARY KEY, title TEXT NOT NULL, updated INTEGER NOT NULL);
             CREATE TABLE messages (
                 session TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
                 idx INTEGER NOT NULL, role TEXT NOT NULL, text TEXT NOT NULL,
                 reasoning TEXT NOT NULL, status TEXT NOT NULL, error TEXT,
                 PRIMARY KEY (session, idx)) WITHOUT ROWID;
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             PRAGMA user_version = 1;",
        )?;
        tx.commit()?;
    }
    if version < 2 {
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE attachments (
                 session TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
                 idx INTEGER NOT NULL, pos INTEGER NOT NULL,
                 name TEXT NOT NULL, kind TEXT NOT NULL, data BLOB NOT NULL,
                 PRIMARY KEY (session, idx, pos));
             PRAGMA user_version = 2;",
        )?;
        tx.commit()?;
    }
    if version < 3 {
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE agent_sessions (
                 session TEXT PRIMARY KEY REFERENCES sessions (id) ON DELETE CASCADE,
                 agent TEXT NOT NULL, cwd TEXT NOT NULL, remote TEXT, baseline TEXT);
             CREATE TABLE agent_entries (
                 session TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
                 idx INTEGER NOT NULL, text TEXT NOT NULL, data TEXT NOT NULL,
                 PRIMARY KEY (session, idx)) WITHOUT ROWID;
             PRAGMA user_version = 3;",
        )?;
        tx.commit()?;
    }
    if version < 4 {
        let tx = db.transaction()?;
        tx.execute_batch("ALTER TABLE messages ADD COLUMN model TEXT; PRAGMA user_version = 4;")?;
        tx.commit()?;
    }
    if version < 5 {
        let tx = db.transaction()?;
        tx.execute_batch(
            "ALTER TABLE sessions ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE sessions ADD COLUMN project TEXT;
             CREATE TABLE projects (key TEXT PRIMARY KEY, name TEXT NOT NULL);
             PRAGMA user_version = 5;",
        )?;
        tx.commit()?;
    }
    if version < 6 {
        let tx = db.transaction()?;
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN used INTEGER; PRAGMA user_version = 6;")?;
        tx.commit()?;
    }
    if version < 7 {
        let tx = db.transaction()?;
        tx.execute_batch("ALTER TABLE sessions ADD COLUMN parent TEXT; PRAGMA user_version = 7;")?;
        tx.commit()?;
    }
    if version < 8 {
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE works (
                 id TEXT PRIMARY KEY, kind TEXT NOT NULL, title TEXT NOT NULL,
                 prompt TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL,
                 detail TEXT NOT NULL, root TEXT NOT NULL, task TEXT, file TEXT,
                 state TEXT NOT NULL, error TEXT, created INTEGER NOT NULL);
             PRAGMA user_version = 8;",
        )?;
        tx.commit()?;
    }
    if version < 9 {
        let tx = db.transaction()?;
        tx.execute_batch(
            "ALTER TABLE messages ADD COLUMN notes TEXT;
             ALTER TABLE sessions ADD COLUMN bot TEXT;
             CREATE TABLE bots (
                 id TEXT PRIMARY KEY, data TEXT NOT NULL, position INTEGER NOT NULL);
             PRAGMA user_version = 9;",
        )?;
        tx.commit()?;
    }
    Ok(())
}

fn encode_notes(notes: &[Note]) -> Option<String> {
    (!notes.is_empty())
        .then(|| serde_json::to_string(notes).ok())
        .flatten()
}

/// 读不懂的（例如更新的版本写的）当作没有，不影响看正文。
fn decode_notes(notes: Option<String>) -> Vec<Note> {
    let notes = notes.and_then(|notes| serde_json::from_str(&notes).ok());
    notes.unwrap_or_default()
}

/// 文本附件的 `kind`；图片存 MIME 类型。
const TEXT: &str = "text";
const DOCUMENT: &str = "document";
const FIGURE: &str = "image/svg+xml";

fn decode_attachment(row: &Row) -> Result<Attachment, Error> {
    let (kind, data): (String, Vec<u8>) = (row.get(1)?, row.get(2)?);
    let document = (kind == DOCUMENT).then(|| Document::decode(&data));
    Ok(Attachment {
        name: row.get(0)?,
        content: match (ImageKind::from_mime(&kind), document.flatten()) {
            (Some(kind), _) => AttachmentContent::Image(kind, data.into()),
            (_, Some(document)) => AttachmentContent::Document(document.into()),
            _ if kind == FIGURE => AttachmentContent::Figure(String::from_utf8_lossy(&data).into()),
            _ => AttachmentContent::Text(String::from_utf8_lossy(&data).into()),
        },
    })
}

fn encode_role(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

fn decode_role(role: &str) -> Role {
    if role == "user" {
        Role::User
    } else {
        Role::Assistant
    }
}

fn encode_status(status: &MessageStatus) -> (&'static str, Option<&str>) {
    match status {
        MessageStatus::Streaming => ("streaming", None),
        MessageStatus::Done => ("done", None),
        MessageStatus::Stopped => ("stopped", None),
        MessageStatus::Failed(reason) => ("failed", Some(reason)),
    }
}

fn decode_status(status: &str, error: Option<String>) -> MessageStatus {
    match status {
        "done" => MessageStatus::Done,
        "failed" => MessageStatus::Failed(error.unwrap_or_default()),
        _ => MessageStatus::Stopped,
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use super::*;
    use crate::Place;

    fn summary(id: &str) -> SessionSummary {
        SessionSummary {
            id: id.into(),
            title: format!("标题 {id}"),
        }
    }

    #[test]
    fn survives_reopening() {
        let path = std::env::temp_dir().join(format!("nova-store-{}.db", std::process::id()));
        let mut reply = Message::assistant("部分");
        reply.reasoning = "想".into();
        reply.status = MessageStatus::Streaming;
        {
            let store = Store::open(&path).unwrap();
            drop(store.create_session(summary("a")));
            drop(store.save_message("a", 0, &Message::user("你好")));
            drop(store.save_message("a", 1, &reply));
            drop(store.set_setting("model", "m".into()));
            block_on(store.flush()).unwrap().unwrap();
        }
        let store = Store::open(&path).unwrap();
        reply.status = MessageStatus::Stopped;
        assert_eq!(block_on(store.sessions()).unwrap().unwrap(), [summary("a")]);
        assert_eq!(
            block_on(store.messages("a")).unwrap().unwrap(),
            [Message::user("你好"), reply]
        );
        assert_eq!(
            block_on(store.setting("model")).unwrap().unwrap(),
            Some("m".into())
        );
        assert_eq!(block_on(store.setting("none")).unwrap().unwrap(), None);
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn attachments_follow_their_message() {
        let store = Store::in_memory().unwrap();
        drop(store.create_session(summary("a")));
        let png = b"\x89PNG\r\n\x1a\n".to_vec();
        let message = Message {
            attachments: vec![
                Attachment::from_bytes("图.png", png).unwrap(),
                Attachment::from_bytes("b.txt", "内容".into()).unwrap(),
            ],
            model: Some("m".into()),
            ..Message::user("看图")
        };
        for index in [0, 1, 1] {
            drop(store.save_message("a", index, &message));
        }
        drop(store.truncate_messages("a", 1));
        drop(store.save_message("a", 1, &Message::user("无附件")));
        assert_eq!(
            block_on(store.messages("a")).unwrap().unwrap(),
            [message, Message::user("无附件")]
        );
    }

    #[test]
    fn upgrades_the_first_version() {
        let mut db = Connection::open_in_memory().unwrap();
        migrate(&mut db).unwrap();
        db.execute_batch(
            "DROP TABLE attachments; DROP TABLE agent_entries; DROP TABLE agent_sessions;
             DROP TABLE works; DROP TABLE bots;
             ALTER TABLE messages DROP COLUMN notes; ALTER TABLE sessions DROP COLUMN bot;
             ALTER TABLE messages DROP COLUMN model; DROP TABLE projects;
             ALTER TABLE sessions DROP COLUMN pinned;
             ALTER TABLE sessions DROP COLUMN archived;
             ALTER TABLE sessions DROP COLUMN project;
             ALTER TABLE sessions DROP COLUMN used;
             ALTER TABLE sessions DROP COLUMN parent;
             PRAGMA user_version = 1;
             INSERT INTO sessions VALUES ('a', '旧', 1);
             INSERT INTO messages VALUES ('a', 0, 'user', '你好', '', 'done', NULL);",
        )
        .unwrap();
        let store = Store::with_connection(db).unwrap();
        assert_eq!(
            block_on(store.messages("a")).unwrap().unwrap(),
            [Message::user("你好")]
        );
        assert_eq!(
            block_on(store.places()).unwrap().unwrap(),
            [("a".to_string(), Place::default())]
        );
    }

    #[test]
    fn searches_renames_truncates_and_deletes() {
        let store = Store::in_memory().unwrap();
        for id in ["a", "b"] {
            drop(store.create_session(summary(id)));
        }
        drop(store.save_message("a", 0, &Message::user("进度 100% Done")));
        drop(store.save_message("a", 1, &Message::assistant("好的")));
        drop(store.save_message("b", 0, &Message::user("进度 1000")));
        let search = |query: &str| {
            let found = block_on(store.search(query)).unwrap().unwrap();
            found.into_iter().map(|s| s.id).collect::<Vec<_>>()
        };
        assert_eq!(search("进度"), ["b", "a"]);
        assert_eq!(search("100%"), ["a"]);
        assert_eq!(search("done"), ["a"]);
        assert_eq!(search("标题 b"), ["b"]);

        drop(store.rename_session("b", "新名字".into()));
        assert_eq!(search("新名字"), ["b"]);
        drop(store.truncate_messages("a", 1));
        assert_eq!(block_on(store.messages("a")).unwrap().unwrap().len(), 1);
        drop(store.delete_session("a"));
        assert!(block_on(store.messages("a")).unwrap().unwrap().is_empty());
        assert_eq!(block_on(store.sessions()).unwrap().unwrap().len(), 1);
    }

    #[test]
    fn members_follow_their_parent() {
        let store = Store::in_memory().unwrap();
        drop(store.create_session(summary("team")));
        drop(store.create_member("team", summary("one")));
        // 开始时界面还会再建一次，不能因此变成单独的会话。
        drop(store.create_session(summary("one")));
        drop(store.save_agent_entry("one", 0, "写页面".into(), "{}".into()));
        assert_eq!(
            block_on(store.sessions()).unwrap().unwrap(),
            [summary("team")]
        );
        for query in ["写页面", "标题"] {
            let found = block_on(store.search(query)).unwrap().unwrap();
            assert_eq!(found, [summary("team")]);
        }
        drop(store.delete_session("team"));
        assert!(
            block_on(store.agent_entries("one"))
                .unwrap()
                .unwrap()
                .is_empty()
        );
        let members = store.create_session(summary("one"));
        block_on(members).unwrap().unwrap();
        assert_eq!(
            block_on(store.sessions()).unwrap().unwrap(),
            [summary("one")]
        );
    }

    #[test]
    fn recently_used_sessions_come_first() {
        let store = Store::in_memory().unwrap();
        for id in ["a", "b"] {
            drop(store.create_session(summary(id)));
        }
        drop(store.save_message("a", 0, &Message::user("一")));
        drop(store.save_message("a", 0, &Message::user("改")));
        assert_eq!(
            block_on(store.sessions()).unwrap().unwrap(),
            [summary("a"), summary("b")]
        );
        assert_eq!(
            block_on(store.messages("a")).unwrap().unwrap(),
            [Message::user("改")]
        );
    }
}
