//! What keeps a container on the host's network from the host's own services: programs of the
//! host's kernel (BPF, of the kind that sees each address a control group's sockets connect or
//! send to, or receive a datagram from) attached to the container's control group before
//! anything runs in it.
//!
//! A connection or a datagram of the container's to the host itself is refused when it is asked
//! for, with `EPERM`, as an app container on Windows has no loopback exemption: one to 127.0.0.0/8,
//! `::1`, the unspecified address (which means this computer), or any address of the host's own,
//! in IPv4, IPv6 and IPv4 within IPv6. The host's own addresses are kept in a table of the
//! kernel's ([`Guard`]), which the program that started the container fills before anything
//! runs and keeps as the host tells of each address it gains or loses.
//!
//! The host's programs reach the guest's programs as other computers do: a connection the host
//! makes to a listener of the guest's is not the guest's to ask for, so it is let in, and a
//! datagram the host sends to a socket of the guest's arrives. That socket may answer: each
//! address and port of the host's that it receives a datagram from is kept with the socket
//! itself (a socket's own storage, which the host's kernel frees with the socket), a few at
//! once, and a datagram to one of them, or a connection of that socket to one, is let go. Any
//! other socket of the guest's, and that one to any other port of the host's, is refused as
//! before.
//!
//! One service of the host's stays reachable: its resolver (port 53, such as systemd-resolved's
//! stub at 127.0.0.53, or dnsmasq's at 127.0.1.1), which `getaddrinfo` asks for the guest's
//! names, as an app container on Windows still has the host's DNS client.
//!
//! The programs run in the host's kernel only when a socket connects, sends a datagram to an
//! address it names, or receives one on a socket not connected: nothing runs for each packet,
//! no packet is copied, held or sent again, and nothing outside the kernel takes part.
//! Attaching them needs the host's administrator (`CAP_NET_ADMIN`, and `CAP_BPF`); a program
//! inside cannot take them away, as it has no privilege of the host's and no control group of
//! its own to move to.

use dsx_kernel::links::{hear, Hearing};
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;

/// `bpf()`'s commands (`BPF_MAP_CREATE`, `BPF_MAP_UPDATE_ELEM`, `BPF_MAP_DELETE_ELEM`,
/// `BPF_PROG_LOAD`, `BPF_PROG_ATTACH`, `BPF_BTF_LOAD`).
const MAP_CREATE: libc::c_long = 0;
const MAP_UPDATE: libc::c_long = 2;
const MAP_DELETE: libc::c_long = 3;
const PROG_LOAD: libc::c_long = 5;
const PROG_ATTACH: libc::c_long = 8;
const BTF_LOAD: libc::c_long = 18;
/// The kind of program that sees the address a control group's socket connects or sends to
/// (`BPF_PROG_TYPE_CGROUP_SOCK_ADDR`, Linux 4.17).
const CGROUP_SOCK_ADDR: u32 = 18;
/// Where it is attached (`BPF_CGROUP_INET4_CONNECT`, `BPF_CGROUP_INET6_CONNECT`, Linux 4.17;
/// `BPF_CGROUP_UDP4_SENDMSG`, `BPF_CGROUP_UDP6_SENDMSG`, Linux 4.18;
/// `BPF_CGROUP_UDP4_RECVMSG`, `BPF_CGROUP_UDP6_RECVMSG`, Linux 5.2).
const CONNECT4: u32 = 10;
const CONNECT6: u32 = 11;
const SENDMSG4: u32 = 14;
const SENDMSG6: u32 = 15;
const RECVMSG4: u32 = 19;
const RECVMSG6: u32 = 20;
/// Every place, with whether its addresses are IPv6 and whether it is where a datagram came
/// from.
const PLACES: [(u32, bool, bool); 6] = [
    (CONNECT4, false, false),
    (CONNECT6, true, false),
    (SENDMSG4, false, false),
    (SENDMSG6, true, false),
    (RECVMSG4, false, true),
    (RECVMSG6, true, true),
];
/// Another program of the same place keeps running beside this one (`BPF_F_ALLOW_MULTI`).
const ALLOW_MULTI: u32 = 1 << 1;
/// A table whose entries are made as they are added, so none is reserved
/// (`BPF_MAP_TYPE_HASH`, `BPF_F_NO_PREALLOC`).
const HASH: u32 = 1;
const NO_PREALLOC: u32 = 1;
/// Storage of each socket's own, made for a socket when a program asks for it and freed with
/// the socket (`BPF_MAP_TYPE_SK_STORAGE`, Linux 5.2).
const SOCKET_STORAGE: u32 = 24;
/// How many addresses of the host's own the table holds at most.
const ADDRESSES: u32 = 1024;
/// How many of the host's addresses and ports a socket of the guest's keeps, that it heard
/// from: the newest, each in place of the oldest.
pub(super) const PEERS: usize = dsx_kernel::guard::PEERS;
/// The words of a socket's storage: the place the next peer goes to, then each peer as its
/// address's four words and its port's word.
const PEER_WORDS: usize = 5;
const STORAGE_WORDS: usize = 1 + PEERS * PEER_WORDS;
/// The helpers the programs call (`BPF_FUNC_map_lookup_elem`, `BPF_FUNC_sk_storage_get`).
const LOOKUP: i32 = 1;
const STORAGE: i32 = 107;
/// What `BPF_FUNC_sk_storage_get` is asked: make the socket's storage where it has none
/// (`BPF_SK_STORAGE_GET_F_CREATE`).
const CREATE: i32 = 1;
/// The source register of a 64-bit load that names a table by its descriptor
/// (`BPF_PSEUDO_MAP_FD`).
const TABLE_DESCRIPTOR: u8 = 1;

/// What the program says of an address: let the call go on, or refuse it with `EPERM`. Where a
/// datagram came from is never refused: that program only keeps it.
const PASS: i32 = 1;
const REFUSE: i32 = 0;

/// The places in the call's description (`struct bpf_sock_addr`) the programs read: the address
/// asked for, or the one a datagram came from, its port, and the socket.
const USER_IP4: i16 = 4;
const USER_IP6: i16 = 8;
const USER_PORT: i16 = 24;
const SOCKET: i16 = 64;

/// The port of the host's resolver, as the description holds it: in the network's byte order,
/// in the low bytes of its word.
const DNS: u32 = u16::from_ne_bytes(dsx_kernel::guard::RESOLVER.to_be_bytes()) as u32;
/// The third word of an IPv4 address within IPv6 (`::ffff:a.b.c.d`), as memory holds it.
const MAPPED: u32 = u32::from_ne_bytes([0, 0, 0xff, 0xff]);
/// The last word of `::1`, as memory holds it.
const ONE: u32 = u32::from_ne_bytes([0, 0, 0, 1]);
/// The first byte of IPv4's loopback network.
const LOOPBACK_NET: i32 = 127;

/// The instructions of a program (`struct bpf_insn`): its operation, its two registers (the
/// destination in the low four bits), an offset and a value.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Instruction {
    pub(super) code: u8,
    pub(super) registers: u8,
    pub(super) offset: i16,
    pub(super) value: i32,
}

