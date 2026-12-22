//! The web server: [`cc_web::Api`] over the device's shared state.

use cc_api::Live;
use cc_core::history::History;
use cc_core::{Command, Config, Event, Reply, Status};
use cc_web::{Asset, Backend, OtaError, OtaStatus};
use embassy_futures::select::{Either, select};
use embassy_net::tcp::{AcceptError, TcpSocket};
use embassy_time::{Duration, Timer};

use super::http_socket::{EmbassyTimer, HttpSocket};
use super::{Net, Networks};
use crate::shared::{self, RestartKind};
use log::{debug, warn};

use crate::{ota, ui_assets};

pub struct Device;

/// Bytes the heap can still hand out (read before the shared-state lock is taken).
fn free_heap() -> u32 {
    let heap = esp_alloc::HEAP.stats();
    (heap.size - heap.current_usage) as u32
}

/// The live values with the allocator's and stack monitor's figures; `s` is held.
fn live_of(s: &shared::Shared, free_heap: u32) -> Live {
    Live {
        mqtt_connected: s.net.mqtt_connected,
        free_heap,
        min_free_heap: shared::MIN_FREE_HEAP.load(core::sync::atomic::Ordering::Relaxed),
        min_free_stack: crate::stackmon::last(),
        wifi_reconnects: s.net.reconnects,
        ..s.live
    }
}

impl Backend for Device {
    fn read<R>(&self, f: impl FnOnce(&Config, &Status, &Live) -> R) -> R {
        let free_heap = free_heap();
        shared::with(|s| {
            let st = s.machine.status(&s.cfg);
            let live = live_of(s, free_heap);
            f(&s.cfg, &st, &live)
        })
    }

    fn live(&self) -> Live {
        let free_heap = free_heap();
        shared::with(|s| live_of(s, free_heap))
    }

    fn history<R>(&self, f: impl FnOnce(&History) -> R) -> R {
        shared::with(|s| f(&s.history))
    }

    fn load_metrics(&self, live: &mut Live) {
        crate::metrics::fill(live);
    }

    fn logs(&self, since: u64) -> Option<(u64, alloc::vec::Vec<u8>)> {
        crate::logbuf::read_since(since)
    }

    fn command(&self, cmd: Command) -> Reply {
        let (reply, events) = shared::with(|s| {
            let mut ev = cc_core::machine::Events::new();
            let r = s.machine.command(cmd, &mut s.cfg, &mut ev);
            (r, ev)
        });
        dispatch(&events);
        reply
    }

    fn update_config(&self, f: &mut dyn FnMut(&mut Config) -> bool) {
        let changed = shared::with(|s| {
            let changed = f(&mut s.cfg);
            if changed {
                let mut ev = cc_core::machine::Events::new();
                s.machine.command(Command::ConfigUpdated, &mut s.cfg, &mut ev);
                s.config_dirty = true;
                log::set_max_level(crate::level_filter(s.cfg.system_log_level));
            }
            changed
        });
        if changed {
            shared::PERSIST.signal(());
        }
    }

    fn restart(&self) {
        shared::RESTART.signal(RestartKind::Plain);
    }

    fn factory_reset(&self) {
        shared::RESTART.signal(RestartKind::FactoryReset);
    }

    fn wifi_reset(&self) {
        shared::RESTART.signal(RestartKind::WifiReset);
    }

    fn asset(&self, path: &str) -> Option<Asset> {
        ui_assets::ASSETS
            .iter()
            .find(|(p, ..)| *p == path)
            .map(|&(p, bytes, content_type, gzip)| Asset {
                bytes,
                content_type,
                gzip,
                // Vite puts a content hash into every file name under assets/.
                immutable: p.starts_with("assets/"),
            })
    }

    async fn sleep_ms(&self, ms: u64) {
        Timer::after(Duration::from_millis(ms)).await;
    }

    fn heap_free(&self) -> usize {
        esp_alloc::HEAP.free()
    }

    fn deadline(&self, ms: u64) -> core::pin::Pin<alloc::boxed::Box<dyn core::future::Future<Output = ()>>> {
        alloc::boxed::Box::pin(Timer::after(Duration::from_millis(ms)))
    }

    fn ota_status(&self) -> OtaStatus {
        ota::status()
    }

    fn ota_begin(&self) -> Result<(), OtaError> {
        ota::begin()
    }

    async fn ota_write(&self, data: &[u8]) -> Result<(), OtaError> {
        ota::write(data).await
    }

    async fn ota_finish(&self) -> Result<(), OtaError> {
        ota::finish().await
    }

    fn ota_abort(&self, err: OtaError) {
        ota::abort(err);
    }

    #[cfg(feature = "bench")]
    fn debug_hang(&self) {
        crate::control::HANG.signal(());
    }
}

/// Side effects of a command (persisting, scale tare).
fn dispatch(events: &[Event]) {
    for e in events {
        match e {
            Event::ConfigChanged | Event::ShotCounterChanged => shared::PERSIST.signal(()),
            Event::Scale(cc_core::scale::ScaleAction::BluetoothTare) => shared::SCALE_TARE.signal(()),
            Event::StateChanged { .. } | Event::Reboot => {}
        }
    }
}

static DEVICE: Device = Device;

