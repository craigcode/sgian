"""Verify Microsoft.ArtifactSigning.Client 1.0.151 before unpacking any code."""
import hashlib
import io
from pathlib import Path
import sys
import zipfile


PACKAGE_SHA256 = "35375a4bc4e1102da729fc3d8d9925f774c3baae6b8b7ff6398d948ca9ab0d8a"
DLIB_SHA256 = "28f01f0bef83a14117cabe961b85286c25797a69167d011d0de7751ac4233905"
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
