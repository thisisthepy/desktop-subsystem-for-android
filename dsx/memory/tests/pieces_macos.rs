//! The pool's pieces on macOS: each is memory of its own, made when a page of it is first used and
//! gone once all its pages are free and nobody maps it any more.
#![cfg(target_os = "macos")]

use dsx_memory::pool::Block;
use dsx_memory::table::Table;
use dsx_memory::{Access, CodeFile, Gathered, OwnPages, Peer, Pool, Window, PAGE, VIEW};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const MIB: u64 = 1 << 20;

/// What the host counts as this process's memory.
fn footprint() -> u64 {
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut read: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: the buffer is `read`, of the kind asked for, and the process is this one.
    let failed = unsafe {
        libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, (&raw mut read).cast())
    };
    assert_eq!(failed, 0);
    read.ri_phys_footprint
}

fn byte(pool: &Pool, at: u64) -> u8 {
    let mut byte = [0];
    pool.read(at, &mut byte).unwrap();
    byte[0]
}

/// Whether the kernel finds the part that holds `at` ready.
fn ready(pool: &Pool, at: u64) -> bool {
    let part = (at / VIEW) as usize;
    // SAFETY: the pool has a bit for each part of it, and nothing changes them meanwhile.
    unsafe { *pool.parts().add(part / 64) >> (part % 64) & 1 != 0 }
}

#[test]
fn nfr1_a_piece_goes_with_its_last_used_page_and_reads_zeros_when_it_is_made_again() {
    let pool = Pool::create(4 * VIEW).unwrap();
    assert_eq!(pool.committed(), 0);
    assert!(!ready(&pool, VIEW));
    pool.commit(VIEW, VIEW).unwrap();
    assert!(ready(&pool, VIEW) && !ready(&pool, 0));
    let (_, made) = pool.piece(VIEW).unwrap();
    pool.write(VIEW, &[5; VIEW as usize]).unwrap();

    // One page after the other, the last of them in the middle.
    let last = VIEW + 6 * PAGE;
    for page in (0..VIEW / PAGE).map(|page| VIEW + page * PAGE) {
        if page != last {
            assert_eq!(pool.give_back(page, PAGE).unwrap(), []);
            assert!(!ready(&pool, page), "a page of it is free");
        }
    }
    assert_eq!(byte(&pool, last + PAGE - 1), 5, "the page in use stays");
    // The host page it is in holds free pages too, which are zeros at once.
    assert_eq!(byte(&pool, last + PAGE), 0);
    // A page that is used again keeps the piece.
    pool.commit(VIEW, PAGE).unwrap();
    assert_eq!(pool.give_back(last, PAGE).unwrap(), []);
    assert_eq!(pool.give_back(VIEW, PAGE).unwrap(), [(VIEW, made)]);
    assert_eq!((pool.committed(), pool.piece(VIEW)), (0, None));
    // To free it once more changes nothing.
    assert_eq!(pool.give_back(VIEW, VIEW).unwrap(), []);

    pool.commit(VIEW + 3 * PAGE, PAGE).unwrap();
    assert!(!ready(&pool, VIEW), "its other pages are free");
    let (_, again) = pool.piece(VIEW).unwrap();
    assert_ne!(again, made);
    let mut read = vec![9; VIEW as usize];
    pool.read(VIEW, &mut read).unwrap();
    assert!(read.iter().all(|&byte| byte == 0));
    pool.commit(VIEW, VIEW).unwrap();
    assert!(ready(&pool, VIEW));
    assert_eq!(pool.piece(VIEW).unwrap().1, again, "it was there already");
}

