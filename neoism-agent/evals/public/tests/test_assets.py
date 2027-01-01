"""Offline asset tests: fixtures only, no native execution or Docker required."""
from __future__ import annotations

import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location("public_assets", Path(__file__).resolve().parents[1] / "assets.py")
assets = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(assets)


class AssetTests(unittest.TestCase):
    def make_tar(self, path, extra=None):
        with tarfile.open(str(path), "w") as tar:
            for name in ("bin/neoism-agent", "lib/libc.so.6", "lib/ld-linux-x86-64.so.2"):
                member = tarfile.TarInfo(name)
                member.size, member.mode = 1, 0o555
                tar.addfile(member, io.BytesIO(b"x"))
            if extra:
                tar.addfile(extra, io.BytesIO(b"x") if extra.size else None)

    def test_valid_regular_file_only_archive(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "bundle.tar"
            self.make_tar(path)
            assets.validate_archive(path)

    def test_archive_rejects_traversal_links_special_files_and_real_elf(self):
        cases = [("/lib/evil.so", tarfile.REGTYPE), ("lib/../evil.so", tarfile.REGTYPE),
                 ("lib/link.so", tarfile.SYMTYPE), ("lib/hard.so", tarfile.LNKTYPE),
                 ("lib/fifo.so", tarfile.FIFOTYPE), ("bin/neoism-agent.real", tarfile.REGTYPE),
                 ("home/secret", tarfile.REGTYPE), ("lib/libc.so.6", tarfile.REGTYPE),
                 ("lib/./evil.so", tarfile.REGTYPE)]
        with tempfile.TemporaryDirectory() as temp:
            for name, kind in cases:
                with self.subTest(name=name, kind=kind):
                    member = tarfile.TarInfo(name)
                    member.type, member.linkname = kind, "../../outside"
                    path = Path(temp) / "bundle.tar"
                    self.make_tar(path, member)
                    with self.assertRaises(ValueError):
                        assets.validate_archive(path)


if __name__ == "__main__":
    unittest.main()
