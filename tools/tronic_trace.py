"""Summarize TRONIC jobs in a btmon capture. Raster export is opt-in."""

import argparse
import hashlib
import os
import struct
import sys
import zlib

# SHA-256 of img::generate_test_pattern().pack_msb(): 384 x 208, no packet padding.
TEST_PAGE = 'b9b206f285275d1b14bc3ade5ce57cdd5cd9cef60e49dff65cfc64e2de9d6d98'


def records(stream):
    magic, version, link = struct.unpack('>8sII', stream.read(16))
    if (magic, version) != (b'btsnoop\0', 1) or link not in (2001, 1002):
        raise ValueError('expected btmon (Linux monitor) or H4 btsnoop capture')
    while header := stream.read(24):
        size, length, flags, drops, stamp = struct.unpack('>IIIIQ', header)
        if size != length or length > 65540:
            raise ValueError('truncated or invalid record')
        data = stream.read(length)
        if len(data) != length or drops:
            raise ValueError('incomplete capture or dropped records; recapture the job')
        if link == 2001:
            adapter, kind = flags >> 16, flags & 0xffff
        elif data and data[0] in (1, 2, 4):  # H4 command, ACL or event
            adapter, kind = 0, {1: 2, 2: 4 + (flags & 1), 4: 3}[data[0]]
            data = data[1:]
        else:
            continue
        yield stamp, adapter, kind, data


