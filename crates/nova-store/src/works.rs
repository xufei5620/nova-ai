use futures_channel::oneshot;
use rusqlite::params;

use crate::{Error, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkKind {
    Image,
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkState {
    /// 还在做。软件关掉过的话，视频可以用 [`Work::task`] 接着取。
    Running,
    Done,
    Failed(String),
}

/// 画的一张图或做的一个视频。文件单独存放，这里只记文件名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    pub id: String,
    pub kind: WorkKind,
    pub title: String,
    pub prompt: String,
    /// 提供商和模型，接着取视频时要用。
    pub provider: String,
    pub model: String,
    /// 做的时候用的设置，给人看的。
    pub detail: String,
    /// 改自哪一个作品。各次修改都记最早的那个，自己就是最早的则是自己的编号。
    pub root: String,
    /// 视频在接口那边的编号。
    pub task: Option<String>,
    /// 做好后的文件名。
    pub file: Option<String>,
    pub state: WorkState,
    /// 从 1970 年起的秒数。
    pub created: i64,
}

impl Store {
    /// 全部作品，新的在前。
    pub fn works(&self) -> oneshot::Receiver<Result<Vec<Work>, Error>> {
        self.run(|db| {
            db.prepare(
                "SELECT id, kind, title, prompt, provider, model, detail, root, task, file,
                     state, error, created
                 FROM works ORDER BY created DESC, rowid DESC",
            )?
            .query_map([], |row| {
                Ok(Work {
                    id: row.get(0)?,
                    kind: match row.get::<_, String>(1)?.as_str() {
                        "video" => WorkKind::Video,
                        _ => WorkKind::Image,
                    },
                    title: row.get(2)?,
                    prompt: row.get(3)?,
                    provider: row.get(4)?,
                    model: row.get(5)?,
                    detail: row.get(6)?,
                    root: row.get(7)?,
                    task: row.get(8)?,
                    file: row.get(9)?,
                    state: match row.get::<_, String>(10)?.as_str() {
                        "done" => WorkState::Done,
                        "running" => WorkState::Running,
                        _ => {
                            WorkState::Failed(row.get::<_, Option<String>>(11)?.unwrap_or_default())
                        }
                    },
                    created: row.get(12)?,
                })
            })?
            .collect()
        })
    }

    /// 保存一个作品，已存在则覆盖。
    pub fn save_work(&self, work: &Work) -> oneshot::Receiver<Result<(), Error>> {
        let work = work.clone();
        self.run(move |db| {
            let kind = match work.kind {
                WorkKind::Image => "image",
                WorkKind::Video => "video",
            };
            let (state, error) = match work.state {
                WorkState::Running => ("running", None),
                WorkState::Done => ("done", None),
                WorkState::Failed(reason) => ("failed", Some(reason)),
            };
            // 更新时保留原来的行，同一秒的作品才不会换顺序。
            db.execute(
                "INSERT INTO works (id, kind, title, prompt, provider, model, detail, root, task,
                     file, state, error, created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT (id) DO UPDATE SET title = ?3, detail = ?7, task = ?9, file = ?10,
                     state = ?11, error = ?12",
                params![
                    work.id,
                    kind,
                    work.title,
                    work.prompt,
                    work.provider,
                    work.model,
                    work.detail,
                    work.root,
                    work.task,
                    work.file,
                    state,
                    error,
                    work.created
                ],
            )?;
            Ok(())
        })
    }

    pub fn delete_work(&self, id: &str) -> oneshot::Receiver<Result<(), Error>> {
        let id = id.to_string();
        self.run(move |db| {
            db.execute("DELETE FROM works WHERE id = ?1", params![id])?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use super::*;

    #[test]
    fn keeps_works_in_order() {
        let store = Store::in_memory().unwrap();
        let work = |id: &str| Work {
            id: id.into(),
            kind: WorkKind::Video,
            title: "猫".into(),
            prompt: "一只猫".into(),
            provider: "custom".into(),
            model: "video".into(),
            detail: "8 秒".into(),
            root: id.into(),
            task: None,
            file: None,
            state: WorkState::Running,
            created: 5,
        };
        let (mut a, mut b) = (work("a"), work("b"));
        drop(store.save_work(&a));
        drop(store.save_work(&b));
        a.task = Some("task_1".into());
        a.state = WorkState::Failed("超时".into());
        drop(store.save_work(&a));
        (b.file, b.state) = (Some("b.mp4".into()), WorkState::Done);
        drop(store.save_work(&b));
        assert_eq!(
            block_on(store.works()).unwrap().unwrap(),
            [b.clone(), a.clone()]
        );
        drop(store.delete_work("b"));
        assert_eq!(block_on(store.works()).unwrap().unwrap(), [a]);
    }
}
