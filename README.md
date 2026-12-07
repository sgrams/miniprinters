# miniprinters

A self-contained Rust CLI and embedded WebUI studio for Bluetooth Low Energy (BLE) mini thermal pocket printers.

## Supported Printers

| Printer | BLE Service / Characteristics | Notes |
| --- | --- | --- |
| **TRONIC IAN 558978_2601** (Delta-Sport MP-18221 / `Thermo Printer`) | `0xffe6` (`0xffe1` TX, `0xffe2` RX) | CRC-16/XMODEM challenge-response auth, density (`0–6`), flow-controlled streaming, live battery/paper/head status |
| **Classic Cat Printers** (`GT01`, `GB02`, `GB03`, etc.) | `0xae30` / `0xaf30` (`0xae01` TX, `0xae02` RX) | CRC-8 framing, RLE & raw row encoding, thermal energy (`0x0000–0xffff`) |

Both protocols are auto-detected automatically upon connection.

## Platform Notes

- **macOS**: Grant Bluetooth permission to your terminal app when prompted (System Settings → Privacy & Security → Bluetooth).
- **Linux**: Requires BlueZ and `libdbus-1-dev` + `pkg-config` at build time (`sudo apt-get install libdbus-1-dev pkg-config`).

## Building

```bash
cargo build --release
```

## WebUI

Start the embedded WebUI server (single binary, no external assets):

```bash
cargo run -- serve
# Listening on http://127.0.0.1:3000
```

Custom host/port (note: the WebUI has no authentication, so only expose on trusted networks):

```bash
cargo run -- serve --host 0.0.0.0 --port 8080
```

Features:
- **Image Studio**: drag-and-drop, file browse, or clipboard paste (`Ctrl/Cmd+V`), brightness/contrast/gamma/invert/rotate controls, interactive drag-to-crop, top/bottom margins, dashed cut line, and estimated paper length in mm
- **Side-by-Side Dither Comparison**: compare Floyd-Steinberg, Atkinson, Halftone, and Mean Threshold in a 2×2 grid and click to pick
- **Text / Note / Checklist Composer**: titles, `#` headings, `- [ ]` / `- [x]` checkboxes, borders, alignment, and timestamps
- **QR Code & Code 128B Barcode Generator**: URL/Text, Wi-Fi login, vCard contact QR codes, and Code 128B barcodes with optional captions
- **Templates & Multi-Block Builder**: stack Header, Text, QR, Barcode, Divider, and Timestamp blocks with built-in presets and custom saved templates
- **Live SSE Progress & Printer Telemetry**: real-time packet progress bar, battery %, paper & head status pills, and a Stop/Cancel button
- **Quick Printer Utilities**: standalone Feed Paper and Calibration Test Page buttons
- **Print Queue, Recent History & Persistent Settings**: queue multiple items for sequential printing, one-click reprint from history, dark/light theme toggle, and saved preferences in `localStorage`

## CLI Usage

### Scan for printers
```bash
cargo run -- scan
```

### Print an image
```bash
# Auto-discover printer and print with Floyd-Steinberg dithering
cargo run -- print path/to/image.png

# Print to a TRONIC Thermo Printer with density 4 and extra paper feed
cargo run -- print --density 4 --feed 30 path/to/image.png

# Save a 1-bit preview PNG without printing
cargo run -- print -b atkinson --preview-out preview.png path/to/image.png
```

## Development & Testing

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines and [SECURITY.md](SECURITY.md) for security notes.

## Acknowledgments

Classic Cat Printer protocol commands and dithering algorithms were inspired by [rbaron/catprinter](https://github.com/rbaron/catprinter).

## License

Licensed under the [BSD-2-Clause-Patent](LICENSE) license.
