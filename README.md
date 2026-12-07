# miniprinters

A Rust CLI and embedded WebUI for Bluetooth Low Energy (BLE) mini thermal pocket printers, supporting:

- **TRONIC IAN 558978_2601 (Delta-Sport MP-18221 / `Thermo Printer`)** — `0xffe6` service, CRC-16/XMODEM challenge-response authentication, density control (`0–6`), and flow-controlled packet streaming.
- **Classic Cat Printers (`GT01`, `GB02`, `GB03`, etc.)** — `0xae30`/`0xaf30` service, CRC-8 framing, RLE/raw row encoding, and thermal energy control (`0x0000–0xffff`).

Both protocols are auto-detected upon connection.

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

Custom host/port:

```bash
cargo run -- serve --host 0.0.0.0 --port 8080
```

Features:
- Drag-and-drop, file browse, or clipboard paste (`Ctrl/Cmd+V`) image upload
- Live 1-bit dithered thermal paper preview (`floyd-steinberg`, `atkinson`, `halftone`, `mean-threshold`, `none`)
- BLE printer scanner + auto-discovery + manual device name/UUID/MAC override
- Print density (`0–6`) and extra paper feed (`0–255`) controls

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

## Testing

```bash
cargo test
```
