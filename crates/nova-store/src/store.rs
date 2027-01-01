use std::{path::Path, sync::mpsc, thread};

use futures_channel::oneshot;
use nova_core::{Message, MessageStatus, Role};
use rusqlite::{Connection, OptionalExtension as _, params};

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
    fn run<T: Send + 'static>(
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
            db.prepare("SELECT id, title FROM sessions ORDER BY updated DESC")?
                .query_map([], |row| {
                    Ok(SessionSummary {
                        id: row.get(0)?,
                        title: row.get(1)?,
                    })
                })?
                .collect()
        })
    }

    pub fn create_session(&self, session: SessionSummary) -> oneshot::Receiver<Result<(), Error>> {
        self.run(move |db| {
            db.execute(
                "INSERT OR IGNORE INTO sessions (id, title, updated)
                 VALUES (?1, ?2, (SELECT COALESCE(MAX(updated), 0) + 1 FROM sessions))",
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
                 (session, idx, role, text, reasoning, status, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    session,
                    index as i64,
                    encode_role(message.role),
                    message.text,
                    message.reasoning,
                    status,
                    error
                ],
            )?;
            tx.execute(
                "UPDATE sessions SET updated = (SELECT MAX(updated) + 1 FROM sessions)
                 WHERE id = ?1",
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
            db.execute(
                "DELETE FROM messages WHERE session = ?1 AND idx >= ?2",
                params![session, from as i64],
            )?;
            Ok(())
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
            tx.execute("DELETE FROM messages WHERE session = ?1", params![session])?;
            tx.execute("DELETE FROM sessions WHERE id = ?1", params![session])?;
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
                 WHERE title LIKE ?1 ESCAPE '\\' OR id IN
                     (SELECT session FROM messages WHERE text LIKE ?1 ESCAPE '\\')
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
            db.prepare(
                "SELECT role, text, reasoning, status, error FROM messages
                 WHERE session = ?1 ORDER BY idx",
            )?
            .query_map(params![session], |row| {
                Ok(Message {
                    role: decode_role(&row.get::<_, String>(0)?),
                    text: row.get(1)?,
                    reasoning: row.get(2)?,
                    status: decode_status(&row.get::<_, String>(3)?, row.get(4)?),
                })
            })?
            .collect()
        })
    }

    pub fn setting(&self, key: &'static str) -> oneshot::Receiver<Result<Option<String>, Error>> {
        self.run(move |db| {
            db.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
        })
    }

    pub fn set_setting(
        &self,
        key: &'static str,
        value: String,
    ) -> oneshot::Receiver<Result<(), Error>> {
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
    Ok(())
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
