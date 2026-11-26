use crate::{
    engine::Plan,
    model::{validate_manifest, Entry, Manifest},
    storage::{checked_join, is_link, Store},
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct JobItem {
    pub index: usize,
    pub name: String,
    pub directory: bool,
}

enum CompletedTransfer {
    Sent(Plan),
    Received(Manifest),
}

impl CompletedTransfer {
    fn manifest(&self) -> &Manifest {
        match self {
            Self::Sent(plan) => &plan.manifest,
            Self::Received(manifest) => manifest,
        }
    }

    fn load(store: &Store, id: &str) -> Result<Self> {
        if uuid::Uuid::parse_str(id)
            .context("传输编号无效")?
            .to_string()
            != id
        {
            bail!("传输编号无效");
        }
        let job = store.job_by_id(id)?.context("找不到该传输记录")?;
        if job.id != id || job.status != "complete" {
            bail!("只能打开已完成的传输项目");
        }
        let transfer = match job.direction.as_str() {
            "send" => {
                let bytes = fs::read(store.root.join(format!("send-{id}.json")))
                    .context("找不到原发送计划")?;
                let plan: Plan = serde_json::from_slice(&bytes).context("发送计划格式无效")?;
                if plan.peer_id != job.peer || plan.sources.len() != plan.manifest.entries.len() {
                    bail!("发送计划与该传输记录不一致");
                }
                Self::Sent(plan)
            }
            "receive" => {
                let bytes = fs::read(store.root.join(format!("receive-{id}.json")))
                    .context("找不到原接收清单")?;
                let (sender, manifest): (String, Manifest) =
                    serde_json::from_slice(&bytes).context("接收清单格式无效")?;
                if sender != job.peer {
                    bail!("接收清单与该传输记录不一致");
                }
                Self::Received(manifest)
            }
            _ => bail!("传输记录方向无效"),
        };
        let manifest = transfer.manifest();
        if manifest.id != id {
            bail!("文件清单与该传输记录不一致");
        }
        validate_manifest(manifest).context("传输文件清单无效")?;
        Ok(transfer)
    }
}

pub fn items(store: &Store, id: &str) -> Result<Vec<JobItem>> {
    let transfer = CompletedTransfer::load(store, id)?;
    let items: Vec<_> = transfer
        .manifest()
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.path.contains('/'))
        .map(|(index, entry)| JobItem {
            index,
            name: entry.path.clone(),
            directory: entry.directory,
        })
        .collect();
    if items.is_empty() {
        bail!("这条传输记录没有可打开的项目");
    }
    Ok(items)
}

pub fn item_path(store: &Store, download: &Path, id: &str, index: usize) -> Result<PathBuf> {
    let transfer = CompletedTransfer::load(store, id)?;
    let entry = transfer
        .manifest()
        .entries
        .get(index)
        .filter(|entry| !entry.path.contains('/'))
        .context("找不到该传输项目")?;
    let path = match &transfer {
        CompletedTransfer::Sent(plan) => sent_path(plan, index, entry)?,
        CompletedTransfer::Received(_) => {
            require_type(download, true)?;
            let destination = checked_join(download, id)?;
            require_type(&destination, true)?;
            checked_join(&destination, &entry.path)?
        }
    };
    require_type(&path, entry.directory)?;
    Ok(path)
}

fn sent_path(plan: &Plan, index: usize, entry: &Entry) -> Result<PathBuf> {
    if let Some(source) = &plan.sources[index] {
        check_source(source, &entry.path)?;
        return Ok(source.clone());
    }
    if !entry.directory {
        bail!("这条记录没有保存原文件的位置");
    }

    // Older plans retained only file paths. Use descendants of this selected directory.
    let prefix = format!("{}/", entry.path);
    let mut location = None;
    for (child, source) in plan.manifest.entries.iter().zip(&plan.sources) {
        let Some(relative) = child.path.strip_prefix(&prefix) else {
            continue;
        };
        let Some(source) = source else {
            continue;
        };
        check_source(source, &child.path)?;
        let candidate = source
            .ancestors()
            .nth(relative.split('/').count())
            .context("原文件夹路径无效")?;
        if location.is_some_and(|previous| previous != candidate) {
            bail!("无法确定原文件夹的位置");
        }
        location = Some(candidate);
    }
    location
        .map(Path::to_path_buf)
        .context("这条旧记录没有保存原文件夹的位置")
}

fn check_source(source: &Path, relative: &str) -> Result<()> {
    if !source.is_absolute()
        || source
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || !source.ends_with(relative)
    {
        bail!("原发送路径与文件清单不一致");
    }
    Ok(())
}

