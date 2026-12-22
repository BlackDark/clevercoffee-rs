//! Networking: WiFi station (home network) and access point (setup portal), two
//! interfaces of one IP stack. The web server listens on both.
//!
//! Without credentials, or when the station cannot connect for
//! [`AP_FALLBACK_AFTER`], the access point `CleverCoffee-XXXX` opens (password
//! [`AP_PASSWORD`]) and the same web UI is reachable at `http://192.168.4.1`.

mod http_socket;
pub mod portal;
pub mod web;

#[cfg(feature = "mqtt")]
pub mod mqtt;

pub mod mdns;

use core::future::Future as _;
use core::net::Ipv4Addr;
use core::task::Poll;

use embassy_futures::select::{Either, select};
use embassy_net::iface::Iface;
use embassy_net::iface::dhcpv4::DhcpConfig;
use embassy_net::tcp::TcpListener;
use embassy_net::wire::{IpAddr, IpCidr, Ipv4Cidr};
use embassy_net::{Runner, Stack, StackStorage, StaticPool};
use embassy_time::{Duration, Instant, Timer};
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config as WifiConfig, Interface, WifiController, ap, ap::AccessPointConfig,
    sta::StationConfig,
};
use heapless::String;
use log::{info, warn};

use crate::shared;

pub const AP_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);
/// The access point's address and the range of its clients.
pub const AP_NETWORK: Ipv4Cidr = Ipv4Cidr::new(AP_IP, 24);
pub const AP_PASSWORD: &str = "CleverCoffee";
pub const AP_FALLBACK_AFTER: Duration = Duration::from_secs(120);
/// Station retries while the access point is open, and none while a client is on it.
/// Each attempt scans every channel and takes the radio off the access point's: at the
/// normal 5 s the portal barely answered (macOS showed a blank portal window).
pub const STATION_RETRY_WITH_AP: Duration = Duration::from_secs(60);

/// Tasks that wait for the home network or the access point: the HTTP workers, WiFi,
/// mDNS and MQTT.
const WAITERS: usize = web::WORKERS + 3;

/// One network: its interface, its state for the tasks that wait for it, and port 80.
pub struct Net {
    pub iface: Iface<'static>,
    state: cc_net::Network<WAITERS>,
    /// Connection requests wait here for an HTTP worker.
    http: cc_net::Turns<TcpListener<'static>, { web::WORKERS }>,
}

impl Net {
    fn new(iface: Iface<'static>) -> Self {
        let mut listener = TcpListener::new(iface.stack()).expect("one listener per interface");
        listener
            .bind_to_iface(Some(iface.handle()))
            .expect("listener is closed");
        listener.listen(80).expect("port 80 is free");
        Self {
            iface,
            state: cc_net::Network::new(),
            http: cc_net::Turns::new(listener),
        }
    }

    pub fn waiter(&self) -> cc_net::Waiter<'_, WAITERS> {
        self.state.waiter().expect("WAITERS covers every task")
    }

    /// UDP sockets that see this network only: both networks share a stack, and the
    /// portal's DHCP server must not answer on the home network.
    pub fn udp(&self) -> edge_nal_embassy::Udp<'static> {
        edge_nal_embassy::Udp::new(self.iface.stack()).bound_to(self.iface.handle())
    }
}

pub struct Networks {
    pub sta: Net,
    pub ap: Net,
}

/// What the WiFi task needs from the config, read once at boot.
pub struct WifiSettings {
    pub ssid: String<32>,
    pub password: String<64>,
    pub hostname: String<32>,
    pub offline: bool,
}

pub fn ap_ssid(mac: [u8; 6]) -> String<32> {
    let mut s = String::new();
    let _ = core::fmt::write(&mut s, format_args!("CleverCoffee-{:02X}{:02X}", mac[4], mac[5]));
    s
}

fn station(w: &WifiSettings) -> StationConfig {
    let auth = if w.password.is_empty() {
        AuthenticationMethodConfig::Open
    } else {
        AuthenticationMethodConfig::Wpa2Personal(w.password.as_str().try_into().unwrap_or_default())
    };
    StationConfig::default()
        .with_ssid(w.ssid.as_str().try_into().unwrap_or_default())
        .with_authentication(auth)
}

