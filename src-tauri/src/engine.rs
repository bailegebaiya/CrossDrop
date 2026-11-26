use crate::{model::*, storage::*};
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const FRAME_TIMEOUT: Duration = Duration::from_secs(60);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Serialize, Deserialize)]
struct Identity {
    cert: String,
    key: String,
    signing: [u8; 32],
    name: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub(crate) manifest: Manifest,
    pub(crate) sources: Vec<Option<PathBuf>>,
    pub(crate) peer_id: String,
}
pub struct Engine {
    pub store: Store,
    pub me: Peer,
    signing: SigningKey,
    tls: Arc<rustls::ServerConfig>,
    pub peers: Mutex<HashMap<String, Peer>>,
    paused: Mutex<HashSet<String>>,
    active: Mutex<HashSet<String>>,
    pub download: PathBuf,
    pub discovery_error: Mutex<String>,
}
#[derive(Serialize)]
pub struct Snapshot {
    pub me: Peer,
    pub fingerprint: String,
    pub peers: Vec<Peer>,
    pub trusted: Vec<Peer>,
    pub jobs: Vec<Job>,
    pub download: String,
    pub discovery_error: String,
    pub fingerprints: HashMap<String, String>,
}
impl Engine {
    pub async fn new(root: PathBuf, download: PathBuf, name: String) -> Result<Arc<Self>> {
        let listener = TcpListener::bind(("0.0.0.0", 0))
            .await
            .context("无法启动局域网接收服务")?;
        let engine = Arc::new(Self::prepare(
            root,
            download,
            name,
            listener.local_addr()?.port(),
        )?);
        let server = engine.clone();
        tokio::spawn(async move {
            let slots = Arc::new(tokio::sync::Semaphore::new(4));
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    continue;
                };
                let engine = server.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = engine.accept(socket).await;
                });
            }
        });
        Ok(engine)
    }

    fn prepare(root: PathBuf, download: PathBuf, name: String, port: u16) -> Result<Self> {
        let store = Store::new(root)?;
        let file = store.root.join("identity.json");
        let identity: Identity = if file.exists() {
            serde_json::from_slice(&fs::read(&file).context("无法读取本机身份")?)
                .context("本机身份文件格式无效")?
        } else {
            let cert = rcgen::generate_simple_self_signed(vec!["crossdrop.local".into()])?;
            let i = Identity {
                cert: B64.encode(cert.cert.der()),
                key: B64.encode(cert.key_pair.serialize_der()),
                signing: SigningKey::generate(&mut OsRng).to_bytes(),
                name,
            };
            write_json(&file, &i).context("无法保存本机身份")?;
            i
        };
        let signing = SigningKey::from_bytes(&identity.signing);
        let public_key = B64.encode(signing.verifying_key().to_bytes());
        let id = blake3::hash(public_key.as_bytes()).to_hex().to_string();
        let tls = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(B64.decode(&identity.cert)?)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(B64.decode(&identity.key)?)),
            )?;
        fs::create_dir_all(&download).context("无法创建接收目录")?;
        let me = Peer {
            id,
            name: identity.name,
            address: "".into(),
            addresses: Vec::new(),
            port,
            cert: identity.cert,
            public_key,
        };
        Ok(Self {
            store,
            me,
            signing,
            tls: Arc::new(tls),
            peers: Mutex::new(HashMap::new()),
            paused: Mutex::new(HashSet::new()),
            active: Mutex::new(HashSet::new()),
            download,
            discovery_error: Mutex::new(String::new()),
        })
    }
    pub fn snapshot(&self) -> Result<Snapshot> {
        let peers: Vec<Peer> = self.peers.lock().unwrap().values().cloned().collect();
        let fingerprints = peers
            .iter()
            .map(|p| (p.id.clone(), p.fingerprint()))
            .collect();
        Ok(Snapshot {
            me: self.me.clone(),
            fingerprint: self.me.fingerprint(),
            peers,
            trusted: self.store.peers()?,
            jobs: self.store.jobs()?,
            download: self.download.display().to_string(),
            discovery_error: self.discovery_error.lock().unwrap().clone(),
            fingerprints,
        })
    }
    pub fn pause(&self, id: String) {
        self.paused.lock().unwrap().insert(id);
    }
    pub fn trust(&self, id: &str, fingerprint: &str) -> Result<()> {
        let peer = self
            .peers
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .context("设备已离线")?;
        if peer.fingerprint() != fingerprint {
            bail!("设备指纹已变化，请重新核对")
        }
        self.store.trust(&peer)
    }
    fn claim(&self, id: &str) -> Result<()> {
        if !self.active.lock().unwrap().insert(id.into()) {
            bail!("任务已经运行")
        }
        self.paused.lock().unwrap().remove(id);
        Ok(())
    }
    fn is_paused(&self, id: &str) -> bool {
        self.paused.lock().unwrap().contains(id)
    }
    pub async fn send(self: Arc<Self>, peer_id: String, paths: Vec<String>) -> Result<String> {
        let prepared = tokio::task::spawn_blocking(move || collect(&paths))
            .await
            .context("读取所选项目的任务意外中断")??;
        let plan = Plan {
            manifest: prepared.0,
            sources: prepared.1,
            peer_id,
        };
        let id = plan.manifest.id.clone();
        write_json(&self.store.root.join(format!("send-{id}.json")), &plan)?;
        self.start(plan)?;
        Ok(id)
    }
    pub fn resume(self: Arc<Self>, id: String) -> Result<()> {
        uuid::Uuid::parse_str(&id).context("传输编号无效")?;
        let plan: Plan = serde_json::from_slice(
            &fs::read(self.store.root.join(format!("send-{id}.json")))
                .context("找不到原发送计划，请重新选择文件发送")?,
        )
        .context("发送计划格式有误，请重新选择文件发送")?;
        if plan.manifest.id != id {
            bail!("发送计划与该传输记录不一致")
        }
        self.start(plan)
    }
    fn start(self: Arc<Self>, plan: Plan) -> Result<()> {
        validate_manifest(&plan.manifest)?;
        if plan.sources.len() != plan.manifest.entries.len() {
            bail!("发送计划损坏")
        }
        self.claim(&plan.manifest.id)?;
        tokio::spawn(async move {
            let id = plan.manifest.id.clone();
            let mut job = Job {
                id: id.clone(),
                peer: plan.peer_id.clone(),
                direction: "send".into(),
                status: "sending".into(),
                done: 0,
                total: plan.manifest.entries.iter().map(|e| e.size).sum(),
                error: String::new(),
            };
            let result = self.send_plan(&plan, &mut job).await;
            match result {
                Ok(()) => job.status = "complete".into(),
                Err(err) => {
                    job.status = if self.is_paused(&id) {
                        "paused"
                    } else {
                        "interrupted"
                    }
                    .into();
                    job.error = err.to_string();
                }
            }
            let _ = self.store.job(&job);
            self.active.lock().unwrap().remove(&id);
        });
        Ok(())
    }
    async fn send_plan(&self, plan: &Plan, job: &mut Job) -> Result<()> {
        self.store.job(job)?;
        let mut peer = self
            .store
            .peer(&plan.peer_id)?
            .context("请先信任接收设备")?;
        if let Some(live) = self.peers.lock().unwrap().get(&peer.id) {
            if live.fingerprint() != peer.fingerprint() {
                bail!("设备身份已变化，停止连接")
            }
            peer.address = live.address.clone();
            peer.addresses = live.addresses.clone();
            peer.port = live.port;
        }
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from(
                B64.decode(&peer.cert)
                    .context("接收设备证书格式无效，请重新核对身份")?,
            ))
            .context("无法读取接收设备的证书，请重新核对身份")?;
        let config = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut candidates = peer.addresses.clone();
        if !candidates.contains(&peer.address) {
            candidates.insert(0, peer.address.clone());
        }
        let connector = TlsConnector::from(Arc::new(config));
        let mut connected = None;
        let mut handshake_failed = false;
        for address in candidates.iter().take(8) {
            if self.is_paused(&job.id) {
                bail!("已暂停，可继续传输")
            }
            let Ok(Ok(socket)) = tokio::time::timeout(
                Duration::from_secs(3),
                TcpStream::connect((address.as_str(), peer.port)),
            )
            .await
            else {
                continue;
            };
            let connection = connector.connect(ServerName::try_from("crossdrop.local")?, socket);
            if let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(10), connection).await
            {
                connected = Some(stream);
                break;
            }
            handshake_failed = true;
        }
        let mut stream = connected.context(if handshake_failed {
            "无法建立 TLS 加密连接，请重新核对接收设备的身份"
        } else {
            "无法连接接收设备，请检查网络与防火墙"
        })?;
        let Message::Challenge { nonce } = read_msg(&mut stream).await? else {
            bail!("无效身份挑战")
        };
        write_msg(
            &mut stream,
            &Message::Auth {
                id: self.me.id.clone(),
                signature: B64.encode(
                    self.signing
                        .sign(auth_transcript(&nonce, &self.me.id, &peer.id).as_bytes())
                        .to_bytes(),
                ),
            },
        )
        .await?;
        write_msg(
            &mut stream,
            &Message::Offer {
                manifest: plan.manifest.clone(),
            },
        )
        .await?;
        let offsets = match read_msg_with_timeout(&mut stream, VERIFY_TIMEOUT).await? {
            Message::Ready { offsets } => offsets,
            Message::Error { message } => bail!(message),
            _ => bail!("接收方未就绪"),
        };
        if offsets.len() != plan.manifest.entries.len() {
            bail!("续传响应无效")
        }
        for (e, offset) in plan.manifest.entries.iter().zip(&offsets) {
            if *offset > e.size {
                bail!("非法续传偏移")
            }
        }
        job.done = offsets.iter().sum();
        self.store.job(job)?;
        let mut next_progress = Instant::now();
        let mut buf = vec![0; CHUNK];
        for (index, entry) in plan.manifest.entries.iter().enumerate() {
            let mut offset = offsets[index];
            if entry.directory || offset == entry.size {
                continue;
            }
            let source = plan.sources[index].as_ref().context("缺少原文件")?;
            let metadata = tokio::fs::symlink_metadata(source).await.with_context(|| {
                format!("无法访问原文件「{}」，请恢复原文件或重新发送", entry.path)
            })?;
            if is_link(&metadata) || !metadata.is_file() || metadata.len() != entry.size {
                bail!("原文件已变化，请重新发送")
            }
            let mut file = tokio::fs::File::open(source)
                .await
                .with_context(|| format!("无法打开原文件「{}」", entry.path))?;
            file.seek(std::io::SeekFrom::Start(offset))
                .await
                .context("无法定位原文件的续传位置")?;
            while offset < entry.size {
                if self.is_paused(&job.id) {
                    bail!("已暂停，可继续传输")
                }
                let wanted = (entry.size - offset).min(CHUNK as u64) as usize;
                file.read_exact(&mut buf[..wanted])
                    .await
                    .context("读取原文件失败，请确认文件未变动")?;
                write_msg(
                    &mut stream,
                    &Message::Chunk {
                        index,
                        offset,
                        data: B64.encode(&buf[..wanted]),
                    },
                )
                .await?;
                match read_msg(&mut stream).await? {
                    Message::Ack { offset: next } if next == offset + wanted as u64 => {}
                    Message::Error { message } => bail!(message),
                    _ => bail!("无效块确认"),
                }
                offset += wanted as u64;
                job.done += wanted as u64;
                self.record_progress(job, &mut next_progress)?;
            }
        }
        if self.is_paused(&job.id) {
            bail!("已暂停，可继续传输")
        }
        job.status = "verifying".into();
        self.store.job(job)?;
        write_msg(&mut stream, &Message::Finish).await?;
        match read_msg_with_timeout(&mut stream, VERIFY_TIMEOUT).await? {
            Message::Complete => Ok(()),
            Message::Error { message } => bail!(message),
            _ => bail!("接收方未确认完成"),
        }
    }
    async fn accept(&self, socket: TcpStream) -> Result<()> {
        let mut stream = tokio::time::timeout(
            Duration::from_secs(10),
            TlsAcceptor::from(self.tls.clone()).accept(socket),
        )
        .await??;
        let nonce = uuid::Uuid::new_v4().to_string();
        write_msg(
            &mut stream,
            &Message::Challenge {
                nonce: nonce.clone(),
            },
        )
        .await?;
        let Message::Auth { id, signature } = read_msg(&mut stream).await? else {
            bail!("缺少身份")
        };
        let peer = self.store.peer(&id)?;
        let Some(peer) = peer else {
            write_msg(
                &mut stream,
                &Message::Error {
                    message: "接收方尚未信任本机，请在对方设备核对并信任本机".into(),
                },
            )
            .await?;
            bail!("未知设备")
        };
        let key: [u8; 32] = B64
            .decode(&peer.public_key)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("无效密钥"))?;
        VerifyingKey::from_bytes(&key)?.verify(
            auth_transcript(&nonce, &id, &self.me.id).as_bytes(),
            &Signature::from_slice(&B64.decode(signature)?)?,
        )?;
        let Message::Offer { manifest } = read_msg(&mut stream).await? else {
            bail!("缺少传输清单")
        };
        validate_manifest(&manifest)?;
        self.claim(&manifest.id)?;
        let mut job = Job {
            id: manifest.id.clone(),
            peer: id,
            direction: "receive".into(),
            status: "receiving".into(),
            done: 0,
            total: manifest.entries.iter().map(|e| e.size).sum(),
            error: String::new(),
        };
        let result = self.receive(&mut stream, &manifest, &mut job).await;
        let saved = if let Err(err) = &result {
            job.status = if self.is_paused(&job.id) {
                "paused"
            } else {
                "interrupted"
            }
            .into();
            job.error = err.to_string();
            self.store.job(&job)
        } else {
            Ok(())
        };
        self.active.lock().unwrap().remove(&manifest.id);
        saved?;
        if let Err(err) = &result {
            let _ = write_msg(
                &mut stream,
                &Message::Error {
                    message: err.to_string(),
                },
            )
            .await;
        }
        result
    }

    fn record_progress(&self, job: &Job, next_progress: &mut Instant) -> Result<()> {
        if Instant::now() >= *next_progress {
            self.store.job(job)?;
            *next_progress = Instant::now() + PROGRESS_INTERVAL;
        }
        Ok(())
    }

    async fn acknowledge_completion<S: AsyncWrite + Unpin>(
        &self,
        stream: &mut S,
        job: &mut Job,
    ) -> Result<()> {
        job.status = "complete".into();
        job.done = job.total;
        self.store.job(job)?;
        // A dropped acknowledgment cannot undo a completed local transfer.
        let _ = write_msg(stream, &Message::Complete).await;
        Ok(())
    }

    async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: &mut S,
        m: &Manifest,
        job: &mut Job,
    ) -> Result<()> {
        let staging = self.download.join(format!(".partial-{}", m.id));
        let dest = self.download.join(&m.id);
        let manifest_file = self.store.root.join(format!("receive-{}.json", m.id));
        let binding = (&job.peer, m);
        if manifest_file.exists() {
            if fs::read(&manifest_file).context("无法读取原接收清单")?
                != serde_json::to_vec(&binding)?
            {
                bail!("续传清单与原任务不一致")
            }
        } else {
            write_json(&manifest_file, &binding)?;
        }
        if let Ok(metadata) = fs::symlink_metadata(&dest) {
            if is_link(&metadata) || !metadata.is_dir() {
                bail!("已完成任务的目录无效")
            }
            // Recheck the destination without waiting on the async runtime thread.
            let entries = m.entries.clone();
            tokio::task::spawn_blocking(move || verify_destination(dest, &entries))
                .await
                .context("检查已接收文件的任务意外中断")??;
            write_msg(
                stream,
                &Message::Ready {
                    offsets: m.entries.iter().map(|e| e.size).collect(),
                },
            )
            .await?;
            if !matches!(read_msg(stream).await?, Message::Finish) {
                bail!("任务已经完成")
            }
            return self.acknowledge_completion(stream, job).await;
        }
        if let Ok(meta) = fs::symlink_metadata(&staging) {
            if is_link(&meta) || !meta.is_dir() {
                bail!("接收暂存目录无效")
            }
        }
        fs::create_dir_all(&staging).context("无法创建接收暂存目录")?;
        let mut offsets = Vec::new();
        for e in &m.entries {
            let path = checked_join(&staging, &e.path)?;
            if e.directory {
                fs::create_dir_all(path).context("无法创建接收文件夹")?;
                offsets.push(0);
                continue;
            }
            fs::create_dir_all(path.parent().unwrap()).context("无法创建接收文件夹")?;
            let file = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .context("无法打开接收暂存文件")?;
            let length = file.metadata().context("无法读取接收暂存文件的属性")?.len();
            if length > e.size {
                bail!("暂存文件大小无效")
            }
            offsets.push(length);
        }
        job.done = offsets.iter().sum();
        self.store.job(job)?;
        write_msg(
            stream,
            &Message::Ready {
                offsets: offsets.clone(),
            },
        )
        .await?;
        let mut next_progress = Instant::now();
        loop {
            match read_msg(stream).await? {
                Message::Chunk {
                    index,
                    offset,
                    data,
                } => {
                    if self.is_paused(&m.id) {
                        bail!("接收方已暂停，请在发送方继续")
                    }
                    let e = m.entries.get(index).context("非法文件索引")?;
                    let bytes = B64.decode(data).context("收到的数据块格式无效")?;
                    if e.directory
                        || offset != offsets[index]
                        || bytes.is_empty()
                        || bytes.len() > CHUNK
                        || offset
                            .checked_add(bytes.len() as u64)
                            .is_none_or(|n| n > e.size)
                    {
                        bail!("非法分块")
                    }
                    let path = checked_join(&staging, &e.path)?;
                    let mut file = tokio::fs::OpenOptions::new()
                        .write(true)
                        .open(path)
                        .await
                        .context("无法打开接收暂存文件")?;
                    file.seek(std::io::SeekFrom::Start(offset))
                        .await
                        .context("无法定位接收续传位置")?;
                    file.write_all(&bytes)
                        .await
                        .context("写入接收文件失败，请检查磁盘空间与访问权限")?;
                    file.sync_data()
                        .await
                        .context("无法保存接收文件，请检查磁盘空间与访问权限")?;
                    offsets[index] += bytes.len() as u64;
                    job.done += bytes.len() as u64;
                    self.record_progress(job, &mut next_progress)?;
                    write_msg(
                        stream,
                        &Message::Ack {
                            offset: offsets[index],
                        },
                    )
                    .await?;
                }
                Message::Finish => {
                    if self.is_paused(&m.id) {
                        bail!("接收方已暂停，请在发送方继续")
                    }
                    if m.entries
                        .iter()
                        .zip(&offsets)
                        .any(|(entry, offset)| entry.size != *offset)
                    {
                        bail!("文件未传完")
                    }
                    job.status = "verifying".into();
                    self.store.job(job)?;
                    for (i, e) in m.entries.iter().enumerate() {
                        if !e.directory {
                            let path = checked_join(&staging, &e.path)?;
                            let wanted = e.hash.clone();
                            let hash = tokio::task::spawn_blocking(move || hash_file(&path))
                                .await
                                .context("接收文件校验任务意外中断")??;
                            if hash != wanted {
                                // A changed source or corrupt partial must restart from zero.
                                fs::OpenOptions::new()
                                    .write(true)
                                    .truncate(true)
                                    .open(checked_join(&staging, &e.path)?)
                                    .context("无法清空损坏的暂存文件")?
                                    .sync_data()
                                    .context("无法保存暂存文件的修复结果")?;
                                job.done -= offsets[i];
                                bail!("BLAKE3 校验失败，已清空损坏文件，请继续重传")
                            }
                        }
                    }
                    fs::rename(&staging, &dest).context("无法将校验完成的文件移入接收目录")?;
                    return self.acknowledge_completion(stream, job).await;
                }
                _ => bail!("意外协议消息"),
            }
        }
    }
}
fn verify_destination(destination: PathBuf, entries: &[Entry]) -> Result<()> {
    for entry in entries {
        let path = checked_join(&destination, &entry.path)?;
        if entry.directory {
            if !path.is_dir() {
                bail!("已完成任务的文件夹已移除或发生变化")
            }
        } else if !path.is_file() || hash_file(&path)? != entry.hash {
            bail!("已完成任务的文件已移除或发生变化")
        }
    }
    Ok(())
}
pub async fn write_msg<S: AsyncWrite + Unpin>(s: &mut S, m: &Message) -> Result<()> {
    let data = serde_json::to_vec(m).context("无法生成发送消息")?;
    if data.len() > 16 * 1024 * 1024 {
        bail!("消息过大")
    }
    tokio::time::timeout(FRAME_TIMEOUT, async {
        s.write_u32(data.len() as u32).await?;
        s.write_all(&data).await?;
        s.flush().await
    })
    .await
    .context("发送消息超时，请检查两台设备的连接")?
    .context("发送消息失败，请检查网络连接")?;
    Ok(())
}
pub async fn read_msg<S: AsyncRead + Unpin>(s: &mut S) -> Result<Message> {
    read_msg_with_timeout(s, FRAME_TIMEOUT).await
}
async fn read_msg_with_timeout<S: AsyncRead + Unpin>(
    s: &mut S,
    timeout: Duration,
) -> Result<Message> {
    tokio::time::timeout(timeout, async {
        let len = s.read_u32().await.context("连接已中断，可以在发送端继续")? as usize;
        if len > 16 * 1024 * 1024 {
            bail!("消息过大")
        };
        let mut data = vec![0; len];
        s.read_exact(&mut data)
            .await
            .context("接收消息中断，可以在发送端继续")?;
        serde_json::from_slice(&data).context("收到的传输消息格式无效")
    })
    .await
    .context("等待对方响应超时，可以在发送端继续")?
}

