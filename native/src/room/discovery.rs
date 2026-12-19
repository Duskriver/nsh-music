//! Advertises and discovers a playback device on the attached LAN.

use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr, SocketAddrV6},
    sync::Arc,
    time::Duration,
};

use mdns_sd::{ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio_util::sync::CancellationToken;

use super::{
    Group,
    client::dial,
    protocol::{MAX_DEVICES, VERSION},
    valid_name, valid_token,
};

pub(crate) const SERVICE_TYPE: &str = "_nsh-music._tcp.local.";

struct Mdns {
    daemon: ServiceDaemon,
    #[cfg(target_os = "android")]
    _lock: crate::android::MulticastLock,
}

impl Drop for Mdns {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

pub(crate) fn start(group: Arc<Group>, port: u16) {
    // Discovery can fail while Wi-Fi is coming up. Keep the listener, player
    // and established links alive while recreating only the mDNS daemon.
    tokio::spawn(async move {
        let mut delay = 1;
        while !group.closed.is_cancelled() {
            let Err(error) = discover(&group, port, &mut delay).await else {
                break;
            };
            log::warn!("LAN discovery: {error}");
            group
                .state
                .send_modify(|state| state.error = Some(format!("ROOM_DISCOVERY: {error}")));
            tokio::select! {
                _ = group.closed.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
            }
            delay = (delay * 2).min(30);
        }
    });
}

async fn discover(group: &Arc<Group>, port: u16, delay: &mut u64) -> Result<(), String> {
    let mdns = Mdns {
        #[cfg(target_os = "android")]
        _lock: crate::android::MulticastLock::acquire().map_err(|err| err.to_string())?,
        daemon: ServiceDaemon::new().map_err(|err| err.to_string())?,
    };
    let daemon = &mdns.daemon;
    let mut name = group.name.subscribe();
    let fullname = advertise(daemon, &group.key.id, &name.borrow_and_update(), port)?;
    let mut events = daemon.browse(SERVICE_TYPE).map_err(|err| err.to_string())?;
    group
        .state
        .send_if_modified(|state| state.error.take().is_some());
    let mut peers = BTreeMap::<String, (Vec<SocketAddr>, CancellationToken)>::new();
    let scan = group.closed.child_token();
    let _cancel = scan.clone().drop_guard();
    // mDNS normally backs off for minutes. A phone may have missed all the
    // initial queries while the Wi-Fi interface or multicast lock was settling.
    let refresh = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(refresh);
    loop {
        tokio::select! {
            _ = group.closed.cancelled() => break,
            Ok(()) = name.changed() => {
                advertise(daemon, &group.key.id, &name.borrow_and_update(), port)?;
            }
            _ = &mut refresh => {
                *delay = 1;
                if group.state.borrow().devices.len() == 1 {
                    advertise(daemon, &group.key.id, &name.borrow_and_update(), port)?;
                    // mdns-sd replaces the existing subscription for this type.
                    events = daemon.browse(SERVICE_TYPE).map_err(|err| err.to_string())?;
                }
                refresh.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(20));
            }
            event = events.recv_async() => match event {
                Ok(ServiceEvent::ServiceResolved(service)) => {
                    let Some((id, addresses)) = endpoints(&service) else { continue };
                    if id == group.key.id { continue; }
                    let fullname = service.get_fullname().to_owned();
                    if peers.get(&fullname).is_some_and(|(known, _)| *known == addresses) { continue; }
                    if let Some((_, previous)) = peers.remove(&fullname) {
                        previous.cancel();
                    } else if peers.len() >= MAX_DEVICES - 1 {
                        continue;
                    }
                    let stop = scan.child_token();
                    peers.insert(fullname, (addresses.clone(), stop.clone()));
                    tokio::spawn(reconnect(Arc::clone(group), port, id, addresses, stop));
                }
                Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                    if let Some((_, stop)) = peers.remove(&fullname) { stop.cancel(); }
                }
                Ok(ServiceEvent::SearchStopped(_)) | Err(_) => {
                    return Err("局域网发现已停止".into());
                }
                _ => {}
            }
        }
    }
    if let Ok(done) = daemon.unregister(&fullname) {
        let _ = tokio::time::timeout(Duration::from_millis(300), done.recv_async()).await;
    }
    Ok(())
}