/// The operations the programs use (`BPF_*`, each class, operation and source together).
pub(super) mod op {
    pub const LOAD_WORD: u8 = 0x61;
    pub const LOAD_DOUBLE: u8 = 0x79;
    pub const LOAD_BYTE: u8 = 0x71;
    pub const STORE_WORD: u8 = 0x63;
    pub const STORE_WORD_VALUE: u8 = 0x62;
    pub const LOAD_DOUBLE_VALUE: u8 = 0x18;
    pub const MOVE: u8 = 0xb7;
    pub const MOVE_32: u8 = 0xb4;
    pub const MOVE_REGISTER: u8 = 0xbf;
    pub const ADD: u8 = 0x07;
    pub const ADD_REGISTER: u8 = 0x0f;
    pub const MULTIPLY: u8 = 0x27;
    pub const AND: u8 = 0x57;
    pub const OR_REGISTER: u8 = 0x4f;
    pub const JUMP: u8 = 0x05;
    pub const JUMP_EQUAL: u8 = 0x15;
    pub const JUMP_NOT_EQUAL: u8 = 0x55;
    pub const JUMP_EQUAL_REGISTER: u8 = 0x1d;
    pub const JUMP_NOT_EQUAL_REGISTER: u8 = 0x5d;
    pub const CALL: u8 = 0x85;
    pub const EXIT: u8 = 0x95;
}

/// Where a jump goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Label {
    Mapped,
    Lookup,
    Host,
    NotPeer(usize),
    Pass,
    Refuse,
}

/// A program as it is written: its instructions, and the jumps whose places are known once it
/// is whole.
#[derive(Default)]
struct Writing {
    code: Vec<Instruction>,
    labels: Vec<(Label, usize)>,
    jumps: Vec<(usize, Label)>,
}

impl Writing {
    fn op(&mut self, code: u8, destination: u8, source: u8, offset: i16, value: i32) {
        self.code.push(Instruction {
            code,
            registers: destination | (source << 4),
            offset,
            value,
        });
    }

    fn jump(&mut self, code: u8, register: u8, value: i32, to: Label) {
        self.jumps.push((self.code.len(), to));
        self.op(code, register, 0, 0, value);
    }

    fn jump_registers(&mut self, code: u8, register: u8, other: u8, to: Label) {
        self.jumps.push((self.code.len(), to));
        self.op(code, register, other, 0, 0);
    }

    /// Jumps to `to` where the low word of `register` is `word`, whatever its sign as a value.
    fn jump_word(&mut self, register: u8, word: u32, to: Label) {
        self.op(op::MOVE_32, 3, 0, 0, word as i32);
        self.jump_registers(op::JUMP_EQUAL_REGISTER, register, 3, to);
    }

    /// Register 1 names the table whose descriptor is `table`.
    fn table(&mut self, table: RawFd) {
        self.op(op::LOAD_DOUBLE_VALUE, 1, TABLE_DESCRIPTOR, 0, table);
        self.op(0, 0, 0, 0, 0);
    }

    /// Register 0 is the storage of the call's socket in the table `peers`, made where `make`
    /// says and the socket has none, or zero.
    fn storage(&mut self, peers: RawFd, make: bool) {
        self.table(peers);
        self.op(op::LOAD_DOUBLE, 2, 6, SOCKET, 0);
        self.op(op::MOVE, 3, 0, 0, 0);
        self.op(op::MOVE, 4, 0, 0, if make { CREATE } else { 0 });
        self.op(op::CALL, 0, 0, 0, STORAGE);
    }

    /// Jumps to `to` where one of the peers in the storage that `storage` points at is the
    /// address on the stack's last 16 bytes with the port in register 8.
    fn find_peer(&mut self, storage: u8, to: Label) {
        for peer in 0..PEERS {
            let base = (4 * (1 + peer * PEER_WORDS)) as i16;
            self.op(op::LOAD_WORD, 2, storage, base + 16, 0);
            self.jump_registers(op::JUMP_NOT_EQUAL_REGISTER, 2, 8, Label::NotPeer(peer));
            for word in 0..4 {
                self.op(op::LOAD_WORD, 2, storage, base + 4 * word, 0);
                self.op(op::LOAD_WORD, 3, 10, -16 + 4 * word, 0);
                self.jump_registers(op::JUMP_NOT_EQUAL_REGISTER, 2, 3, Label::NotPeer(peer));
            }
            self.jump(op::JUMP, 0, 0, to);
            self.here(Label::NotPeer(peer));
        }
    }

    fn here(&mut self, label: Label) {
        self.labels.push((label, self.code.len()));
    }

    fn end(&mut self, verdict: i32) {
        self.op(op::MOVE, 0, 0, 0, verdict);
        self.op(op::EXIT, 0, 0, 0, 0);
    }

    fn finish(mut self) -> Vec<Instruction> {
        for (at, to) in self.jumps {
            let target = self
                .labels
                .iter()
                .find(|(label, _)| *label == to)
                .map(|(_, place)| *place)
                .expect("every label a program jumps to is in it");
            self.code[at].offset = (target as isize - at as isize - 1) as i16;
        }
        self.code
    }
}