#[test]
fn nfr1_pages_that_are_emptied_read_zeros_and_their_piece_stays() {
    let pool = Pool::create(2 * VIEW).unwrap();
    pool.commit(0, VIEW).unwrap();
    pool.write(0, &[5; VIEW as usize]).unwrap();
    let (_, made) = pool.piece(0).unwrap();
    // Whole pages of the host's, as those of a stack: the kernel goes on using them.
    pool.empty(4 * PAGE, 4 * PAGE).unwrap();
    assert!(ready(&pool, 0));
    assert_eq!((byte(&pool, 4 * PAGE), byte(&pool, 8 * PAGE)), (0, 5));
    // Those stay used, so the piece does not go with the others.
    assert_eq!(pool.give_back(0, 4 * PAGE).unwrap(), []);
    assert_eq!(pool.give_back(8 * PAGE, VIEW - 8 * PAGE).unwrap(), []);
    assert_eq!(pool.piece(0).unwrap().1, made);
    pool.commit(0, VIEW).unwrap();

    // One page after the other: no piece goes, not even with its last page.
    pool.write(0, &[6; VIEW as usize]).unwrap();
    for page in 0..VIEW / PAGE {
        pool.empty(page * PAGE, PAGE).unwrap();
        assert_eq!(byte(&pool, page * PAGE), 0);
        assert!(!ready(&pool, 0), "the page is to be made ready again");
    }
    assert_eq!(pool.piece(0).unwrap().1, made);
    // It goes once the kernel frees a page of it.
    assert_eq!(pool.give_back(0, PAGE).unwrap(), [(0, made)]);
    // Where there is no piece nothing is made.
    pool.empty(VIEW, VIEW).unwrap();
    assert_eq!(pool.committed(), 0);
}

#[test]
fn pr7_a_piece_that_is_lent_is_no_piece_of_the_pools_until_it_is_taken_back() {
    let pool = Pool::create(4 * VIEW).unwrap();
    pool.commit(VIEW, VIEW).unwrap();
    pool.write(VIEW, &[5]).unwrap();
    let _file = pool.lend(&[VIEW], true).unwrap();
    assert_eq!((pool.committed(), pool.piece(VIEW)), (0, None));
    assert!(ready(&pool, VIEW), "the kernel writes there as it is");
    assert_eq!(byte(&pool, VIEW), 0);
    pool.write(VIEW, &[6]).unwrap();
    // A view of several pieces shows the file's pages too.
    let gathered = Gathered::new(&pool, &[VIEW]).unwrap();
    // SAFETY: inside the view.
    assert_eq!(unsafe { gathered.as_ptr().read_volatile() }, 6);
    assert_eq!(pool.give_back(VIEW, VIEW).unwrap(), []);
    pool.empty(VIEW, VIEW).unwrap();
    assert_eq!(byte(&pool, VIEW), 6, "neither touches the file's pages");
    assert_eq!(pool.retire(VIEW, VIEW).unwrap().len(), 1);
    assert!(!ready(&pool, VIEW));
    pool.commit(VIEW, VIEW).unwrap();
    assert_eq!(byte(&pool, VIEW), 0);
}

#[test]
fn nfr1_a_touch_of_a_piece_that_went_makes_it_again() {
    let pool = Pool::create(4 * VIEW).unwrap();
    let place = |at: u64| pool.address(0) as u64 + at;
    assert!(pool.touched(place(2 * VIEW + 9)));
    assert!(ready(&pool, 2 * VIEW));
    assert_eq!(pool.committed(), VIEW);
    assert!(pool.touched(place(2 * VIEW)), "another thread made it");
    assert!(!pool.touched(place(4 * VIEW)), "not the pool's");
    // What the kernel's process may not touch is not made anew.
    pool.shut(2 * VIEW, 8 * PAGE, true).unwrap();
    assert!(!pool.touched(place(2 * VIEW)));
    pool.shut(2 * VIEW, 8 * PAGE, false).unwrap();
    // Addresses without a piece are left as they are.
    pool.shut(3 * VIEW, VIEW, false).unwrap();
    assert_eq!(pool.piece(3 * VIEW), None);
}

