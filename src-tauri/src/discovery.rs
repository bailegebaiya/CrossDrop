use crate::{engine::Engine, model::*, storage::write_json};
use anyhow::{Context, Result};
use mdns_sd::{DaemonStatus, Error as MdnsError, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);

pub struct Discovery {
    engine: Arc<Engine>,
    preference: PathBuf,
    enabled: bool,
    running: Option<RunningDiscovery>,
}

impl Discovery {
    pub fn load(engine: Arc<Engine>) -> Self {
        let preference = engine.store.root.join("discovery-enabled.json");
        let mut discovery = Self {
            engine,
            preference,
            enabled: false,
            running: None,
        };
        if let Err(error) = discovery.restore() {
            discovery.set_error(&error.to_string());
        }
        discovery
    }

    fn restore(&mut self) -> Result<()> {
        self.enabled = read_preference(&self.preference)?;
        if self.enabled {
            self.running = Some(RunningDiscovery::start(self.engine.clone())?);
        }
        Ok(())
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            if self.running.is_none() {
                let running = RunningDiscovery::start(self.engine.clone())?;
                if let Err(error) = self.save_preference(true) {
                    let _ = running.stop(&self.engine);
                    return Err(error);
                }
                self.running = Some(running);
            }
        } else {
            self.save_preference(false)?;
            self.shutdown()?;
        }
        self.set_error("");
        Ok(())
    }

    fn save_preference(&mut self, enabled: bool) -> Result<()> {
        write_json(&self.preference, &enabled).context("无法保存附近设备发现设置")?;
        self.enabled = enabled;
        Ok(())
    }

    fn set_error(&self, message: &str) {
        *self.engine.discovery_error.lock().unwrap() = message.to_owned();
    }

    pub fn shutdown(&mut self) -> Result<()> {
        if let Some(running) = self.running.take() {
            running.stop(&self.engine)?;
        }
        Ok(())
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn read_preference(path: &Path) -> Result<bool> {
    match fs::read(path) {
        Ok(value) => {
            serde_json::from_slice(&value).context("附近设备发现设置损坏，请重新选择开关状态")
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).context("无法读取附近设备发现设置"),
    }
}

struct RunningDiscovery {
    daemon: ServiceDaemon,
    fullname: String,
    active: Arc<AtomicBool>,
}

impl RunningDiscovery {
    fn start(engine: Arc<Engine>) -> Result<Self> {
        let info = service_info(&engine).context("无法准备本机设备发现信息")?;
        let daemon = ServiceDaemon::new().context("无法启动局域网设备发现")?;
        let discovery = Self {
            daemon,
            fullname: info.get_fullname().to_owned(),
            active: Arc::new(AtomicBool::new(true)),
        };
        if let Err(error) = discovery.begin_browsing(engine.clone(), info) {
            let _ = discovery.stop(&engine);
            return Err(error);
        }
        Ok(discovery)
    }

    fn begin_browsing(&self, engine: Arc<Engine>, info: ServiceInfo) -> Result<()> {
        self.daemon.register(info).context("无法广播本机设备")?;
        let events = self.daemon.browse(SERVICE).context("无法搜索附近设备")?;
        let active = self.active.clone();
        thread::Builder::new()
            .name("crossdrop-discovery".into())
            .spawn(move || {
                let mut names = HashMap::new();
                while let Ok(event) = events.recv() {
                    match event {
                        ServiceEvent::ServiceResolved(info) => {
                            let Some(peer) = resolve_peer(&info, &engine.me.id) else {
                                continue;
                            };
                            let mut peers = engine.peers.lock().unwrap();
                            if active.load(Ordering::Relaxed) {
                                names.insert(info.get_fullname().to_owned(), peer.id.clone());
                                peers.insert(peer.id.clone(), peer);
                            }
                        }
                        ServiceEvent::ServiceRemoved(_, name) => {
                            if let Some(id) = names.remove(&name) {
                                let mut peers = engine.peers.lock().unwrap();
                                if active.load(Ordering::Relaxed) {
                                    peers.remove(&id);
                                }
                            }
                        }
                        ServiceEvent::SearchStopped(_) => break,
                        _ => {}
                    }
                }
            })
            .context("无法启动附近设备搜索任务")?;
        Ok(())
    }

    fn stop(&self, engine: &Engine) -> Result<()> {
        {
            // Both signal cancellation and clear under the same lock that guards callbacks.
            // This prevents a queued event from repopulating the list after toggling off.
            let mut peers = engine.peers.lock().unwrap();
            self.active.store(false, Ordering::Relaxed);
            peers.clear();
        }
        let _ = retry_on_busy(|| self.daemon.stop_browse(SERVICE));
        let unregister = retry_on_busy(|| self.daemon.unregister(&self.fullname));
        if let Ok(response) = unregister {
            if response.recv_timeout(RESPONSE_TIMEOUT).is_ok() {
                // mdns-sd 0.13 resends the farewell after 120 ms. Give it time to do so
                // before shutting down the socket, in case the first packet was dropped.
                thread::sleep(Duration::from_millis(150));
            }
        }
        let status = retry_on_busy(|| self.daemon.shutdown()).context("无法停止局域网设备发现")?;
        anyhow::ensure!(
            matches!(
                status.recv_timeout(RESPONSE_TIMEOUT),
                Ok(DaemonStatus::Shutdown)
            ),
            "停止局域网设备发现超时"
        );
        Ok(())
    }
}

fn retry_on_busy<T>(mut command: impl FnMut() -> mdns_sd::Result<T>) -> mdns_sd::Result<T> {
    for _ in 0..3 {
        match command() {
            Err(MdnsError::Again) => thread::sleep(Duration::from_millis(25)),
            result => return result,
        }
    }
    command()
}

fn resolve_peer(info: &ServiceInfo, local_id: &str) -> Option<Peer> {
    let get = |key: &str| info.get_property_val_str(key).unwrap_or_default();
    let id = get("id");
    if id == local_id || id.len() != 64 || get("v") != "1" {
        return None;
    }
    let public_key = get("pk");
    if blake3::hash(public_key.as_bytes()).to_hex().as_str() != id {
        return None;
    }
    let mut addresses: Vec<_> = info
        .get_addresses()
        .iter()
        .filter(|address| address.is_ipv4())
        .map(ToString::to_string)
        .collect();
    addresses.sort();
    addresses.truncate(8);
    Some(Peer {
        id: id.into(),
        name: get("name").into(),
        address: addresses.first()?.clone(),
        addresses,
        port: info.get_port(),
        cert: (0..16).map(|index| get(&format!("cert{index}"))).collect(),
        public_key: public_key.into(),
    })
}

fn service_info(engine: &Engine) -> Result<ServiceInfo> {
    let mut props = HashMap::new();
    props.insert("id".to_string(), engine.me.id.clone());
    props.insert(
        "name".to_string(),
        engine.me.name.chars().take(48).collect(),
    );
    props.insert("pk".to_string(), engine.me.public_key.clone());
    props.insert("v".to_string(), "1".to_string());
    for (i, chunk) in engine.me.cert.as_bytes().chunks(180).enumerate() {
        props.insert(format!("cert{i}"), String::from_utf8(chunk.to_vec())?);
    }
    let instance = format!("crossdrop-{}", &engine.me.id[..16]);
    Ok(ServiceInfo::new(
        SERVICE,
        &instance,
        &format!("{instance}.local."),
        "",
        engine.me.port,
        props,
    )?
    .enable_addr_auto())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_discovery_setting_preserves_existing_default() {
        let root = std::env::temp_dir().join(format!("crossdrop-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let preference = root.join("discovery-enabled.json");
        assert!(read_preference(&preference).unwrap());
        write_json(&preference, &false).unwrap();
        assert!(!read_preference(&preference).unwrap());
        fs::write(&preference, "corrupt").unwrap();
        assert!(read_preference(&preference).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires multicast-capable LAN; run explicitly"]
    async fn live_mdns_two_instances() {
        let root = std::env::temp_dir().join(format!("crossdrop-mdns-{}", uuid::Uuid::new_v4()));
        let a = Engine::new(root.join("a"), root.join("da"), "Discovery A".into())
            .await
            .unwrap();
        let b = Engine::new(root.join("b"), root.join("db"), "Discovery B".into())
            .await
            .unwrap();
        let mut da = Discovery::load(a.clone());
        let db = Discovery::load(b.clone());
        assert!(da.enabled() && db.enabled(), "discovery defaults to on");
        wait_for_peer(&a, &b, true).await;
        wait_for_peer(&b, &a, true).await;
        assert_eq!(
            a.peers.lock().unwrap()[&b.me.id].fingerprint(),
            b.me.fingerprint()
        );

        da.set_enabled(false).unwrap();
        assert!(a.peers.lock().unwrap().is_empty());
        wait_for_peer(&b, &a, false).await;
        drop(da);

        let mut da = Discovery::load(a.clone());
        assert!(!da.enabled(), "disabled preference persists on restart");
        assert!(da.running.is_none());
        assert!(a.peers.lock().unwrap().is_empty());
        da.set_enabled(true).unwrap();
        wait_for_peer(&a, &b, true).await;
        wait_for_peer(&b, &a, true).await;
        assert!(read_preference(&da.preference).unwrap());

        da.shutdown().unwrap();
        wait_for_peer(&b, &a, false).await;
        assert!(read_preference(&da.preference).unwrap());

        drop(da);
        drop(db);
        let _ = fs::remove_dir_all(root);
    }

    async fn wait_for_peer(observer: &Engine, peer: &Engine, visible: bool) {
        for _ in 0..100 {
            if observer.peers.lock().unwrap().contains_key(&peer.me.id) == visible {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("expected {} visibility to be {visible}", peer.me.name);
    }
}
