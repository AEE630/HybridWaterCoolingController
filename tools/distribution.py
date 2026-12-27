"""Check the reviewed dependency inventory and assemble the release source supplement."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tomllib
import zipfile
import sidecar

ROOT = Path(__file__).resolve().parents[1]
HOST = ROOT / "software/host-bypass-rev2"
LEGAL = ROOT / "tools/public-source" if (ROOT / "tools/public-source/LICENSE").exists() else ROOT
LICENSES = LEGAL / "licenses"


def load(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check_inventory():
    manifest = load(LICENSES / "manifest.json")
    names = {file.name for file in LICENSES.iterdir()}
    require(names == set(manifest) | {"manifest.json"}, "Unexpected or missing license files")
    for name, expected in manifest.items():
        data = (LICENSES / name).read_bytes().replace(b"\r\n", b"\n")
        require(hashlib.sha256(data).hexdigest() == expected, f"Review changed notice: {name}")
    for name in ["LICENSE", "THIRD-PARTY-NOTICES.txt", "README.md"]:
        require((LEGAL / name).stat().st_size > 500, f"Missing distribution material: {name}")

    inventory = load(LICENSES / "dependencies.json")
    lock = tomllib.loads((HOST / "Cargo.lock").read_text(encoding="utf-8"))
    rust = {(p["name"], p["version"]): p["sha256"] for p in inventory["rust"]}
    resolved = {(p["name"], p["version"]): p.get("checksum")
                for p in lock["package"] if "source" in p}
    require(rust == resolved, "Cargo.lock changed. Review licenses and source distribution.")
    nuget = {p["name"]: (p["version"], p["contentHash"]) for p in inventory["nuget"]}
    targets = load(HOST / "sidecar-lhm/packages.lock.json")["dependencies"]
    require(set(targets) == {"net8.0", "net8.0/win-x64"}, "Review the new .NET targets")
    for name, package in targets["net8.0/win-x64"].items():
        require(package == targets["net8.0"].get(name), f"Unreviewed win-x64 package: {name}")
    packages = {name: (p["resolved"], p["contentHash"]) for name, p in targets["net8.0"].items()}
    require(nuget == packages, "NuGet packages changed. Review licenses and embedded components.")
    for project in ("rp2040-v2", "rp2040-v1backport", "rp2040-bypass"):
        ini = (ROOT / "firmware" / project / "platformio.ini").read_text(encoding="utf-8")
        require("platform = raspberrypi@1.20.0" in ini, f"Review firmware dependencies for {project}")
    gui = load(HOST / "crates/bypass-gui/tauri.conf.json")
    workspace = tomllib.loads((HOST / "Cargo.toml").read_text(encoding="utf-8"))
    require(gui["version"] == workspace["workspace"]["package"]["version"], "GUI version mismatch")
    print(f"Checked {len(rust)} Rust packages, {len(nuget)} NuGet packages and {len(manifest)} license files.")
    return inventory


def add_rust_sources(archive, inventory):
    # Read the exact upstream crate archives, never a developer's working directory.
    registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry"
    cache = registry / "cache"
    loader = next(p for p in inventory["supplemental"] if p["name"] == "Microsoft.Web.WebView2/loader")
    candidates = (registry / "src").glob("*/webview2-com-sys-0.39.1/x64/WebView2LoaderStatic.lib")
    require(any(hashlib.sha256(p.read_bytes()).hexdigest() == loader["sha256"] for p in candidates),
            "WebView2 loader differs from the reviewed Microsoft SDK")
    for package in inventory["rust"]:
        if not package["windows"] or package["license"] != "MPL-2.0":
            continue
        filename = f"{package['name']}-{package['version']}.crate"
        for path in cache.glob("*/" + filename):
            data = path.read_bytes()
            if hashlib.sha256(data).hexdigest() == package["sha256"]:
                archive.writestr("rust/" + filename, data)
                break
        else:
            raise ValueError(f"Missing verified source for {filename}. Run cargo fetch --locked.")


def add_git_sources(archive, repo, revision, folder, paths):
    def git(*args):
        return subprocess.check_output(["git", "-C", str(repo), *args])

    require(git("rev-parse", "HEAD").decode().strip() == revision, f"Review version of {folder}")
    require(not git("status", "--porcelain", "--", *paths), f"Modified dependency: {folder}")
    data = git("archive", "--format=zip", revision, "--", *paths)
    with zipfile.ZipFile(io.BytesIO(data)) as source:
        for item in source.infolist():
            if not item.is_dir():
                archive.writestr(folder + "/" + item.filename, source.read(item))


def add_firmware_sources(archive):
    core = Path(os.environ.get("PLATFORMIO_CORE_DIR", Path.home() / ".platformio"))
    packages = Path(os.environ.get("PLATFORMIO_PACKAGES_DIR", core / "packages"))
    pico = packages / "framework-arduinopico"
    # Exclude the optional BTstack debug implementation. No Wi-Fi or BT build is released.
    add_git_sources(archive, pico, "fd65f6d4ab168d4bb181a3709738fe353ac93585", "Arduino-Pico", [
        "LICENSE", "cores/rp2040", ":(exclude)cores/rp2040/BluetoothDebug.cpp",
        "variants/rpipico", "boot2", "tools/platformio-build.py", "tools/libpico",
        "package.json", "platform.txt", "boards.txt",
    ])
    add_git_sources(archive, pico / "ArduinoCore-API", "82928635c893189343cf8eb78569f0c4136fded0",
                    "Arduino-Pico/ArduinoCore-API", ["LICENSE", "api"])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--assets", type=Path, help="Existing, newly prepared release directory")
    args = parser.parse_args()
    inventory = check_inventory()
    if not args.assets:
        return
    with zipfile.ZipFile(args.assets / "ThirdPartySources.zip", "x", zipfile.ZIP_DEFLATED) as archive:
        for name in ["LICENSE", "THIRD-PARTY-NOTICES.txt", "README.md"]:
            archive.write(LEGAL / name, name)
        for path in sorted(LICENSES.iterdir()):
            archive.write(path, "licenses/" + path.name)
        if (args.assets / "latest.json").exists():
            add_rust_sources(archive, inventory)
        if any(args.assets.glob("*.uf2")):
            add_firmware_sources(archive)
        if any(args.assets.glob("Clearflow-LHM_*_win-x64.zip")):
            sidecar.add_sources(archive, inventory)


if __name__ == "__main__":
    main()
