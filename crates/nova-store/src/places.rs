use futures_channel::oneshot;
use rusqlite::params;

use crate::{Error, Store};

/// 会话在侧边栏里的位置。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub pinned: bool,
    pub archived: bool,
    /// 用户指定的项目，空字符串表示不放进任何项目。没指定时按工作文件夹归类。
    pub project: Option<String>,
    /// 最近一次使用的时间，从 1970 年起的秒数。旧版本留下的会话没有。
    /// 保存消息时自动更新，[`Store::set_place`] 不改它。
    pub used: Option<i64>,
}

/// 项目。`key` 是工作文件夹的路径，用户自己建的项目则是一个编号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub key: String,
    pub name: String,
}

impl Store {
    /// 全部会话的位置，键是会话编号。
    pub fn places(&self) -> oneshot::Receiver<Result<Vec<(String, Place)>, Error>> {
        self.run(|db| {
            db.prepare("SELECT id, pinned, archived, project, used FROM sessions")?
                .query_map([], |row| {
                    let place = Place {
                        pinned: row.get(1)?,
                        archived: row.get(2)?,
                        project: row.get(3)?,
                        used: row.get(4)?,
                    };
                    Ok((row.get(0)?, place))
                })?
                .collect()
        })
    }

    pub fn set_place(&self, session: &str, place: Place) -> oneshot::Receiver<Result<(), Error>> {
        let session = session.to_string();
        self.run(move |db| {
            db.execute(
                "UPDATE sessions SET pinned = ?2, archived = ?3, project = ?4 WHERE id = ?1",
                params![session, place.pinned, place.archived, place.project],
            )?;
            Ok(())
        })
    }

    /// 用户建的或改过名字的项目。只按文件夹归类的不在里面。
    pub fn projects(&self) -> oneshot::Receiver<Result<Vec<Project>, Error>> {
        self.run(|db| {
            db.prepare("SELECT key, name FROM projects ORDER BY rowid")?
                .query_map([], |row| {
                    Ok(Project {
                        key: row.get(0)?,
                        name: row.get(1)?,
                    })
                })?
                .collect()
        })
    }

    pub fn save_project(&self, project: Project) -> oneshot::Receiver<Result<(), Error>> {
        self.run(move |db| {
            db.execute(
                "INSERT INTO projects (key, name) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET name = excluded.name",
                params![project.key, project.name],
            )?;
            Ok(())
        })
    }

    /// 只删除项目本身，不动里面的会话。
    pub fn delete_project(&self, key: &str) -> oneshot::Receiver<Result<(), Error>> {
        let key = key.to_string();
        self.run(move |db| {
            db.execute("DELETE FROM projects WHERE key = ?1", params![key])?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use crate::{Place, Project, SessionSummary, Store};

    #[test]
    fn remembers_places_and_projects() {
        let store = Store::in_memory().unwrap();
        drop(store.create_session(SessionSummary {
            id: "a".into(),
            title: "一".into(),
        }));
        let place = Place {
            pinned: true,
            archived: true,
            project: Some("p".into()),
            used: None,
        };
        drop(store.set_place("a", place.clone()));
        let (_, mut saved) = block_on(store.places()).unwrap().unwrap().remove(0);
        assert!(saved.used.take().is_some_and(|used| used > 1_700_000_000));
        assert_eq!(saved, place);

        let project = |name: &str| Project {
            key: "p".into(),
            name: name.into(),
        };
        drop(store.save_project(project("旧")));
        drop(store.save_project(project("新")));
        let projects = || block_on(store.projects()).unwrap().unwrap();
        assert_eq!(projects(), [project("新")]);
        drop(store.delete_project("p"));
        assert!(projects().is_empty());
    }
}
