"""Generate Homebrew and Scoop manifests from the actual release archives."""

import hashlib
import json
import re
import sys
from pathlib import Path


def checksum(archive):
    with archive.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def generate(directory, repository, tag):
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ValueError("expected an owner/repository pair")
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?", tag):
        raise ValueError("expected a version tag such as v0.4.1")

    homepage = f"https://github.com/{repository}"
    release = f"{homepage}/releases/download/{tag}"
    version = tag.removeprefix("v")
    platforms = {
        "macos": {"arm": "aarch64-apple-darwin", "intel": "x86_64-apple-darwin"},
        "linux": {"arm": "aarch64-unknown-linux-gnu", "intel": "x86_64-unknown-linux-gnu"},
    }
    formula = [
        "class Ytsled < Formula",
        '  desc "Archive, clean, and search yt-dlp transcripts"',
        f'  homepage "{homepage}"',
        f'  version "{version}"',
        '  license "Apache-2.0"',
    ]
    for os_name, targets in platforms.items():
        formula.extend(["", f"  on_{os_name} do"])
        for arch, target in targets.items():
            archive = f"ytsled-{target}.tar.gz"
            formula.extend([
                f"    on_{arch} do",
                f'      url "{release}/{archive}"',
                f'      sha256 "{checksum(directory / archive)}"',
                "    end",
            ])
        formula.append("  end")
    formula.extend([
        "",
        "  def install",
        '    bin.install "ytsled"',
        "  end",
        "",
        "  test do",
        '    assert_match "ytsled #{version}", shell_output("#{bin}/ytsled --version")',
        "  end",
        "end",
    ])
    windows = "ytsled-x86_64-pc-windows-msvc.zip"
    scoop = {
        "version": version,
        "description": "Archive, clean, and search yt-dlp transcripts",
        "homepage": homepage,
        "license": "Apache-2.0",
        "architecture": {
            "64bit": {"url": f"{release}/{windows}", "hash": checksum(directory / windows)},
        },
        "bin": "ytsled.exe",
    }
    (directory / "ytsled.rb").write_text("\n".join(formula) + "\n", encoding="utf-8")
    (directory / "ytsled.json").write_text(json.dumps(scoop, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: release_manifests.py <archive-directory> <owner/repo> <vX.Y.Z>")
    generate(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
