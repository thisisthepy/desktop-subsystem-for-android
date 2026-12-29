# /// script
# requires-python = ">=3.10"
# dependencies = ["cryptography"]
# ///
"""Makes the example files of a VM user's /data and of what its carry to 2.0 must leave.

    uv run make.py

It is written apart from the code it checks. `vm.pages` is the ext4 of the VM's userdata
partition. `data.pages` is the disk 2.0 finds, encrypted under KEY, and `contents` holds
the host files beside it. A `.pages` file holds each 4096-byte page that is not all zeros, after
its number (4 bytes, little endian). 2.0 has the same `data.pages` and `contents` in its own
tests, where its kernel mounts them.

Two files have fs-verity: `base.apk`, whose inode has room for the attribute that says where its
descriptor is, and `signed.apk`, whose inode has none.
"""

import hashlib
import hmac
import struct
import uuid
from pathlib import Path

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

HERE = Path(__file__).parent
PAGE = 4096
KEY = b"a data disk key of 32 bytes long"
UUID = uuid.UUID("5d8e0c2a-91f4-4b63-a7d0-3e69b51c842f").bytes
BLOCKS = 2048  # 8 MiB
INODES = 64
JOURNAL, JOURNAL_BLOCKS = 1000, 1040
TIME = 1700000000
APP = 10123

ext4 = bytearray(BLOCKS * PAGE)


def put(at: int, form: str, *values: int) -> None:
    struct.pack_into("<" + form, ext4, at, *values)


def pattern(block: int) -> bytes:
    return bytes((block * 7 & 255) ^ (i & 255) for i in range(PAGE))


VERITY = 0x100000


def inode(number, mode, owner, links, size, extents, xattr=None, flags=0):
    """`extents` holds (logical, count, block, written)."""
    at = 4 * PAGE + (number - 1) * 256
    held = sum(e[1] for e in extents)
    put(at, "HHIIIIIHHII", mode, owner, size, TIME, TIME, TIME, 0, owner, links, held * 8, 0x80000 | flags)
    put(at + 0x28, "HHHHI", 0xF30A, len(extents), 4, 0, 0)
    for k, (logical, count, block, written) in enumerate(extents):
        put(at + 0x34 + 12 * k, "IHHI", logical, count + (0 if written else 32768), 0, block)
    put(at + 0x80, "H", 32)
    if xattr:
        # In the inode, after its own fields: the entry, and the value at the inode's end.
        name, value = xattr
        assert len(value) % 4 == 0
        first = at + 0xA4
        put(at + 0xA0, "I", 0xEA020000)
        put(first, "BBHIII", len(name), 1, 256 - 0xA4 - len(value), 0, len(value), 0)
        ext4[first + 16 : first + 16 + len(name)] = name
        ext4[at + 256 - len(value) : at + 256] = value


def folder(block: int, entries: list[tuple[int, bytes, int]]) -> None:
    at = block * PAGE
    for k, (number, name, kind) in enumerate(entries):
        room = 8 + (len(name) + 3) // 4 * 4
        if k == len(entries) - 1:
            room = (block + 1) * PAGE - at
        put(at, "IHBB", number, room, len(name), kind)
        ext4[at + 8 : at + 8 + len(name)] = name
        at += room


