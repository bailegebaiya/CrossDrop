use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};
use unicode_normalization::UnicodeNormalization;
fn path_key(s: &str) -> String {
    s.nfc().collect::<String>().to_lowercase()
}

pub const CHUNK: usize = 256 * 1024;
pub const SERVICE: &str = "_crossdrop._tcp.local.";
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub address: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    pub port: u16,
    pub cert: String,
    pub public_key: String,
}
impl Peer {
    pub fn fingerprint(&self) -> String {
        blake3::hash(format!("{}:{}", self.cert, self.public_key).as_bytes())
            .to_hex()
            .to_string()
    }
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub hash: String,
    pub directory: bool,
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Manifest {
    pub id: String,
    pub entries: Vec<Entry>,
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Job {
    pub id: String,
    pub peer: String,
    pub direction: String,
    pub status: String,
    pub done: u64,
    pub total: u64,
    pub error: String,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Message {
    Challenge {
        nonce: String,
    },
    Auth {
        id: String,
        signature: String,
    },
    Offer {
        manifest: Manifest,
    },
    Ready {
        offsets: Vec<u64>,
    },
    Chunk {
        index: usize,
        offset: u64,
        data: String,
    },
    Ack {
        offset: u64,
    },
    Finish,
    Complete,
    Error {
        message: String,
    },
}
// Use a portable subset: reject Windows aliases, ADS, path traversal and case collisions.
pub fn safe_path(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 1024 || value.contains('\\') || value.starts_with('/') {
        bail!("不安全的相对路径")
    }
    for part in value.split('/') {
        if part.is_empty()
            || part.len() > 255
            || part.encode_utf16().count() > 255
            || part == "."
            || part == ".."
            || part.ends_with([' ', '.'])
            || part.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c))
        {
            bail!("路径不兼容 macOS/Windows: {value}")
        }
        let stem = part.split('.').next().unwrap().to_uppercase();
        if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
            || (stem.chars().count() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.chars().last(), Some('1'..='9' | '¹' | '²' | '³')))
        {
            bail!("Windows 保留文件名")
        }
    }
    if Path::new(value)
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        bail!("不安全的路径")
    }
    Ok(())
}
pub fn validate_manifest(m: &Manifest) -> Result<()> {
    if uuid::Uuid::parse_str(&m.id)?.to_string() != m.id {
        bail!("任务 ID 必须使用标准 UUID 格式")
    }
    if m.entries.is_empty() || m.entries.len() > 100_000 {
        bail!("文件数量超出限制")
    }
    let mut paths = std::collections::HashSet::new();
    let mut total = 0u64;
    for e in &m.entries {
        safe_path(&e.path)?;
        if !paths.insert(path_key(&e.path)) {
            bail!("文件名大小写或 Unicode 规范形式冲突")
        }
        total = total
            .checked_add(e.size)
            .ok_or_else(|| anyhow::anyhow!("文件大小溢出"))?;
        if e.directory {
            if e.size != 0 {
                bail!("目录大小无效")
            }
        } else if e.hash.len() != 64 || !e.hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            bail!("无效校验值")
        }
    }
    let files: std::collections::HashSet<_> = m
        .entries
        .iter()
        .filter(|x| !x.directory)
        .map(|x| path_key(&x.path))
        .collect();
    for e in &m.entries {
        let mut parent = Path::new(&e.path).parent();
        while let Some(p) = parent {
            if files.contains(&path_key(&p.to_string_lossy())) {
                bail!("文件与目录冲突")
            }
            parent = p.parent();
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_paths() {
        for p in [
            "../secret",
            "/etc/passwd",
            "C:/x",
            "a\\b",
            "a/../b",
            "CON.txt",
            "a.",
            "x//y",
            "LPT9",
            "COM¹.txt",
            "CONOUT$",
        ] {
            assert!(safe_path(p).is_err(), "{p}");
        }
        for p in ["项目/资料.txt", "a/b.zip", "empty"] {
            safe_path(p).unwrap();
        }
    }
    #[test]
    fn duplicate_paths() {
        let mut m = Manifest {
            id: uuid::Uuid::new_v4().to_string(),
            entries: vec![Entry {
                path: "A".into(),
                size: 0,
                hash: "".into(),
                directory: true,
            }],
        };
        m.entries.push(Entry {
            path: "a".into(),
            ..m.entries[0].clone()
        });
        assert!(validate_manifest(&m).is_err());
    }
    #[test]
    fn unicode_aliases_rejected() {
        let m = Manifest {
            id: uuid::Uuid::new_v4().to_string(),
            entries: vec![
                Entry {
                    path: "é.txt".into(),
                    size: 0,
                    hash: "0".repeat(64),
                    directory: false,
                },
                Entry {
                    path: "e\u{301}.txt".into(),
                    size: 0,
                    hash: "0".repeat(64),
                    directory: false,
                },
            ],
        };
        assert!(validate_manifest(&m).is_err());
    }
    #[test]
    fn parent_conflict() {
        let m = Manifest {
            id: uuid::Uuid::new_v4().to_string(),
            entries: vec![
                Entry {
                    path: "A".into(),
                    size: 0,
                    hash: "0".repeat(64),
                    directory: false,
                },
                Entry {
                    path: "a/b".into(),
                    size: 0,
                    hash: "0".repeat(64),
                    directory: false,
                },
            ],
        };
        assert!(validate_manifest(&m).is_err());
    }
}