/// The program for the addresses of IPv6 sockets (`ipv6`) or IPv4's: of a call that asks for
/// an address, or of where a datagram came from (`heard`). It looks the address up in the table
/// of the host's own addresses whose descriptor is `table`, and the socket's peers in the table
/// of each socket's storage whose descriptor is `peers`.
///
/// It writes the address onto the stack's last 16 bytes as IPv6 has it, an IPv4 address within
/// IPv6, and finds whether it is the host itself: `::`, `::1`, `::ffff:0.0.0.0`,
/// `::ffff:127.0.0.0/104`, or an address in the table. A call that asks for one is refused, but
/// for port 53 and for a peer the socket heard from. A datagram that came from one has its
/// address and port kept among the socket's peers, in place of the oldest.
pub(super) fn program(ipv6: bool, heard: bool, table: RawFd, peers: RawFd) -> Vec<Instruction> {
    let mut it = Writing::default();
    it.op(op::MOVE_REGISTER, 6, 1, 0, 0);
    it.op(op::LOAD_WORD, 8, 6, USER_PORT, 0);
    if !heard {
        it.jump_word(8, DNS, Label::Pass);
    }
    if ipv6 {
        for word in 0..4 {
            it.op(op::LOAD_WORD, 2, 6, USER_IP6 + 4 * word, 0);
            it.op(op::STORE_WORD, 10, 2, -16 + 4 * word, 0);
        }
    } else {
        it.op(op::STORE_WORD_VALUE, 10, 0, -16, 0);
        it.op(op::STORE_WORD_VALUE, 10, 0, -12, 0);
        it.op(op::STORE_WORD_VALUE, 10, 0, -8, MAPPED as i32);
        it.op(op::LOAD_WORD, 2, 6, USER_IP4, 0);
        it.op(op::STORE_WORD, 10, 2, -4, 0);
    }
    // The first eight bytes are zero only for `::`, `::1` and an IPv4 address within IPv6.
    it.op(op::LOAD_WORD, 2, 10, -16, 0);
    it.op(op::LOAD_WORD, 3, 10, -12, 0);
    it.op(op::OR_REGISTER, 2, 3, 0, 0);
    it.jump(op::JUMP_NOT_EQUAL, 2, 0, Label::Lookup);
    it.op(op::LOAD_WORD, 2, 10, -8, 0);
    it.jump_word(2, MAPPED, Label::Mapped);
    it.jump(op::JUMP_NOT_EQUAL, 2, 0, Label::Lookup);
    it.op(op::LOAD_WORD, 2, 10, -4, 0);
    it.jump(op::JUMP_EQUAL, 2, 0, Label::Host);
    it.jump_word(2, ONE, Label::Host);
    it.jump(op::JUMP, 0, 0, Label::Lookup);

    it.here(Label::Mapped);
    it.op(op::LOAD_WORD, 2, 10, -4, 0);
    it.jump(op::JUMP_EQUAL, 2, 0, Label::Host);
    it.op(op::LOAD_BYTE, 2, 10, -4, 0);
    it.jump(op::JUMP_EQUAL, 2, LOOPBACK_NET, Label::Host);

    it.here(Label::Lookup);
    it.table(table);
    it.op(op::MOVE_REGISTER, 2, 10, 0, 0);
    it.op(op::ADD, 2, 0, 0, -16);
    it.op(op::CALL, 0, 0, 0, LOOKUP);
    it.jump(op::JUMP_NOT_EQUAL, 0, 0, Label::Host);
    it.jump(op::JUMP, 0, 0, Label::Pass);

    it.here(Label::Host);
    if heard {
        // Kept once, in the place of the oldest.
        it.storage(peers, true);
        it.jump(op::JUMP_EQUAL, 0, 0, Label::Pass);
        it.op(op::MOVE_REGISTER, 7, 0, 0, 0);
        it.find_peer(7, Label::Pass);
        it.op(op::LOAD_WORD, 2, 7, 0, 0);
        it.op(op::AND, 2, 0, 0, PEERS as i32 - 1);
        it.op(op::MULTIPLY, 2, 0, 0, (4 * PEER_WORDS) as i32);
        it.op(op::ADD, 2, 0, 0, 4);
        it.op(op::MOVE_REGISTER, 3, 7, 0, 0);
        it.op(op::ADD_REGISTER, 3, 2, 0, 0);
        for word in 0..4 {
            it.op(op::LOAD_WORD, 4, 10, -16 + 4 * word, 0);
            it.op(op::STORE_WORD, 3, 4, 4 * word, 0);
        }
        it.op(op::STORE_WORD, 3, 8, 16, 0);
        it.op(op::LOAD_WORD, 2, 7, 0, 0);
        it.op(op::ADD, 2, 0, 0, 1);
        it.op(op::AND, 2, 0, 0, PEERS as i32 - 1);
        it.op(op::STORE_WORD, 7, 2, 0, 0);
        it.jump(op::JUMP, 0, 0, Label::Pass);
    } else {
        // A port of zero is nobody's; an empty place of the storage is zero.
        it.jump(op::JUMP_EQUAL, 8, 0, Label::Refuse);
        it.storage(peers, false);
        it.jump(op::JUMP_EQUAL, 0, 0, Label::Refuse);
        it.find_peer(0, Label::Pass);
        it.jump(op::JUMP, 0, 0, Label::Refuse);
    }

    it.here(Label::Pass);
    it.end(PASS);
    // The host's kernel takes no instruction that nothing reaches.
    if !heard {
        it.here(Label::Refuse);
        it.end(REFUSE);
    }
    it.finish()
}