FILE, DIR = 1, 2
inode(2, 0o040755, 1000, 3, PAGE, [(0, 1, 40, True)])
folder(40, [(2, b".", DIR), (2, b"..", DIR), (15, b"app", DIR), (18, b"base.apk", FILE), (19, b"signed.apk", FILE)])
inode(8, 0o100600, 0, 1, JOURNAL_BLOCKS * PAGE, [(0, JOURNAL_BLOCKS, JOURNAL, True)])
inode(12, 0o100600, APP, 1, 10000, [(0, 3, 20, True)], (b"from", b"a VM's disk."))
inode(13, 0o100664, APP, 1, 6 * PAGE, [(0, 1, 30, True), (5, 1, 700, True)])
inode(14, 0o100600, APP, 1, 2 * PAGE, [(0, 2, 35, False)])
inode(15, 0o040700, APP, 2, PAGE, [(0, 1, 41, True)])
folder(41, [(15, b".", DIR), (2, b"..", DIR), (12, b"notes.txt", FILE), (13, b"gaps", FILE), (14, b"kept", FILE)])
# Two blocks with a tree of one after them, and one block, which needs no tree.
LABEL = b"this leaves an inode's attributes no more room.."
inode(18, 0o100644, 1000, 1, 5000, [(0, 2, 45, True), (16, 2, 47, True)], flags=VERITY)
inode(19, 0o100644, 1000, 1, 100, [(0, 1, 50, True), (16, 1, 51, True)], (b"from", LABEL), VERITY)
for block in (20, 21, 22, 30, 45, 46, 50, 700):
    ext4[block * PAGE : (block + 1) * PAGE] = pattern(block)
# Past the end of a file its last block is zeros, as fs-verity takes it.
ext4[46 * PAGE + 5000 - PAGE : 47 * PAGE] = bytes(2 * PAGE - 5000)
ext4[50 * PAGE + 100 : 51 * PAGE] = bytes(PAGE - 100)


def sha256(block: int) -> bytes:
    return hashlib.sha256(ext4[block * PAGE : (block + 1) * PAGE]).digest()


def descriptor(block: int, size: int, root: bytes) -> None:
    """Version 1, SHA-256, blocks of 4096 bytes, no salt and no signature; and its length."""
    at = block * PAGE
    struct.pack_into("<BBBBIQ", ext4, at, 1, 1, 12, 0, 0, size)
    ext4[at + 16 : at + 16 + len(root)] = root
    put(at + PAGE - 4, "I", 256)


ext4[47 * PAGE : 47 * PAGE + 64] = sha256(45) + sha256(46)
descriptor(48, 5000, sha256(47))
descriptor(51, 100, sha256(50))

# The journal: version 2, with nothing in its log.
struct.pack_into(">7I", ext4, JOURNAL * PAGE, 0xC03B3998, 4, 0, PAGE, JOURNAL_BLOCKS, 1, 5)
ext4[JOURNAL * PAGE + 0x30 : JOURNAL * PAGE + 0x40] = UUID
struct.pack_into(">I", ext4, JOURNAL * PAGE + 0x40, 1)

