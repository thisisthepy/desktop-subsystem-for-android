"""Compares a library the framework build made with the published build's own.

    uv run dsa/guest/framework/published.py check --android android17 --arch arm64 \\
        --collected <folder collect.py made>
    uv run dsa/guest/framework/published.py pins --android android17

libinputflinger carries the input of every app, and DSA changes one of its input mappers. The
rest of the library must stay what the published build has, so for each release and processor
`check` holds the library it is given against the published one (framework_lock.PUBLISHED_OUTPUTS)
and fails when

  - a symbol the published library exports is gone: something in the image may look it up;
  - it needs another set of libraries, or has another name, than the published one;
  - its size differs by more than SIZE_LIMIT: the same source and compiler make nearly the same
    size, so more says it was built another way, or without part of its source.

It prints both sizes, and the symbols that are new.

The published library is one member of the build's target_files, an archive of over 2 GB that
ci.android.com serves by byte ranges, so only the archive's directory and that member are
fetched. Which build and target it is comes from inputs.json, as each processor's image is made
from a target of its own. The lock pins the member by its SHA-256 (`pins` prints what to put
there when the lock moves to another build).
"""

import argparse
import hashlib
import io
import json
import re
import struct
import sys
import urllib.request
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import framework_lock  # noqa: E402

ARTIFACT_URL = "https://ci.android.com/builds/submitted/{build_id}/{target}/latest/raw/{name}"
# How far the size may be from the published library's, as a fraction of it.
SIZE_LIMIT = 0.03

SHT_DYNAMIC, SHT_DYNSYM = 6, 11
DT_NEEDED, DT_SONAME = 1, 14
STB_LOCAL = 0


# A Rust symbol names each crate with a hash of how the crate was built (its disambiguator, "s"
# and a number in base 62 before the crate's name). No other library looks a symbol up by it.
RUST_CRATE_HASH = re.compile(r"Cs[0-9A-Za-z]*_")


class PublishedError(ValueError):
    pass


def elf_facts(data):
    """What other files see of a little-endian 64-bit ELF library: the symbols it exports, the
    libraries it needs and its name."""
    if len(data) < 64 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise PublishedError("it is not a 64-bit little-endian ELF file")
    (section_offset,) = struct.unpack_from("<Q", data, 0x28)
    entry_size, count = struct.unpack_from("<HH", data, 0x3A)
    # sh_name, sh_type, sh_flags, sh_addr, sh_offset, sh_size, sh_link, sh_info, sh_addralign,
    # sh_entsize
    sections = [struct.unpack_from("<IIQQQQIIQQ", data, section_offset + i * entry_size) for i in range(count)]

    def strings_of(section):
        strings = sections[section[6]]
        return data[strings[4]:strings[4] + strings[5]]

    def text(strings, at):
        return strings[at:strings.index(b"\0", at)].decode()

    exported, needed, name = set(), [], None
    dynsym = [s for s in sections if s[1] == SHT_DYNSYM]
    dynamic = [s for s in sections if s[1] == SHT_DYNAMIC]
    if len(dynsym) != 1 or len(dynamic) != 1:
        raise PublishedError("it has no dynamic symbols, so it is not a shared library")
    strings = strings_of(dynsym[0])
    for at in range(dynsym[0][4], dynsym[0][4] + dynsym[0][5], 24):
        st_name, st_info, _, st_shndx = struct.unpack_from("<IBBH", data, at)
        if st_shndx != 0 and st_info >> 4 != STB_LOCAL:
            symbol = text(strings, st_name)
            exported.add(RUST_CRATE_HASH.sub("C", symbol) if symbol.startswith("_R") else symbol)
    strings = strings_of(dynamic[0])
    for at in range(dynamic[0][4], dynamic[0][4] + dynamic[0][5], 16):
        tag, value = struct.unpack_from("<QQ", data, at)
        if tag == 0:
            break
        if tag == DT_NEEDED:
            needed.append(text(strings, value))
        elif tag == DT_SONAME:
            name = text(strings, value)
    return {"exported": exported, "needed": needed, "name": name}


