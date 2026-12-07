use std::time::Duration;

use btleplug::api::{
    Central, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use rand::RngCore;
use serde::Serialize;
use thiserror::Error;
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

pub async fn print_image(
    img: &BinaryImage,
    opts: &PrintOptions,
) -> Result<PrintReport, BleError> {
    let adapter = get_adapter().await?;
    let (peripheral, device_name) =
        find_target_peripheral(&adapter, opts.device.as_deref()).await?;
    let device_id = peripheral.id().to_string();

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
            run_tronic(&peripheral, &tx, &rx, img, density, opts.feed, device_name, device_id)
                .await
        } else if let (Some(tx), Some(rx)) = (
            find_char(&peripheral, catprinter::TX_CHARACTERISTIC_UUID),
            find_char(&peripheral, catprinter::RX_CHARACTERISTIC_UUID),
        ) {
            run_catprinter(&peripheral, &tx, &rx, img, opts.energy, device_name, device_id).await
        } else {
            Err(BleError::UnsupportedPrinter)
        }
    }
    .await;

    let _ = peripheral.disconnect().await;
    result
}

async fn run_tronic(
    peripheral: &Peripheral,
    tx: &Characteristic,
    rx: &Characteristic,
    img: &BinaryImage,
    density: u8,
    feed: u8,
    device_name: String,
    device_id: String,
) -> Result<PrintReport, BleError> {
    peripheral.subscribe(rx).await?;
    let mut notifications = peripheral.notifications().await?;

    // 1. Device info / MAC query (0x5a 0x01)
    info!("Handshaking with TRONIC Thermo Printer...");
    peripheral
        .write(tx, &tronic::cmd_init(), WriteType::WithoutResponse)
        .await?;

    let mut latest_status: Option<PrinterStatus> = None;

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
                Some(TronicEvent::Status(st)) => latest_status = Some(st),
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

    // 2. CRC-16/XMODEM challenge-response authentication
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
                Some(TronicEvent::Status(st)) => latest_status = Some(st),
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
                Some(TronicEvent::Status(st)) => latest_status = Some(st),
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

    // 3. Set density
    peripheral
        .write(
            tx,
            &tronic::cmd_set_density(density),
            WriteType::WithoutResponse,
        )
        .await?;
    time::sleep(Duration::from_millis(50)).await;

    // 4. Pack image & build packets
    let buffer = tronic::pack_image_buffer(img, data_length);
    let packets = tronic::build_print_packets(&buffer, data_length);
    let total_packets = packets.len();
    if total_packets == 0 {
        return Err(BleError::EmptyImage);
    }

    // 5. Start print & stream packets with flow control
    info!("Sending {} packets ({} bytes)...", total_packets, buffer.len());
    peripheral
        .write(
            tx,
            &tronic::cmd_start_print(total_packets as u16),
            WriteType::WithoutResponse,
        )
        .await?;

    let mut next_idx: usize = 0;
    let mut paused = false;
    let mut done = false;
    let mut deadline = time::Instant::now() + PRINT_DONE_TIMEOUT;

    while !done {
        if time::Instant::now() >= deadline {
            warn!("Timed out waiting for TRONIC print completion (0x5a 0x06)");
            break;
        }

        if paused || next_idx >= total_packets {
            let remaining = deadline.saturating_duration_since(time::Instant::now());
            match time::timeout(remaining, notifications.next()).await {
                Ok(Some(n)) if n.uuid == rx.uuid => {
                    handle_tronic_event(
                        &n.value,
                        total_packets,
                        &mut next_idx,
                        &mut paused,
                        &mut done,
                        &mut latest_status,
                    );
                    deadline = time::Instant::now() + PRINT_DONE_TIMEOUT;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => {
                    warn!("Timed out waiting for printer notification");
                    break;
                }
            }
        } else {
            let pkt = &packets[next_idx];
            next_idx += 1;
            peripheral
                .write(tx, pkt, WriteType::WithoutResponse)
                .await?;

            // Drain any pending flow-control notifications during the 3ms pacing window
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
                            &mut paused,
                            &mut done,
                            &mut latest_status,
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

    // 6. End print & optional paper feed
    peripheral
        .write(
            tx,
            &tronic::cmd_end_print(total_packets as u16),
            WriteType::WithoutResponse,
        )
        .await?;

    if feed > 0 {
        time::sleep(Duration::from_millis(100)).await;
        peripheral
            .write(
                tx,
                &tronic::cmd_move_paper(feed),
                WriteType::WithoutResponse,
            )
            .await?;
    }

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

fn handle_tronic_event(
    raw: &[u8],
    total_packets: usize,
    next_idx: &mut usize,
    paused: &mut bool,
    done: &mut bool,
    latest_status: &mut Option<PrinterStatus>,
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
            if count >= total_packets {
                *done = true;
            }
        }
        Some(TronicEvent::Status(st)) => {
            *latest_status = Some(st);
        }
        _ => {}
    }
}

async fn run_catprinter(
    peripheral: &Peripheral,
    tx: &Characteristic,
    rx: &Characteristic,
    img: &BinaryImage,
    energy: u16,
    device_name: String,
    device_id: String,
) -> Result<PrintReport, BleError> {
    let data = catprinter::cmds_print_img(img, energy);
    peripheral.subscribe(rx).await?;
    let mut notifications = peripheral.notifications().await?;

    info!(
        "Sending {} bytes to classic Cat Printer in {} byte chunks...",
        data.len(),
        CATPRINTER_CHUNK_SIZE
    );
    let mut chunks = 0usize;
    for chunk in data.chunks(CATPRINTER_CHUNK_SIZE) {
        peripheral
            .write(tx, chunk, WriteType::WithoutResponse)
            .await?;
        chunks += 1;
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
