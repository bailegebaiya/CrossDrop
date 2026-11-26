use crate::model::*;
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub struct Store {
    pub root: PathBuf,
}
impl Store {
    pub fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        }
        let s = Self { root };
        s.db()?.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS peers (id TEXT PRIMARY KEY, body TEXT NOT NULL); CREATE TABLE IF NOT EXISTS jobs (id TEXT PRIMARY KEY, body TEXT NOT NULL); UPDATE jobs SET body=json_set(body,'$.status','interrupted') WHERE json_extract(body,'$.status') IN ('sending','receiving','hashing','verifying');")
            .context("无法初始化本地记录")?;
        Ok(s)
    }
    fn db(&self) -> Result<Connection> {
        let c =
            Connection::open(self.root.join("crossdrop.sqlite3")).context("无法打开本地记录")?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(c)
    }
    pub fn trust(&self, peer: &Peer) -> Result<()> {
        self.db()?
            .execute(
                "INSERT OR REPLACE INTO peers VALUES (?1,?2)",
                params![peer.id, serde_json::to_string(peer)?],
            )
            .context("无法保存设备信任记录")?;
        Ok(())
    }
    pub fn forget(&self, id: &str) -> Result<()> {
        self.db()?
            .execute("DELETE FROM peers WHERE id=?1", [id])
            .context("无法移除设备的信任记录")?;
        Ok(())
    }
    pub fn peer(&self, id: &str) -> Result<Option<Peer>> {
        let body = self
            .db()?
            .query_row("SELECT body FROM peers WHERE id=?1", [id], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .context("无法读取设备信任记录")?;
        body.map(|body| serde_json::from_str(&body))
            .transpose()
            .context("设备信任记录格式无效")
    }
    pub fn peers(&self) -> Result<Vec<Peer>> {
        let c = self.db()?;
        let mut s = c.prepare("SELECT body FROM peers")?;
        let rows = s.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|r| serde_json::from_str(&r?).context("设备信任记录格式无效"))
            .collect()
    }
    pub fn job(&self, j: &Job) -> Result<()> {
        self.db()?
            .execute(
                "INSERT OR REPLACE INTO jobs VALUES (?1,?2)",
                params![j.id, serde_json::to_string(j)?],
            )
            .context("无法保存传输记录")?;
        Ok(())
    }
    pub fn job_by_id(&self, id: &str) -> Result<Option<Job>> {
        let body = self
            .db()?
            .query_row("SELECT body FROM jobs WHERE id=?1", [id], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .context("无法读取本地传输记录")?;
        body.map(|body| serde_json::from_str(&body))
            .transpose()
            .context("传输记录格式无效")
    }
    pub fn jobs(&self) -> Result<Vec<Job>> {
        let c = self.db()?;
        let mut s = c.prepare("SELECT body FROM jobs ORDER BY rowid DESC LIMIT 200")?;
        let rows = s.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|r| serde_json::from_str(&r?).context("传输记录格式无效"))
            .collect()
    }
}
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    use std::io::Write;

    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        serde_json::to_writer(&mut file, value)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.context("无法写入本地传输状态")
}
pub fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}
pub fn checked_join(root: &Path, relative: &str) -> Result<PathBuf> {
    safe_path(relative)?;
    let mut p = root.to_path_buf();
    for part in relative.split('/') {
        p.push(part);
        match fs::symlink_metadata(&p) {
            Ok(metadata) if is_link(&metadata) => bail!("不支持符号链接或重解析点"),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("无法检查接收路径"),
        }
    }
    Ok(p)
}
pub fn hash_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut f = fs::File::open(path).context("无法打开待校验的文件")?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0; CHUNK];
    loop {
        let n = f.read(&mut buf).context("读取待校验的文件失败")?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().to_hex().to_string())
}
pub fn collect(paths: &[String]) -> Result<(Manifest, Vec<Option<PathBuf>>)> {
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    for input in paths {
        let root = PathBuf::from(input);
        if is_link(&fs::symlink_metadata(&root).context("无法访问所选项目")?) {
            bail!("不支持发送符号链接或重解析点")
        }
        let base = root
            .parent()
            .ok_or_else(|| anyhow::anyhow!("不能发送磁盘根目录"))?;
        for item in walkdir::WalkDir::new(&root).follow_links(false) {
            let item = item.context("无法遍历所选文件夹")?;
            let metadata = item.metadata().context("无法读取所选项目的属性")?;
            if is_link(&metadata) || (!metadata.is_file() && !metadata.is_dir()) {
                bail!("不支持链接或特殊文件")
            }
            let relative = item
                .path()
                .strip_prefix(base)?
                .components()
                .map(|c| {
                    c.as_os_str()
                        .to_str()
                        .ok_or_else(|| anyhow::anyhow!("文件名不是 UTF-8"))
                })
                .collect::<Result<Vec<_>>>()?
                .join("/");
            safe_path(&relative)?;
            let directory = metadata.is_dir();
            entries.push(Entry {
                path: relative,
                size: if directory { 0 } else { metadata.len() },
                hash: if directory {
                    String::new()
                } else {
                    hash_file(item.path())?
                },
                directory,
            });
            // Keep the original location of files and folders, including empty folders.
            sources.push(Some(item.path().to_path_buf()));
        }
    }
    let m = Manifest {
        id: uuid::Uuid::new_v4().to_string(),
        entries,
    };
    validate_manifest(&m)?;
    Ok((m, sources))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hash_stream() {
        let p = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::write(&p, b"hello").unwrap();
        assert_eq!(
            hash_file(&p).unwrap(),
            blake3::hash(b"hello").to_hex().to_string()
        );
        fs::remove_file(p).unwrap();
    }
    #[test]
    fn sqlite_round_trip() {
        let p = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let s = Store::new(p.clone()).unwrap();
        let j = Job {
            id: "job".into(),
            peer: "peer".into(),
            direction: "send".into(),
            status: "paused".into(),
            done: 1,
            total: 2,
            error: "".into(),
        };
        s.job(&j).unwrap();
        assert_eq!(s.jobs().unwrap()[0].done, 1);
        drop(s);
        fs::remove_dir_all(p).unwrap();
    }
}
