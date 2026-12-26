/// What the kernel's process hands a guest process when it starts it: the new process's own
/// handles of the pool, of its first thread's channel and of its line of stops, and where in
/// the pool its queue of address space changes is.
///
/// The handles exist only once the process does, so this cannot come as arguments: it is the
/// one line the new process reads from its input.
///
/// On Linux the process starts with its descriptors at fixed numbers, which these name
/// (`kernel::start_line`): `channel` holds its three sockets (the trap's, the control's
/// and the files'), `stops` the table of passed descriptors and the bell, and `own_at` where the
/// host's pages of the process are.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
pub struct Start {
    /// The process's handle of the piece of the pool that holds its queue of changes. It is
    /// given every other piece it reaches through that queue.
    pub pool: usize,
    pub pool_len: u64,
    pub channel: [usize; 3],
    /// The process's control channel, which the kernel's side starts threads through.
    pub control: [usize; 3],
    pub stops: [usize; 2],
    /// What the process rings when a thread asks that the kernel's process let go
    /// ([`dsx_syscall::Channel::rings`]): an event on Windows, a pipe's end on macOS. 0 on Linux,
    /// where the bell is one of `stops`.
    pub bell: usize,
    pub changes_at: u64,
    pub changes_pages: u64,
    /// Where the kernel's process reserved the addresses for the process's own pages, as many
    /// as the pool has bytes, or 0 when it did not. On Linux, where the host's pages of the
    /// process are.
    pub own_at: u64,
    /// The commands of membarrier() the process registers itself with before it does anything
    /// else, as its maker did: bit n is command 1 << n. None but on Linux, where the host's
    /// kernel makes the guest's barriers.
    pub barriers: u64,
    /// Where the kernel's process reserved the addresses for the process's view of the pool
    /// ([`dsx_memory::Peer::reserve_pool`]), when the kernel's code is to run in its compartment
    /// too. 0 when the process finds addresses by itself.
    pub pool_at: u64,
    /// What the process is given of the pool at once ([`dsx_memory::Pool::with_block`]), or nothing.
    pub block: dsx_memory::pool::Block,
    /// Up to which byte, from the end of the pool on, the kernel's process has pages of the host's files
    /// ([`dsx_memory::Pool::room`]), which no other process is given. 0 when it does not say.
    pub files_end: u64,
    /// Whether the process may be another child's once its program ended ([`dsx_syscall::Reply::Empty`]):
    /// what it lets go of in its own memory is overwritten from its start on.
    pub empties: bool,
    /// Where the kernel's memory is in its own process, when its code is to run in this one's
    /// compartment too: the address of the first byte, the length, and from where to where its code and
    /// its read-only data are. Then where the kernel's own mappings begin, how many GiB they are, and at
    /// which byte of its memory the tables for them are, or three times 0. All 0 when it is not.
    pub kernel: [u64; KERNEL],
    /// What each of the kernel's processors sleeps on while it has nothing to do, an event for each: the
    /// process sets one when the kernel's code in its compartment has an interrupt for that processor.
    /// Empty when no such code runs there.
    pub rings: Vec<usize>,
    /// What the host's hypervisor gives every compartment of this computer, which the kernel's
    /// process asked once for all of them. Empty where there is nothing to ask.
    pub platform: Vec<u64>,
}

/// How many numbers say where the kernel's memory is ([`Start::kernel`]).
pub const KERNEL: usize = 9;

/// How the line begins that a process reads before its [`Start`], if it is made before the guest has
/// anything for it to run.
const AHEAD: &str = "ahead";

/// That line. The process gets a compartment ready with nothing in it, and then reads the next line,
/// which is its [`Start`]. `platform` is as [`Start::platform`].
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ahead_line(kernel: &[u64; KERNEL], platform: &[u64]) -> String {
    let mut line = AHEAD.to_owned();
    for word in kernel.iter().chain(platform) {
        line.push_str(&format!(" {word}"));
    }
    line.push('\n');
    line
}

/// Where the kernel's memory is and the platform, in what [`ahead_line`] wrote. `None` when the line
/// is anything else.
pub(crate) fn from_ahead_line(line: &str) -> Option<([u64; KERNEL], Vec<u64>)> {
    let mut words = line.split_ascii_whitespace();
    if words.next() != Some(AHEAD) {
        return None;
    }
    let words: Vec<u64> = words.map(|word| word.parse().ok()).collect::<Option<_>>()?;
    let (kernel, platform) = words.split_first_chunk()?;
    Some((*kernel, platform.to_vec()))
}

impl Start {
    /// The line that carries this to the new process.
    pub fn to_line(&self) -> String {
        let values = [
            self.pool as u64,
            self.pool_len,
            self.channel[0] as u64,
            self.channel[1] as u64,
            self.channel[2] as u64,
            self.control[0] as u64,
            self.control[1] as u64,
            self.control[2] as u64,
            self.stops[0] as u64,
            self.stops[1] as u64,
            self.bell as u64,
            self.changes_at,
            self.changes_pages,
            self.own_at,
            self.barriers,
            self.pool_at,
            self.block.all.start,
            self.block.all.end,
            self.block.file_end,
            self.block.from,
            self.files_end,
            self.empties as u64,
        ];
        let rings: Vec<u64> = std::iter::once(self.rings.len())
            .chain(self.rings.iter().copied())
            .map(|value| value as u64)
            .collect();
        let values = (values.iter())
            .chain(&self.kernel)
            .chain(&rings)
            .chain(&self.platform);
        let values: Vec<String> = values.map(u64::to_string).collect();
        let mut line = values.join(" ");
        line.push('\n');
        line
    }