fn advertise(daemon: &ServiceDaemon, id: &str, name: &str, port: u16) -> Result<String, String> {
    let version = VERSION.to_string();
    let record = ServiceInfo::new(
        SERVICE_TYPE,
        id,
        &format!("nsh-music-{}.local.", id.replace('_', "-")),
        "",
        port,
        &[
            ("deviceId", id),
            ("deviceName", name),
            ("version", version.as_str()),
        ][..],
    )
    .map_err(|err| format!("ROOM_ADVERTISE: {err}"))?
    .enable_addr_auto();
    let fullname = record.get_fullname().to_owned();
    daemon
        .register(record)
        .map_err(|err| format!("ROOM_ADVERTISE: {err}"))?;
    Ok(fullname)
}

pub(super) async fn reconnect(
    group: Arc<Group>,
    port: u16,
    id: String,
    addresses: Vec<SocketAddr>,
    stop: CancellationToken,
) {
    let mut state = group.state.subscribe();
    let missing =
        |state: &super::RoomState| !state.devices.iter().any(|device| device.device_id == id);
    // Give the smaller id the first attempt. If only the other device heard
    // the advertisement, let it initiate instead of waiting forever.
    let fallback = group.key.id > id;
    loop {
        tokio::select! {
            _ = stop.cancelled() => return,
            result = state.wait_for(missing) => if result.is_err() { return; },
        }
        if fallback {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
            }
        }
        for &address in &addresses {
            if stop.is_cancelled() || !missing(&state.borrow()) {
                break;
            }
            if on_link(address.ip()) {
                dial(Arc::clone(&group), port, &id, address, &stop).await;
            }
        }
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(600)) => {}
        }
    }
}

pub(crate) fn endpoints(service: &ResolvedService) -> Option<(String, Vec<SocketAddr>)> {
    if service
        .get_property_val_str("version")?
        .parse::<u8>()
        .ok()?
        != VERSION
        || service.get_port() == 0
    {
        return None;
    }
    let id = service.get_property_val_str("deviceId")?.to_owned();
    if !valid_token(&id, 22)
        || valid_name(service.get_property_val_str("deviceName")?.to_owned()).is_err()
    {
        return None;
    }
    let mut addresses: Vec<_> = service
        .get_addresses()
        .iter()
        .filter_map(|address| {
            let ip = address.to_ip_addr();
            if ip.is_unspecified() || ip.is_multicast() {
                return None;
            }
            match address {
                ScopedIp::V6(v6) if v6.addr().is_unicast_link_local() => {
                    let index = v6.scope_id().index;
                    (index != 0).then(|| {
                        SocketAddr::V6(SocketAddrV6::new(*v6.addr(), service.get_port(), 0, index))
                    })
                }
                _ => Some(SocketAddr::new(ip, service.get_port())),
            }
        })
        .collect();
    addresses.sort_unstable();
    addresses.dedup();
    (!addresses.is_empty()).then_some((id, addresses))
}

pub(crate) fn on_link(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    if ip.is_loopback() || matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local()) {
        return true;
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    if_addrs::get_if_addrs().is_ok_and(|interfaces| {
        interfaces
            .into_iter()
            .any(|interface| match (ip, interface.addr) {
                (IpAddr::V4(ip), if_addrs::IfAddr::V4(local)) => {
                    let mask = u32::from(local.netmask);
                    mask != 0 && u32::from(ip) & mask == u32::from(local.ip) & mask
                }
                (IpAddr::V6(ip), if_addrs::IfAddr::V6(local)) => {
                    let mask = u128::from(local.netmask);
                    mask != 0 && u128::from(ip) & mask == u128::from(local.ip) & mask
                }
                _ => false,
            })
    })
}
