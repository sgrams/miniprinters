# miniprinters

[![License](https://img.shields.io/badge/license-BSD--2--Clause--Patent-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-edition%202024-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey.svg)](#platform-notes)
[![Transport](https://img.shields.io/badge/BLE-local%20%26%20offline-2ecc71.svg)](#supported-printers)

A fast, self-contained Rust CLI and embedded WebUI studio for **Bluetooth Low Energy (BLE) mini thermal pocket printers** — including the **TRONIC thermal pocket printer sold at Lidl** (**IAN `558978_2601`**, **Delta-Sport-Nr.: `MP-18221`**, advertised as `Thermo Printer`) as well as classic **Cat Printers** (`GT01`, `GB02`, `GB03`, etc.).

No vendor mobile app, no account, and no cloud connection required.

![miniprinters WebUI Studio](docs/webui.png)

## Supported Printers

| Printer | Sold As | BLE Service / Characteristics | Protocol Details |
| --- | --- | --- | --- |
| **TRONIC IAN `558978_2601`** (Delta-Sport `MP-18221`) | Lidl TRONIC Mini Thermal Pocket Printer (`Thermo Printer`) | `0xffe6` (`0xffe1` TX, `0xffe2` RX) | CRC-16/XMODEM challenge-response auth, density (`0–6`), flow-controlled streaming, live battery/paper/head telemetry |
| **Classic Cat Printers** | `GT01`, `GB02`, `GB03`, etc. | `0xae30` / `0xaf30` (`0xae01` TX, `0xae02` RX) | CRC-8 framing, RLE & raw row encoding, thermal energy (`0x0000–0xffff`) |

Both protocols are **auto-detected automatically** when connecting.

## Quick Start

### 1. Prerequisites

- **Rust** (`cargo` / `rustc` supporting Rust 2024 edition) — install via [rustup.rs](https://rustup.rs/).
- **macOS**: Grant Bluetooth permission to your terminal app when prompted (*System Settings → Privacy & Security → Bluetooth*).
- **Linux**: Requires BlueZ and D-Bus development headers at build time:
  ```bash
  sudo apt-get install libdbus-1-dev pkg-config
  ```

### 2. Build & Start the WebUI

```bash
git clone https://github.com/sgrams/miniprinters.git
cd miniprinters

# Start the embedded WebUI server (single binary, no external JS/CSS dependencies)
cargo run --release -- serve
```

Open **[http://127.0.0.1:3000](http://127.0.0.1:3000)** in your browser.

To bind to a custom host or port (note: the WebUI has no authentication, so only expose on trusted networks):

```bash
cargo run --release -- serve --host 0.0.0.0 --port 8080
```

## Operating Guide

### Preparing the Printer
1. **Power on**: Long-press the printer's power button until the status LED lights up.
2. **Disconnect from phone**: BLE thermal printers only accept one active connection at a time — close the vendor mobile app if it was previously connected.
3. **Verify paper orientation**: Double-press the power button to print the printer's built-in self-test page. If it feeds blank paper, flip the thermal paper roll around.

### Using the WebUI Studio
- **Top Printer Bar**:
  - Leave the selector on **Auto-discover** (or click **Scan BLE** to pick a specific printer, or type a name/UUID/MAC manually).
  - Adjust **Density** (`0–6` for Lidl TRONIC) and **Feed** (extra paper advance after printing).
  - Use **Feed Paper** to advance paper without printing, or **Test Page** to print a 384 px calibration strip.
  - Toggle **Dark / Light** mode in the top-right header (follows your OS theme by default).
- **Live Telemetry & Progress**:
  - The header pills display live **Battery %**, **Paper status**, and **Print Head temperature** streamed over Server-Sent Events (SSE).
  - While printing, a live packet progress bar updates in real time and a **Stop** button lets you cancel mid-print.
- **5 Studio Tabs**:
  1. **Image**: Drag & drop, browse, or paste (`Ctrl/Cmd+V`) any image. Tune **Brightness**, **Contrast**, **Gamma**, **Invert**, **±90° Rotate**, **Interactive Crop**, **Top/Bottom Margins**, and a **Dashed Cut Line**. Click **Compare All Dithers** to view Floyd-Steinberg, Atkinson, Halftone, and Mean Threshold side by side.
  2. **Text / Note**: Write notes or checklists (`- [ ]` / `- [x]` checkboxes, `#` headings) with custom font size, alignment, border styles, and timestamps.
  3. **QR / Barcode**: Generate crisp, pixel-aligned QR codes (**URL/Text**, **Wi-Fi login**, **vCard contact**) and **Code 128B barcodes** with optional captions.
  4. **Templates & Blocks**: Stack Header, Text/List, QR, Barcode, Divider, and Timestamp blocks. Load built-in presets (*Daily To-Do*, *Pantry Jar Label*, *Guest Wi-Fi Card*, *Mini Receipt*) or save your own templates locally.
  5. **Queue & History**: Click **+ Queue** on any tab to batch-print multiple items sequentially, or one-click **Reprint** / **Load** from your recent local history.

### Using the CLI

```bash
# Scan for nearby supported BLE thermal printers
cargo run --release -- scan

# Auto-discover and print an image with Floyd-Steinberg dithering
cargo run --release -- print path/to/image.png

# Print to the Lidl TRONIC Thermo Printer with density 4 and extra paper feed
cargo run --release -- print --density 4 --feed 30 path/to/image.png

# Pick a specific dithering algorithm or save a 1-bit preview PNG without printing
cargo run --release -- print -b atkinson --preview-out preview.png path/to/image.png
```

## Troubleshooting

- **TRONIC prints repeat the top or contain parts of an earlier print**: On a Raspberry Pi Zero 2 W, 15 ms worked for the Test Page but a four-item note still repeated. The same note printed correctly at 7.5 ms. [Test the BLE interval and configure reconnects](docs/tronic-linux.md). No rebuild required.
- **Prints are completely blank**: Thermal paper only reacts on one side. Flip the paper roll over and test with a double-press of the power button.
- **Printer not found during scan**: Make sure it is powered on, charged, and not currently connected to a phone app.
- **macOS crashes or fails on BLE scan**: Ensure your terminal app has Bluetooth permission in *System Settings → Privacy & Security → Bluetooth*.

## Development & Testing

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidelines and [SECURITY.md](SECURITY.md) for security notes.

## Acknowledgments

Classic Cat Printer protocol commands and dithering algorithms were inspired by [rbaron/catprinter](https://github.com/rbaron/catprinter).

## License

Licensed under the [BSD-2-Clause-Patent](LICENSE) license.
