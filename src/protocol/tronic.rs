use serde::Serialize;
use uuid::Uuid;

use crate::img::BinaryImage;

pub const SERVICE_UUID: Uuid = Uuid::from_u128(0x0000ffe6_0000_1000_8000_00805f9b34fb);
pub const TX_CHARACTERISTIC_UUID: Uuid = Uuid::from_u128(0x0000ffe1_0000_1000_8000_00805f9b34fb);
pub const RX_CHARACTERISTIC_UUID: Uuid = Uuid::from_u128(0x0000ffe2_0000_1000_8000_00805f9b34fb);

pub const DEVICE_NAME_PREFIXES: &[&str] = &["Thermo Printer", "NLT", "LX", "CK"];

#[derive(Debug, Clone, Serialize)]
pub struct PrinterStatus {
    pub battery: u8,
    pub has_paper: bool,
    pub in_charge: u8,
    pub is_hot: bool,
    pub is_low_battery: bool,
    pub density: u8,
}

#[derive(Debug, Clone)]
pub enum TronicEvent {
    DeviceInfo { mac: [u8; 6], data_length: usize },
    AuthChallenge([u8; 10]),
    AuthResult(bool),
    Status(PrinterStatus),
    StartAck(bool),
    RequestPacket(usize),
    Pause,
    Progress(usize),
}

pub fn is_tronic_device_name(name: &str) -> bool {
    DEVICE_NAME_PREFIXES.iter().any(|p| name.starts_with(p))
}

pub fn crc16_xmodem(data: &[u8]) -> u16 {
    let mut crc: u16 = 0x0000;
    for &byte in data {
        for bit_idx in 0..8 {
            let bit = ((byte >> (7 - bit_idx)) & 1) != 0;
            let c15 = ((crc >> 15) & 1) != 0;
            crc <<= 1;
            if c15 ^ bit {
                crc ^= 0x1021;
            }
        }
    }
    crc
}

/// Compute the 10-byte low CRC (expected from printer in 0x5a 0x0a)
/// and 10-byte high CRC (sent to printer in 0x5a 0x0b).
pub fn compute_auth_crcs(mac: &[u8; 6], random_bytes: &[u8; 10]) -> ([u8; 10], [u8; 10]) {
    let mut low = [0u8; 10];
    let mut high = [0u8; 10];
    let mut buf = [0u8; 7];
    buf[1..7].copy_from_slice(mac);
    for (i, &r) in random_bytes.iter().enumerate() {
        buf[0] = r;
        let crc = crc16_xmodem(&buf);
        low[i] = (crc & 0xff) as u8;
        high[i] = ((crc >> 8) & 0xff) as u8;
    }
    (low, high)
}

pub fn cmd_init() -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0] = 0x5a;
    b[1] = 0x01;
    b
}

pub fn cmd_auth_challenge(random_bytes: &[u8; 10]) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0] = 0x5a;
    b[1] = 0x0a;
    b[2..12].copy_from_slice(random_bytes);
    b
}

pub fn cmd_auth_response(high_crc: &[u8; 10]) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0] = 0x5a;
    b[1] = 0x0b;
    b[2..12].copy_from_slice(high_crc);
    b
}

pub fn cmd_set_density(density: u8) -> [u8; 3] {
    [0x5a, 0x0c, density.min(6)]
}

pub fn cmd_move_paper(height: u8) -> [u8; 5] {
    [0x5a, 0x03, height.max(1), 0x00, 0x00]
}

pub fn cmd_start_print(num_packets: u16) -> [u8; 6] {
    [
        0x5a,
        0x04,
        (num_packets >> 8) as u8,
        (num_packets & 0xff) as u8,
        0x00,
        0x00,
    ]
}

pub fn cmd_end_print(num_packets: u16) -> [u8; 6] {
    [
        0x5a,
        0x04,
        (num_packets >> 8) as u8,
        (num_packets & 0xff) as u8,
        0x01,
        0x00,
    ]
}

pub fn energy_to_density(energy: u16) -> u8 {
    (((energy as f64) * 6.0 / (u16::MAX as f64)).round() as u8).min(6)
}