#[test]
fn fr48_a_window_and_a_gathered_view_show_pages_of_many_pieces() {
    let pool = Pool::create(8 * VIEW).unwrap();
    pool.commit(0, 5 * VIEW).unwrap();
    for piece in 0..5 {
        pool.write(piece * VIEW, &[piece as u8 + 1]).unwrap();
    }
    let window = Window::reserve(16 * VIEW).unwrap();
    // From the middle of one piece to the middle of another.
    let (from, len) = (VIEW / 2, 4 * VIEW);
    window
        .show(VIEW, &pool, from, len, Access::READ_WRITE)
        .unwrap();
    // SAFETY: inside the window, where the pages were just shown.
    let shown = |at: u64| unsafe { window.address().add((VIEW + at - from) as usize) };
    let gathered = Gathered::new(&pool, &[4 * VIEW, 7 * VIEW, VIEW]).unwrap();
    // SAFETY: inside the view.
    let beside = |at: u64| unsafe { gathered.as_ptr().add(at as usize) };
    // SAFETY: pages shown above, which live as long as the test.
    unsafe {
        for piece in 1..5 {
            assert_eq!(shown(piece * VIEW).read_volatile(), piece as u8 + 1);
        }
        shown(4 * VIEW + 1).write_volatile(44);
        assert_eq!(beside(1).read_volatile(), 44);
        beside(VIEW + 2).write_volatile(77);
        assert_eq!(beside(2 * VIEW).read_volatile(), 2);
    }
    assert_eq!(
        (byte(&pool, 4 * VIEW + 1), byte(&pool, 7 * VIEW + 2)),
        (44, 77)
    );

    // A piece that goes stays for who still shows it, and the pool's new one is another.
    assert_eq!(pool.give_back(VIEW, VIEW).unwrap().len(), 1);
    pool.commit(VIEW, VIEW).unwrap();
    assert_eq!(byte(&pool, VIEW), 0);
    // SAFETY: as above.
    unsafe {
        assert_eq!(shown(VIEW).read_volatile(), 2);
        assert_eq!(beside(2 * VIEW).read_volatile(), 2);
    }
}

/// Another run of this program that is a guest process of this one ([`other_process`]), and does
/// what it is told.
struct Other {
    child: Child,
    asks: ChildStdin,
    says: BufReader<ChildStdout>,
}

const LEN: &str = "DSX_PIECES_LEN";
/// How long it is with what is behind it, and where the block is that is given whole, if there is one.
const REACH: &str = "DSX_PIECES_REACH";
const BLOCK: &str = "DSX_PIECES_BLOCK";

