"""Run with python3 -m unittest discover -s tools."""

import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path


SCRIPT = Path(__file__).with_name('tronic_trace.py').resolve()


def capture(*jobs):
    data = bytearray(struct.pack('>8sII', b'btsnoop', 1, 2001))

    def write(value):
        att = struct.pack('<BH', 0x52, 8) + value
        l2cap = struct.pack('<HH', len(att), 4) + att
        for i in range(0, len(l2cap), 27):
            part = l2cap[i:i + 27]
            acl = struct.pack('<HH', 1 if not i else 0x1001, len(part)) + part
            data.extend(struct.pack('>IIIIQ', len(acl), len(acl), 4, 0, len(data)))
            data.extend(acl)

    for raster, size in jobs:
        count = len(raster) // size
        cmd = struct.pack('>BBH', 0x5a, 4, count)
        write(cmd + b'\0\0')
        for index in range(count):
            start = index * size
            write(struct.pack('>BH', 0x55, index) + raster[start:start + size] + b'\0')
        write(cmd + b'\1\0')
    return data


class ExportTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)

    def trace(self, data, *args):
        return subprocess.run([sys.executable, SCRIPT, *args, '-'], input=data,
                              capture_output=True, cwd=self.folder)

    def test_selects_second_job_and_preserves_every_dot(self):
        page = bytes(104 * 96)
        note = bytearray(240 * 48)
        for row in (14, 46, 78, 110, 182):
            note[row * 48:row * 48 + 2] = b'\x81\x40'
        note[229 * 48:231 * 48] = b'\xff\x00' * 48
        data = capture((page, 96), (note, 96), (page, 96))
        self.trace(data).check_returncode()
        self.assertFalse(list(self.folder.iterdir()))
        result = self.trace(data, '--export-job', '2')
        result.check_returncode()
        self.assertIn(b'cut-line pattern near bottom: present', result.stdout)
        path = self.folder / 'tronic-job-2.png'
        self.assertEqual(path.stat().st_mode & 0o077, 0)
        png = path.read_bytes()
        self.assertEqual(struct.unpack_from('>IIBB', png, 16), (384, 240, 1, 0))
        size = struct.unpack_from('>I', png, 33)[0]
        rows = zlib.decompress(png[41:41 + size])
        expected = b''.join(b'\0' + bytes(v ^ 255 for v in note[i:i + 48])
                            for i in range(0, len(note), 48))
        self.assertEqual(rows, expected)
        self.assertNotEqual(self.trace(data, '--export-job', '2').returncode, 0)
        self.assertEqual(path.read_bytes(), png)

    def test_repeated_prefix_is_not_a_footer(self):
        prefix = bytes([0x81]) * 48 * 64
        result = self.trace(capture((prefix + bytes(112 * 48) + prefix, 96)),
                            '--export-job', '1')
        result.check_returncode()
        self.assertIn(b'cut-line pattern near bottom: not detected', result.stdout)

    def test_alternate_packet_size_and_missing_job(self):
        data = capture((bytes(208), 104))
        self.assertNotEqual(self.trace(data, '--export-job', '2').returncode, 0)
        self.assertFalse(list(self.folder.iterdir()))
        result = self.trace(data, '--export-job', '1')
        result.check_returncode()
        self.assertIn(b'384 x 4, including padding', result.stdout)
