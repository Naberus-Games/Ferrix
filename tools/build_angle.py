"""Package the Windows cube with ANGLE's D3D11 backend using a verified Electron archive."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import zipfile

VERSION = "37.10.3"
DIGESTS = {
    "aarch64": "46d07143500f3bea54964fa8f4b9338ced1cb09f101a483fedb56331e3a413ea",
    "x86_64": "af69b8a4326432a8bf655eb23f808dcff02bcb2555cac9667e72e943f53542e4",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", help="Rust Windows target triple")
    parser.add_argument("archive", type=Path, help="Electron v37.10.3 Windows ZIP")
    args = parser.parse_args()
    arch = args.target.split("-")[0]
    if arch not in DIGESTS or args.target not in {
        f"{arch}-pc-windows-{abi}" for abi in ("msvc", "gnu", "gnullvm")
    }:
        parser.error("expected an ARM64 or x64 Windows target")
    digest = hashlib.sha256()
    with args.archive.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    if digest.hexdigest() != DIGESTS[arch]:
        parser.error(f"expected the official Electron v{VERSION} archive for {arch}")

    root = Path(__file__).resolve().parents[1]
    build = root / "target" / "angle"
    flags = "CARGO_TARGET_" + args.target.upper().replace("-", "_") + "_RUSTFLAGS"
    env = os.environ.copy()
    if "RUSTFLAGS" in env or "CARGO_ENCODED_RUSTFLAGS" in env:
        parser.error("unset global Rust flags so the target-specific ANGLE flag takes effect")
    env[flags] = (env.get(flags, "") + " --cfg windows_angle").strip()
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "-p", "cube",
         "--target", args.target, "--target-dir", str(build)],
        cwd=root, env=env, check=True,
    )
    dest = build / args.target / "release"
    with zipfile.ZipFile(args.archive) as archive:
        for name in ("libEGL.dll", "libGLESv2.dll", "LICENSE", "LICENSES.chromium.html"):
            with archive.open(name) as src, (dest / name).open("wb") as dst:
                shutil.copyfileobj(src, dst)
    print(dest / "cube.exe")


if __name__ == "__main__":
    main()