impl Other {
    fn start(pool: &Pool) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "other_process", "--nocapture"])
            .env(LEN, pool.len().to_string())
            .env(REACH, pool.inside_len().to_string())
            .env(
                BLOCK,
                pool.block().map_or(String::new(), |it| {
                    format!("{} {} {}", it.all.start, it.file_end, it.all.end)
                }),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            asks: child.stdin.take().unwrap(),
            says: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    /// What the process says next, which the test's own output is beside.
    fn hear(&mut self) -> String {
        loop {
            let mut line = String::new();
            assert_ne!(self.says.read_line(&mut line).unwrap(), 0, "it ended");
            if let Some((_, said)) = line.split_once("## ") {
                return said.trim().to_string();
            }
        }
    }

    fn ask(&mut self, what: &str, at: u64, value: u64) -> String {
        writeln!(self.asks, "{what} {at} {value}").unwrap();
        self.hear()
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The other process of the tests here, and nothing when the tests are run.
#[test]
fn other_process() {
    let Ok(len) = std::env::var(LEN) else { return };
    let len: u64 = len.parse().unwrap();
    let (pieces, own) = dsx_memory::peer::meet().unwrap();
    let _own = OwnPages::of(own, len).unwrap();
    let reach = std::env::var(REACH).unwrap().parse().unwrap();
    let mut pool = Pool::open_with_window(pieces, len, reach).unwrap();
    let block = std::env::var(BLOCK).unwrap();
    let block: Vec<u64> = (block.split_whitespace())
        .map(|at| at.parse().unwrap())
        .collect();
    if let [start, file_end, end] = block[..] {
        let block = Block {
            all: start..end,
            file_end,
            from: 0,
        };
        pool = pool.with_block(block).unwrap();
    }
    println!("## met");
    for line in std::io::stdin().lines() {
        let line = line.unwrap();
        let mut words = line.split(' ');
        let what = words.next().unwrap();
        let [at, value] = std::array::from_fn(|_| words.next().unwrap().parse::<u64>().unwrap());
        let said = match what {
            "give" => format!("{}", pool.give(at, value).is_ok()),
            "take" => format!("{}", pool.take(at).is_ok()),
            "read" => format!("{}", byte(&pool, at)),
            "has" => format!("{} {}", pool.has_given(at), pool.piece_len(at)),
            // The pool's own reads and writes are of its pages alone.
            // SAFETY: the test gave the process the piece that holds the byte.
            "look" => format!("{}", unsafe { pool.address(at).read_volatile() }),
            // SAFETY: as above.
            "put" => format!("{:?}", unsafe {
                pool.address(at).write_volatile(value as u8)
            }),
            "write" => format!("{}", pool.write(at, &[value as u8]).is_ok()),
            _ => unreachable!("{what}"),
        };
        println!("## {said}");
    }
}

#[test]
fn nfr1_a_piece_given_to_another_process_is_the_hosts_again_once_both_let_go_of_it() {
    const LARGE: u64 = 32 * MIB;
    let pool = Pool::create(VIEW + LARGE).unwrap();
    pool.commit(0, VIEW + LARGE).unwrap();
    pool.write(3, &[33]).unwrap();
    let mut other = Other::start(&pool);
    let (peer, first) = Peer::meet(other.child.id(), &pool, 0).unwrap();
    assert_eq!(pool.piece(0).unwrap().1, first);
    assert_eq!(other.hear(), "met");
    assert_eq!(
        other.ask("read", 3, 0),
        "33",
        "the first piece came with the answer"
    );

    let before = footprint();
    let bytes = vec![7; VIEW as usize];
    for at in (VIEW..VIEW + LARGE).step_by(VIEW as usize) {
        pool.write(at, &bytes).unwrap();
        let (number, made) = peer.send_piece(&pool, at).unwrap();
        assert_eq!(pool.piece(at).unwrap().1, made);
        assert_eq!(other.ask("give", at, number), "true");
    }
    // The pages are the same on both sides.
    assert_eq!(other.ask("read", 9 * VIEW + 5, 0), "7");
    assert_eq!(other.ask("write", 9 * VIEW + 5, 8), "true");
    assert_eq!(byte(&pool, 9 * VIEW + 5), 8);
    let full = footprint();
    assert!(full >= before + LARGE - MIB, "{before} then {full}");

    // The kernel is done with them. The other process still has what is in them.
    let gone = pool.give_back(VIEW, LARGE).unwrap();
    assert_eq!(gone.len() as u64, LARGE / VIEW);
    assert_eq!(other.ask("read", 9 * VIEW + 5, 0), "8");
    pool.commit(9 * VIEW, VIEW).unwrap();
    assert_eq!(
        byte(&pool, 9 * VIEW + 5),
        0,
        "the kernel's piece is another"
    );
    for &(at, _) in &gone {
        assert_eq!(other.ask("take", at, 0), "true");
    }
    let after = footprint();
    assert!(after <= before + MIB, "{before}, {full}, then {after}");
}

#[test]
fn fr48_a_process_maps_only_the_piece_that_was_sent_for_the_change_it_applies() {
    let pool = Pool::create(8 * VIEW).unwrap();
    pool.commit(0, VIEW).unwrap();
    let mut other = Other::start(&pool);
    let (peer, _) = Peer::meet(other.child.id(), &pool, 0).unwrap();
    assert_eq!(other.hear(), "met");
    assert_eq!(other.ask("give", VIEW, 1), "false", "nothing was sent");
    // A piece that is not there is made for who is given it.
    let (number, _) = peer.send_piece(&pool, 2 * VIEW).unwrap();
    assert_eq!(pool.committed(), 2 * VIEW);
    assert_eq!(
        other.ask("give", 3 * VIEW, number),
        "false",
        "another place"
    );
    assert_eq!(other.ask("take", 3 * VIEW, 0), "true", "it has none there");
}

#[test]
fn fr48_a_piece_that_finds_no_room_is_sent_again_after_the_process_took_others() {
    let pool = Pool::create(2048 * VIEW).unwrap();
    pool.commit(0, VIEW).unwrap();
    let mut other = Other::start(&pool);
    let (peer, _) = Peer::meet(other.child.id(), &pool, 0).unwrap();
    assert_eq!(other.hear(), "met");
    let mut sent = Vec::new();
    let full = (1..2048)
        .map(|piece| piece * VIEW)
        .find(|&at| match peer.send_piece(&pool, at) {
            Ok((number, _)) => {
                sent.push((at, number));
                false
            }
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::WouldBlock);
                true
            }
        });
    let full = full.expect("the host keeps only so many messages");
    for (at, number) in sent {
        assert_eq!(other.ask("give", at, number), "true");
    }
    let (number, _) = peer.send_piece(&pool, full).unwrap();
    pool.write(full, &[4]).unwrap();
    assert_eq!(other.ask("give", full, number), "true");
    assert_eq!(other.ask("read", full, 0), "4");
    // One that is gone is another matter.
    other.child.kill().unwrap();
    other.child.wait().unwrap();
    let error = peer.send_piece(&pool, VIEW).unwrap_err();
    assert_ne!(error.kind(), ErrorKind::WouldBlock);
}

