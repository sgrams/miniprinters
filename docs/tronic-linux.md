# TRONIC: repeated or stale rows on Linux

If the top prints correctly but the bottom contains blanks, an earlier job or a repeat of the top, test whether the BLE link is keeping up. This applies to `Thermo Printer` (FFE6), not the Cat Printer protocol.

**Test with the actual failing print, not just the calibration page.** On a Raspberry Pi Zero 2 W, the same saved note failed at 15 ms and printed correctly after a [live update to 7.5 ms](#3-test-one-live-connection). If that works, try the [BlueZ startup defaults](#bluez-startup-defaults) and verify the interval on fresh connections.

The WebUI **Test Page** is generated on the server, independently of the note editor. It has a checkerboard, a gradient, vertical bars, a bottom border and a dashed cut line. Including margins it's 384 × 208 dots: 9,984 bytes, or 104 packets of 96 bytes (96 packets of 104 bytes on the alternate model). There is no second checkerboard.

**On a Raspberry Pi Zero 2 W, an active interval of 15 ms fixed the Test Page.** The two failed captures and the successful one all contained exactly the same 104 packets in order, and all three reported completion. In the failed prints, the bars were cut short, the bottom border and dashed line were missing, and the top border and checkerboard repeated.

| Run | Host request | Active at print start | First to last write | Longest gap | Paper |
|---|---|---:|---:|---:|---|
| Unchanged defaults, run 1 | 30–50 ms | 48.75 ms | 5.54 s | 195 ms | Repeated top |
| Unchanged defaults, run 2 | 30–50 ms | 48.75 ms | 8.32 s | 341 ms | Repeated top |
| Live update | 30–50 ms, then 7.5–15 ms | 15 ms | 2.35 s | 105 ms | Correct |

This implicates delivery timing, not a second copy sent by the host. A printer buffer underrun is consistent with the results and an [independent Linux report](https://github.com/mvidner/thermal-printer/blob/HEAD/Troubleshooting.md), but the captures cannot show what the firmware did. The printer accepts writes without response. Neither a fixed interval nor a completion count guarantees correct printing on every adapter.

With `MinConnectionInterval=6` and `MaxConnectionInterval=12`, the BlueZ startup defaults applied automatically on three subsequent connections on this Pi (BlueZ 5.72, kernel 6.8.0-1064-raspi). Each connection requested 7.5–15 ms and started at 15 ms without a live update. The printer had only a discovery cache entry; no per-device `info` file or binary change was needed.

| Job | Distinct packets / expected | Host write rate | Captured raster | Paper |
|---|---:|---:|---|---|
| First Test Page | 104/104 | 45.6 packets/s | Exact match | Correct |
| Four-item list | 120/120 | 41.2 packets/s | Visually correct, including timestamp and separator | Four items, then items 1–2 again instead of the timestamp and separator |
| Second Test Page | 104/104 | 43.9 packets/s | Exact match | Correct |

The 15 ms interval fixed the calibration pages but did **not** eliminate all corruption. Both the saved WebUI image and the [reconstructed note](#inspect-a-note-without-reprinting) were correct. In this 384 × 240 capture, the fourth item ended at row 132, rows 133–183 were blank, the timestamp occupied packets 92–99 and the dashed line occupied packets 114–115 (zero-based). The longest host write gap, 105 ms before packet 109, occurred **after** the timestamp writes. The capture shows no host-side repeat and does not establish whether the printer received or processed each packet in time.

Reprinting the same saved note with a fixed 7.5 ms interval changed the result:

| Active interval | Distinct packets | First to last write | Host write rate | Longest gap | Paper |
|---|---:|---:|---:|---:|---|
| 15 ms | 120/120 | 2.89 s | 41.2 packets/s | 105 ms | Repeated items |
| 7.5 ms (live update) | 120/120 | 1.54 s | 77.3 packets/s | 67.4 ms | Correct |

This confirms one successful live reprint, not a universal throughput threshold or a test of fixed 7.5 ms across reconnects.

## 1. Measure the current link

Use the existing binary. Copy [tronic_trace.py](../tools/tronic_trace.py) to the Pi; it needs Python 3.8+ and no packages. `btmon` is part of BlueZ. **Raw captures contain print contents and other Bluetooth traffic.** Keep them private and share only the script's summary.

From the directory containing the script, start recording **before** clicking Test Page:

```sh
mkdir -m 700 tronic-check
sudo btmon -w tronic-check/before.btsnoop >/dev/null
```

Print one Test Page, wait for the job to finish, then stop `btmon` with Ctrl+C. Run:

```sh
sudo cat tronic-check/before.btsnoop | python3 tronic_trace.py -
```

- **Matches built-in Test Page by packet index: yes** means the captured host-to-controller payloads reconstruct the expected page. It does **not** prove over-the-air delivery or printing. Check for sequence warnings too: reconstruction uses the last copy of each index.
- `pause` (`5A 08`) followed by `resume from N` (`5A 05`) can legitimately replay discarded data. An unexpected jump to zero, missing indices, a changed payload on replay or completion before the last write deserves investigation. See the [annotated vendor-app capture](https://github.com/mvidner/thermal-printer/blob/HEAD/Protocol.md#flow-control).
- `BLE setup` shows what the host requested when creating the connection and the active intervals up to the start of printing. For example, `host create: 30–50 ms -> active: 48.75 ms` means Linux still requested the long range. `active: 15 ms -> … -> active: 48.75 ms` indicates a later update. `unknown` means the capture missed the connection event or the controller reported it in an unsupported format.
- Compare first/last write times and the largest gap with the second run. The same active interval in both runs means the intended comparison has not yet been made.

### Inspect a note without reprinting

In the same browser, open **Queue & History → Load** for the affected entry. This loads the PNG submitted for printing, rather than regenerating a new timestamp. The note composer draws the timestamp and cut line into that image; they are not separate printer commands.

To inspect the host writes for the second job of a Test Page → note → Test Page capture, run this in a private directory:

```sh
sudo cat persistent.btsnoop | python3 tronic_trace.py --export-job 2 -
```

Open `tronic-job-2.png` locally. It contains the note, so treat it as private. Export is optional, refuses to overwrite an existing file, and uses the last payload for each packet index, including any full rows of white padding. The script also checks for the Text / Note composer's two-row, 8-on/8-off dashed cut line near the bottom. This check does not recognize timestamps or template dividers.

- If the history PNG is wrong, investigate composition or selection of the preview.
- If history is correct but the capture is not, check for sequence warnings and compare the server's conversion with the uploaded bitmap.
- If both are correct and only the paper repeats items, use **Queue & History → Reprint** for the same entry (it reuses the saved bitmap, density and feed). First confirm the result on a fresh 15 ms connection. Then follow the [live update procedure](#3-test-one-live-connection) and reprint that entry at 7.5 ms. Use the current handle each time.

## 2. Compare with a shorter interval

This **temporary, adapter-wide** test affects new LE connections on `hci0`, not just the printer. It can increase power use. Only do this on an adapter you control. With the printer disconnected, read and record both original values (minimum first):

```sh
sudo cat /sys/kernel/debug/bluetooth/hci0/conn_min_interval
sudo cat /sys/kernel/debug/bluetooth/hci0/conn_max_interval
```

If both files exist, request 7.5 ms (units of 1.25 ms). Set the minimum first so it never exceeds the maximum:

```sh
echo 6 | sudo tee /sys/kernel/debug/bluetooth/hci0/conn_min_interval
echo 6 | sudo tee /sys/kernel/debug/bluetooth/hci0/conn_max_interval
```

Repeat the capture and analysis using `after.btsnoop` instead of `before.btsnoop`, keeping the same density, feed and printer position. Verify the **reported interval actually changed**; device-specific settings can override the defaults. Repeat the three-line note and Test Page in sequence. Restore the recorded values **maximum first, then minimum**, or reboot to undo the temporary settings. Delete the private captures when finished.

### BlueZ startup defaults

If the live update works and changing defaults for **all new BLE connections** is acceptable, try this instead of repeating `lecup` for each job. Shorter intervals can increase power use for other devices. Back up `/etc/bluetooth/main.conf`, then uncomment and set these two keys in the existing `[LE]` section. Do not duplicate the section or change other settings.

```ini
[LE]
MinConnectionInterval=6
MaxConnectionInterval=6
```

If the minimum is already `6`, only change the maximum from `12` to `6`. Reboot the Pi when convenient. Without manually connecting or running `lecup`, capture the saved note, Test Page and saved note again. Look for `host create: 7.5–7.5 ms -> active: 7.5 ms` on each connection. Check that the notes have all four items exactly once, the original timestamp and the cut line, and that the Test Page has its bottom border. To revert, restore the previous values and reboot.

## 3. Test one live connection

Try a **single live connection** instead of changing the defaults again. This requires BlueZ's optional `hcitool` with `lecup` support. The following assumes the Pi's `hci0` adapter. Start `sudo btmon -w tronic-check/live.btsnoop >/dev/null` in one terminal **before connecting**. In another terminal, with the printer on and idle:

```sh
bluetoothctl devices
bluetoothctl connect PRINTER_MAC
sudo hcitool -i hci0 con
```

Substitute the printer's BLE address from the WebUI scan for `PRINTER_MAC`. If it isn't known to BlueZ, run `bluetoothctl --timeout 5 scan on` first. Look for `< LE PRINTER_MAC handle N state 1` in the connection list. Only use the handle for the matching address on that adapter; if it isn't listed or the connection drops, stop and check again. Replace `N` with the decimal handle:

```sh
sudo hcitool -i hci0 lecup --handle=N --min=6 --max=6 --latency=0 --timeout=400
```

Select the same printer explicitly in the WebUI and use **Queue & History → Reprint** for the affected entry, or **Test Page** if that was the failing job. Stop the capture after printing and run:

```sh
sudo cat tronic-check/live.btsnoop | python3 tronic_trace.py -
```

The update requests a fixed 7.5 ms interval with zero peripheral latency and a 4 s supervision timeout. It applies only to this connection; the application disconnects after the job. A successful command alone is not proof: check the **active interval at Start** and any changes during the job.

## 4. Keep the shorter interval for one printer

First try another capture with no manual connection or `lecup`. If each fresh job already starts at 7.5–15 ms and prints correctly, no further change is needed.

### If the printer's `info` file is missing

**Do not create the file or edit the discovery cache.** A file under `cache/` is not a saved device record, even for a public address. Reanalyze an existing capture and check `Peer address type`. Alternatively, run `bluetoothctl info PRINTER_MAC` while the printer is connected; the first line shows `public` or `random`. For a random address, the first octet determines the subtype: `00`–`3F` is non-resolvable private and `40`–`7F` is resolvable private. The prefix alone says nothing about a public address. [BlueZ skips storing private addresses](https://github.com/bluez/bluez/blob/5.82/src/device.c). Pairing or trusting the printer is not required for printing.

If no saved record exists, use the [live update](#3-test-one-live-connection) or the [BlueZ startup defaults](#bluez-startup-defaults). Skip the saved-record procedure below.

### If the printer already has a saved record

[BlueZ loads per-device parameters](https://github.com/bluez/bluez/blob/5.66/src/adapter.c) at startup, and the [Pi kernel prefers them to adapter defaults](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/net/bluetooth/hci_sync.c) when creating a connection. This requests the working range from the outset rather than updating an existing link. This per-device alternative was not tested on the Pi above; it used the adapter-wide startup defaults.

This is an optional administrator workaround, not a public BlueZ configuration API. BlueZ discourages direct edits to its internal storage. Use only an existing saved printer record, with Bluetooth stopped and a backup. The file may contain private keys; never share it. Stopping Bluetooth temporarily disconnects **all** Bluetooth devices, so use SSH or a wired terminal.

1. Get the adapter address from `bluetoothctl list` and the printer address from `bluetoothctl devices`. Replace `ADAPTER_MAC` and `PRINTER_MAC` below with the actual uppercase addresses, including colons. Verify the name and that `AddressType` is `public` or `static`. If the file or those fields are missing, do not create or guess them; use the live procedure instead.

   ```sh
   sudo grep -E '^(Name|AddressType)=' /var/lib/bluetooth/ADAPTER_MAC/PRINTER_MAC/info
   ```

2. Stop Bluetooth, back up the record with its permissions intact and edit just this printer. Choose a new backup name if `info.before-tronic` already exists. If any step fails, do not edit; restart Bluetooth.

   ```sh
   sudo systemctl stop bluetooth
   sudo cp -a -n /var/lib/bluetooth/ADAPTER_MAC/PRINTER_MAC/info /var/lib/bluetooth/ADAPTER_MAC/PRINTER_MAC/info.before-tronic
   sudoedit /var/lib/bluetooth/ADAPTER_MAC/PRINTER_MAC/info
   ```

3. Update the existing section or append it once if absent. Leave all other settings unchanged. The interval unit is 1.25 ms and the timeout unit is 10 ms.

   ```ini
   [ConnectionParameters]
   MinInterval=6
   MaxInterval=6
   Latency=0
   Timeout=400
   ```

4. Run `sudo systemctl start bluetooth`. Start a new capture before printing. **Without** `bluetoothctl connect` or `lecup`, reprint the saved note, print a Test Page, then reprint the note again. Confirm each `Start` line reports 7.5 ms and check the paper. Repeat after a reboot to check persistence.

To undo, stop Bluetooth, restore just the original `[ConnectionParameters]` section from the backup (remove the section if previously absent), then start Bluetooth again. If the controller still uses cached parameters, reboot when convenient. Removing and rediscovering the printer may also discard saved settings.