blocks = {*range(8), 20, 21, 22, 30, 35, 36, 40, 41, 45, 46, 47, 48, 50, 51, 700, *range(JOURNAL, JOURNAL + JOURNAL_BLOCKS)}
inodes = {*range(1, 16), 18, 19}
# What a bitmap has past the group's end counts as used.
for at, used, count in ((2 * PAGE, blocks, BLOCKS), (3 * PAGE, {n - 1 for n in inodes}, INODES)):
    for bit in range(PAGE * 8):
        if bit in used or bit >= count:
            ext4[at + bit // 8] |= 1 << bit % 8
free_blocks, free_inodes = BLOCKS - len(blocks), INODES - len(inodes)
put(PAGE, "IIIHHHH", 2, 3, 4, free_blocks, free_inodes, 2, 0)

sb = 1024
put(sb, "7I", INODES, BLOCKS, 0, free_blocks, free_inodes, 0, 2)
put(sb + 0x1C, "7I", 2, 32768, 32768, INODES, TIME, TIME, 0)
put(sb + 0x34, "HHHHHH", 0, 0xFFFF, 0xEF53, 1, 1, 0)
put(sb + 0x40, "IIIIHH", TIME, 0, 0, 1, 0, 0)
put(sb + 0x54, "IHHIII", 11, 256, 0, 0x4, 0x2 | 0x40, 0x8000)
ext4[sb + 0x68 : sb + 0x78] = UUID
put(sb + 0xE0, "I", 8)
put(sb + 0xFC, "BB", 0, 1)
put(sb + 0x108, "I", TIME)
at = 4 * PAGE + 7 * 256 + 0x28
ext4[sb + 0x10C : sb + 0x148] = ext4[at : at + 60]
put(sb + 0x14C, "I", JOURNAL_BLOCKS * PAGE)
put(sb + 0x15C, "HH", 32, 32)

VM = {n: bytes(ext4[n * PAGE : (n + 1) * PAGE]) for n in range(BLOCKS)}


def write_pages(name: str, pages: dict[int, bytes]) -> None:
    held = [(n, page) for n, page in sorted(pages.items()) if any(page)]
    (HERE / name).write_bytes(b"".join(struct.pack("<I", n) + page for n, page in held))
    print(name, len(held), "pages")


write_pages("vm.pages", VM)

# The host files: whole blocks, with a hole where the file has one.
hole = bytes(PAGE)
files = {
    12: b"".join(pattern(n) for n in (20, 21, 22)),
    13: pattern(30) + hole * 4 + pattern(700),
    18: VM[45] + VM[46] + hole * 14 + VM[47] + VM[48],
    19: VM[50] + hole * 15 + VM[51],
}
for number, held in files.items():
    path = HERE / "contents" / f"{number >> 12:x}" / f"{number:x}"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(held)

# What the carry makes of the two files with fs-verity: ext4 takes them for ones without, an
# attribute says where the descriptor is, and their blocks past the end were never written.


def attribute(at: int, base: int, end: int, where: int) -> int:
    """Writes the entry at `at`, its value before `end`; returns the entry's hash."""
    name, value = b"dsx.verity", struct.pack("<QII", where, 256, 0)
    hashed = 0
    for c in name:
        hashed = (hashed << 5 & 0xFFFFFFFF | hashed >> 27) ^ c
    for word in struct.unpack("<4I", value):
        hashed = (hashed << 16 & 0xFFFFFFFF | hashed >> 16) ^ word
    put(at, "BBHIII", len(name), 4, end - 16 - base, 0, 16, hashed)
    ext4[at + 16 : at + 26] = name
    ext4[end - 16 : end] = value
    return hashed


at = 4 * PAGE + 17 * 256
put(at + 0x20, "I", 0x80000)
put(at + 0x34 + 12 + 4, "H", 2 + 32768)
put(at + 0xA0, "I", 0xEA020000)
attribute(at + 0xA4, at + 0xA4, at + 256, 17 * PAGE)
# The second gets a block of attributes of its own: the one its descriptor was in.
at += 256
put(at + 0x20, "I", 0x80000)
put(at + 0x2A, "H", 1)
put(at + 0x68, "I", 51)
ext4[51 * PAGE : 52 * PAGE] = bytes(PAGE)
put(51 * PAGE, "III", 0xEA020000, 1, 1)
put(51 * PAGE + 12, "I", attribute(51 * PAGE + 32, 51 * PAGE, 52 * PAGE, 16 * PAGE))
MOVED = {n: bytes(ext4[n * PAGE : (n + 1) * PAGE]) for n in range(BLOCKS)}

# 2.0's disk: misc from page 0, metadata from page 256, and userdata from page 65 * 256, without
# the blocks that went to the host files.
disk = {0: bytes(0x11 ^ (i & 255) for i in range(PAGE))}
disk[256] = bytes(0x22 ^ (i & 255) for i in range(PAGE))
disk[258] = bytes(0x23 ^ (i & 255) for i in range(PAGE))
for n, page in MOVED.items():
    if n not in (20, 21, 22, 30, 45, 46, 47, 48, 50, 700):
        disk[65 * 256 + n] = page
xts = hmac.new(KEY, b"data", hashlib.sha512).digest()
for n, page in disk.items():
    if any(page):
        encrypt = Cipher(algorithms.AES(xts), modes.XTS(n.to_bytes(16, "little"))).encryptor()
        disk[n] = encrypt.update(page) + encrypt.finalize()
write_pages("data.pages", disk)
low, high = struct.unpack("<QQ", UUID)
print(f"file system {low ^ high:016x}")
