use std::{fs::File, io, path::Path};

/// 判断有没有别的 Nova AI 正在运行。每个实例都对同一个文件持有共享锁，
/// 能拿到独占锁就说明只有自己。进程结束时系统会自动释放。
pub struct Instances {
    file: File,
}

impl Instances {
    pub fn join(path: &Path) -> io::Result<Self> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(path)?;
        let _ = file.try_lock_shared();
        Ok(Self { file })
    }

    pub fn alone(&self) -> bool {
        // 同一个句柄不能直接从共享升级到独占，要先放开。
        let _ = self.file.unlock();
        let alone = self.file.try_lock().is_ok();
        if alone {
            let _ = self.file.unlock();
        }
        let _ = self.file.try_lock_shared();
        alone
    }
}

#[cfg(test)]
mod tests {
    use super::Instances;

    #[test]
    fn notices_other_instances() {
        let path = std::env::temp_dir().join(format!("nova-instances-{}", std::process::id()));
        let first = Instances::join(&path).unwrap();
        assert!(first.alone());
        let second = Instances::join(&path).unwrap();
        assert!(!second.alone());
        assert!(!first.alone());
        drop(second);
        assert!(first.alone());
        drop(first);
        std::fs::remove_file(path).unwrap();
    }
}
