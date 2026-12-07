use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use btleplug::api::{
    Central, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use rand::RngCore;
use serde::Serialize;
use thiserror::Error;
use tokio::sync::broadcast;
use tokio::time;
use tracing::{debug, info, warn};

use crate::img::BinaryImage;
use crate::protocol::catprinter;
use crate::protocol::tronic::{self, PrinterStatus, TronicEvent};

const SCAN_TIMEOUT: Duration = Duration::from_secs(6);
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const PRINT_DONE_TIMEOUT: Duration = Duration::from_secs(60);
const TRONIC_PACKET_INTERVAL: Duration = Duration::from_millis(3);
const CATPRINTER_CHUNK_INTERVAL: Duration = Duration::from_millis(20);
const CATPRINTER_CHUNK_SIZE: usize = 100;

#[derive(Debug, Error)]
pub enum BleError {
    #[error("BLE error: {0}")]
    Btleplug(#[from] btleplug::Error),
    #[error("no Bluetooth adapter found")]
    NoAdapter,
    #[error("printer not found; make sure it is turned on and in range")]
    PrinterNotFound,
    #[error("printer does not expose a supported service (ffe6 or ae30/af30)")]
    UnsupportedPrinter,
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("authentication failed: {0}")]
    AuthFailed(String),
    #[error("image produced zero print packets")]
    EmptyImage,
    #[error("print cancelled by user")]
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredPrinter {
    pub id: String,
    pub name: String,
    pub address: String,
    pub rssi: Option<i16>,
    pub protocol: String,
}

#[derive(Debug, Clone)]
pub struct PrintOptions {
    pub device: Option<String>,
    pub energy: u16,
    pub density: Option<u8>,
    pub feed: u8,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self {
            device: None,
            energy: 0xffff,
            density: None,
            feed: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PrintReport {
    pub device_name: String,
    pub device_id: String,
    pub protocol: String,
    pub width: usize,
    pub height: usize,
    pub packets: usize,
    pub bytes_sent: usize,
    pub status: Option<PrinterStatus>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PrintEvent {
    Stage {
        stage: String,
        message: String,
    },
    Status {
        status: PrinterStatus,
    },
    Progress {
        sent: usize,
        done: usize,
        total: usize,
    },
    Completed {
        report: PrintReport,
    },
    Cancelled {
        message: String,
    },
    Error {
        message: String,
    },
}

fn emit(tx: &Option<broadcast::Sender<PrintEvent>>, ev: PrintEvent) {
    if let Some(sender) = tx {
        let _ = sender.send(ev);
    }
}

async fn get_adapter() -> Result<Adapter, BleError> {
    let manager = Manager::new().await?;
    let adapters = manager.adapters().await?;
    adapters.into_iter().next().ok_or(BleError::NoAdapter)
}

fn detect_protocol_from_props(name: Option<&str>, services: &[uuid::Uuid]) -> Option<&'static str> {
    if services.contains(&tronic::SERVICE_UUID) || name.is_some_and(tronic::is_tronic_device_name) {
        Some("tronic")
    } else if services.contains(&catprinter::SERVICE_UUID_AE30)
        || services.contains(&catprinter::SERVICE_UUID_AF30)
    {
        Some("catprinter")
    } else {
        None
    }
}

pub async fn scan_printers(timeout: Duration) -> Result<Vec<DiscoveredPrinter>, BleError> {
    let adapter = get_adapter().await?;
    adapter.start_scan(ScanFilter::default()).await?;
    time::sleep(timeout).await;
    let _ = adapter.stop_scan().await;

    let peripherals = adapter.peripherals().await?;
    let mut found = Vec::new();
    for p in peripherals {
        let Some(props) = p.properties().await? else {
            continue;
        };
        let name = props.local_name.as_deref();
        if let Some(proto) = detect_protocol_from_props(name, &props.services) {
            found.push(DiscoveredPrinter {
                id: p.id().to_string(),
                name: props.local_name.unwrap_or_else(|| "Unknown".to_string()),
                address: props.address.to_string(),
                rssi: props.rssi,
                protocol: proto.to_string(),
            });
        }
    }
    Ok(found)
}

async fn find_target_peripheral(
    adapter: &Adapter,
    target: Option<&str>,
) -> Result<(Peripheral, String), BleError> {
    let target_norm = target.map(str::trim).filter(|s| !s.is_empty());
    info!(
        "Scanning for BLE printer{}...",
        target_norm
            .map(|t| format!(" matching '{t}'"))
            .unwrap_or_default()
    );

    adapter.start_scan(ScanFilter::default()).await?;
    let deadline = time::Instant::now() + SCAN_TIMEOUT;

    let mut matched: Option<(Peripheral, String)> = None;
    while time::Instant::now() < deadline {
        for p in adapter.peripherals().await? {
            let Some(props) = p.properties().await? else {
                continue;
            };
            let id_str = p.id().to_string();
            let addr_str = props.address.to_string();
            let name_opt = props.local_name.as_deref();

            let is_match = if let Some(t) = target_norm {
                id_str.eq_ignore_ascii_case(t)
                    || addr_str.eq_ignore_ascii_case(t)
                    || name_opt.is_some_and(|n| n.eq_ignore_ascii_case(t))
            } else {
                detect_protocol_from_props(name_opt, &props.services).is_some()
            };

            if is_match {
                let display_name = props.local_name.unwrap_or_else(|| id_str.clone());
                matched = Some((p, display_name));
                break;
            }
        }
        if matched.is_some() {
            break;
        }
        time::sleep(Duration::from_millis(250)).await;
    }

    let _ = adapter.stop_scan().await;
    matched.ok_or(BleError::PrinterNotFound)
}

fn find_char(peripheral: &Peripheral, uuid: uuid::Uuid) -> Option<Characteristic> {
    peripheral
        .characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
}

pub async fn print_image(img: &BinaryImage, opts: &PrintOptions) -> Result<PrintReport, BleError> {
    let cancel = Arc::new(AtomicBool::new(false));
    print_image_with_progress(img, opts, None, cancel).await
}

pub async fn print_image_with_progress(
    img: &BinaryImage,
    opts: &PrintOptions,
    events: Option<broadcast::Sender<PrintEvent>>,
    cancel: Arc<AtomicBool>,
) -> Result<PrintReport, BleError> {
    emit(
        &events,
        PrintEvent::Stage {
            stage: "scanning".into(),
            message: "Scanning for BLE printer...".into(),
        },
    );
    let adapter = get_adapter().await?;
    let (peripheral, device_name) =
        find_target_peripheral(&adapter, opts.device.as_deref()).await?;
    let device_id = peripheral.id().to_string();

    if cancel.load(Ordering::Relaxed) {
        return Err(BleError::Cancelled);
    }

    emit(
        &events,
        PrintEvent::Stage {
            stage: "connecting".into(),
            message: format!("Connecting to {device_name}..."),
        },
    );
    info!("Connecting to {device_name} ({device_id})...");
    peripheral.connect().await?;
    let result = async {
        peripheral.discover_services().await?;

        if let (Some(tx), Some(rx)) = (
            find_char(&peripheral, tronic::TX_CHARACTERISTIC_UUID),
            find_char(&peripheral, tronic::RX_CHARACTERISTIC_UUID),
        ) {
            let density = opts
                .density
                .unwrap_or_else(|| tronic::energy_to_density(opts.energy));
            run_tronic(
                &peripheral,
                &tx,
                &rx,
                img,
                density,
                opts.feed,
                device_name,
                device_id,
                &events,
                &cancel,
            )
            .await
        } else if let (Some(tx), Some(rx)) = (
            find_char(&peripheral, catprinter::TX_CHARACTERISTIC_UUID),
            find_char(&peripheral, catprinter::RX_CHARACTERISTIC_UUID),
        ) {
            run_catprinter(
                &peripheral,
                &tx,
                &rx,
                img,
                opts.energy,
                device_name,
                device_id,
                &events,
                &cancel,
            )
            .await
        } else {
            Err(BleError::UnsupportedPrinter)
        }
    }
    .await;

    let _ = peripheral.disconnect().await;
    result
}

/// Advance paper without printing an image.
pub async fn feed_paper(device: Option<&str>, steps: u8) -> Result<String, BleError> {
    let adapter = get_adapter().await?;
    let (peripheral, device_name) = find_target_peripheral(&adapter, device).await?;
    peripheral.connect().await?;

    let res = async {
        peripheral.discover_services().await?;
        if let (Some(tx), Some(rx)) = (
            find_char(&peripheral, tronic::TX_CHARACTERISTIC_UUID),
            find_char(&peripheral, tronic::RX_CHARACTERISTIC_UUID),
        ) {
            let mut latest_status = None;
            let (mut _notifications, _) =
                tronic_authenticate(&peripheral, &tx, &rx, &None, &mut latest_status).await?;
            peripheral
                .write(
                    &tx,
                    &tronic::cmd_move_paper(steps.max(1)),
                    WriteType::WithoutResponse,
                )
                .await?;
            time::sleep(Duration::from_millis(300)).await;
            Ok(device_name)
        } else if let Some(tx) = find_char(&peripheral, catprinter::TX_CHARACTERISTIC_UUID) {
            let cmd = catprinter::cmd_feed_paper(steps.max(1));
            peripheral
                .write(&tx, &cmd, WriteType::WithoutResponse)
                .await?;
            time::sleep(Duration::from_millis(300)).await;
            Ok(device_name)
        } else {
            Err(BleError::UnsupportedPrinter)
        }
    }
    .await;

    let _ = peripheral.disconnect().await;
    res
}

async fn tronic_authenticate(
    peripheral: &Peripheral,
    tx: &Characteristic,
    rx: &Characteristic,
    events: &Option<broadcast::Sender<PrintEvent>>,
    latest_status: &mut Option<PrinterStatus>,
) -> Result<
    (
        std::pin::Pin<Box<dyn futures::Stream<Item = btleplug::api::ValueNotification> + Send>>,
        usize,
    ),
    BleError,
> {
    peripheral.subscribe(rx).await?;
    let mut notifications = peripheral.notifications().await?;

    emit(
        events,
        PrintEvent::Stage {
            stage: "handshaking".into(),
            message: "Handshaking with TRONIC Thermo Printer...".into(),
        },
    );
    info!("Handshaking with TRONIC Thermo Printer...");
    peripheral
        .write(tx, &tronic::cmd_init(), WriteType::WithoutResponse)
        .await?;

    let (mac, data_length) = time::timeout(AUTH_TIMEOUT, async {
        while let Some(n) = notifications.next().await {
            if n.uuid != rx.uuid {
                continue;
            }
            debug!("RX: {:02x?}", n.value);
            match tronic::parse_notification(&n.value) {
                Some(TronicEvent::DeviceInfo { mac, data_length }) => {
                    return Ok((mac, data_length));
                }
                Some(TronicEvent::Status(st)) => {
                    emit(events, PrintEvent::Status { status: st.clone() });
                    *latest_status = Some(st);
                }
                _ => {}
            }
        }
        Err(BleError::AuthFailed("notification stream closed".into()))
    })
    .await
    .map_err(|_| BleError::Timeout("printer info (0x5a 0x01)"))??;

    info!(
        "Printer MAC: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, packet data length: {} bytes",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], data_length
    );

    let mut random_bytes = [0u8; 10];
    rand::thread_rng().fill_bytes(&mut random_bytes);
    let (expected_low_crc, high_crc) = tronic::compute_auth_crcs(&mac, &random_bytes);

    peripheral
        .write(
            tx,
            &tronic::cmd_auth_challenge(&random_bytes),
            WriteType::WithoutResponse,
        )
        .await?;

    let got_low_crc = time::timeout(AUTH_TIMEOUT, async {
        while let Some(n) = notifications.next().await {
            if n.uuid != rx.uuid {
                continue;
            }
            debug!("RX: {:02x?}", n.value);
            match tronic::parse_notification(&n.value) {
                Some(TronicEvent::AuthChallenge(c)) => return Ok(c),
                Some(TronicEvent::Status(st)) => {
                    emit(events, PrintEvent::Status { status: st.clone() });
                    *latest_status = Some(st);
                }
                _ => {}
            }
        }
        Err(BleError::AuthFailed("notification stream closed".into()))
    })
    .await
    .map_err(|_| BleError::Timeout("auth challenge (0x5a 0x0a)"))??;

    if got_low_crc != expected_low_crc {
        return Err(BleError::AuthFailed(format!(
            "CRC mismatch: expected {:02x?}, got {:02x?}",
            expected_low_crc, got_low_crc
        )));
    }

    peripheral
        .write(
            tx,
            &tronic::cmd_auth_response(&high_crc),
            WriteType::WithoutResponse,
        )
        .await?;

    let auth_ok = time::timeout(AUTH_TIMEOUT, async {
        while let Some(n) = notifications.next().await {
            if n.uuid != rx.uuid {
                continue;
            }
            debug!("RX: {:02x?}", n.value);
            match tronic::parse_notification(&n.value) {
                Some(TronicEvent::AuthResult(ok)) => return Ok(ok),
                Some(TronicEvent::Status(st)) => {
                    emit(events, PrintEvent::Status { status: st.clone() });
                    *latest_status = Some(st);
                }
                _ => {}
            }
        }
        Err(BleError::AuthFailed("notification stream closed".into()))
    })
    .await
    .map_err(|_| BleError::Timeout("auth confirmation (0x5a 0x0b)"))??;

    if !auth_ok {
        return Err(BleError::AuthFailed("printer rejected credentials".into()));
    }
    info!("Authenticated with TRONIC Thermo Printer.");
    emit(
        events,
        PrintEvent::Stage {
            stage: "authenticated".into(),
            message: "Authenticated with TRONIC Thermo Printer".into(),
        },
    );

    Ok((notifications, data_length))
}

#[allow(clippy::too_many_arguments)]
async fn run_tronic(
    peripheral: &Peripheral,
    tx: &Characteristic,
    rx: &Characteristic,
    img: &BinaryImage,
    density: u8,
    feed: u8,
    device_name: String,
    device_id: String,
    events: &Option<broadcast::Sender<PrintEvent>>,
    cancel: &Arc<AtomicBool>,
) -> Result<PrintReport, BleError> {
    let mut latest_status: Option<PrinterStatus> = None;
    let (mut notifications, data_length) =
        tronic_authenticate(peripheral, tx, rx, events, &mut latest_status).await?;

    if cancel.load(Ordering::Relaxed) {
        return Err(BleError::Cancelled);
    }

    // Set density
    peripheral
        .write(
            tx,
            &tronic::cmd_set_density(density),
            WriteType::WithoutResponse,
        )
        .await?;
    time::sleep(Duration::from_millis(50)).await;

    // Pack image & build packets
    let buffer = tronic::pack_image_buffer(img, data_length);
    let packets = tronic::build_print_packets(&buffer, data_length);
    let total_packets = packets.len();
    if total_packets == 0 {
        return Err(BleError::EmptyImage);
    }

    emit(
        events,
        PrintEvent::Stage {
            stage: "printing".into(),
            message: format!("Printing {total_packets} packets..."),
        },
    );
    info!(
        "Sending {} packets ({} bytes)...",
        total_packets,
        buffer.len()
    );
    peripheral
        .write(
            tx,
            &tronic::cmd_start_print(total_packets as u16),
            WriteType::WithoutResponse,
        )
        .await?;

    let mut next_idx: usize = 0;
    let mut done_count: usize = 0;
    let mut paused = false;
    let mut done = false;
    let mut cancelled = false;
    let mut deadline = time::Instant::now() + PRINT_DONE_TIMEOUT;

    while !done {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        if time::Instant::now() >= deadline {
            warn!("Timed out waiting for TRONIC print completion (0x5a 0x06)");
            break;
        }

        if paused || next_idx >= total_packets {
            let wait_step = deadline
                .saturating_duration_since(time::Instant::now())
                .min(Duration::from_millis(250));
            match time::timeout(wait_step, notifications.next()).await {
                Ok(Some(n)) if n.uuid == rx.uuid => {
                    handle_tronic_event(
                        &n.value,
                        total_packets,
                        &mut next_idx,
                        &mut done_count,
                        &mut paused,
                        &mut done,
                        &mut latest_status,
                        events,
                    );
                    deadline = time::Instant::now() + PRINT_DONE_TIMEOUT;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => {}
            }
        } else {
            let pkt = &packets[next_idx];
            next_idx += 1;
            peripheral
                .write(tx, pkt, WriteType::WithoutResponse)
                .await?;

            if next_idx.is_multiple_of(8) || next_idx == total_packets {
                emit(
                    events,
                    PrintEvent::Progress {
                        sent: next_idx,
                        done: done_count,
                        total: total_packets,
                    },
                );
            }

            let pace_end = time::Instant::now() + TRONIC_PACKET_INTERVAL;
            loop {
                let rem = pace_end.saturating_duration_since(time::Instant::now());
                if rem.is_zero() {
                    break;
                }
                match time::timeout(rem, notifications.next()).await {
                    Ok(Some(n)) if n.uuid == rx.uuid => {
                        handle_tronic_event(
                            &n.value,
                            total_packets,
                            &mut next_idx,
                            &mut done_count,
                            &mut paused,
                            &mut done,
                            &mut latest_status,
                            events,
                        );
                        deadline = time::Instant::now() + PRINT_DONE_TIMEOUT;
                        if paused || done {
                            break;
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        done = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
    }

    // Always send end/stop print frame
    peripheral
        .write(
            tx,
            &tronic::cmd_end_print(total_packets as u16),
            WriteType::WithoutResponse,
        )
        .await?;

    if cancelled {
        return Err(BleError::Cancelled);
    }

    if feed > 0 {
        emit(
            events,
            PrintEvent::Stage {
                stage: "feeding".into(),
                message: format!("Feeding paper ({feed} steps)..."),
            },
        );
        time::sleep(Duration::from_millis(100)).await;
        peripheral
            .write(
                tx,
                &tronic::cmd_move_paper(feed),
                WriteType::WithoutResponse,
            )
            .await?;
    }

    emit(
        events,
        PrintEvent::Progress {
            sent: total_packets,
            done: total_packets,
            total: total_packets,
        },
    );

    info!("TRONIC print complete.");
    Ok(PrintReport {
        device_name,
        device_id,
        protocol: "tronic".to_string(),
        width: img.width,
        height: img.height,
        packets: total_packets,
        bytes_sent: buffer.len(),
        status: latest_status,
    })
}

#[allow(clippy::too_many_arguments)]
fn handle_tronic_event(
    raw: &[u8],
    total_packets: usize,
    next_idx: &mut usize,
    done_count: &mut usize,
    paused: &mut bool,
    done: &mut bool,
    latest_status: &mut Option<PrinterStatus>,
    events: &Option<broadcast::Sender<PrintEvent>>,
) {
    debug!("RX: {:02x?}", raw);
    match tronic::parse_notification(raw) {
        Some(TronicEvent::Pause) => {
            debug!("Printer requested pause");
            *paused = true;
        }
        Some(TronicEvent::RequestPacket(idx)) => {
            debug!("Printer requested packet index {idx}");
            *next_idx = idx;
            *paused = false;
        }
        Some(TronicEvent::Progress(count)) => {
            debug!("Printer progress: {count}/{total_packets}");
            *done_count = count;
            emit(
                events,
                PrintEvent::Progress {
                    sent: *next_idx,
                    done: count,
                    total: total_packets,
                },
            );
            if count >= total_packets {
                *done = true;
            }
        }
        Some(TronicEvent::Status(st)) => {
            emit(events, PrintEvent::Status { status: st.clone() });
            *latest_status = Some(st);
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_catprinter(
    peripheral: &Peripheral,
    tx: &Characteristic,
    rx: &Characteristic,
    img: &BinaryImage,
    energy: u16,
    device_name: String,
    device_id: String,
    events: &Option<broadcast::Sender<PrintEvent>>,
    cancel: &Arc<AtomicBool>,
) -> Result<PrintReport, BleError> {
    let data = catprinter::cmds_print_img(img, energy);
    peripheral.subscribe(rx).await?;
    let mut notifications = peripheral.notifications().await?;

    let total_chunks = data.len().div_ceil(CATPRINTER_CHUNK_SIZE);
    emit(
        events,
        PrintEvent::Stage {
            stage: "printing".into(),
            message: format!("Sending {total_chunks} chunks to Cat Printer..."),
        },
    );
    info!(
        "Sending {} bytes to classic Cat Printer in {} byte chunks...",
        data.len(),
        CATPRINTER_CHUNK_SIZE
    );
    let mut chunks = 0usize;
    for chunk in data.chunks(CATPRINTER_CHUNK_SIZE) {
        if cancel.load(Ordering::Relaxed) {
            return Err(BleError::Cancelled);
        }
        peripheral
            .write(tx, chunk, WriteType::WithoutResponse)
            .await?;
        chunks += 1;
        if chunks.is_multiple_of(4) || chunks == total_chunks {
            emit(
                events,
                PrintEvent::Progress {
                    sent: chunks,
                    done: chunks,
                    total: total_chunks,
                },
            );
        }
        time::sleep(CATPRINTER_CHUNK_INTERVAL).await;
    }

    info!("Waiting for printer ready notification...");
    let _ = time::timeout(Duration::from_secs(30), async {
        while let Some(n) = notifications.next().await {
            if n.uuid == rx.uuid && n.value == catprinter::PRINTER_READY_NOTIFICATION {
                break;
            }
        }
    })
    .await;

    Ok(PrintReport {
        device_name,
        device_id,
        protocol: "catprinter".to_string(),
        width: img.width,
        height: img.height,
        packets: chunks,
        bytes_sent: data.len(),
        status: None,
    })
}
