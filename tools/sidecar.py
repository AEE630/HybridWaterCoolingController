"""Build and verify the Windows x64 monitor and its corresponding source supplement."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import urllib.request
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT / 'software/host-bypass-rev2/sidecar-lhm/sidecar-lhm.csproj'
LEGAL = ROOT / 'tools/public-source' if (ROOT / 'tools/public-source/LICENSE').exists() else ROOT
PREFIX = 'sidecar-lhm/'
TARGET = '.NETCoreApp,Version=v8.0/win-x64'
SOURCE_PATHS = {
    'LibreHardwareMonitorLib': ('LibreHardwareMonitorLib/', 'Directory.Build.props'),
    'BlackSharp.Core': ('BlackSharp.Core/',),
    'DiskInfoToolkit': ('DiskInfoToolkit/', 'Tools/GZipSingleFile/'),
    'RAMSPDToolkit-NDD': ('RAMSPDToolkit/', 'Tools/JedecUpdate.py'),
    'PawnIO.Modules': ('include/', '.github/workflows/ci.yml'),
}


def require(value, message):
    if not value:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def source_files(package, data):
    name = package['name']
    revision = package['source'].rsplit('/', 1)[1]
    files = {}
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        require(z.comment.decode() == revision, f'Wrong source revision for {name}')
        for item in z.infolist():
            if item.is_dir():
                continue
            path = item.filename.split('/', 1)[1]
            if not (path in ('LICENSE', 'COPYING', 'README.md', 'THIRD-PARTY-NOTICES.txt', 'THIRD-PARTY-NOTICES')
                    or path.startswith(SOURCE_PATHS[name])
                    or (name == 'PawnIO.Modules' and '/' not in path and path.endswith('.p'))):
                continue
            # NDD has no driver resources. The LHM build receives its 12 modules from
            # the published DLL or from the user's local Pawn build, never a driver installer.
            if path.startswith(('RAMSPDToolkit/Resources/Binaries/', 'LibreHardwareMonitorLib/Resources/PawnIo/')):
                continue
            if name == 'RAMSPDToolkit-NDD' and path.endswith('.gz'):
                continue
            require(not path.lower().endswith(('.dll', '.exe', '.sys', '.bin', '.rpm', '.gz', '.zip')),
                    f'Unexpected binary resource: {path}')
            require('..' not in path.split('/') and not path.startswith('/') and '\\' not in path
                    and ':' not in path and path not in files, f'Invalid source path: {path}')
            files[path] = z.read(item)
    return files


def tree_hash(files):
    return sha(''.join(f'{sha(files[path])}  {path}\n' for path in sorted(files)).encode())


def add_sources(archive, inventory):
    cache = Path(os.environ.get('HWCC_SIDECAR_SOURCES', ROOT / 'artifacts/sidecar-sources'))
    packages = {p['name']: p for p in inventory['nuget'] + inventory['supplemental']}
    for name in SOURCE_PATHS:
        package = packages[name]
        cached = cache / f"{name}-{package['version']}.zip"
        if cached.is_file():
            data = cached.read_bytes()
        else:
            url = package['source'].replace('https://github.com/', 'https://codeload.github.com/').replace('/tree/', '/zip/')
            with urllib.request.urlopen(url, timeout=90) as response:
                data = response.read(32 * 1024 * 1024)
        files = source_files(package, data)
        require(tree_hash(files) == package['sourceTreeSha256'], f'Review changed source files for {name}')
        for path, content in sorted(files.items()):
            archive.writestr(f'sidecar/{name}/{path}', content)
    archive.write(ROOT / 'tools/rebuild-pawn.ps1', 'sidecar/rebuild-pawn.ps1')
    archive.write(PROJECT.parent / 'BUILD.txt', 'sidecar/BUILD.txt')


def verify_sources(path):
    with zipfile.ZipFile(path) as z:
        inventory = json.loads(z.read('licenses/dependencies.json'))
        packages = {p['name']: p for p in inventory['nuget'] + inventory['supplemental']}
        expected = {'sidecar/BUILD.txt', 'sidecar/rebuild-pawn.ps1'}
        for name in SOURCE_PATHS:
            prefix = f'sidecar/{name}/'
            files = {n[len(prefix):]: z.read(n) for n in z.namelist() if n.startswith(prefix)}
            require(files and tree_hash(files) == packages[name]['sourceTreeSha256'], f'Wrong source: {name}')
            expected.update(prefix + n for n in files)
        actual = [n for n in z.namelist() if n.startswith('sidecar/')]
        require(sorted(expected) == sorted(actual), 'Missing or unexpected sidecar source materials')


def verify_payload(files, version):
    inventory = json.loads(files['licenses/dependencies.json'])
    libraries = inventory['sidecarWinX64']
    deps = json.loads(files['sidecar-lhm.deps.json'])
    require(deps['runtimeTarget']['name'] == TARGET and f'sidecar-lhm/{version}' in deps['targets'][TARGET],
            'Sidecar version or runtime mismatch')
    require(json.loads(files['sidecar-lhm.runtimeconfig.json'])['runtimeOptions']['framework']['name']
            == 'Microsoft.NETCore.App', 'Framework-dependent .NET build required')
    expected = {'sidecar-lhm' + ext for ext in ('.exe', '.dll', '.runtimeconfig.json', '.deps.json')}
    expected.update(['README.md', 'LICENSE', 'THIRD-PARTY-NOTICES.txt', 'licenses/manifest.json'])
    expected.update(libraries)
    for name, digest in libraries.items():
        require(sha(files[name]) == digest, f'Unreviewed runtime: {name}')
    for name, digest in json.loads(files['licenses/manifest.json']).items():
        path = 'licenses/' + name
        require(sha(files[path].replace(b'\r\n', b'\n')) == digest, f'Stale license: {path}')
        expected.add(path)
    require(set(files) == expected, f'Sidecar file set mismatch: {set(files) ^ expected}')
    for name in ('sidecar-lhm.dll', 'sidecar-lhm.exe'):
        data = files[name]
        # Only the SDK's native apphost may retain its own upstream apphost.pdb reference.
        debug = re.findall(rb'[ -~]*\.pdb', data.lower())
        require(data.startswith(b'MZ') and str(ROOT).encode() not in data
                and (not debug or (name.endswith('.exe') and all(d.endswith(b'\\apphost.pdb') for d in debug))),
                f'Check PE debug data: {name}')
    exe = files['sidecar-lhm.exe']
    pe = int.from_bytes(exe[60:64], 'little')
    require(exe[pe:pe + 6] == b'PE\0\0\x64\x86', 'Expected an AMD64 apphost')


def verify_zip(path, version):
    with zipfile.ZipFile(path) as z:
        names = z.namelist()
        require(len(names) == len(set(n.lower() for n in names)) <= 96, 'Duplicate or excessive entries')
        require(sum(i.file_size for i in z.infolist()) <= 64 * 1024 * 1024, 'Excessive uncompressed size')
        for name in names:
            require(re.fullmatch(r'sidecar-lhm/(?:licenses/)?[\w-][\w.-]*', name, re.ASCII), name)
        files = {n[len(PREFIX):]: z.read(n) for n in names}
        info = json.loads(files.pop('sidecar.json'))
        require(info == manifest(files, version), 'Sidecar manifest mismatch')
        verify_payload(files, version)


def manifest(files, version):
    return {'schema': 1, 'platform': 'win-x64', 'version': version,
            'files': {name: sha(content) for name, content in sorted(files.items())}}


def build(output):
    version = ET.parse(PROJECT).findtext('./PropertyGroup/Version')
    require(re.fullmatch(r'\d+\.\d+\.\d+', version), 'Invalid sidecar version')
    output.mkdir(parents=True, exist_ok=True)
    target = output / f'Clearflow-LHM_{version}_win-x64.zip'
    with tempfile.TemporaryDirectory() as stage:
        subprocess.run(['dotnet', 'publish', str(PROJECT), '-c', 'Release', '-r', 'win-x64',
                        '--self-contained', 'false', '-p:RestoreLockedMode=true', '-p:DebugType=None',
                        '-p:DebugSymbols=false', '-o', stage], check=True)
        subprocess.run(['pwsh', '-NoProfile', '-File', str(ROOT / 'tools/verify-product.ps1'),
                        '-SidecarDirectory', stage], check=True)
        files = {f.relative_to(stage).as_posix(): f.read_bytes() for f in Path(stage).rglob('*') if f.is_file()}
    files['README.md'] = (LEGAL / 'README.md').read_bytes()
    verify_payload(files, version)
    files['sidecar.json'] = json.dumps(manifest(files, version), indent=2).encode()
    with zipfile.ZipFile(target, 'x') as z:
        for name, content in sorted(files.items()):
            z.writestr(zipfile.ZipInfo(PREFIX + name), content, compress_type=zipfile.ZIP_DEFLATED)
    verify_zip(target, version)
    print(target)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(dest='action', required=True)
    commands.add_parser('build').add_argument('directory', type=Path)
    verify = commands.add_parser('verify')
    verify.add_argument('zip', type=Path)
    verify.add_argument('version')
    verify.add_argument('--sources', type=Path)
    args = parser.parse_args()
    if args.action == 'build':
        build(args.directory)
    else:
        verify_zip(args.zip, args.version)
        if args.sources:
            verify_sources(args.sources)