/// Whether this process may attach the programs: it has the host's privilege over networks
/// (`CAP_NET_ADMIN`) and over BPF (`CAP_BPF`, or `CAP_SYS_ADMIN` before Linux 5.8).
pub(super) fn may_attach() -> bool {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Set {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    // The third version of the capabilities' layout, of two words of 32 bits.
    let mut header = Header {
        version: 0x2008_0522,
        pid: 0,
    };
    let mut sets = [Set::default(); 2];
    // SAFETY: the header and two sets, as the third version's layout has them.
    let asked = unsafe {
        libc::syscall(
            libc::SYS_capget,
            std::ptr::from_mut(&mut header),
            sets.as_mut_ptr(),
        )
    };
    if asked != 0 {
        return false;
    }
    let has = |bit: usize| sets[bit / 32].effective & (1 << (bit % 32)) != 0;
    const NET_ADMIN: usize = 12;
    const SYS_ADMIN: usize = 21;
    const BPF: usize = 39;
    has(NET_ADMIN) && (has(BPF) || has(SYS_ADMIN))
}

/// The guard of one container: the table of the host's own addresses its programs read, and the
/// host's news of its addresses, which keep the table as the host's.
pub(super) struct Guard {
    table: OwnedFd,
    news: OwnedFd,
    addresses: Addresses,
}

/// Attaches the programs to the control group whose folder is `group`, with the table of the
/// host's own addresses filled first.
pub(super) fn attach(group: &Path) -> Result<Guard> {
    let folder = File::open(group)?;
    let table = table()?;
    // The news is heard from before the host is asked for its addresses, so none it gains
    // meanwhile is missed.
    let news = news()?;
    let mut addresses = Addresses::default();
    ask_addresses(news.as_raw_fd())?;
    addresses.asked = true;
    while !addresses.read(news.as_raw_fd(), table.as_raw_fd())? {}
    // SAFETY: plain values on this function's own descriptor.
    if unsafe { libc::fcntl(news.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
        return Err(Error::last_os_error());
    }
    let peers = peers()?;
    for (place, ipv6, heard) in PLACES {
        let code = program(ipv6, heard, table.as_raw_fd(), peers.as_raw_fd());
        let loaded = load(&code, place)?;
        #[repr(C)]
        struct Attach {
            target_fd: u32,
            attach_bpf_fd: u32,
            attach_type: u32,
            attach_flags: u32,
            replace_bpf_fd: u32,
        }
        let attach = Attach {
            target_fd: folder.as_raw_fd() as u32,
            attach_bpf_fd: loaded.as_raw_fd() as u32,
            attach_type: place,
            attach_flags: ALLOW_MULTI,
            replace_bpf_fd: 0,
        };
        if bpf(PROG_ATTACH, &attach) != 0 {
            let why = Error::last_os_error();
            return Err(Error::new(
                why.kind(),
                format!("the host did not attach the guard to the container's group: {why}"),
            ));
        }
        // The group holds the program from now on; this descriptor of it goes.
    }
    Ok(Guard {
        table,
        news,
        addresses,
    })
}

impl Guard {
    /// Keeps the table as the host's own addresses for as long as the result is kept: each time
    /// the host tells of an address it gained or lost.
    pub(super) fn follow(self) -> Result<Hearing> {
        let Guard {
            table,
            news,
            mut addresses,
        } = self;
        hear(news, move |fd| loop {
            match addresses.read(fd, table.as_raw_fd()) {
                Ok(_) => {}
                Err(why) if why.raw_os_error() == Some(libc::EAGAIN) => return true,
                Err(why) if why.raw_os_error() == Some(libc::ENOBUFS) => {
                    // The host told of more than there was room for: it is asked again.
                    addresses.asked = true;
                    addresses.fresh.clear();
                    if let Err(why) = ask_addresses(fd) {
                        eprintln!("the guard does not follow the host's addresses any more: {why}");
                        return false;
                    }
                }
                Err(why) => {
                    eprintln!("the guard does not follow the host's addresses any more: {why}");
                    return false;
                }
            }
        })
    }
}

/// Runs `bpf()` with `attributes`.
fn bpf<T>(command: libc::c_long, attributes: &T) -> libc::c_long {
    // SAFETY: the attributes and everything they point at live through the call.
    unsafe {
        libc::syscall(
            libc::SYS_bpf,
            command,
            std::ptr::from_ref(attributes),
            std::mem::size_of::<T>(),
        )
    }
}

/// The attributes of `BPF_MAP_CREATE`, up to the types its keys and values are described by.
#[repr(C)]
struct Create {
    map_type: u32,
    key_size: u32,
    value_size: u32,
    max_entries: u32,
    map_flags: u32,
    inner_map_fd: u32,
    numa_node: u32,
    map_name: [u8; 16],
    map_ifindex: u32,
    btf_fd: u32,
    btf_key_type_id: u32,
    btf_value_type_id: u32,
}

/// Has the host's kernel make the table `create` says, which is `what` to say why not.
fn made_table(create: &Create, what: &str) -> Result<OwnedFd> {
    let made = bpf(MAP_CREATE, create);
    if made < 0 {
        let why = Error::last_os_error();
        return Err(Error::new(
            why.kind(),
            format!("the host did not make the guard's {what}: {why}"),
        ));
    }
    // SAFETY: the kernel made the descriptor just now, for this process.
    Ok(unsafe { OwnedFd::from_raw_fd(made as i32) })
}

/// The table of the host's own addresses: an IPv6 address (an IPv4 one within IPv6) to
/// anything.
fn table() -> Result<OwnedFd> {
    made_table(
        &Create {
            map_type: HASH,
            key_size: 16,
            value_size: 4,
            max_entries: ADDRESSES,
            map_flags: NO_PREALLOC,
            inner_map_fd: 0,
            numa_node: 0,
            map_name: *b"dsx_guard_host\0\0",
            map_ifindex: 0,
            btf_fd: 0,
            btf_key_type_id: 0,
            btf_value_type_id: 0,
        },
        "table of the host's addresses",
    )
}

/// The table of each socket's own storage of the peers it heard from. Linux has such a table
/// say what its keys and values are (BTF): the key a 32-bit number, the value an array of them.
fn peers() -> Result<OwnedFd> {
    let types = peer_types();
    #[repr(C)]
    struct BtfLoad {
        btf: u64,
        btf_log_buf: u64,
        btf_size: u32,
        btf_log_size: u32,
        btf_log_level: u32,
    }
    let loaded = bpf(
        BTF_LOAD,
        &BtfLoad {
            btf: types.as_ptr() as u64,
            btf_log_buf: 0,
            btf_size: types.len() as u32,
            btf_log_size: 0,
            btf_log_level: 0,
        },
    );
    if loaded < 0 {
        let why = Error::last_os_error();
        return Err(Error::new(
            why.kind(),
            format!("the host did not take the description of the guard's peers: {why}"),
        ));
    }
    // SAFETY: the kernel made the descriptor just now, for this process.
    let described = unsafe { OwnedFd::from_raw_fd(loaded as i32) };
    // The table holds the description from now on; this descriptor of it goes.
    made_table(
        &Create {
            map_type: SOCKET_STORAGE,
            key_size: 4,
            value_size: (STORAGE_WORDS * 4) as u32,
            max_entries: 0,
            map_flags: NO_PREALLOC,
            inner_map_fd: 0,
            numa_node: 0,
            map_name: *b"dsx_guard_peers\0",
            map_ifindex: 0,
            btf_fd: described.as_raw_fd() as u32,
            btf_key_type_id: 1,
            btf_value_type_id: 2,
        },
        "storage of the peers each socket heard from",
    )
}

/// The description (BTF) of the peers' table: type 1 a signed 32-bit number (`int`), type 2 an
/// array of [`STORAGE_WORDS`] of them.
fn peer_types() -> Vec<u8> {
    let mut types = Vec::new();
    let word = |words: &mut Vec<u8>, value: u32| words.extend_from_slice(&value.to_ne_bytes());
    // The number: its name at 1, BTF_KIND_INT, 4 bytes, signed, 32 bits from bit 0.
    word(&mut types, 1);
    word(&mut types, 1 << 24);
    word(&mut types, 4);
    word(&mut types, (1 << 24) | 32);
    // The array: no name, BTF_KIND_ARRAY, of type 1, counted by type 1.
    word(&mut types, 0);
    word(&mut types, 3 << 24);
    word(&mut types, 0);
    word(&mut types, 1);
    word(&mut types, 1);
    word(&mut types, STORAGE_WORDS as u32);
    let names = b"\0int\0";
    let mut all = Vec::new();
    // The header: its magic, version 1, no flags, 24 bytes long, then where the types and the
    // names are after it, and how long each is.
    all.extend_from_slice(&0xeb9fu16.to_ne_bytes());
    all.extend_from_slice(&[1, 0]);
    word(&mut all, 24);
    word(&mut all, 0);
    word(&mut all, types.len() as u32);
    word(&mut all, types.len() as u32);
    word(&mut all, names.len() as u32);
    all.extend_from_slice(&types);
    all.extend_from_slice(names);
    all
}

/// The attributes of `BPF_MAP_UPDATE_ELEM` and `BPF_MAP_DELETE_ELEM`.
#[repr(C)]
struct Element {
    map_fd: u32,
    pad: u32,
    key: u64,
    value: u64,
    flags: u64,
}

fn put(table: RawFd, key: &[u8; 16]) -> Result<()> {
    let value = 1u32;
    let element = Element {
        map_fd: table as u32,
        pad: 0,
        key: key.as_ptr() as u64,
        value: std::ptr::from_ref(&value) as u64,
        flags: 0,
    };
    if bpf(MAP_UPDATE, &element) != 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

fn take(table: RawFd, key: &[u8; 16]) {
    let element = Element {
        map_fd: table as u32,
        pad: 0,
        key: key.as_ptr() as u64,
        value: 0,
        flags: 0,
    };
    bpf(MAP_DELETE, &element);
}

/// The routing socket's groups of the host's IPv4 and IPv6 addresses (`RTMGRP_IPV4_IFADDR`,
/// `RTMGRP_IPV6_IFADDR`).
const ADDRESS_GROUPS: u32 = 0x10 | 0x100;
/// The routing messages of an address (`RTM_NEWADDR`, `RTM_DELADDR`, `RTM_GETADDR`).
const NEW_ADDRESS: u16 = 20;
const GONE_ADDRESS: u16 = 21;
const GET_ADDRESS: u16 = 22;
/// The end of a list the host gave, and an error (`NLMSG_DONE`, `NLMSG_ERROR`).
const DONE: u16 = 3;
const FAILED: u16 = 2;
/// The number of the question for all addresses, which its answers carry.
const ASKED: u32 = 1;
/// An address's attributes (`IFA_ADDRESS`, `IFA_LOCAL`).
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;

/// A routing socket that hears of every address the host gains or loses.
fn news() -> Result<OwnedFd> {
    // SAFETY: plain values.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: made just now, and this function's own.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: a zeroed address is valid; its family and groups are set below.
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    address.nl_groups = ADDRESS_GROUPS;
    // SAFETY: an address as long as is said.
    let bound = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            std::ptr::from_ref(&address).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if bound != 0 {
        return Err(Error::last_os_error());
    }
    Ok(fd)
}

/// Asks the host over `fd` for every address it has.
fn ask_addresses(fd: RawFd) -> Result<()> {
    #[repr(C)]
    struct Question {
        length: u32,
        kind: u16,
        flags: u16,
        sequence: u32,
        port: u32,
        family: u8,
        prefix: u8,
        address_flags: u8,
        scope: u8,
        index: u32,
    }
    let question = Question {
        length: std::mem::size_of::<Question>() as u32,
        kind: GET_ADDRESS,
        flags: (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16,
        sequence: ASKED,
        port: 0,
        family: libc::AF_UNSPEC as u8,
        prefix: 0,
        address_flags: 0,
        scope: 0,
        index: 0,
    };
    // SAFETY: the question, as long as is said.
    let sent = unsafe {
        libc::send(
            fd,
            std::ptr::from_ref(&question).cast(),
            std::mem::size_of::<Question>(),
            0,
        )
    };
    if sent < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// The host's own addresses as the table holds them: each with the devices that have it, so an
/// address two devices have stays until both lost it.
#[derive(Default)]
struct Addresses {
    known: HashMap<[u8; 16], BTreeSet<u32>>,
    /// What the answer to the last question for every address said so far, while it comes.
    fresh: HashMap<[u8; 16], BTreeSet<u32>>,
    /// Whether an answer to that question is still coming.
    asked: bool,
}

impl Addresses {
    /// Reads one message of the host's over `fd` and keeps `table` as it says. `true` once the
    /// answer to the question for every address has ended.
    fn read(&mut self, fd: RawFd, table: RawFd) -> Result<bool> {
        let mut buffer = [0u64; 4096];
        let room = std::mem::size_of_val(&buffer);
        // SAFETY: the buffer is this frame's own and as long as `room`.
        let got = unsafe { libc::recv(fd, buffer.as_mut_ptr().cast(), room, 0) };
        if got < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: the bytes the call wrote, as bytes.
        let bytes =
            unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), got as usize) };
        let mut ended = false;
        for (kind, sequence, body) in messages(bytes) {
            let answer = self.asked && sequence == ASKED;
            match kind {
                NEW_ADDRESS | GONE_ADDRESS => {
                    let Some((address, device)) = address_of(body) else {
                        continue;
                    };
                    let there = kind == NEW_ADDRESS;
                    if answer {
                        if there {
                            self.fresh.entry(address).or_default().insert(device);
                        }
                        continue;
                    }
                    if self.asked {
                        // News while the answer comes holds for the answer too.
                        let devices = self.fresh.entry(address).or_default();
                        if there {
                            devices.insert(device);
                        } else {
                            devices.remove(&device);
                        }
                    }
                    self.change(table, address, device, there);
                }
                DONE | FAILED if answer => {
                    self.settle(table);
                    ended = true;
                }
                _ => {}
            }
        }
        Ok(ended)
    }

    fn change(&mut self, table: RawFd, address: [u8; 16], device: u32, there: bool) {
        let devices = self.known.entry(address).or_default();
        if there {
            devices.insert(device);
            if let Err(why) = put(table, &address) {
                eprintln!(
                    "the guard does not keep the guest from {}: {why}",
                    std::net::Ipv6Addr::from(address)
                );
            }
        } else {
            devices.remove(&device);
            if devices.is_empty() {
                self.known.remove(&address);
                take(table, &address);
            }
        }
    }

    /// Makes the table what the answer said, once it ended.
    fn settle(&mut self, table: RawFd) {
        self.asked = false;
        let mut fresh = std::mem::take(&mut self.fresh);
        fresh.retain(|_, devices| !devices.is_empty());
        for address in self.known.keys() {
            if !fresh.contains_key(address) {
                take(table, address);
            }
        }
        for address in fresh.keys() {
            if let Err(why) = put(table, address) {
                eprintln!(
                    "the guard does not keep the guest from {}: {why}",
                    std::net::Ipv6Addr::from(*address)
                );
            }
        }
        self.known = fresh;
    }
}

/// Each message of a routing socket's `bytes`: its kind, its question's number and its body.
fn messages(bytes: &[u8]) -> Vec<(u16, u32, &[u8])> {
    let mut found = Vec::new();
    let mut at = 0;
    while at + 16 <= bytes.len() {
        let word = |from: usize| u32::from_ne_bytes(bytes[from..from + 4].try_into().unwrap());
        let length = word(at) as usize;
        if length < 16 || at + length > bytes.len() {
            break;
        }
        let kind = u16::from_ne_bytes([bytes[at + 4], bytes[at + 5]]);
        found.push((kind, word(at + 8), &bytes[at + 16..at + length]));
        at += (length + 3) & !3;
    }
    found
}

/// The address and the device of an address message's body (`struct ifaddrmsg` and its
/// attributes), as the table keys it: the local address where it has one, as on a link to one
/// other computer, else its address.
fn address_of(body: &[u8]) -> Option<([u8; 16], u32)> {
    if body.len() < 8 {
        return None;
    }
    let family = i32::from(body[0]);
    let device = u32::from_ne_bytes(body[4..8].try_into().ok()?);
    let mut address = None;
    let mut local = None;
    let mut at = 8;
    while at + 4 <= body.len() {
        let length = usize::from(u16::from_ne_bytes([body[at], body[at + 1]]));
        let kind = u16::from_ne_bytes([body[at + 2], body[at + 3]]);
        if length < 4 || at + length > body.len() {
            break;
        }
        let value = &body[at + 4..at + length];
        let key = match (family, value.len()) {
            (libc::AF_INET, 4) => {
                let mut key = [0u8; 16];
                key[10] = 0xff;
                key[11] = 0xff;
                key[12..].copy_from_slice(value);
                Some(key)
            }
            (libc::AF_INET6, 16) => value.try_into().ok(),
            _ => None,
        };
        match kind {
            IFA_ADDRESS => address = key.or(address),
            IFA_LOCAL => local = key.or(local),
            _ => {}
        }
        at += (length + 3) & !3;
    }
    local.or(address).map(|key| (key, device))
}

/// The attributes of `BPF_PROG_LOAD`, up to the place the program is for.
#[repr(C)]
struct Load {
    prog_type: u32,
    insn_cnt: u32,
    insns: u64,
    license: u64,
    log_level: u32,
    log_size: u32,
    log_buf: u64,
    kern_version: u32,
    prog_flags: u32,
    prog_name: [u8; 16],
    prog_ifindex: u32,
    expected_attach_type: u32,
}

/// Has the host's kernel check and take `code`, for `place`. Where it refuses, it is asked
/// again with room to say why, and that is the error.
fn load(code: &[Instruction], place: u32) -> Result<OwnedFd> {
    let mut name = [0u8; 16];
    let called: &[u8] = match place {
        CONNECT4 => b"dsx_guard_conn4",
        CONNECT6 => b"dsx_guard_conn6",
        SENDMSG4 => b"dsx_guard_send4",
        SENDMSG6 => b"dsx_guard_send6",
        RECVMSG4 => b"dsx_guard_recv4",
        _ => b"dsx_guard_recv6",
    };
    name[..called.len()].copy_from_slice(called);
    let mut attributes = Load {
        prog_type: CGROUP_SOCK_ADDR,
        insn_cnt: code.len() as u32,
        insns: code.as_ptr() as u64,
        license: c"Apache-2.0".as_ptr() as u64,
        log_level: 0,
        log_size: 0,
        log_buf: 0,
        kern_version: 0,
        prog_flags: 0,
        prog_name: name,
        prog_ifindex: 0,
        expected_attach_type: place,
    };
    let loaded = bpf(PROG_LOAD, &attributes);
    if loaded >= 0 {
        // SAFETY: the kernel made the descriptor just now, for this process.
        return Ok(unsafe { OwnedFd::from_raw_fd(loaded as i32) });
    }
    let why = Error::last_os_error();
    let mut log = vec![0u8; 64 << 10];
    attributes.log_level = 1;
    attributes.log_size = log.len() as u32;
    attributes.log_buf = log.as_mut_ptr() as u64;
    let again = bpf(PROG_LOAD, &attributes);
    if again >= 0 {
        // SAFETY: as above.
        return Ok(unsafe { OwnedFd::from_raw_fd(again as i32) });
    }
    let end = log.iter().position(|&b| b == 0).unwrap_or(log.len());
    let said = String::from_utf8_lossy(&log[..end]);
    let last: Vec<&str> = said.lines().rev().take(4).collect();
    let said = last.into_iter().rev().collect::<Vec<_>>().join(" / ");
    Err(Error::new(
        why.kind(),
        format!("the host's kernel refused the guard: {why} {said}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    /// Where the description, the stack and a socket's storage are, to the registers of [`run`].
    const DESCRIPTION: u64 = 1 << 40;
    const STACK_TOP: u64 = 1 << 41;
    const STORAGE_PLACE: u64 = 1 << 42;
    const FOUND: u64 = 1 << 43;
    /// What the description's socket reads as.
    const THE_SOCKET: u64 = 1 << 44;
    /// The tables' numbers in the programs that [`run`] runs.
    const TABLE: RawFd = 7;
    const PEER_TABLE: RawFd = 8;

    /// A socket of the guest's, as the programs see it: its own storage, where it has one.
    #[derive(Default)]
    struct Socket {
        storage: Option<[u8; STORAGE_WORDS * 4]>,
    }

    /// Runs `code` as the host's kernel would on a call of `socket`'s that asks for `to`, or on
    /// a datagram it received from it, with `own` the host's addresses in the table, for the
    /// operations the programs use.
    fn run(
        code: &[Instruction],
        to: (IpAddr, u16),
        own: &HashSet<[u8; 16]>,
        socket: &mut Socket,
    ) -> i32 {
        let port = u32::from(u16::from_ne_bytes(to.1.to_be_bytes()));
        let (ip4, ip6) = match to.0 {
            IpAddr::V4(it) => (u32::from_ne_bytes(it.octets()), [0u8; 16]),
            IpAddr::V6(it) => (0, it.octets()),
        };
        let mut registers = [0u64; 11];
        registers[1] = DESCRIPTION;
        registers[10] = STACK_TOP;
        let mut stack = [0u8; 512];
        let mut at = 0usize;
        // The bytes a register's place names: the stack's, or the storage's.
        fn memory<'a>(
            stack: &'a mut [u8; 512],
            socket: &'a mut Socket,
            place: u64,
            length: usize,
        ) -> &'a mut [u8] {
            if (STORAGE_PLACE..STORAGE_PLACE + 4096).contains(&place) {
                let from = (place - STORAGE_PLACE) as usize;
                let storage = socket.storage.as_mut().expect("the socket has storage");
                assert!(from + length <= storage.len(), "past the storage's end");
                &mut storage[from..from + length]
            } else {
                let from = (512 + (place as i64 - STACK_TOP as i64)) as usize;
                assert!(from + length <= 512, "past the stack's end");
                &mut stack[from..from + length]
            }
        }
        for _ in 0..10_000 {
            let instruction = code[at];
            let destination = usize::from(instruction.registers & 0x0f);
            let source = usize::from(instruction.registers >> 4);
            let value = i64::from(instruction.value) as u64;
            let offset = i64::from(instruction.offset);
            at += 1;
            let jump = |at: &mut usize| *at = (*at as i64 + offset) as usize;
            match instruction.code {
                op::LOAD_WORD if registers[source] == DESCRIPTION => {
                    registers[destination] = u64::from(match instruction.offset {
                        USER_IP4 => ip4,
                        USER_PORT => port,
                        word @ USER_IP6..=20 if word % 4 == 0 => {
                            let from = (word - USER_IP6) as usize;
                            u32::from_ne_bytes(ip6[from..from + 4].try_into().unwrap())
                        }
                        other => panic!("the program reads {other} of the description"),
                    });
                }
                op::LOAD_DOUBLE => {
                    assert_eq!(registers[source], DESCRIPTION);
                    assert_eq!(instruction.offset, SOCKET, "the description's socket");
                    registers[destination] = THE_SOCKET;
                }
                op::LOAD_WORD => {
                    let place = registers[source].wrapping_add(offset as u64);
                    let bytes = memory(&mut stack, socket, place, 4);
                    registers[destination] =
                        u64::from(u32::from_ne_bytes((&*bytes).try_into().unwrap()));
                }
                op::LOAD_BYTE => {
                    let place = registers[source].wrapping_add(offset as u64);
                    registers[destination] = u64::from(memory(&mut stack, socket, place, 1)[0]);
                }
                op::STORE_WORD | op::STORE_WORD_VALUE => {
                    let word = if instruction.code == op::STORE_WORD {
                        registers[source] as u32
                    } else {
                        instruction.value as u32
                    };
                    let place = registers[destination].wrapping_add(offset as u64);
                    memory(&mut stack, socket, place, 4).copy_from_slice(&word.to_ne_bytes());
                }
                op::LOAD_DOUBLE_VALUE => {
                    assert_eq!(source, usize::from(TABLE_DESCRIPTOR));
                    assert!([TABLE, PEER_TABLE].contains(&instruction.value));
                    assert_eq!(code[at].code, 0, "the second half of the load");
                    registers[destination] = instruction.value as u64;
                    at += 1;
                }
                op::MOVE => registers[destination] = value,
                op::MOVE_32 => registers[destination] = u64::from(instruction.value as u32),
                op::MOVE_REGISTER => registers[destination] = registers[source],
                op::ADD => registers[destination] = registers[destination].wrapping_add(value),
                op::ADD_REGISTER => {
                    registers[destination] = registers[destination].wrapping_add(registers[source])
                }
                op::MULTIPLY => registers[destination] = registers[destination].wrapping_mul(value),
                op::AND => registers[destination] &= value,
                op::OR_REGISTER => registers[destination] |= registers[source],
                op::JUMP => jump(&mut at),
                op::JUMP_EQUAL | op::JUMP_NOT_EQUAL => {
                    let equal = registers[destination] == value;
                    if equal == (instruction.code == op::JUMP_EQUAL) {
                        jump(&mut at);
                    }
                }
                op::JUMP_EQUAL_REGISTER | op::JUMP_NOT_EQUAL_REGISTER => {
                    let equal = registers[destination] == registers[source];
                    if equal == (instruction.code == op::JUMP_EQUAL_REGISTER) {
                        jump(&mut at);
                    }
                }
                op::CALL if instruction.value == LOOKUP => {
                    assert_eq!(registers[1], TABLE as u64);
                    let key: [u8; 16] = memory(&mut stack, socket, registers[2], 16)
                        .try_into()
                        .unwrap();
                    registers[0] = if own.contains(&key) { FOUND } else { 0 };
                }
                op::CALL => {
                    assert_eq!(instruction.value, STORAGE);
                    assert_eq!(registers[1], PEER_TABLE as u64);
                    assert_eq!(registers[2], THE_SOCKET);
                    assert_eq!(registers[3], 0, "no value to start the storage with");
                    if socket.storage.is_none() && registers[4] == CREATE as u64 {
                        socket.storage = Some([0; STORAGE_WORDS * 4]);
                    }
                    registers[0] = if socket.storage.is_some() {
                        STORAGE_PLACE
                    } else {
                        0
                    };
                }
                op::EXIT => return registers[0] as i32,
                other => panic!("the program has an operation {other:#x} it was not meant to"),
            }
        }
        panic!("the program did not end");
    }

    fn key(address: IpAddr) -> [u8; 16] {
        match address {
            IpAddr::V4(it) => it.to_ipv6_mapped().octets(),
            IpAddr::V6(it) => it.octets(),
        }
    }

    /// The programs for asking for an address and for hearing from one, of IPv4 or IPv6
    /// sockets.
    fn asking(ipv6: bool) -> Vec<Instruction> {
        program(ipv6, false, TABLE, PEER_TABLE)
    }

    fn hearing(ipv6: bool) -> Vec<Instruction> {
        program(ipv6, true, TABLE, PEER_TABLE)
    }

    #[test]
    fn fr28_the_guard_refuses_the_hosts_own_services_when_they_are_asked_for() {
        let own_v4: IpAddr = Ipv4Addr::new(192, 168, 1, 20).into();
        let own_v6: IpAddr = "2001:db8::20".parse::<Ipv6Addr>().unwrap().into();
        let own: HashSet<[u8; 16]> = [key(own_v4), key(own_v6)].into();
        let (v4, v6) = (asking(false), asking(true));
        let socket = &mut Socket::default();
        let v4_mapped = |it: Ipv4Addr| IpAddr::V6(it.to_ipv6_mapped());
        // Other computers, on the network and the internet, are reached whatever the port.
        for to in [
            Ipv4Addr::new(192, 168, 1, 30),
            Ipv4Addr::new(140, 82, 112, 3),
        ] {
            assert_eq!(run(&v4, (to.into(), 443), &own, socket), PASS);
            assert_eq!(run(&v6, (v4_mapped(to), 8080), &own, socket), PASS);
        }
        let other_v6: IpAddr = "2001:db8::30".parse::<Ipv6Addr>().unwrap().into();
        assert_eq!(run(&v6, (other_v6, 22), &own, socket), PASS);
        // Multicast and broadcast go to the network; none loops back to the host's sockets.
        let group = Ipv4Addr::new(224, 0, 0, 251).into();
        assert_eq!(run(&v4, (group, 5353), &own, socket), PASS);
        assert_eq!(
            run(&v4, (Ipv4Addr::BROADCAST.into(), 1716), &own, socket),
            PASS
        );
        // The host itself is refused, by any of its names, in IPv4, IPv6 and IPv4 within IPv6.
        let hosts: [IpAddr; 7] = [
            Ipv4Addr::LOCALHOST.into(),
            Ipv4Addr::new(127, 1, 2, 3).into(),
            Ipv4Addr::UNSPECIFIED.into(),
            Ipv6Addr::LOCALHOST.into(),
            Ipv6Addr::UNSPECIFIED.into(),
            own_v4,
            own_v6,
        ];
        for host in hosts {
            for port in [22, 631, 8080, 5353] {
                let code = if host.is_ipv4() { &v4 } else { &v6 };
                assert_eq!(
                    run(code, (host, port), &own, socket),
                    REFUSE,
                    "{host}:{port}"
                );
                if let IpAddr::V4(it) = host {
                    let to = (v4_mapped(it), port);
                    assert_eq!(run(&v6, to, &own, socket), REFUSE, "{it}");
                }
            }
        }
        // Only its resolver answers, at any of them.
        for host in hosts {
            let code = if host.is_ipv4() { &v4 } else { &v6 };
            assert_eq!(run(code, (host, 53), &own, socket), PASS, "{host}");
        }
        // Nothing was kept of any of it: the socket asked, and heard from nobody.
        assert!(socket.storage.is_none());
        // An address the host lost is another computer's again.
        assert_eq!(run(&v4, (own_v4, 8080), &HashSet::new(), socket), PASS);
    }

    #[test]
    fn fr28_a_socket_answers_the_host_programs_it_heard_from() {
        let own_v4: IpAddr = Ipv4Addr::new(192, 168, 1, 20).into();
        let own: HashSet<[u8; 16]> = [key(own_v4)].into();
        let (ask4, ask6, heard4, heard6) =
            (asking(false), asking(true), hearing(false), hearing(true));
        let loopback: IpAddr = Ipv4Addr::LOCALHOST.into();
        let loopback6: IpAddr = Ipv6Addr::LOCALHOST.into();
        let socket = &mut Socket::default();
        // A datagram from the network or the internet is nobody's to keep.
        let out_there = (Ipv4Addr::new(140, 82, 112, 3).into(), 443);
        assert_eq!(run(&heard4, out_there, &own, socket), PASS);
        assert!(socket.storage.is_none());
        // One from a program of the host's, at each of its addresses, is kept, and the socket
        // may answer it there, and connect to it.
        for (from, heard, ask) in [
            ((loopback, 40001), &heard4, &ask4),
            ((own_v4, 40002), &heard4, &ask4),
            ((loopback6, 40003), &heard6, &ask6),
        ] {
            assert_eq!(run(ask, from, &own, socket), REFUSE, "{from:?} before");
            assert_eq!(run(heard, from, &own, socket), PASS);
            assert_eq!(run(ask, from, &own, socket), PASS, "{from:?} after");
        }
        let mapped = IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
        assert_eq!(run(&ask6, (mapped, 40001), &own, socket), PASS);
        // Hearing it again keeps it once.
        assert_eq!(run(&heard4, (loopback, 40001), &own, socket), PASS);
        // Another port of the same address, and the same port of another, stay refused.
        assert_eq!(run(&ask4, (loopback, 40009), &own, socket), REFUSE);
        assert_eq!(run(&ask4, (own_v4, 40001), &own, socket), REFUSE);
        // Port zero is nobody's, though an empty place of the storage reads as zero.
        assert_eq!(
            run(&ask6, (Ipv6Addr::UNSPECIFIED.into(), 0), &own, socket),
            REFUSE
        );
        // Another socket heard from none of them.
        let other = &mut Socket::default();
        assert_eq!(run(&ask4, (loopback, 40001), &own, other), REFUSE);
        // A few are kept: the newest, each in the place of the oldest.
        for port in 40004..40004 + PEERS as u16 {
            assert_eq!(run(&heard4, (loopback, port), &own, socket), PASS);
        }
        assert_eq!(run(&ask4, (loopback, 40001), &own, socket), REFUSE);
        for port in 40004..40004 + PEERS as u16 {
            assert_eq!(run(&ask4, (loopback, port), &own, socket), PASS, "{port}");
        }
    }

    #[test]
    fn fr28_the_programs_answer_as_the_rule_every_host_shares() {
        use dsx_kernel::guard::{Guard, Own, Peers};
        fn addresses() -> Result<Vec<IpAddr>> {
            Ok(vec![
                Ipv4Addr::new(192, 168, 1, 20).into(),
                "2001:db8::20".parse::<Ipv6Addr>().unwrap().into(),
            ])
        }
        let own: HashSet<[u8; 16]> = addresses().unwrap().into_iter().map(key).collect();
        let guard = Guard::new(std::sync::Arc::new(Own::new(addresses)));
        let (mut peers, socket) = (Peers::default(), &mut Socket::default());
        let all: Vec<IpAddr> = [
            "127.0.0.1",
            "127.9.9.9",
            "0.0.0.0",
            "::1",
            "::",
            "192.168.1.20",
            "192.168.1.30",
            "::ffff:192.168.1.20",
            "::ffff:127.0.0.1",
            "2001:db8::20",
            "2001:db8::30",
            "224.0.0.251",
            "ff02::fb",
        ]
        .map(|it| it.parse().unwrap())
        .into();
        // Before any was heard from, and after each was in turn.
        for heard in std::iter::once(None).chain(all.iter().copied().map(Some)) {
            if let Some(from) = heard {
                run(&hearing(from.is_ipv6()), (from, 4001), &own, socket);
                guard.heard((from, 4001).into(), &mut peers);
            }
            for to in &all {
                for port in [0, 22, 53, 4001] {
                    let said = run(&asking(to.is_ipv6()), (*to, port), &own, socket);
                    let rule = guard.check((*to, port).into(), &peers);
                    assert_eq!(said == PASS, rule.is_ok(), "{to}:{port} after {heard:?}");
                }
            }
        }
    }

    #[test]
    fn fr28_every_jump_of_the_guard_lands_in_it_and_it_ends() {
        for (_, ipv6, heard) in PLACES {
            let code = program(ipv6, heard, TABLE, PEER_TABLE);
            assert!(code.len() < 4096);
            let mut reached = vec![false; code.len()];
            reached[0] = true;
            for (at, instruction) in code.iter().enumerate() {
                let jumps = [
                    op::JUMP,
                    op::JUMP_EQUAL,
                    op::JUMP_NOT_EQUAL,
                    op::JUMP_EQUAL_REGISTER,
                    op::JUMP_NOT_EQUAL_REGISTER,
                ];
                if jumps.contains(&instruction.code) {
                    let to = at as isize + 1 + isize::from(instruction.offset);
                    assert!(
                        (0..code.len() as isize).contains(&to) && to > at as isize,
                        "a jump at {at} leaves the program or goes back"
                    );
                    reached[to as usize] = true;
                }
                // What follows an instruction that goes on is reached, but for the second
                // half of a 64-bit load.
                let goes_on = ![op::JUMP, op::EXIT].contains(&instruction.code);
                if goes_on && at + 1 < code.len() {
                    reached[at + 1] = true;
                }
            }
            assert!(
                reached.iter().all(|it| *it),
                "the host's kernel takes no instruction that nothing reaches"
            );
            assert_eq!(code.last().unwrap().code, op::EXIT);
            if heard {
                // Where a datagram came from is never refused.
                assert!(!code.windows(2).any(|it| it[0]
                    == Instruction {
                        code: op::MOVE,
                        registers: 0,
                        offset: 0,
                        value: REFUSE
                    }
                    && it[1].code == op::EXIT));
            }
        }
        assert_eq!(std::mem::size_of::<Instruction>(), 8);
        assert_eq!(std::mem::size_of::<Load>(), 72);
        assert_eq!(std::mem::size_of::<Element>(), 32);
        assert_eq!(std::mem::size_of::<Create>(), 60);
    }

    #[test]
    fn fr28_the_peers_table_is_described_as_linux_asks() {
        let types = peer_types();
        // The header, two types (the number's 16 bytes, the array's 24) and the names.
        assert_eq!(types.len(), 24 + 16 + 24 + 5);
        assert_eq!(u16::from_ne_bytes([types[0], types[1]]), 0xeb9f);
        assert_eq!(&types[types.len() - 5..], b"\0int\0");
        let word = |at: usize| u32::from_ne_bytes(types[at..at + 4].try_into().unwrap());
        // The array is as long as the storage.
        assert_eq!(word(24 + 16 + 20) as usize * 4, STORAGE_WORDS * 4);
    }

    /// A routing message of `kind` for `address` on device `device`, answering question
    /// `sequence`.
    fn address_message(kind: u16, sequence: u32, address: IpAddr, device: u32) -> Vec<u8> {
        let (family, bytes) = match address {
            IpAddr::V4(it) => (libc::AF_INET as u8, it.octets().to_vec()),
            IpAddr::V6(it) => (libc::AF_INET6 as u8, it.octets().to_vec()),
        };
        let mut body = vec![family, 24, 0, 0];
        body.extend_from_slice(&device.to_ne_bytes());
        let attribute = |kind: u16, value: &[u8]| {
            let mut it = ((4 + value.len()) as u16).to_ne_bytes().to_vec();
            it.extend_from_slice(&kind.to_ne_bytes());
            it.extend_from_slice(value);
            while it.len() % 4 != 0 {
                it.push(0);
            }
            it
        };
        body.extend(attribute(IFA_ADDRESS, &bytes));
        if family == libc::AF_INET as u8 {
            body.extend(attribute(IFA_LOCAL, &bytes));
        }
        let mut message = ((16 + body.len()) as u32).to_ne_bytes().to_vec();
        message.extend_from_slice(&kind.to_ne_bytes());
        message.extend_from_slice(&0u16.to_ne_bytes());
        message.extend_from_slice(&sequence.to_ne_bytes());
        message.extend_from_slice(&0u32.to_ne_bytes());
        message.extend(body);
        message
    }

    #[test]
    fn fr28_the_guard_reads_the_hosts_addresses_from_its_news() {
        let v4: IpAddr = Ipv4Addr::new(10, 0, 0, 5).into();
        let v6: IpAddr = "fe80::1".parse::<Ipv6Addr>().unwrap().into();
        let mut bytes = address_message(NEW_ADDRESS, ASKED, v4, 2);
        bytes.extend(address_message(GONE_ADDRESS, 0, v6, 3));
        let found = messages(&bytes);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].0, found[0].1), (NEW_ADDRESS, ASKED));
        assert_eq!(address_of(found[0].2), Some((key(v4), 2)));
        assert_eq!((found[1].0, found[1].1), (GONE_ADDRESS, 0));
        assert_eq!(address_of(found[1].2), Some((key(v6), 3)));
        // A body too short, or an attribute that runs past it, names no address.
        assert_eq!(address_of(&[2, 24, 0]), None);
        assert!(messages(&[1, 2, 3]).is_empty());
    }
}