fn access_point(ssid: &str) -> AccessPointConfig {
    AccessPointConfig::default()
        .with_ssid(ssid.try_into().unwrap_or_default())
        .with_authentication(AuthenticationMethodConfig::Wpa2Personal(
            AP_PASSWORD.try_into().unwrap_or_default(),
        ))
}

pub fn initial_config(w: &WifiSettings, ap_ssid: &str) -> WifiConfig {
    if w.ssid.is_empty() {
        WifiConfig::AccessPoint(access_point(ap_ssid))
    } else {
        WifiConfig::Station(station(w))
    }
}

macro_rules! mk_static {
    ($t:ty, $val:expr) => {{
        static CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        CELL.uninit().write($val)
    }};
}

/// The largest UDP payload that arrives in one frame (fragments are not reassembled).
/// Receive buffers of servers hold it: a longer datagram than the buffer is an error on
/// xarxa, which ends the edge-net servers. smoltcp dropped it silently.
pub const MAX_DATAGRAM: usize = 1500 - 20 - 8;

/// Packet buffers for both networks, 1.5 KB each. One per frame in flight; the driver
/// keeps one per interface, a UDP socket queues at most four.
const PACKETS: usize = 12;
/// With a Bluetooth scale the heap is 64 KB smaller (ADR 0008).
const PACKETS_WITH_BLE: usize = 8;

/// `N` packet buffers on the heap (reclaimed RAM), once: main RAM has no room.
fn packets<const N: usize>() -> &'static mut StaticPool<1514, N, 4> {
    alloc::boxed::Box::leak(alloc::boxed::Box::new(StaticPool::new()))
}

