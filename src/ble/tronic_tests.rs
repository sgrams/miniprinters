use super::*;
use crate::img::PRINT_WIDTH;
use btleplug::api::ValueNotification;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use rand::{SeedableRng, rngs::StdRng};

type Replies = UnboundedSender<ValueNotification>;

fn notify(tx: &Replies, value: &[u8]) {
    tx.unbounded_send(ValueNotification {
        uuid: tronic::RX_CHARACTERISTIC_UUID,
        value: value.to_vec(),
    })
    .unwrap();
}

fn progress(tx: &Replies, count: usize) {
    let [hi, lo] = u16::try_from(count).unwrap().to_be_bytes();
    notify(tx, &[0x5a, 0x06, hi, lo]);
}

fn bitmap(height: usize) -> BinaryImage {
    let mut img = BinaryImage::blank(PRINT_WIDTH, height);
    let mut rng = StdRng::seed_from_u64(height as u64);
    for px in &mut img.pixels {
        *px = rng.next_u32() & 1 != 0;
    }
    img.set(PRINT_WIDTH - 1, height - 1, true);
    img
}

fn packet_count(img: &BinaryImage, size: usize) -> usize {
    (img.height * 48).div_ceil(2 * size) * 2
}

struct Capture<F>(F);

impl<F: FnMut(&[u8]) + Send> TronicWriter for Capture<F> {
    async fn write(&mut self, frame: &[u8]) -> Result<(), btleplug::Error> {
        (self.0)(frame);
        Ok(())
    }
}

async fn simulate(
    img: &BinaryImage,
    size: usize,
    mut on_packet: impl FnMut(usize, &Replies) + Send,
) -> (Result<usize, BleError>, Vec<Vec<u8>>) {
    let (tx, rx) = unbounded();
    let mut frames = Vec::new();
    let result = send_tronic(
        img,
        size,
        rx,
        Capture(|frame: &[u8]| {
            frames.push(frame.to_vec());
            if frame[0] == 0x55 {
                on_packet(u16::from_be_bytes([frame[1], frame[2]]) as usize, &tx);
            }
        }),
        &mut None,
        &None,
        &AtomicBool::new(false),
    )
    .await;
    (result, frames)
}

