use futures_channel::oneshot;
use rusqlite::params;

use crate::{Error, Store};

/// 智能体会话的设置。标题和排序与普通会话共用 `sessions` 表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRecord {
    pub agent: String,
    /// 工作文件夹。
    pub cwd: String,
    /// 智能体自己的会话编号，用于恢复。
    pub remote: Option<String>,
    /// 审阅改动时用来对比的起点。
    pub baseline: Option<String>,
}

impl Store {
    /// 全部智能体会话，键是会话编号。
    pub fn agent_records(&self) -> oneshot::Receiver<Result<Vec<(String, AgentRecord)>, Error>> {
        self.run(|db| {
            db.prepare("SELECT session, agent, cwd, remote, baseline FROM agent_sessions")?
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        AgentRecord {
                            agent: row.get(1)?,
                            cwd: row.get(2)?,
                            remote: row.get(3)?,
                            baseline: row.get(4)?,
                        },
                    ))
                })?
                .collect()
        })
    }

    pub fn save_agent_record(
        &self,
        session: &str,
        record: AgentRecord,
    ) -> oneshot::Receiver<Result<(), Error>> {
        let session = session.to_string();
        self.run(move |db| {
            db.execute(
                "INSERT OR REPLACE INTO agent_sessions (session, agent, cwd, remote, baseline)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    session,
                    record.agent,
                    record.cwd,
                    record.remote,
                    record.baseline
                ],
            )?;
            Ok(())
        })
    }

    /// 会话里的各项内容，按顺序排列。
    pub fn agent_entries(&self, session: &str) -> oneshot::Receiver<Result<Vec<String>, Error>> {
        let session = session.to_string();
        self.run(move |db| {
            db.prepare("SELECT data FROM agent_entries WHERE session = ?1 ORDER BY idx")?
                .query_map(params![session], |row| row.get(0))?
                .collect()
        })
    }

    /// 写入第 `index` 项，已存在则覆盖。`text` 供搜索，`data` 是完整内容。
    pub fn save_agent_entry(
        &self,
        session: &str,
        index: usize,
        text: String,
        data: String,
    ) -> oneshot::Receiver<Result<(), Error>> {
        let session = session.to_string();
        self.run(move |db| {
            let tx = db.transaction()?;
            tx.execute(
                "INSERT OR REPLACE INTO agent_entries (session, idx, text, data)
                 VALUES (?1, ?2, ?3, ?4)",
                params![session, index as i64, text, data],
            )?;
            tx.execute(
                "UPDATE sessions SET updated = (SELECT MAX(updated) + 1 FROM sessions),
                     used = unixepoch() WHERE id = ?1",
                params![session],
            )?;
            tx.commit()
        })
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use crate::{AgentRecord, SessionSummary, Store};

    #[test]
    fn saves_searches_and_deletes_agent_sessions() {
        let store = Store::in_memory().unwrap();
        drop(store.create_session(SessionSummary {
            id: "a".into(),
            title: "任务".into(),
        }));
        let mut record = AgentRecord {
            agent: "claude".into(),
            cwd: "C:\\项目".into(),
            remote: None,
            baseline: None,
        };
        drop(store.save_agent_record("a", record.clone()));
        record.remote = Some("r".into());
        drop(store.save_agent_record("a", record.clone()));
        let records = block_on(store.agent_records()).unwrap().unwrap();
        assert_eq!(records, [("a".to_string(), record)]);

        drop(store.save_agent_entry("a", 0, "旧".into(), "{0}".into()));
        drop(store.save_agent_entry("a", 0, "修复登录".into(), "{1}".into()));
        drop(store.save_agent_entry("a", 1, String::new(), "{2}".into()));
        let entries = || block_on(store.agent_entries("a")).unwrap().unwrap();
        assert_eq!(entries(), ["{1}", "{2}"]);
        let found = block_on(store.search("登录")).unwrap().unwrap();
        assert_eq!(found.len(), 1);

        drop(store.delete_session("a"));
        assert!(entries().is_empty());
        assert!(block_on(store.agent_records()).unwrap().unwrap().is_empty());
    }
}