/// Builds the IP stack with the station and access point interfaces.
pub fn networks(hostname: &str, seed: u64, ble_scale: bool) -> (&'static Networks, Runner<'static>) {
    let storage = mk_static!(StackStorage<'static>, StackStorage::new());
    let (stack, runner) = if ble_scale {
        Stack::new(storage, packets::<PACKETS_WITH_BLE>(), seed)
    } else {
        Stack::new(storage, packets::<PACKETS>(), seed)
    };
    if stack.set_hostname(hostname).is_err() {
        warn!("hostname {hostname} is too long for DHCP");
    }
    let sta = stack
        .add_iface_borrowed(mk_static!(Interface, Interface::station()))
        .expect("room for two interfaces");
    let ap = stack
        .add_iface_borrowed(mk_static!(Interface, Interface::access_point()))
        .expect("room for two interfaces");
    sta.set_dhcpv4(Some(DhcpConfig::default()))
        .expect("WiFi is Ethernet");
    let networks = mk_static!(
        Networks,
        Networks {
            sta: Net::new(sta),
            ap: Net::new(ap),
        }
    );
    (networks, runner)
}

#[embassy_executor::task]
pub async fn net_task(mut runner: Runner<'static>) -> ! {
    runner.run().await
}

/// Publishes the state of a network. The only task that waits on the interface itself:
/// it keeps one waker, and several tasks would wake each other forever (`cc_net`).
///
/// `address` is set while the link is up (access point). While it is down the address
/// would take the packets of a home network that uses the same range.
#[embassy_executor::task(pool_size = 2)]
pub async fn state_task(net: &'static Net, address: Option<Ipv4Cidr>) -> ! {
    let iface = net.iface;
    loop {
        let link_up = iface.is_link_up();
        if let Some(address) = address {
            if !link_up {
                iface.remove_ip_addr(address.address());
            } else if !iface.has_ip_addr(address.address())
                && let Err(e) = iface.add_ip_addr(IpCidr::V4(address))
            {
                warn!("net: {address}: {e:?}");
            }
        }
        let generation = iface.config_generation();
        let ip = iface.ip_addrs().iter().find_map(|a| match a.cidr.address() {
            IpAddr::V4(ip) if link_up => Some(ip),
            _ => None,
        });
        net.state.publish(cc_net::State { link_up, ip });
        let mut link = core::pin::pin!(async {
            if link_up {
                iface.wait_link_down().await;
            } else {
                iface.wait_link_up().await;
            }
        });
        // The interface wakes this task for the link and for its addresses.
        core::future::poll_fn(|cx| {
            if link.as_mut().poll(cx).is_ready() || iface.config_generation() != generation {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

/// Keeps the station connected; opens the access point when needed.
#[embassy_executor::task]
pub async fn wifi_task(
    mut controller: WifiController<'static>,
    w: WifiSettings,
    ap_name: String<32>,
    sta: &'static Net,
) {
    if w.ssid.is_empty() || w.offline {
        info!("wifi: no network configured, access point {ap_name} open");
        shared::with(|s| s.net.ap_active = true);
        // Dropping the controller stops the driver, and with it the access point.
        core::future::pending::<()>().await;
    }
    let mut sta = sta.waiter();
    let mut ap_open = false;
    let mut ap_clients = 0u8;
    let mut failing_since = embassy_time::Instant::now();
    loop {
        match controller.connect_async().await {
            Ok(_) => {
                info!("wifi: connected to {}", w.ssid);
                let ip = sta.ip().await;
                info!("wifi: address {ip}");
                shared::with(|s| {
                    s.net.wifi_connected = true;
                    s.net.ip = ip.octets();
                });
                if ap_open {
                    restart_when_idle().await;
                }
                // Refresh the RSSI until the link drops.
                loop {
                    let rssi = controller.rssi().unwrap_or(-100);
                    shared::with(|s| {
                        s.net.rssi = rssi.clamp(-128, 0) as i8;
                        s.live.wifi_rssi = s.net.rssi;
                        s.live.wifi_connected = true;
                    });
                    match select(
                        controller.wait_for_disconnect_async(),
                        Timer::after(Duration::from_secs(5)),
                    )
                    .await
                    {
                        Either::First(_) => break,
                        Either::Second(()) => {}
                    }
                }
                warn!("wifi: disconnected");
                shared::with(|s| {
                    s.net.wifi_connected = false;
                    s.net.reconnects += 1;
                    s.live.wifi_connected = false;
                });
                failing_since = embassy_time::Instant::now();
            }
            Err(e) => {
                warn!("wifi: connect failed: {e:?}");
                if !ap_open && failing_since.elapsed() > AP_FALLBACK_AFTER {
                    info!("wifi: opening access point {ap_name}");
                    let cfg = WifiConfig::AccessPointStation(station(&w), access_point(&ap_name));
                    if controller.set_config(&cfg).is_ok() {
                        ap_open = true;
                        shared::with(|s| s.net.ap_active = true);
                    }
                }
                if ap_open {
                    wait_for_station_retry(&controller, &mut ap_clients).await;
                } else {
                    Timer::after(Duration::from_secs(5)).await;
                }
            }
        }
    }
}

/// The home network is back while the fallback access point is open. A restart
/// closes the access point (its password is printed in the docs) and brings the
/// device back to one network, which the HTTP workers rely on (`web::task`).
/// It waits until no shot, steam or hot water is running.
async fn restart_when_idle() -> ! {
    info!("wifi: home network back, restarting once the machine is idle to close the access point");
    loop {
        if shared::with(|s| s.machine.status(&s.cfg).idle_for_restart()) {
            shared::RESTART.signal(shared::RestartKind::Plain);
            core::future::pending::<()>().await;
        }
        Timer::after(Duration::from_secs(1)).await;
    }
}

/// Waits [`STATION_RETRY_WITH_AP`], and on while a client is on the access point.
/// Clients that join during a connect attempt are missed; they get the 60 s retries.
async fn wait_for_station_retry(controller: &WifiController<'static>, clients: &mut u8) {
    let mut until = Instant::now() + STATION_RETRY_WITH_AP;
    loop {
        match select(
            Timer::at(until),
            controller.wait_for_access_point_connected_event_async(),
        )
        .await
        {
            Either::First(()) if *clients == 0 => return,
            Either::First(()) => until = Instant::now() + STATION_RETRY_WITH_AP,
            Either::Second(Ok(ap::EventInfo::Connected(_))) => *clients = clients.saturating_add(1),
            Either::Second(Ok(ap::EventInfo::Disconnected(_))) => *clients = clients.saturating_sub(1),
            Either::Second(Err(_)) => {}
        }
    }
}
