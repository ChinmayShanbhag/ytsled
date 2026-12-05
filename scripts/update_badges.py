"""Refresh the README badges from Cargo.toml with Python 3.11 or newer."""

import argparse
from pathlib import Path
import tomllib
from urllib.parse import urlsplit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    options = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    package = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["package"]
    repo = package["repository"].rstrip("/").removesuffix(".git")
    slug = urlsplit(repo).path.strip("/")
    name = package["name"]
    license_label = package["license"].replace("-", "--")
    badges = [
        ("Crates.io", f"crates/v/{name}", f"https://crates.io/crates/{name}"),
        ("GitHub Release", f"github/v/release/{slug}", f"{repo}/releases/latest"),
        ("CI", f"github/actions/workflow/status/{slug}/ci.yml?branch=main", f"{repo}/actions/workflows/ci.yml"),
        ("License", f"badge/license-{license_label}-blue", "LICENSE"),
    ]
    readme = root / package["readme"]
    original = readme.read_text(encoding="utf-8")
    before, _, old_badges = original.partition("<!-- badges:start -->\n")
    _, end, after = old_badges.partition("<!-- badges:end -->")
    if not end:
        parser.error("README badge markers are missing")
    lines = (f"[![{label}](https://img.shields.io/{image})]({link})" for label, image, link in badges)
    updated = f"{before}<!-- badges:start -->\n" + "\n".join(lines) + f"\n{end}{after}"
    if options.check:
        if original != updated:
            parser.error("README badges are out of date. Run python scripts/update_badges.py.")
    elif original != updated:
        readme.write_text(updated, encoding="utf-8")


if __name__ == "__main__":
    main()
