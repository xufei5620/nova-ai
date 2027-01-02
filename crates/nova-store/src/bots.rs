use futures_channel::oneshot;
use rusqlite::params;

use crate::{Error, Store};

impl Store {
    /// 保存过的 bot，先建的在前。第一项是编号，第二项是内容，格式由 nova-bots 决定。
    pub fn bots(&self) -> oneshot::Receiver<Result<Vec<(String, String)>, Error>> {
        self.run(|db| {
            db.prepare("SELECT id, data FROM bots ORDER BY position")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
    }

    /// 已存在则覆盖，位置不变。
    pub fn save_bot(&self, id: &str, data: String) -> oneshot::Receiver<Result<(), Error>> {
        let id = id.to_string();
        self.run(move |db| {
            db.execute(
                "INSERT INTO bots (id, data, position)
                 VALUES (?1, ?2, (SELECT COALESCE(MAX(position), 0) + 1 FROM bots))
                 ON CONFLICT (id) DO UPDATE SET data = excluded.data",
                params![id, data],
            )?;
            Ok(())
        })
    }

    /// 只删除 bot 本身，和它聊过的对话留着。
    pub fn delete_bot(&self, id: &str) -> oneshot::Receiver<Result<(), Error>> {
        let id = id.to_string();
        self.run(move |db| {
            db.execute("DELETE FROM bots WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    /// 和 bot 聊的会话：会话编号和 bot 编号。
    pub fn bot_sessions(&self) -> oneshot::Receiver<Result<Vec<(String, String)>, Error>> {
        self.run(|db| {
            db.prepare("SELECT id, bot FROM sessions WHERE bot IS NOT NULL")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
    }

    pub fn set_session_bot(
        &self,
        session: &str,
        bot: &str,
    ) -> oneshot::Receiver<Result<(), Error>> {
        let (session, bot) = (session.to_string(), bot.to_string());
        self.run(move |db| {
            db.execute(
                "UPDATE sessions SET bot = ?2 WHERE id = ?1",
                params![session, bot],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;
    use nova_core::{Message, Note, NoteKind};

    use crate::{SessionSummary, Store};

    #[test]
    fn keeps_bots_and_what_they_said() {
        let store = Store::in_memory().unwrap();
        let pair = |id: &str, data: &str| (id.to_string(), data.to_string());
        for (id, data) in [("a", "1"), ("b", "2"), ("a", "3")] {
            drop(store.save_bot(id, data.into()));
        }
        let bots = || block_on(store.bots()).unwrap().unwrap();
        assert_eq!(bots(), [pair("a", "3"), pair("b", "2")]);
        drop(store.create_session(SessionSummary {
            id: "s".into(),
            title: "聊".into(),
        }));
        drop(store.set_session_bot("s", "a"));
        let mut reply = Message::assistant("好");
        reply.notes = vec![Note {
            id: "1".into(),
            kind: NoteKind::Relay {
                from: "甲".into(),
                to: "乙".into(),
                text: "帮个忙".into(),
                answer: Some(Err("没空".into())),
            },
        }];
        drop(store.save_message("s", 0, &reply));
        assert_eq!(block_on(store.messages("s")).unwrap().unwrap(), [reply]);
        drop(store.delete_bot("a"));
        assert_eq!(bots(), [pair("b", "2")]);
        // 删了 bot，对话还在，也还记得是和谁聊的。
        let sessions = block_on(store.bot_sessions()).unwrap().unwrap();
        assert_eq!(sessions, [pair("s", "a")]);
    }
}
