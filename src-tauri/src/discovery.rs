use crate::{engine::Engine, model::*};
use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{collections::HashMap, sync::Arc};
pub fn start(engine: Arc<Engine>) -> Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new()?;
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
    let info = ServiceInfo::new(
        SERVICE,
        &instance,
        &format!("{instance}.local."),
        "",
        engine.me.port,
        props,
    )?
    .enable_addr_auto();
    daemon.register(info)?;
    let events = daemon.browse(SERVICE)?;
    std::thread::spawn(move || {
        let mut names = HashMap::new();
        while let Ok(event) = events.recv() {
            match event {
                ServiceEvent::ServiceResolved(info) => {
                    let get = |key: &str| info.get_property_val_str(key).unwrap_or("").to_string();
                    let id = get("id");
                    if id == engine.me.id || id.len() != 64 || get("v") != "1" {
                        continue;
                    }
                    let mut addresses: Vec<String> = info
                        .get_addresses()
                        .iter()
                        .filter(|a| a.is_ipv4())
                        .map(ToString::to_string)
                        .collect();
                    addresses.sort();
                    addresses.truncate(8);
                    let Some(address) = addresses.first().cloned() else {
                        continue;
                    };
                    let cert = (0..16)
                        .map(|i| get(&format!("cert{i}")))
                        .collect::<String>();
                    let public_key = get("pk");
                    if blake3::hash(public_key.as_bytes()).to_hex().to_string() != id {
                        continue;
                    }
                    let peer = Peer {
                        id: id.clone(),
                        name: get("name"),
                        address,
                        addresses,
                        port: info.get_port(),
                        cert,
                        public_key,
                    };
                    names.insert(info.get_fullname().to_string(), id.clone());
                    engine.peers.lock().unwrap().insert(id, peer);
                }
                ServiceEvent::ServiceRemoved(_, name) => {
                    if let Some(id) = names.remove(&name) {
                        engine.peers.lock().unwrap().remove(&id);
                    }
                }
                _ => {}
            }
        }
    });
    Ok(daemon)
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let da = start(a.clone()).unwrap();
        let db = start(b.clone()).unwrap();
        let mut found = false;
        for _ in 0..100 {
            if a.peers.lock().unwrap().contains_key(&b.me.id)
                && b.peers.lock().unwrap().contains_key(&a.me.id)
            {
                found = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let _ = da.shutdown();
        let _ = db.shutdown();
        assert!(found, "multicast discovery failed on this network");
        assert_eq!(
            a.peers.lock().unwrap()[&b.me.id].fingerprint(),
            b.me.fingerprint()
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
