"""Print a thin Gentoo Manifest (DIST lines) for a hostvane ebuild.

    python3 manifest.py <hostvane-VERSION.ebuild> <distdir>

Every distfile the ebuild fetches must already be in <distdir>: the source
tarball hostvane-VERSION.tar.gz and one NAME-VERSION.crate per CRATES entry.
"""

import hashlib
import re
import sys
from pathlib import Path


def distfiles(ebuild: Path) -> list[str]:
    text = ebuild.read_text()
    version = ebuild.name.removeprefix("hostvane-").removesuffix(".ebuild")
    match = re.search(r'^CRATES="\n(.*?)^"', text, re.MULTILINE | re.DOTALL)
    if not match:
        sys.exit(f"{ebuild}: no CRATES block")
    crates = [line.strip() for line in match.group(1).splitlines() if line.strip()]
    if not crates:
        sys.exit(f"{ebuild}: CRATES is empty")
    names = [f"hostvane-{version}.tar.gz"]
    for crate in crates:
        name, _, ver = crate.partition("@")
        if not ver:
            sys.exit(f"{ebuild}: unexpected CRATES entry {crate!r}")
        names.append(f"{name}-{ver}.crate")
    return sorted(set(names))


def main() -> None:
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    ebuild, distdir = Path(sys.argv[1]), Path(sys.argv[2])
    for name in distfiles(ebuild):
        path = distdir / name
        if not path.is_file():
            sys.exit(f"{path}: missing")
        data = path.read_bytes()
        blake2b = hashlib.blake2b(data).hexdigest()
        sha512 = hashlib.sha512(data).hexdigest()
        print(f"DIST {name} {len(data)} BLAKE2B {blake2b} SHA512 {sha512}")


if __name__ == "__main__":
    main()
