## Fix TRONIC print truncation, premature completion and job synchronization

### Summary

This PR addresses several reliability issues in the TRONIC BLE thermal printer transmission pipeline that could result in incomplete prints, premature job completion and potential interference between consecutive print jobs.

The investigation was prompted by two observed hardware symptoms:

- **Truncated prints:** only the beginning of the bitmap was printed, with the remaining portion missing.
- **Interlaced print jobs:** a portion of the previous bitmap appeared in the middle of a subsequent print, suggesting that printer-side buffering or job synchronization was not working correctly.

The changes introduce stricter transmission state management, improved error handling, exclusive access to printer operations through the WebUI, and a hardware-independent regression test suite that verifies bitmap integrity at the BLE write boundary.

### Root cause analysis

The investigation identified multiple defects in the TRONIC transmission state machine.

#### 1. Premature print completion

Previously, the transmission loop considered a print job complete whenever the printer reported a progress count greater than or equal to the expected packet count:

```rust
if count >= total_packets {
    *done = true;
}
```

This condition did not verify whether the application had actually transmitted all packets belonging to the current job.

Since TRONIC progress notifications do not contain a job identifier, a delayed or stale notification could incorrectly terminate an active transmission.

This behavior was reproduced in a regression test:

| Metric | Expected | Before fix | After fix |
|---|---:|---:|---:|
| Bitmap dimensions | 384 × 17 px | 384 × 17 px | 384 × 17 px |
| Data packets transmitted | 10 | 1 | 10 |
| Total frames, including start/end | 12 | 3 | 12 |
| Complete bitmap transmitted | Yes | ❌ No | ✅ Yes |
| Application reported success | Yes | ⚠️ Yes | ✅ Yes |

The original implementation reported a successful print despite transmitting only **10% of the expected data packets** in this simulated failure scenario.

The updated implementation rejects progress notifications that exceed the number of packets already transmitted and requires an exact completion count.

#### 2. Unvalidated packet retransmission requests

The previous implementation accepted arbitrary packet indices from the printer:

```rust
*next_idx = idx;
*paused = false;
```

An unexpected forward request could therefore skip an entire section of the bitmap.

The updated implementation validates incoming packet requests and permits only legitimate resume or rewind operations.

| Request | Behavior |
|---|---|
| Previously transmitted packet | Retransmit from the requested index |
| Next expected packet | Resume transmission |
| Unsent future packet | Ignore and log a warning |
| Out-of-range packet | Ignore and log a warning |

This preserves retransmission support while preventing gaps in the outgoing bitmap.

#### 3. Timeouts incorrectly reported as successful prints

Previously, exceeding `PRINT_DONE_TIMEOUT` caused the transmission loop to exit without returning an error.

Execution then continued through the normal completion path, potentially:

- Sending the end-print command.
- Advancing the paper.
- Reporting 100% progress.
- Returning a successful `PrintReport`.
- Allowing the WebUI queue to start the next job.

A timeout now returns an explicit `BleError::Timeout`, preventing incomplete jobs from being treated as successful.

#### 4. BLE notification stream closure treated as completion

A closed BLE notification stream could previously terminate the transmission loop and fall through to the successful completion path.

The updated implementation introduces `BleError::NotificationsClosed` and treats unexpected notification loss as a failed print.

The end/stop command is still attempted after a transmission failure, without masking the original error.

#### 5. Incorrect timeout management

Previously, receiving any notification on the TRONIC RX characteristic reset the print completion deadline.

Periodic battery and printer status notifications could therefore keep an otherwise stalled job alive indefinitely.

The timeout is now extended only when genuine forward progress occurs:

- A previously unsent packet is successfully submitted.
- The printer reports an increased, valid progress count.

Repeated progress notifications, telemetry and retransmissions of previously submitted packets no longer indefinitely extend the deadline.

#### 6. Concurrent WebUI printer operations

The existing asynchronous job management prevented multiple background print jobs from running simultaneously. However, synchronous printing and paper-feed operations could bypass that protection.

A shared exclusive printer lock now prevents conflicting operations across the following endpoints:

| Endpoint | Operation | Protected |
|---|---|:---:|
| `POST /api/print` | Synchronous printing | ✅ |
| `POST /api/print/start` | Asynchronous printing | ✅ |
| `POST /api/test-page` | Calibration page printing | ✅ |
| `POST /api/feed` | Paper advancement | ✅ |

Conflicting requests return HTTP `409 Conflict` rather than attempting to communicate with a printer already in use.

Cancellation remains available during asynchronous printing, and exclusive access is retained until the cancelled operation finishes.

---

### Architecture and testability improvements

The TRONIC transmission loop has been extracted into `send_tronic()` behind a small `TronicWriter` abstraction.

This allows the same production transmission logic to operate against either a physical BLE peripheral or a simulated receiver.

