# Fix premature TRONIC print completion and document the Raspberry Pi BLE timing fix

## Summary

TRONIC prints could stop early, repeat the top of the image, or show fragments of a previous job. This PR addresses two distinct failure modes: the application could report success before finishing a transfer, and a Raspberry Pi Zero 2 W could submit the correct bitmap but still produce corrupted paper output.

The Rust changes prevent false success and overlapping printer operations. **On the affected Pi, reliable printing also required a 7.5 ms BLE connection interval.** The application does not change system Bluetooth settings automatically.

## What changed

- **TRONIC transport:** Require all packets to be submitted and an exact completion count. Reject requests that skip unsent data, preserve pause and retransmission support, and return errors for stalled transfers, lost notifications and oversized jobs. Status heartbeats no longer keep a stalled job alive.
- **WebUI:** Serialize synchronous prints, background jobs, test pages and paper feeds. Conflicting requests return HTTP `409 Conflict`. Cancellation retains exclusive access until the active operation exits.
- **Diagnostics:** `tools/tronic_trace.py` analyzes Bluetooth captures for negotiated intervals, packet order, pauses, replays and write timing. It checks the built-in Test Page against a known bitmap and can reconstruct a selected job as a PNG. Captures and exported images may contain private content; keep them local and out of Git.
- **Documentation:** `docs/tronic-linux.md` covers capture analysis, a one-connection timing test, persistent BlueZ settings and rollback. The TRONIC wire format, authentication, bitmap encoding and Cat Printer protocol are unchanged.

## Hardware findings

Tested with a Lidl TRONIC Thermo Printer on a Raspberry Pi Zero 2 W running BlueZ 5.72 and Linux `6.8.0-1064-raspi`.

| Active BLE interval | Job | Distinct packets | Host write rate | Physical result |
|---|---|---:|---:|---|
| 48.75 ms | Test Page, two runs | 104/104 each | 12.4–18.6 packets/s | Top repeated; bottom missing |
| 15 ms | Test Pages before and after the note | 104/104 each | 43.9–45.6 packets/s | Both correct |
| 15 ms | Four-item note | 120/120 | 41.2 packets/s | First two items repeated instead of the timestamp and cut line |
| 7.5 ms | Same saved note | 120/120 | 77.3 packets/s | Correct |

The failed note looked correct both in WebUI history and in the image reconstructed from the Pi's host-to-controller writes. Reprinting the saved bitmap at 7.5 ms reduced the time between first and last write from 2.89 s to 1.54 s. The printer reported completion in both cases.

This points to a delivery timing problem consistent with printer buffer underrun. The captures cannot establish how the firmware consumed the data. A successful completion notification or calibration page alone is not sufficient to verify the fix.

## Deployment on affected Linux hosts

After testing the shorter interval on a live connection, set both values in the existing `[LE]` section of `/etc/bluetooth/main.conf` and reboot:

```ini
[LE]
MinConnectionInterval=6
MaxConnectionInterval=6
```

The units are 1.25 ms. These defaults affect other BLE connections and can increase power use. Back up the configuration first; restore the previous settings and reboot to revert. The timing workaround requires no application privileges or binary rebuild.

## Validation

- [x] `cargo fmt -- --check`
- [x] `cargo clippy --locked --all-targets -- -D warnings`
- [x] `cargo test --locked` — 21 tests passed, including pixel-level packet reconstruction for both payload sizes, stale notifications, retransmissions, timeouts and WebUI exclusivity.
- [x] `python3 -B -m unittest discover -s tools -v` — 3 tests passed for capture selection, raster export and footer detection.
- [x] Hardware retest after configuring fixed 7.5 ms startup defaults: the saved four-item note, Test Page, repeated note and longer checklist all printed correctly across fresh connections.