fn require_type(path: &Path, directory: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context("找不到文件或文件夹，可能已移动或删除")?;
    if is_link(&metadata) {
        bail!("无法打开符号链接或重解析点");
    }
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        bail!("原位置的项目类型已变化");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::Job,
        storage::{collect, write_json},
    };

    struct Sandbox {
        dir: PathBuf,
        store: Store,
    }

    impl Sandbox {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("crossdrop-files-{}", uuid::Uuid::new_v4()));
            let store = Store::new(dir.join("data")).unwrap();
            Self { dir, store }
        }

        fn completed(&self, id: &str, direction: &str, status: &str) {
            self.store
                .job(&Job {
                    id: id.into(),
                    peer: "peer".into(),
                    direction: direction.into(),
                    status: status.into(),
                    done: 0,
                    total: 0,
                    error: String::new(),
                })
                .unwrap();
        }

        fn add_receive(&self, path: &str) -> (String, PathBuf) {
            let id = uuid::Uuid::new_v4().to_string();
            let manifest = Manifest {
                id: id.clone(),
                entries: vec![Entry {
                    path: path.into(),
                    size: 0,
                    hash: "0".repeat(64),
                    directory: false,
                }],
            };
            write_json(
                &self.store.root.join(format!("receive-{id}.json")),
                &("peer", manifest),
            )
            .unwrap();
            self.completed(&id, "receive", "complete");
            let download = self.dir.join("download");
            fs::create_dir_all(download.join(&id)).unwrap();
            (id, download)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn resolves_existing_receive_history_and_reports_missing_files() {
        let env = Sandbox::new();
        let (id, download) = env.add_receive("已接收.txt");
        let target = download.join(&id).join("已接收.txt");
        fs::write(&target, []).unwrap();
        let results = items(&env.store, &id).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "已接收.txt");
        assert_eq!(
            item_path(&env.store, &download, &id, results[0].index).unwrap(),
            target
        );
        assert!(item_path(&env.store, &download, &id, 999).is_err());
        fs::remove_file(target).unwrap();
        assert!(item_path(&env.store, &download, &id, 0).is_err());
        env.completed(&id, "receive", "verifying");
        assert!(items(&env.store, &id).is_err());
    }

    #[test]
    fn resolves_legacy_sent_folder_and_tracks_new_empty_folder() {
        let env = Sandbox::new();
        let source = env.dir.join("目录");
        let empty = env.dir.join("空目录");
        fs::create_dir_all(source.join("子目录")).unwrap();
        fs::create_dir_all(&empty).unwrap();
        fs::write(source.join("子目录").join("文件"), b"example").unwrap();
        let (manifest, mut sources) =
            collect(&[source.display().to_string(), empty.display().to_string()]).unwrap();
        for (entry, path) in manifest.entries.iter().zip(&mut sources) {
            if entry.directory && entry.path != "空目录" {
                *path = None;
            }
        }
        let id = manifest.id.clone();
        write_json(
            &env.store.root.join(format!("send-{id}.json")),
            &Plan {
                manifest,
                sources,
                peer_id: "peer".into(),
            },
        )
        .unwrap();
        env.completed(&id, "send", "complete");
        let results = items(&env.store, &id).unwrap();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|item| item.directory));
        assert_eq!(
            item_path(&env.store, &env.dir, &id, results[0].index).unwrap(),
            source
        );
        assert_eq!(
            item_path(&env.store, &env.dir, &id, results[1].index).unwrap(),
            empty
        );
    }

    #[test]
    fn rejects_manifest_traversal_and_noncanonical_ids() {
        let env = Sandbox::new();
        let (id, download) = env.add_receive("../outside.txt");
        assert!(items(&env.store, &id).is_err());
        assert!(item_path(&env.store, &download, &id, 0).is_err());
        assert!(items(&env.store, &id.replace('-', "")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_linked_received_items_and_job_folders() {
        use std::os::unix::fs::symlink;

        let env = Sandbox::new();
        let (id, download) = env.add_receive("outside.txt");
        let outside = env.dir.join("outside.txt");
        fs::write(&outside, []).unwrap();
        let job_dir = download.join(&id);
        symlink(&outside, job_dir.join("outside.txt")).unwrap();
        assert!(item_path(&env.store, &download, &id, 0).is_err());
        fs::remove_dir_all(&job_dir).unwrap();
        symlink(&env.dir, &job_dir).unwrap();
        assert!(item_path(&env.store, &download, &id, 0).is_err());
    }
}