def export_png(number, raster):
    def chunk(tag, data):
        return struct.pack('>I', len(data)) + tag + data + struct.pack('>I', zlib.crc32(tag + data))

    # TRONIC and 1-bit PNG both pack MSB first, but 1 means white in grayscale PNG.
    # Only the final packet can end in a partial (white padding) row.
    height, partial = divmod(len(raster), 48)
    if partial and any(raster[-partial:]):
        raise ValueError('non-white partial raster row')
    rows = [raster[i * 48:(i + 1) * 48] for i in range(height)]
    invert = bytes(reversed(range(256)))
    pixels = b''.join(b'\0' + row.translate(invert) for row in rows)
    header = struct.pack('>IIBBBBB', 384, height, 1, 0, 0, 0, 0)
    path = f'tronic-job-{number}.png'
    with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), 'wb') as out:
        out.write(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', header))
        out.write(chunk(b'IDAT', zlib.compress(pixels)) + chunk(b'IEND', b''))
    print(f'Exported job {number} by packet index: {path} (384 x {height}, including padding)')
    # Text / Note draws a 2px full-width stroke with an 8-on, 8-off dash pattern.
    dash = b'\xff\x00' * 24
    cut = any(rows[i - 1] == rows[i] == dash for i in range(max(1, height - 19), height))
    print('Note cut-line pattern near bottom:', 'present' if cut else 'not detected')


class Job:
    def __init__(self, stamp, count, attr, interval, export=None):
        self.export = export
        self.start, self.count, self.attr = stamp, count, attr
        self.next = self.writes = self.gap = 0
        self.last = None
        self.first_write = self.last_write = None
        self.payloads = {}
        print(f'\nStart: {count} packets, BLE interval: {interval} ms')

    def frame(self, stamp, tx, attr, value):
        ms = (stamp - self.start) / 1000
        prefix = f'{ms:8.1f} ms'
        if tx and attr == self.attr and value[:1] == b'\x55' and len(value) >= 3:
            index = int.from_bytes(value[1:3], 'big')
            if index != self.next:
                print(prefix, f'expected packet {self.next}, saw {index}')
            if len(value) not in (100, 108) or value[-1] != 0 or index >= self.count:
                print(prefix, f'invalid packet {index}, length {len(value)}')
            if self.last is not None and ms - self.last > self.gap:
                self.gap, self.gap_at = ms - self.last, index
            if index in self.payloads and self.payloads[index] != value[3:-1]:
                print(prefix, f'payload changed on replay of packet {index}')
            if not self.writes:
                self.first_write = ms
            self.last_write = ms
            self.payloads[index] = value[3:-1]
            self.next, self.last = index + 1, ms
            self.writes += 1
        elif not tx and value[:2] == b'\x5a\x08':
            print(prefix, f'pause at next={self.next}')
            self.last = None
        elif not tx and value[:2] == b'\x5a\x05' and len(value) >= 4:
            index = int.from_bytes(value[2:4], 'big')
            print(prefix, f'resume from {index} at next={self.next}')
            self.next, self.last = index, None
        elif not tx and value[:2] == b'\x5a\x06' and len(value) >= 4:
            count = int.from_bytes(value[2:4], 'big')
            print(prefix, f'printer reports {count}, host next={self.next},',
                  f'distinct={len(self.payloads)}')

    def summary(self):
        print(f'{self.writes} writes, {len(self.payloads)}/{self.count} distinct indices')
        if self.writes:
            print(f'First/last write: {self.first_write:.1f}/{self.last_write:.1f} ms after start')
            # N writes span N-1 intervals. This is HCI timing, not printer acknowledgments.
            elapsed = self.last_write - self.first_write
            if elapsed > 0:
                rate = (self.writes - 1) * 1000 / elapsed
                print(f'Host write rate including pauses and replays: {rate:.1f} packets/s')
        if self.gap:
            print(f'Longest gap excluding pause/resume: {self.gap:.1f} ms',
                  f'before packet {self.gap_at}')
        if not self.count or self.payloads.keys() != set(range(self.count)):
            if self.export:
                raise ValueError('cannot export job with missing or invalid packet indices')
            return
        raster = b''.join(self.payloads[i] for i in range(self.count))
        if len(raster) == 9984:
            match = hashlib.sha256(raster).hexdigest() == TEST_PAGE
            print('Matches built-in Test Page by packet index:', 'yes' if match else 'no')
        if self.export:
            sizes = {len(payload) for payload in self.payloads.values()}
            if sizes not in ({96}, {104}):
                raise ValueError('cannot export mixed or invalid packet sizes')
            export_png(self.export, raster)


def att_frame(fragments, key, kind, data):
    # A single ATT write can span multiple HCI ACL packets on the Pi.
    handle, length = struct.unpack_from('<HH', data)
    if len(data) != length + 4:
        raise ValueError('incomplete ACL packet')
    if (handle >> 12) & 3 != 1:
        fragments[key, kind] = bytearray()
    buf = fragments.get((key, kind))
    if buf is None:
        return None
    buf.extend(data[4:])
    if len(buf) < 4 or len(buf) < 4 + int.from_bytes(buf[:2], 'little'):
        return None
    del fragments[key, kind]
    # ATT fixed channel, Write Command (TX) or Handle Value Notification (RX).
    if len(buf) < 7 or buf[2:4] != b'\x04\x00' or buf[4] != (0x52 if kind == 4 else 0x1b):
        return None
    return int.from_bytes(buf[5:7], 'little'), buf[7:]


def interval_range(data, offset):
    low, high = struct.unpack_from('<HH', data, offset)
    return f'{low * 1.25:g}–{high * 1.25:g} ms'


def peer_address_type(event):
    # Both LE connection-complete events carry the peer address least significant byte first.
    if event[7] == 1:
        subtype = ('private non-resolvable', 'private resolvable', 'reserved', 'static')
        return f'random ({subtype[event[13] >> 6]})'
    return {0: 'public', 2: 'public identity', 3: 'random identity'}.get(event[7], 'unknown')


def analyze(stream, export_job=None):
    intervals, fragments, jobs = {}, {}, {}
    pending, history, address_types = {}, {}, {}
    job_number = 0
    for stamp, adapter, kind, data in records(stream):
        if kind == 2:  # HCI commands have a three-byte header.
            opcode = struct.unpack_from('<H', data)[0]
            params = data[3:]
            # Only one outgoing LE connection attempt can be pending per adapter.
            if opcode == 0x200d:
                pending[adapter] = interval_range(params, 13)
            elif opcode == 0x2043:  # LE Extended Create Connection: one block per PHY.
                pending[adapter] = ', '.join(interval_range(params, pos)
                                             for pos in range(14, len(params), 16))
            elif opcode == 0x200e:
                pending.pop(adapter, None)
            elif opcode in (0x2013, 0x2020):
                key = adapter, struct.unpack_from('<H', params)[0]
                label = 'host update' if opcode == 0x2013 else 'host reply'
                history.setdefault(key, []).append(f'{label}: {interval_range(params, 2)}')
        elif kind == 3 and data[:1] == b'\x3e' and len(data) >= 6:
            event = data[2]
            if event == 6:  # LE Remote Connection Parameter Request has no status byte.
                key = adapter, struct.unpack_from('<H', data, 3)[0]
                history.setdefault(key, []).append(f'peer request: {interval_range(data, 5)}')
                continue
            offset = {1: 14, 10: 26, 3: 6}.get(event)
            if not offset or data[3] != 0:
                continue
            key = adapter, struct.unpack_from('<H', data, 4)[0]
            intervals[key] = struct.unpack_from('<H', data, offset)[0] * 1.25
            if event != 3:
                address_types[key] = peer_address_type(data)
                request = pending.pop(adapter, None) if data[6] == 0 else None
                history[key] = [f'host create: {request}'] if request else []
            history.setdefault(key, []).append(f'active: {intervals[key]:g} ms')
            if key in jobs:
                print(f'BLE interval changed to {intervals[key]} ms')
        elif kind == 3 and data[:1] == b'\x05':
            key = adapter, struct.unpack_from('<H', data, 3)[0]
            intervals.pop(key, None)
            history.pop(key, None)
            address_types.pop(key, None)
            if key in jobs:
                print('Disconnected before job end')
                jobs.pop(key).summary()
        elif kind in (4, 5):
            key = adapter, struct.unpack_from('<H', data)[0] & 0xfff
            frame = att_frame(fragments, key, kind, data)
            if frame is None:
                continue
            attr, value = frame
            if kind == 4 and value[:2] == b'\x5a\x04' and len(value) >= 6:
                if key in jobs:
                    jobs.pop(key).summary()
                if value[4] == 0:
                    job_number += 1
                    count = int.from_bytes(value[2:4], 'big')
                    export = job_number if job_number == export_job else None
                    jobs[key] = Job(stamp, count, attr, intervals.get(key, 'unknown'), export)
                    if key in address_types:
                        print('Peer address type:', address_types[key])
                    if history.get(key):
                        print('BLE setup:', ' -> '.join(history[key]))
            elif key in jobs:
                jobs[key].frame(stamp, kind == 4, attr, value)
    for job in jobs.values():
        print('Capture ended before job end')
        job.summary()
    if not job_number:
        raise ValueError('no TRONIC start command found; start btmon before connecting')
    if export_job is not None and not 1 <= export_job <= job_number:
        raise ValueError(f'job number must be between 1 and {job_number}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('capture', type=argparse.FileType('rb'))
    parser.add_argument('--export-job', type=int, metavar='N',
                        help='save the Nth job (1-based) as a private tronic-job-N.png')
    args = parser.parse_args()
    try:
        analyze(args.capture, args.export_job)
    except (OSError, ValueError, struct.error) as error:
        sys.exit(f'Cannot analyze capture: {error}')