def differences(published, built):
    """(problems, notes) of the library `built` beside the `published` one, both as bytes."""
    try:
        theirs, ours = elf_facts(published), elf_facts(built)
    except PublishedError as error:
        return [str(error)], []
    problems = []
    gone = sorted(theirs["exported"] - ours["exported"])
    if gone:
        problems.append(f"{len(gone)} symbols the published library exports are gone: " + ", ".join(gone[:20])
                        + (", ..." if len(gone) > 20 else ""))
    if sorted(theirs["needed"]) != sorted(ours["needed"]):
        lost = sorted(set(theirs["needed"]) - set(ours["needed"]))
        added = sorted(set(ours["needed"]) - set(theirs["needed"]))
        problems.append("it needs other libraries than the published one: "
                        f"{', '.join(added) or 'none'} added, {', '.join(lost) or 'none'} gone")
    if theirs["name"] != ours["name"]:
        problems.append(f"its name is {ours['name']}, not {theirs['name']}")
    change = (len(built) - len(published)) / len(published)
    if abs(change) > SIZE_LIMIT:
        problems.append(f"it is {len(built)} bytes, {change:+.1%} from the published {len(published)}, more than "
                        "a change in one of its files makes")
    new = sorted(ours["exported"] - theirs["exported"])
    notes = [f"{len(built)} bytes, the published one {len(published)} ({change:+.2%})",
             f"{len(ours['exported'])} exported symbols, the published one {len(theirs['exported'])}",
             f"new symbols: {', '.join(new) or 'none'}"]
    return problems, notes


class RangeFile(io.RawIOBase):
    """A file on a server that serves byte ranges, as far as zipfile reads one."""

    def __init__(self, url, open_url=urllib.request.urlopen):
        self.open_url, self.at = open_url, 0
        # The address the first answer came from: ci.android.com sends each request on to a
        # signed address, which later requests go to at once.
        with self.request(url, 0, 0) as answer:
            total = answer.headers.get("Content-Range", "").rpartition("/")[2]
            if not total.isdigit():
                raise PublishedError(f"{url} is not served by byte ranges")
            self.size, self.url = int(total), answer.geturl()

    def request(self, url, first, last):
        return self.open_url(urllib.request.Request(url, headers={"Range": f"bytes={first}-{last}"}))

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.at

    def seek(self, offset, whence=io.SEEK_SET):
        self.at = offset + {io.SEEK_SET: 0, io.SEEK_CUR: self.at, io.SEEK_END: self.size}[whence]
        return self.at

    def readinto(self, buffer):
        length = min(len(buffer), self.size - self.at)
        if length <= 0:
            return 0
        with self.request(self.url, self.at, self.at + length - 1) as answer:
            data = answer.read()
        if len(data) != length:
            raise PublishedError(f"the server sent {len(data)} bytes of a range of {length}")
        buffer[:length] = data
        self.at += length
        return length


def image_of(images, major, arch):
    for image in images:
        if image["android_major"] == major and image.get("arch", "x86_64") == arch:
            return image
    raise PublishedError(f"inputs.json has no image for Android {major} on {arch}")


def fetch(image, names):
    """The published build's files `names`, by their target_files names."""
    url = ARTIFACT_URL.format(build_id=image["build_id"], target=image["target"],
                              name=image["files"]["target_files"]["name"])
    with zipfile.ZipFile(io.BufferedReader(RangeFile(url), 1 << 20)) as archive:
        return {name: archive.read(name) for name in names}


def pins(images, major):
    """The SHA-256 of each published file, for each processor, as the lock holds them."""
    return {arch: {name: hashlib.sha256(data).hexdigest()
                   for name, data in fetch(image_of(images, major, arch), framework_lock.PUBLISHED_OUTPUTS).items()}
            for arch in framework_lock.ARCHES}


def check(version, arch, collected, published):
    """The problems of the libraries in `collected` beside the build's own (`published`, by name)."""
    problems = []
    for name in framework_lock.PUBLISHED_OUTPUTS:
        pin = version["published"][arch][name]
        if hashlib.sha256(published[name]).hexdigest() != pin:
            problems.append(f"{name}: the published file is not the one the lock pins (SHA-256 differs)")
            continue
        found, notes = differences(published[name], (Path(collected) / name).read_bytes())
        for note in notes:
            print(f"{name}: {note}")
        problems += [f"{name}: {problem}" for problem in found]
    return problems


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["check", "pins"])
    parser.add_argument("--android", required=True)
    parser.add_argument("--arch", choices=framework_lock.ARCHES)
    parser.add_argument("--collected", type=Path)
    args = parser.parse_args()
    version = framework_lock.version_entry(framework_lock.load(), args.android)
    images = json.loads(framework_lock.INPUTS.read_text())["images"]
    if args.command == "pins":
        print(json.dumps(pins(images, version["android_major"]), indent=2))
        return
    if args.arch is None or args.collected is None:
        parser.error("check needs --arch and --collected")
    published = fetch(image_of(images, version["android_major"], args.arch), framework_lock.PUBLISHED_OUTPUTS)
    problems = check(version, args.arch, args.collected, published)
    for problem in problems:
        print(f"::error::{problem}", file=sys.stderr)
    if problems:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