pub fn pack_image_buffer(img: &BinaryImage, data_length: usize) -> Vec<u8> {
    let mut raw = img.pack_msb();
    let block_size = data_length * 2;
    let rem = raw.len() % block_size;
    if rem != 0 {
        raw.resize(raw.len() + (block_size - rem), 0);
    }
    raw
}

pub fn build_print_packets(buffer: &[u8], data_length: usize) -> Vec<Vec<u8>> {
    let mut num_packets = buffer.len() / data_length;
    if !num_packets.is_multiple_of(2) {
        num_packets -= 1;
    }

    let mut packets = Vec::with_capacity(num_packets);
    for idx in 0..num_packets {
        let start = idx * data_length;
        let chunk = &buffer[start..start + data_length];
        let mut pkt = vec![0u8; data_length + 4];
        pkt[0] = 0x55;
        pkt[1] = ((idx >> 8) & 0xff) as u8;
        pkt[2] = (idx & 0xff) as u8;
        pkt[3..3 + data_length].copy_from_slice(chunk);
        pkt[3 + data_length] = 0x00;
        packets.push(pkt);
    }
    packets
}

pub fn parse_notification(data: &[u8]) -> Option<TronicEvent> {
    if data.len() < 2 || data[0] != 0x5a {
        return None;
    }
    match data[1] {
        0x01 if data.len() >= 12 => {
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&data[4..10]);
            let data_length = if data[11] == 0xa4 { 104 } else { 96 };
            Some(TronicEvent::DeviceInfo { mac, data_length })
        }
        0x0a if data.len() >= 12 => {
            let mut challenge = [0u8; 10];
            challenge.copy_from_slice(&data[2..12]);
            Some(TronicEvent::AuthChallenge(challenge))
        }
        0x0b if data.len() >= 3 => Some(TronicEvent::AuthResult(data[2] == 0x01)),
        0x02 if data.len() >= 8 => Some(TronicEvent::Status(PrinterStatus {
            battery: data[2],
            has_paper: data[3] == 0,
            in_charge: data[4],
            is_hot: data[5] != 0,
            is_low_battery: data[6] != 0,
            density: data[7],
        })),
        0x04 if data.len() >= 5 => Some(TronicEvent::StartAck(data[4] == 1)),
        0x05 if data.len() >= 4 => {
            let idx = ((data[2] as usize) << 8) | (data[3] as usize);
            Some(TronicEvent::RequestPacket(idx))
        }
        0x08 => Some(TronicEvent::Pause),
        0x06 if data.len() >= 4 => {
            let count = ((data[2] as usize) << 8) | (data[3] as usize);
            Some(TronicEvent::Progress(count))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::img::PRINT_WIDTH;

    #[test]
    fn crc16_xmodem_check_value() {
        assert_eq!(crc16_xmodem(b"123456789"), 0x31C3);
    }

    #[test]
    fn auth_crcs_and_packets_are_well_formed() {
        let mac = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        let rand = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let (low, high) = compute_auth_crcs(&mac, &rand);
        assert_eq!(low.len(), 10);
        assert_eq!(high.len(), 10);

        let mut pixels = vec![false; PRINT_WIDTH * 10];
        for px in pixels.iter_mut().take(8) {
            *px = true;
        }
        let img = BinaryImage {
            width: PRINT_WIDTH,
            height: 10,
            pixels,
        };
        let buf = pack_image_buffer(&img, 96);
        assert_eq!(buf.len() % 192, 0);
        let packets = build_print_packets(&buf, 96);
        assert_eq!(packets.len() % 2, 0);
        assert_eq!(packets[0].len(), 100);
        assert_eq!(packets[0][0], 0x55);
        assert_eq!(packets[0][3], 0xff);
        assert_eq!(packets[0][99], 0x00);
    }

    #[test]
    fn parses_real_status_heartbeat() {
        let raw = [
            0x5a, 0x02, 0x64, 0x00, 0x00, 0x00, 0x00, 0x03, 0x02, 0xff, 0x23, 0x23,
        ];
        match parse_notification(&raw) {
            Some(TronicEvent::Status(s)) => {
                assert_eq!(s.battery, 100);
                assert!(s.has_paper);
                assert!(!s.is_hot);
                assert!(!s.is_low_battery);
                assert_eq!(s.density, 3);
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }
}