```mermaid
flowchart TD
    A[BinaryImage] --> B[MSB-first bitmap packing]
    B --> C[TRONIC packet generation]
    C --> D[Production transmission loop]
    D --> E[TronicWriter]
    E --> F[Physical BLE peripheral]
    E --> G[Simulated BLE receiver]
    F --> H[TRONIC thermal printer]
    G --> I[Captured protocol frames]
    I --> J[Independent bitmap decoder]
    J --> K{Pixel-perfect comparison}
    A --> K
    G -->|Simulated notifications| D
    K -->|Match| L[Test passes]
    K -->|Mismatch| M[Report packet and pixel location]
```

The simulated receiver operates at the BLE write boundary rather than testing only the packet-generation functions.

This distinction is important because a correctly encoded bitmap can still be truncated or corrupted by incorrect transmission state management.

### Bitmap integrity verification

The new regression tests independently decode captured TRONIC data frames and compare their contents against the original `BinaryImage`.

The decoder deliberately does not reuse the production `pack_msb()` implementation, avoiding a situation where the same encoding defect could exist on both sides of the comparison.

The tests verify:

- Start-print and end-print command framing.
- Expected packet count.
- Packet sequence numbering.
- Packet payload length.
- Packet header and terminator bytes.
- MSB-first pixel ordering.
- Every original bitmap pixel, including the final pixel.
- Zero-filled padding after the bitmap.
- Packet indices crossing the 8-bit boundary.
- Correct reconstruction following retransmission.
- Independence of consecutive print jobs.

Both negotiated TRONIC payload sizes are covered:

| Property | 96-byte payload | 104-byte payload |
|---|---:|---:|
| Bitmap width | 384 px | 384 px |
| Bytes per bitmap row | 48 | 48 |
| Rows per packet | 2 | 2⅙ |
| Complete BLE frame size | 100 bytes | 108 bytes |
| Padding alignment | 192 bytes | 208 bytes |
| Packet boundaries aligned with rows | Yes | Not always |

The 104-byte variant is particularly relevant because packet boundaries can cross bitmap rows.

---

### Regression test coverage

#### TRONIC transport tests

New file: `src/ble/tronic_tests.rs`

| Test | Purpose |
|---|---|
| `tronic_roundtrip_preserves_every_pixel_and_white_padding` | Verifies complete bitmap integrity across multiple image heights and both payload sizes. |
| `previous_job_progress_and_forward_requests_cannot_skip_pixels` | Verifies that premature completion notifications and forward packet requests cannot truncate the bitmap. |
| `consecutive_jobs_ignore_a_delayed_completion_from_the_previous_bitmap` | Simulates consecutive jobs sharing a notification stream, including stale completion notifications and a blank bitmap. |
| `pause_and_retransmission_restore_the_missing_tail` | Verifies that transmission stops while paused and correctly replays requested packets. |
| `notification_loss_is_not_success` | Ensures unexpected notification stream closure results in an error. |
| `missing_final_progress_times_out_instead_of_reporting_success` | Ensures incomplete jobs time out even when telemetry and repeated progress notifications continue. |

#### WebUI synchronization tests

Added to `src/web.rs`:

| Test | Purpose |
|---|---|
| `background_print_blocks_feed_and_sync_print_until_cancellation_finishes` | Ensures printer access remains exclusive throughout cancellation. |
| `foreground_operation_blocks_all_printer_routes_without_becoming_cancellable` | Ensures foreground operations prevent conflicting requests. |
| `failed_background_job_emits_error_and_releases_printer` | Verifies error propagation and lock release after failure. |

All new tests run without Bluetooth hardware.

Tokio's `test-util` feature is enabled as a development dependency, allowing timeout and flow-control scenarios to execute against a simulated clock without introducing real-time delays into the test suite.

---

### Validation results

Three newly introduced regression tests reproduced failures against the original transmission logic before the fixes were applied.

| Regression scenario | Before fix | After fix |
|---|:---:|:---:|
| Premature completion and forward packet requests | ❌ Failed | ✅ Passed |
| Missing final progress notification | ❌ Failed | ✅ Passed |
| Unexpected notification stream closure | ❌ Failed | ✅ Passed |
| Pixel-perfect bitmap round-trip | ✅ Passed | ✅ Passed |
| Pause and retransmission | ✅ Passed | ✅ Passed |

The successful bitmap round-trip tests against the original encoder also help narrow the investigation: the existing bitmap packing and packet generation preserved the tested input images, while the transmission state machine exhibited reproducible failures.

#### Complete test suite

| Component | Tests | Result |
|---|---:|:---:|
| Image processing | 5 | ✅ |
| TRONIC protocol | 3 | ✅ |
| TRONIC BLE transport | 6 | ✅ |
| Cat Printer protocol | 1 | ✅ |
| WebUI backend | 6 | ✅ |
| **Total** | **21** | **✅ All passed** |

