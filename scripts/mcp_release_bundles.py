"""Bundle standalone GitHub release archives for MCP Registry publication."""

import hashlib
import json
import sys
import tarfile
import zipfile
from pathlib import Path

TARGETS = {
    "aarch64-apple-darwin.tar.gz": "darwin",
    "x86_64-apple-darwin.tar.gz": "darwin",
    "aarch64-unknown-linux-gnu.tar.gz": "linux",
    "x86_64-unknown-linux-gnu.tar.gz": "linux",
    "x86_64-pc-windows-msvc.zip": "win32",
}


def read_archive(path, program):
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            return archive.read(program), archive.read("LICENSE")
    with tarfile.open(path, "r:gz") as archive:
        with archive.extractfile(program) as binary, archive.extractfile("LICENSE") as license:
            return binary.read(), license.read()


def bundle(archives, output, version, server):
    homepage = server["repository"]["url"]
    output.mkdir(parents=True, exist_ok=True)
    packages = []
    for target, platform in TARGETS.items():
        program = "ytsled.exe" if platform == "win32" else "ytsled"
        binary, license = read_archive(archives / f"ytsled-{target}", program)
        entry = f"server/{program}"
        manifest = {
            "manifest_version": "0.3",
            "name": "ytsled",
            "version": version,
            "description": server["description"],
            "author": {"name": "ChinmayShanbhag"},
            "homepage": homepage,
            "license": "Apache-2.0",
            "compatibility": {"platforms": [platform]},
            "tools_generated": True,
            "user_config": {
                "database": {
                    "type": "string",
                    "title": "Archive database",
                    "description": "Absolute path to the local ytsled database.",
                    "required": True,
                },
            },
            "server": {
                "type": "binary",
                "entry_point": entry,
                "mcp_config": {
                    "command": f"${{__dirname}}/{entry}",
                    "args": ["--database", "${user_config.database}", "mcp"],
                },
            },
        }
        name = target.removesuffix(".zip").removesuffix(".tar.gz")
        path = output / f"ytsled-{name}.mcpb"
        with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for name, content, mode in (
                ("manifest.json", json.dumps(manifest, indent=2) + "\n", 0o644),
                ("LICENSE", license, 0o644),
                (entry, binary, 0o755),
            ):
                member = zipfile.ZipInfo(name)
                member.create_system = 3
                member.external_attr = (0o100000 | mode) << 16
                archive.writestr(member, content, compress_type=zipfile.ZIP_DEFLATED)
        with path.open("rb") as source:
            checksum = hashlib.file_digest(source, "sha256").hexdigest()
        packages.append({
            "registryType": "mcpb",
            "identifier": f"{homepage}/releases/download/v{version}/{path.name}",
            "fileSha256": checksum,
            "transport": {"type": "stdio"},
        })
    server["packages"] = packages
    (output / "server.json").write_text(json.dumps(server, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: mcp_release_bundles.py <archive-directory> <bundle-directory>")
    server = json.loads(Path("server.json").read_text(encoding="utf-8"))
    bundle(Path(sys.argv[1]), Path(sys.argv[2]), server["version"], server)