    /// Reads what [`Start::to_line`] wrote. `None` when the line is anything else.
    pub fn from_line(line: &str) -> Option<Self> {
        let values: Vec<u64> = line
            .split_ascii_whitespace()
            .map(|value| value.parse().ok())
            .collect::<Option<_>>()?;
        let (fixed, rest) = values.split_at_checked(22 + KERNEL)?;
        let (&rings, rest) = rest.split_first()?;
        let (rings, platform) = rest.split_at_checked(rings.try_into().ok()?)?;
        let (fixed, kernel_is) = fixed.split_at(22);
        let [pool, pool_len, call, kernel, caller, control_call, control_kernel, control_caller, marks, asked, bell, changes_at, changes_pages, own_at, barriers, pool_at, block_at, block_end, block_file_end, block_from, files_end, empties] =
            *fixed
        else {
            return None;
        };
        Some(Self {
            pool: pool as usize,
            pool_len,
            channel: [call as usize, kernel as usize, caller as usize],
            control: [
                control_call as usize,
                control_kernel as usize,
                control_caller as usize,
            ],
            stops: [marks as usize, asked as usize],
            bell: bell as usize,
            changes_at,
            changes_pages,
            own_at,
            barriers,
            pool_at,
            block: dsx_memory::pool::Block {
                all: block_at..block_end,
                file_end: block_file_end,
                from: block_from,
            },
            files_end,
            empties: empties != 0,
            kernel: kernel_is.try_into().ok()?,
            rings: rings.iter().map(|&ring| ring as usize).collect(),
            platform: platform.to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ahead_line, from_ahead_line, Start};

    #[test]
    fn x_fr23_the_line_of_a_process_made_ahead_is_no_start() {
        for platform in [vec![], vec![0x410F_D4F0, 40]] {
            let kernel = [
                0x7F00_0000_0000,
                1 << 36,
                0,
                1,
                1,
                2,
                0x7F80_0000_0000,
                3,
                4,
            ];
            let line = ahead_line(&kernel, &platform);
            assert_eq!(from_ahead_line(&line), Some((kernel, platform)));
            assert_eq!(Start::from_line(&line), None);
        }
        for other in [
            "",
            "\n",
            "1 2 3\n",
            "ahead x\n",
            "ahead 1 2 3 4 5 6 7 8\n",
            "aheads 1\n",
        ] {
            assert_eq!(from_ahead_line(other), None, "{other:?}");
        }
    }

    #[test]
    fn fr48_a_start_survives_the_way_through_a_line() {
        let start = Start {
            pool: 0x1F4,
            pool_len: 1 << 40,
            channel: [0x200, 0x204, 0x208],
            control: [0x214, 0x218, 0x21C],
            stops: [0x20C, 0x210],
            bell: 0x220,
            changes_at: 0x3000,
            changes_pages: 2,
            own_at: 0x7FF0_0000_0000,
            barriers: 1 << 4,
            pool_at: 0x7FE0_0000_0000,
            block: dsx_memory::pool::Block {
                all: 0..0xC0_0000,
                file_end: 0x70_0000,
                from: 0x1_0000,
            },
            files_end: (1 << 40) + (1 << 30),
            empties: false,
            kernel: [
                0x7F00_0000_0000,
                1 << 36,
                0,
                0x90_0000,
                0x90_0000,
                0xC0_0000,
                0x7F20_0000_0000,
                2,
                0x100_0000,
            ],
            rings: Vec::new(),
            platform: Vec::new(),
        };
        let told = Start {
            platform: vec![0x410F_D4F0, 40],
            ..start.clone()
        };
        let rings = Start {
            rings: vec![0x224, 0x228, 0x22C],
            ..told.clone()
        };
        let empties = Start {
            empties: true,
            ..start.clone()
        };
        for start in [start, told, rings, empties] {
            assert_eq!(Start::from_line(&start.to_line()), Some(start));
        }
        assert_eq!(Start::from_line("1\n"), None);
        assert_eq!(Start::from_line("1 2 3 4 5 6 7\n"), None);
        assert_eq!(Start::from_line("1 2 3 4 5 6 7 8 9\n"), None);
        assert_eq!(Start::from_line("1 2 3 4 5 6 7 8 9 10 11 12\n"), None);
        assert_eq!(Start::from_line("1 2 3 4 5 6 7 8 9 10 11 12 13\n"), None);
        assert_eq!(Start::from_line("1 2 3 4 5 6 7 8 9 10 11 12 13 14\n"), None);
        assert_eq!(Start::from_line(&"1 ".repeat(28)), None);
        // It says that a ring follows, and none does.
        assert_eq!(Start::from_line(&"1 ".repeat(29)), None);
        assert_eq!(Start::from_line(&"x ".repeat(29)), None);
        assert_eq!(Start::from_line(""), None);
    }
}