const ROOM: u64 = 2 * VIEW;

#[test]
fn x_fr33_another_process_is_given_the_windows_own_memory_in_pieces() {
    let (pool, window) = Pool::for_kernel_with_window(4 * VIEW, ROOM, 16 * VIEW, 0, MIB).unwrap();
    let behind = 4 * VIEW + ROOM;
    assert_eq!(pool.inside_len(), behind + 16 * VIEW);
    assert_eq!(window.address(), pool.address(behind));
    assert_eq!(pool.address(0) as u64 % MIB, 0);
    pool.commit(0, PAGE).unwrap();
    window.own(VIEW, 8 * VIEW).unwrap();
    let at = behind + 3 * VIEW;
    assert!(pool.piece(at).is_none(), "nothing is there before a commit");
    window.commit(3 * VIEW, VIEW).unwrap();
    assert!(pool.piece(at - VIEW).is_none() && pool.piece(at + VIEW).is_none());
    // SAFETY: the page is there.
    let place = |at: u64| unsafe { window.address().add(at as usize) };
    // SAFETY: as above.
    unsafe { place(3 * VIEW + 5).write_volatile(7) };

    let mut other = Other::start(&pool);
    let (peer, _) = Peer::meet(other.child.id(), &pool, 0).unwrap();
    assert_eq!(other.hear(), "met");
    assert!(
        peer.send_piece(&pool, at + VIEW).is_err(),
        "none is made for it"
    );
    let (number, made) = peer.send_piece(&pool, at).unwrap();
    assert_eq!(pool.piece(at).unwrap().1, made);
    assert_eq!(other.ask("has", at, 0), format!("false {VIEW}"));
    assert_eq!(other.ask("give", at, number), "true");
    assert_eq!(other.ask("has", at, 0), format!("true {VIEW}"));
    assert_eq!(other.ask("look", at + 5, 0), "7");
    assert_eq!(other.ask("put", at + 6, 8), "()");
    // SAFETY: as above.
    assert_eq!(unsafe { place(3 * VIEW + 6).read_volatile() }, 8);

    // The kernel is done with a part of it, and then with the rest.
    assert_eq!(window.give_back(&pool, 3 * VIEW, 4 * PAGE).unwrap(), []);
    // SAFETY: as above.
    assert_eq!(unsafe { place(3 * VIEW + 5).read_volatile() }, 0);
    let gone = window
        .give_back(&pool, 3 * VIEW + 4 * PAGE, VIEW - 4 * PAGE)
        .unwrap();
    assert_eq!(gone, [(at, made)]);
    assert_eq!(other.ask("take", at, 0), "true");
    // A touch has it made again, as the fault's handler does.
    assert!(window.touched(place(3 * VIEW) as u64));
    assert!(
        !window.touched(place(12 * VIEW) as u64),
        "that is none of its own memory"
    );
    // Either may go first.
    drop(pool);
    // SAFETY: as above.
    unsafe { place(3 * VIEW).write_volatile(1) };
}

