"""Verify Microsoft.Trusted.Signing.Client 1.0.95 before unpacking any code."""
import hashlib
import io
from pathlib import Path
import sys
import zipfile


PACKAGE_SHA256 = "3bfcf1e0a3cb42af1692f0a8ed45c15de070c2de86f28a59b2795d904d8a920f"
DLIB_SHA256 = "a359b420f676bc0223a379a84ca8369588ae7f265fd4f3e761e3425cba376916"
DLIB = "bin/x64/Azure.CodeSigning.Dlib.dll"


def prepare(package: Path, destination: Path) -> Path:
    # Verify and unpack the same bytes. The package pin covers companion
    # libraries and runtime configuration loaded alongside the signing DLL.
    with package.open("rb") as stream:
        data = stream.read(16 * 1024 * 1024)
        if stream.read(1) or hashlib.sha256(data).hexdigest() != PACKAGE_SHA256:
            raise ValueError("unexpected Trusted Signing package digest")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        if DLIB not in archive.namelist() or hashlib.sha256(archive.read(DLIB)).hexdigest() != DLIB_SHA256:
            raise ValueError("missing or unexpected x64 signing DLL")
        destination.mkdir(mode=0o700)
        for member in archive.namelist():
            if member.startswith("bin/x64/"):
                archive.extract(member, destination)
    return destination / DLIB


if __name__ == "__main__":
    print(prepare(Path(sys.argv[1]), Path(sys.argv[2])))