// Decode the captured writes without calling the production encoder or pack_msb.
fn assert_bitmap(img: &BinaryImage, size: usize, frames: &[Vec<u8>]) {
    let count = packet_count(img, size);
    let [hi, lo] = u16::try_from(count).unwrap().to_be_bytes();
    assert_eq!(frames[0], [0x5a, 4, hi, lo, 0, 0]);
    assert_eq!(frames.len(), count + 2, "incomplete or duplicated payload");
    assert_eq!(frames[count + 1], [0x5a, 4, hi, lo, 1, 0]);
    for (idx, frame) in frames[1..=count].iter().enumerate() {
        assert_eq!(frame.len(), size + 4);
        assert_eq!(frame[0], 0x55);
        assert_eq!(u16::from_be_bytes([frame[1], frame[2]]) as usize, idx);
        assert_eq!(frame[size + 3], 0);
        for (byte, value) in frame[3..3 + size].iter().enumerate() {
            for bit in 0..8 {
                let offset = (idx * size + byte) * 8 + bit;
                let expected = img.pixels.get(offset).copied().unwrap_or(false);
                assert_eq!(
                    value & (0x80 >> bit) != 0,
                    expected,
                    "packet {idx}, pixel ({}, {}), payload {size}, height {}",
                    offset % PRINT_WIDTH,
                    offset / PRINT_WIDTH,
                    img.height
                );
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn tronic_roundtrip_preserves_every_pixel_and_white_padding() {
    for size in [96, 104] {
        for height in [1, 3, 4, 5, 12, 13, 14, 1025] {
            let img = bitmap(height);
            let total = packet_count(&img, size);
            let (result, frames) = simulate(&img, size, |idx, tx| {
                if idx + 1 == total {
                    progress(tx, total);
                }
            })
            .await;
            assert_eq!(result.unwrap(), total);
            assert_bitmap(&img, size, &frames);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn previous_job_progress_and_forward_requests_cannot_skip_pixels() {
    let img = bitmap(17);
    let total = packet_count(&img, 96);
    let (result, frames) = simulate(&img, 96, |idx, tx| match idx {
        0 => progress(tx, total + 2),
        1 => progress(tx, total),
        2 => notify(tx, &[0x5a, 5, 0, 7]),
        n if n + 1 == total => progress(tx, total),
        _ => {}
    })
    .await;
    assert_eq!(result.unwrap(), total);
    assert_bitmap(&img, 96, &frames);
}

#[tokio::test(start_paused = true)]
async fn consecutive_jobs_ignore_a_delayed_completion_from_the_previous_bitmap() {
    for size in [96, 104] {
        let (tx, mut rx) = unbounded();
        for img in [bitmap(51), bitmap(27), BinaryImage::blank(PRINT_WIDTH, 27)] {
            let total = packet_count(&img, size);
            let mut frames = Vec::new();
            let result = send_tronic(
                &img,
                size,
                &mut rx,
                Capture(|frame: &[u8]| {
                    frames.push(frame.to_vec());
                    if frame[0] == 0x55 && frames.len() == total + 1 {
                        progress(&tx, total);
                    }
                }),
                &mut None,
                &None,
                &AtomicBool::new(false),
            )
            .await;
            assert_eq!(result.unwrap(), total);
            assert_bitmap(&img, size, &frames);
            // Leave a duplicate completion in the stream for the next job.
            progress(&tx, total);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn pause_and_retransmission_restore_the_missing_tail() {
    let img = bitmap(21);
    let total = packet_count(&img, 104);
    let mut retried = false;
    let mut resume_at = None;
    let (result, mut frames) = simulate(&img, 104, |idx, tx| {
        if idx == 3 && !retried {
            retried = true;
            notify(tx, &[0x5a, 8]);
            let tx = tx.clone();
            let resume = time::Instant::now() + Duration::from_millis(50);
            resume_at = Some(resume);
            tokio::spawn(async move {
                time::sleep_until(resume).await;
                notify(&tx, &[0x5a, 5, 0, 2]);
            });
        } else if let Some(resume) = resume_at {
            assert!(time::Instant::now() >= resume, "wrote while paused");
            if idx + 1 == total {
                progress(tx, total);
            }
        }
    })
    .await;
    assert_eq!(result.unwrap(), total);
    assert_eq!(
        frames[3..5],
        frames[5..7],
        "expected replay of packets 2, 3"
    );
    frames.drain(3..5);
    assert_bitmap(&img, 104, &frames);
}

#[tokio::test(start_paused = true)]
async fn notification_loss_is_not_success() {
    for close_at in [0, 3] {
        let (result, frames) = simulate(&bitmap(8), 96, |idx, tx| {
            if idx == close_at {
                tx.close_channel();
            }
        })
        .await;
        assert!(matches!(result, Err(BleError::NotificationsClosed)));
        assert_eq!(frames.last().unwrap(), &[0x5a, 4, 0, 4, 1, 0]);
    }
}

#[tokio::test(start_paused = true)]
async fn missing_final_progress_times_out_instead_of_reporting_success() {
    let start = time::Instant::now();
    let (result, frames) = simulate(&bitmap(8), 96, |idx, tx| {
        if idx == 3 {
            progress(tx, 3);
            let tx = tx.clone();
            tokio::spawn(async move {
                time::sleep(PRINT_DONE_TIMEOUT / 2).await;
                notify(&tx, &[0x5a, 2, 100, 0, 0, 0, 0, 3]);
                progress(&tx, 3);
            });
        }
    })
    .await;
    assert!(matches!(result, Err(BleError::Timeout(_))));
    assert!(start.elapsed() >= PRINT_DONE_TIMEOUT);
    assert!(start.elapsed() < PRINT_DONE_TIMEOUT + Duration::from_secs(1));
    assert_eq!(frames.last().unwrap(), &[0x5a, 4, 0, 4, 1, 0]);
}