/// picoserve's defaults, but 5 s instead of 1 s to write a piece of a response: one
/// lost packet costs about a second of TCP retransmission, and a write timeout ends
/// the connection with a RST (seen under parallel downloads on the bench).
static CONFIG: picoserve::Config = picoserve::Config::new(picoserve::Timeouts {
    start_read_request: picoserve::time::Duration::from_secs(5),
    persistent_start_read_request: picoserve::time::Duration::from_secs(1),
    read_request: picoserve::time::Duration::from_secs(3),
    write: picoserve::time::Duration::from_secs(5),
})
.close_connection_after_response();

/// HTTP workers, shared by the home network and the access point: a boot runs one of
/// them at a time (the device restarts when the home network comes back after the
/// fallback, `net::wifi_task`). Each UI tab holds one for its event stream; a
/// connection that finds every worker busy waits in the listener's queue (ADR 0008).
pub const WORKERS: usize = 4;
/// With a Bluetooth scale the controller keeps its 64 KB and the heap is that much
/// smaller: two workers (ADR 0008).
const WORKERS_WITH_BLE: usize = 2;
/// Event streams (one per open UI tab) may hold at most half the workers; the rest
/// stay free for page loads and API calls.
static STREAMS: cc_web::StreamSlots = cc_web::StreamSlots::new(WORKERS / 2);
static STREAMS_WITH_BLE: cc_web::StreamSlots = cc_web::StreamSlots::new(WORKERS_WITH_BLE / 2);

/// The HTTP workers' share of RAM.
pub struct Pool {
    pub workers: usize,
    pub streams: &'static cc_web::StreamSlots,
    /// TCP send buffer per worker: what goes out per round trip. 1.5 KB took 0.4 s for
    /// the 21 KB parameter list, 4 KB 0.19 s; with a Bluetooth scale the heap has no
    /// 10 KB to spare.
    pub tx_buf: usize,
}

pub fn pool(ble_scale: bool) -> Pool {
    if ble_scale {
        Pool {
            workers: WORKERS_WITH_BLE,
            streams: &STREAMS_WITH_BLE,
            tx_buf: 1536,
        }
    } else {
        Pool {
            workers: WORKERS,
            streams: &STREAMS,
            tx_buf: 4096,
        }
    }
}

/// The TCP receive buffer is the window a client may send without waiting: 1 KB held a
/// firmware upload to 35–45 KB/s (one window per round trip).
const RX_BUF: usize = 2048;
const HTTP_BUF: usize = 2048;

/// Serves the home network if its link is up, else the access point, else whichever
/// comes up first; again after every connection.
#[embassy_executor::task(pool_size = WORKERS)]
pub async fn task(id: usize, nets: &'static Networks, pool: &'static Pool) -> ! {
    let mut sta = nets.sta.waiter();
    let mut ap = nets.ap.waiter();
    // Buffers only once a network is up.
    select(sta.link_up(), ap.link_up()).await;
    let app = cc_web::Api::new(&DEVICE, pool.streams).router();
    // Socket and request buffers on the heap (reclaimed RAM), not in the static task
    // pool: main RAM is short once Bluetooth reserves its 64 KB.
    let mut rx = alloc::vec![0; RX_BUF];
    let mut tx = alloc::vec![0; pool.tx_buf];
    let mut http = alloc::vec![0; HTTP_BUF];
    loop {
        let (net, link) = if sta.is_link_up() {
            (&nets.sta, &mut sta)
        } else if ap.is_link_up() {
            (&nets.ap, &mut ap)
        } else {
            select(sta.link_up(), ap.link_up()).await;
            continue;
        };
        // Waiting on a network that goes away (the home network drops, the fallback
        // opens the access point) would hold this worker forever.
        let accepted = select(accept(net, &mut rx, &mut tx), link.link_down()).await;
        let mut socket = match accepted {
            Either::First(Ok(socket)) => socket,
            // The client gave up during the handshake.
            Either::First(Err(AcceptError::ConnectionReset)) | Either::Second(()) => continue,
            Either::First(Err(e)) => {
                warn!("http {id}: accept: {e:?}");
                // Not a busy loop if the error persists.
                Timer::after(Duration::from_millis(100)).await;
                continue;
            }
        };
        socket.set_keep_alive(Some(Duration::from_secs(30)));
        socket.set_timeout(Some(Duration::from_secs(45)));
        if let Err(e) = picoserve::Server::custom(&app, EmbassyTimer, &CONFIG, &mut http)
            .serve(HttpSocket(socket))
            .await
        {
            debug!("http {id}: {e:?}");
        }
    }
}

/// The next connection of `net`, once it is this worker's turn.
async fn accept<'a>(
    net: &'static Net,
    rx: &'a mut [u8],
    tx: &'a mut [u8],
) -> Result<TcpSocket<'a, 'static>, AcceptError> {
    let request = {
        let mut turn = net.http.turn().await.ok_or(AcceptError::InvalidState)?;
        turn.resource.accept().await?
    };
    let mut socket = TcpSocket::new(net.iface.stack(), rx, tx).map_err(|_| AcceptError::InvalidState)?;
    // A client that vanishes mid-handshake would hold the worker in SYN-RECEIVED; the
    // SYN-ACK is retransmitted after 1 s, so 3 s covers a lost one.
    socket.set_timeout(Some(Duration::from_secs(3)));
    socket.accept(request).await?;
    Ok(socket)
}