#[test]
fn x_fr33_the_kernels_code_is_given_whole_and_to_read_alone() {
    // The image file has the first piece from its second one on.
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("pieces-code-file");
    let mut bytes = vec![0u8; 2 * VIEW as usize];
    bytes[VIEW as usize + 9] = 5;
    std::fs::write(&path, &bytes).unwrap();
    let file = CodeFile::open(&path).unwrap();
    let (pool, _window) = Pool::for_kernel_with_window(8 * VIEW, 0, VIEW, 0, MIB).unwrap();
    pool.commit(0, VIEW).unwrap();
    let block = Block {
        all: 2 * VIEW..5 * VIEW,
        file_end: 3 * VIEW,
        from: VIEW,
    };
    pool.commit_block(&block, Some(&file)).unwrap();
    let another = Block::of_memory(5 * VIEW..6 * VIEW);
    assert!(
        pool.commit_block(&another, None).is_err(),
        "there is one at the most"
    );
    pool.write(4 * VIEW + 9, &[6]).unwrap();
    assert_eq!(byte(&pool, 2 * VIEW + 9), 5);
    assert_eq!(pool.start_of(2 * VIEW + 9), 2 * VIEW);
    assert_eq!(pool.start_of(4 * VIEW + 9), 3 * VIEW);
    let number = |at| pool.piece(at).unwrap().1;
    assert_eq!(number(4 * VIEW), number(3 * VIEW));
    assert_ne!(number(2 * VIEW), number(3 * VIEW));
    // Sealed, as the kernel's code is, it can still be given.
    pool.seal_code(2 * VIEW, 2 * VIEW).unwrap();
    let mut other = Other::start(&pool);
    let (peer, _) = Peer::meet(other.child.id(), &pool, 0).unwrap();
    assert_eq!(other.hear(), "met");
    for at in [2 * VIEW, 3 * VIEW] {
        let (number, _) = peer.send_piece(&pool, at).unwrap();
        assert_eq!(other.ask("give", at, number), "true");
    }
    assert_eq!(other.ask("has", 2 * VIEW, 0), format!("true {VIEW}"));
    assert_eq!(other.ask("has", 3 * VIEW, 0), format!("true {}", 2 * VIEW));
    assert_eq!(other.ask("look", 2 * VIEW + 9, 0), "5");
    assert_eq!(other.ask("has", 4 * VIEW, 0), format!("true {VIEW}"));
    assert_eq!(other.ask("look", 4 * VIEW + 9, 0), "6");
    assert_eq!(other.ask("take", 2 * VIEW, 0), "false", "it stays");
    // The host ends a process that writes there.
    writeln!(other.asks, "put {} 1", 4 * VIEW + 9).unwrap();
    assert!(!other.child.wait().unwrap().success());
    assert_eq!(byte(&pool, 4 * VIEW + 9), 6);
}

#[test]
fn x_fr33_a_table_behind_the_window_goes_once_others_let_go_of_it() {
    let len = 3 * VIEW;
    let (pool, window) = Pool::for_kernel_with_window(4 * VIEW, ROOM, 16 * VIEW, len, MIB).unwrap();
    let from = 4 * VIEW + ROOM + 16 * VIEW;
    // Behind the table is one piece more, which says what is ready of the pool.
    assert_eq!(pool.inside_len(), from + len + VIEW);
    assert_eq!(pool.parts() as u64, pool.address(from + len) as u64);
    pool.commit(VIEW, VIEW).unwrap();
    assert!(ready(&pool, VIEW) && !ready(&pool, 0));
    assert!(pool.piece(from + len).is_some());

    assert!(Table::beside(&pool, len as usize + 1).is_err());
    let table = Table::beside(&pool, len as usize).unwrap();
    assert_eq!(table.address(), pool.address(from));
    let page = Table::part();
    let at = |part: usize| table.address().wrapping_add(part * page).cast::<u64>();
    // Two pages of the second piece.
    let first = VIEW as usize / page;
    table.have(first * page, 2 * page).unwrap();
    let place = from + VIEW;
    assert!(pool.piece(from).is_none() && pool.piece(place).is_some());
    // SAFETY: the pages are there, and this test alone has the table.
    unsafe {
        at(first).write_volatile(7);
        at(first + 1).write_volatile(8);
    }
    let (_, had) = pool.piece(place).unwrap();
    // SAFETY: nobody touches the page before it is there again.
    let gone = unsafe { table.let_go(first * page, page) }.unwrap();
    assert_eq!(gone, [(place, had)]);
    table.release(&gone).unwrap();
    table.have(first * page, page).unwrap();
    // SAFETY: as above.
    unsafe {
        assert_eq!(at(first).read_volatile(), 0);
        assert_eq!(at(first + 1).read_volatile(), 8, "the other stays");
    }
    // The piece stays until every other process let go of it, and is the same if a page comes first.
    // SAFETY: as above.
    let gone = unsafe { table.let_go(first * page, 2 * page) }.unwrap();
    assert!(pool.piece(place).is_some());
    table.have(first * page, page).unwrap();
    table.release(&gone).unwrap();
    assert!(pool.piece(place).is_some());
    // SAFETY: as above.
    let gone = unsafe { table.let_go(first * page, page) }.unwrap();
    table.release(&gone).unwrap();
    assert!(pool.piece(place).is_none());
    // Any of the three may go first.
    drop((pool, window));
    table.have(0, page).unwrap();
    // SAFETY: the page is there.
    unsafe { at(0).write_volatile(1) };
}