#### Quality checks

| Command | Result |
|---|:---:|
| `cargo fmt -- --check` | ✅ Passed |
| `cargo clippy --locked --all-targets -- -D warnings` | ✅ Passed |
| `cargo check --locked` | ✅ Passed |
| `cargo test --locked` | ✅ 21 passed, 0 failed |
| `git diff --check` | ✅ Passed |

Validated on Ubuntu 24.04 LTS (Noble), ARM64.

---

### Files changed

| File | Changes |
|---|---|
| `src/ble.rs` | TRONIC transmission state management, packet validation, completion detection, timeout handling, error propagation and mockable BLE writer. |
| `src/ble/tronic_tests.rs` | Hardware-independent bitmap integrity and transport regression tests. |
| `src/web.rs` | Exclusive printer access, improved job synchronization and concurrency regression tests. |
| `Cargo.toml` | Enable Tokio test utilities for deterministic asynchronous testing. |
| `README.md` | Document native Linux build dependencies and TRONIC regression testing. |

### Compatibility and behavioral changes

- No changes to the TRONIC wire format.
- No changes to authentication or CRC calculation.
- No changes to image processing or dithering algorithms.
- No changes to Cat Printer protocol encoding.
- No changes to CLI arguments or existing HTTP endpoint paths.
- No new runtime dependencies.

Intentional behavioral changes:

- Incomplete TRONIC jobs now return errors instead of false success reports.
- Conflicting WebUI printer operations return HTTP `409 Conflict`.
- Print jobs exceeding the TRONIC 16-bit packet count limit are explicitly rejected rather than allowing integer truncation.
- Invalid packet requests and premature progress notifications are ignored and logged.

---

### How to test

#### Automated testing

On Ubuntu/Debian:

```sh
sudo apt install build-essential libdbus-1-dev pkg-config
```

Run the TRONIC-specific regression tests:

```sh
cargo test --locked ble::tronic_tests
```

Run the WebUI tests:

```sh
cargo test --locked web::tests
```

Run the complete validation suite:

```sh
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

#### Physical printer testing

Start the WebUI with debug logging:

```sh
cargo run --release -- --log-level debug serve
```

Recommended hardware validation checklist:

- [ ] Print a short bitmap and verify the first and final rows.
- [ ] Print a long bitmap spanning more than 256 packets.
- [ ] Print several visually distinct images consecutively.
- [ ] Alternate between long and short print jobs.
- [ ] Print a predominantly black bitmap followed by a predominantly white bitmap.
- [ ] Verify that no content from a previous job appears in subsequent prints.
- [ ] Cancel an active print and immediately submit another bitmap.
- [ ] Verify that paper-feed operations are rejected during printing.
- [ ] Verify that interrupted jobs do not report successful completion.
- [ ] Verify that the WebUI queue advances only after successful completion.
- [ ] Confirm normal operation on both macOS and Linux.
- [ ] Confirm compatibility with both negotiated TRONIC payload sizes, where hardware is available.

---

### Limitations and follow-up investigation

The automated tests establish that the application submits the expected bitmap contents to the BLE writer under the simulated protocol conditions.

They do **not** establish that every packet reaches the physical printer or that the printer firmware processes every received packet correctly.

The implementation continues to use BLE writes without response (`WriteType::WithoutResponse`), so successful submission to the Bluetooth stack is not equivalent to confirmed physical delivery.

Additionally, the TRONIC protocol's progress notifications do not contain explicit job identifiers. The new validation prevents premature completion while packets remain unsent, but cannot distinguish every possible stale notification from a legitimate one after all packets have been submitted.

The observed truncation has a reproducible software-level explanation. The previous-job interlacing symptom remains a plausible consequence of incomplete transmission or printer-side buffer synchronization, but requires physical hardware validation before its root cause can be conclusively established.

Potential follow-up improvements include:

- Optional timestamped capture of outgoing BLE frames and incoming notifications.
- Reconstruction of captured outgoing bitmap data into diagnostic PNG files.
- Further investigation of printer-side buffering and flow-control behavior.
- Verification of start-print acknowledgement semantics.
- Hardware-validated recovery procedures following cancellation or connection loss.
- Evaluation of adaptive packet pacing if printer buffer exhaustion is observed.

### Conclusion

This PR fixes multiple independently reproducible transmission defects and introduces regression coverage for the complete software-side path from a generated monochrome bitmap through TRONIC packet transmission.

Most importantly, **a print job can no longer be reported as successfully completed merely because the transmission loop terminated**. Successful completion now requires submission of the complete packet sequence and a matching printer progress notification.

The changes provide a substantially stronger foundation for reliable consecutive printing and for diagnosing any remaining hardware-specific issues.