fn auth_transcript(nonce: &str, client: &str, server: &str) -> String {
    format!("crossdrop-v1:{nonce}:{client}:{server}")
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn pair() -> (PathBuf, Arc<Engine>, Arc<Engine>) {
        let root = std::env::temp_dir().join(format!("crossdrop-test-{}", uuid::Uuid::new_v4()));
        let a = Engine::new(root.join("a"), root.join("a-downloads"), "A".into())
            .await
            .unwrap();
        let b = Engine::new(root.join("b"), root.join("b-downloads"), "B".into())
            .await
            .unwrap();
        let mut pa = a.me.clone();
        pa.address = "127.0.0.1".into();
        let mut pb = b.me.clone();
        pb.address = "127.0.0.1".into();
        a.store.trust(&pb).unwrap();
        b.store.trust(&pa).unwrap();
        (root, a, b)
    }
    fn plan(paths: Vec<String>, peer: &Engine) -> Plan {
        let (manifest, sources) = collect(&paths).unwrap();
        Plan {
            manifest,
            sources,
            peer_id: peer.me.id.clone(),
        }
    }
    fn job(p: &Plan) -> Job {
        Job {
            id: p.manifest.id.clone(),
            peer: p.peer_id.clone(),
            direction: "send".into(),
            status: "sending".into(),
            done: 0,
            total: p.manifest.entries.iter().map(|e| e.size).sum(),
            error: String::new(),
        }
    }
    async fn settled(e: &Engine, id: &str) {
        for _ in 0..200 {
            if !e.active.lock().unwrap().contains(id) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("job did not settle")
    }
    #[tokio::test]
    async fn tls_folder_bidirectional_and_idempotent_finish() {
        let (root, a, b) = pair().await;
        let src = root.join("资料");
        fs::create_dir_all(src.join("空目录")).unwrap();
        fs::write(src.join("hello.txt"), "你好，CrossDrop").unwrap();
        fs::write(src.join("zero"), []).unwrap();
        fs::write(src.join("binary"), vec![42; CHUNK * 2 + 17]).unwrap();
        let p = plan(vec![src.display().to_string()], &b);
        let mut j = job(&p);
        a.send_plan(&p, &mut j).await.unwrap();
        settled(&b, &j.id).await;
        let result = b.download.join(&p.manifest.id).join("资料");
        assert_eq!(
            fs::read(result.join("hello.txt")).unwrap(),
            "你好，CrossDrop".as_bytes()
        );
        assert!(result.join("空目录").is_dir());
        assert_eq!(fs::metadata(result.join("zero")).unwrap().len(), 0);
        assert_eq!(
            hash_file(&result.join("binary")).unwrap(),
            hash_file(&src.join("binary")).unwrap()
        );
        // A confirmation retry does not need the source after the receiver has all bytes.
        fs::remove_dir_all(&src).unwrap();
        a.send_plan(&p, &mut job(&p)).await.unwrap();
        settled(&b, &p.manifest.id).await;
        let back = plan(vec![result.display().to_string()], &a);
        b.send_plan(&back, &mut job(&back)).await.unwrap();
        assert_eq!(
            hash_file(&a.download.join(&back.manifest.id).join("资料/binary")).unwrap(),
            hash_file(&result.join("binary")).unwrap()
        );
        let _ = fs::remove_dir_all(root);
    }
    #[tokio::test]
    async fn lost_completion_ack_keeps_receiver_complete() {
        let root = std::env::temp_dir().join(format!("crossdrop-test-{}", uuid::Uuid::new_v4()));
        let b = Engine::prepare(root.join("b"), root.join("b-downloads"), "B".into(), 0).unwrap();
        let source = root.join("empty.txt");
        fs::write(&source, []).unwrap();
        let plan = plan(vec![source.display().to_string()], &b);
        let mut receiving = Job {
            peer: "test-sender".into(),
            direction: "receive".into(),
            status: "receiving".into(),
            ..job(&plan)
        };
        let (mut receiver, mut sender) = tokio::io::duplex(1024);
        let (received, ()) = tokio::join!(
            b.receive(&mut receiver, &plan.manifest, &mut receiving),
            async move {
                assert!(matches!(
                    read_msg(&mut sender).await.unwrap(),
                    Message::Ready { .. }
                ));
                write_msg(&mut sender, &Message::Finish).await.unwrap();
                drop(sender);
            }
        );
        received.unwrap();
        assert!(b.download.join(&receiving.id).join("empty.txt").is_file());
        assert_eq!(b.store.jobs().unwrap()[0].status, "complete");
        let _ = fs::remove_dir_all(root);
    }
    #[tokio::test]
    async fn partial_resume_and_corruption_recovery() {
        let (root, a, b) = pair().await;
        let src = root.join("large.bin");
        fs::write(&src, vec![63; CHUNK * 3 + 123]).unwrap();
        let p = plan(vec![src.display().to_string()], &b);
        let staging = b.download.join(format!(".partial-{}", p.manifest.id));
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("large.bin"), vec![63; CHUNK]).unwrap();
        let mut j = job(&p);
        a.send_plan(&p, &mut j).await.unwrap();
        assert_eq!(j.done, j.total);
        settled(&b, &j.id).await;
        assert_eq!(
            hash_file(&b.download.join(&j.id).join("large.bin")).unwrap(),
            hash_file(&src).unwrap()
        );
        let corrupt = plan(vec![src.display().to_string()], &b);
        let dir = b.download.join(format!(".partial-{}", corrupt.manifest.id));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("large.bin"), vec![0; CHUNK]).unwrap();
        let err = a.send_plan(&corrupt, &mut job(&corrupt)).await.unwrap_err();
        assert!(err.to_string().contains("BLAKE3"));
        settled(&b, &corrupt.manifest.id).await;
        assert_eq!(fs::metadata(dir.join("large.bin")).unwrap().len(), 0);
        a.send_plan(&corrupt, &mut job(&corrupt)).await.unwrap();
        let _ = fs::remove_dir_all(root);
    }
    #[tokio::test]
    async fn untrusted_and_changed_identity_rejected() {
        let (root, a, b) = pair().await;
        let src = root.join("secret");
        fs::write(&src, b"private").unwrap();
        let p = plan(vec![src.display().to_string()], &b);
        b.store.forget(&a.me.id).unwrap();
        assert!(a.send_plan(&p, &mut job(&p)).await.is_err());
        assert!(!b.download.join(&p.manifest.id).exists());
        let mut fake = b.me.clone();
        fake.cert = a.me.cert.clone();
        a.peers.lock().unwrap().insert(b.me.id.clone(), fake);
        assert!(a
            .send_plan(&p, &mut job(&p))
            .await
            .unwrap_err()
            .to_string()
            .contains("身份已变化"));
        let _ = fs::remove_dir_all(root);
    }
    #[tokio::test]
    async fn wrong_tls_certificate_rejected() {
        let (root, a, b) = pair().await;
        let source = root.join("secret");
        fs::write(&source, b"secret").unwrap();
        let p = plan(vec![source.display().to_string()], &b);
        let mut wrong = b.me.clone();
        wrong.address = "127.0.0.1".into();
        wrong.cert = a.me.cert.clone();
        a.store.trust(&wrong).unwrap();
        assert!(a.send_plan(&p, &mut job(&p)).await.is_err());
        assert!(!b.download.join(&p.manifest.id).exists());
        let _ = fs::remove_dir_all(root);
    }
    #[tokio::test]
    async fn pause_and_restart_resume_from_durable_offset() {
        let (root, a, b) = pair().await;
        let src = root.join("pause.bin");
        fs::write(&src, vec![7; CHUNK * 64]).unwrap();
        let id = a
            .clone()
            .send(b.me.id.clone(), vec![src.display().to_string()])
            .await
            .unwrap();
        let mut observed = 0;
        for _ in 0..1000 {
            if let Some(j) = b.store.jobs().unwrap().into_iter().find(|j| j.id == id) {
                if j.done >= CHUNK as u64 {
                    observed = j.done;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(observed > 0);
        a.pause(id.clone());
        settled(&a, &id).await;
        settled(&b, &id).await;
        let paused = a
            .store
            .jobs()
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        assert_eq!(paused.status, "paused");
        assert!(paused.done > 0 && paused.done < paused.total);
        let restarted = Engine::new(root.join("a"), root.join("a-downloads"), "A".into())
            .await
            .unwrap();
        assert_eq!(restarted.me.id, a.me.id);
        assert_eq!(restarted.snapshot().unwrap().trusted.len(), 1);
        restarted.clone().resume(id.clone()).unwrap();
        settled(&restarted, &id).await;
        settled(&b, &id).await;
        let complete = restarted
            .store
            .jobs()
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        assert_eq!(complete.status, "complete");
        assert_eq!(
            hash_file(&b.download.join(&id).join("pause.bin")).unwrap(),
            hash_file(&src).unwrap()
        );
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn authentication_is_bound_to_both_devices() {
        assert_ne!(
            auth_transcript("nonce", "a", "b"),
            auth_transcript("nonce", "a", "c")
        );
        let key = SigningKey::generate(&mut OsRng);
        let sig = key.sign(auth_transcript("nonce", "a", "b").as_bytes());
        assert!(key
            .verifying_key()
            .verify(auth_transcript("nonce", "a", "c").as_bytes(), &sig)
            .is_err());
    }
    #[tokio::test]
    async fn oversized_frame_rejected_before_allocation() {
        let (mut a, mut b) = tokio::io::duplex(8);
        a.write_u32(17 * 1024 * 1024).await.unwrap();
        assert!(read_msg(&mut b)
            .await
            .unwrap_err()
            .to_string()
            .contains("消息过大"));
    }
}
