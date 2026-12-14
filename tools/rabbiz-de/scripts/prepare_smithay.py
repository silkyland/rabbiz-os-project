#!/usr/bin/env python3
"""Materialize the pinned Smithay source and the local SHM hook correction."""
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile

VERSION = "0.7.0"
ARCHIVE = f"smithay-{VERSION}.crate"
SHA256 = "740cea6927892bc182d5bf70c8f79806c8bc9f68f2fb96e55a30be171b63af98"
SOURCE = Path("src/wayland/shm/mod.rs")
OLD = "guard.iter().position(|hook| hook.id != hook_id)"
NEW = "guard.iter().position(|hook| hook.id == hook_id)"


def prepare(dest: Path) -> None:
    if dest.exists():
        if not (dest / SOURCE).is_file() or NEW not in (dest / SOURCE).read_text():
            raise SystemExit(f"Unexpected Smithay checkout at {dest}. Inspect it before rebuilding.")
        return

    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
        cache = cargo / "registry/cache"
        archive = next(cache.glob(f"*/{ARCHIVE}"), None)
        if archive is None:
            archive = Path(tmp) / ARCHIVE
            subprocess.run(["curl", "-fsSL", "--retry", "3", "-o", str(archive),
                            f"https://static.crates.io/crates/smithay/{ARCHIVE}"], check=True)
        if hashlib.sha256(archive.read_bytes()).hexdigest() != SHA256:
            raise SystemExit("Smithay archive checksum mismatch")
        subprocess.run(["tar", "-xzf", str(archive), "-C", tmp], check=True)
        root = Path(tmp) / f"smithay-{VERSION}"
        source = root / SOURCE
        text = source.read_text()
        if text.count(OLD) != 1:
            raise SystemExit("Unexpected SHM hook implementation")
        source.write_text(text.replace(OLD, NEW))
        root.rename(dest)


if __name__ == "__main__":
    prepare(Path(__file__).resolve().parents[1] / "vendor/smithay")
