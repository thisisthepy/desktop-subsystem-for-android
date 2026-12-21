//! A fault in the kernel's code, taken and reported instead of ending the process.
//!
//! The kernel runs as code of the host process, so when it touches memory that is not there
//! or runs an instruction that cannot run, the host tells the process. While a kernel is
//! running, a [`Watch`] takes what the host says. If the instruction is one of the kernel's,
//! in its image or in code that it made as it ran,
//! the fault is written down and the thread is sent out of the kernel the way a halt sends
//! it. The kernel may name one stretch of its code that goes on elsewhere after such a touch
//! of memory ([`go_on`]). A fault anywhere else is not the kernel's and is left to whoever had it before.

use std::fmt;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[cfg_attr(windows, path = "fault.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "fault.linux.rs")]
mod host;

/// What the kernel's code did that the processor or the host refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultKind {
    /// It read, wrote or ran memory it may not.
    Access,
    /// It ran an instruction that cannot run.
    Instruction,
    /// It divided by zero, or a like error of arithmetic.
    Arithmetic,
    /// It touched something when its stack had no room for what the host writes there then.
    Stack,
    /// Something else the host reports as a fault.
    Other,
}

/// A fault in the kernel's code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    pub kind: FaultKind,
    /// Where the instruction is, counted from the start of the kernel's image: the address
    /// the image's own symbols give it. Counted from the start of the kernel's own mappings
    /// when it is in code that the kernel made there (`made`).
    pub at: u64,
    pub made: bool,
    /// The address it touched, when the host says.
    pub address: Option<u64>,
    /// Its stack pointer, and the word there when the stack is the kernel's memory: for a
    /// return that faults, the address it was to return to.
    pub stack: u64,
    pub top: Option<u64>,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            FaultKind::Access => "touched memory it may not",
            FaultKind::Instruction => "ran an instruction that cannot run",
            FaultKind::Arithmetic => "made an error of arithmetic",
            FaultKind::Stack => "had no room on its stack for the host's report of a touch",
            FaultKind::Other => "faulted",
        };
        match self.made {
            false => write!(f, "the kernel {what} at image offset {:#x}", self.at)?,
            true => write!(f, "code the kernel made {what}, at offset {:#x}", self.at)?,
        }
        if let Some(address) = self.address {
            write!(f, " (address {address:#x})")?;
        }
        write!(f, ", stack pointer {:#x}", self.stack)?;
        if let Some(top) = self.top {
            write!(f, " holding {top:#x}")?;
        }
        if let Some((seen_by, ip, sp)) = crate::interrupt::first_odd_stack() {
            write!(
                f,
                "; the first stack pointer off a word was {sp:#x} at {ip:#x}, seen by {seen_by}"
            )?;
            let start = IMAGE_START.load(Ordering::Acquire);
            if (start..IMAGE_END.load(Ordering::Acquire)).contains(&ip) {
                write!(f, " (image offset {:#x})", ip - start)?;
            }
        }
        Ok(())
    }
}

// One kernel runs in a process, and what the host calls on a fault carries nothing of ours,
// so the image's place and the fault are words that call can read and write.
static IMAGE_START: AtomicU64 = AtomicU64::new(0);
static IMAGE_END: AtomicU64 = AtomicU64::new(0);
// Where the kernel maps memory again, the code it makes as it runs included.
static MAPS_START: AtomicU64 = AtomicU64::new(0);
static MAPS_END: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicBool = AtomicBool::new(false);
static LEAVE: AtomicU64 = AtomicU64::new(0);
static KIND: AtomicU32 = AtomicU32::new(0);
static AT: AtomicU64 = AtomicU64::new(0);
static ADDRESS: AtomicU64 = AtomicU64::new(0);
// Kept apart from the address: a general protection fault reports `u64::MAX`, which is an
// address like any other.
static HAS_ADDRESS: AtomicBool = AtomicBool::new(false);
static STACK: AtomicU64 = AtomicU64::new(0);
static TOP: AtomicU64 = AtomicU64::new(0);
static HAS_TOP: AtomicBool = AtomicBool::new(false);
// The code that may touch memory that is not there, and where it goes on when it did.
static MAY_START: AtomicU64 = AtomicU64::new(0);
static MAY_END: AtomicU64 = AtomicU64::new(0);
static GO_ON: AtomicU64 = AtomicU64::new(0);

/// A touch of memory that is not there, by an instruction from `start` up to `end`, has the
/// thread go on at `at` from now on. Until a kernel says so there is no such code.
pub(crate) fn go_on(start: u64, end: u64, at: u64) {
    GO_ON.store(at, Ordering::Release);
    MAY_END.store(end, Ordering::Release);
    MAY_START.store(start, Ordering::Release);
}

/// Faults in the kernel's code are taken for as long as this lives.
pub(crate) struct Watch {
    _host: host::Installed,
}

impl Watch {
    /// Takes faults of code in the kernel's `image` and in the range it maps memory in, and
    /// sends the thread to `leave`.
    pub(crate) fn new(image: Range<u64>, maps: Range<u64>, leave: u64) -> io::Result<Watch> {
        KIND.store(0, Ordering::Release);
        go_on(0, 0, 0);
        LEAVE.store(leave, Ordering::Release);
        MAPS_END.store(maps.end, Ordering::Release);
        MAPS_START.store(maps.start, Ordering::Release);
        IMAGE_END.store(image.end, Ordering::Release);
        IMAGE_START.store(image.start, Ordering::Release);
        match host::Installed::new() {
            Ok(host) => Ok(Watch { _host: host }),
            Err(why) => {
                IMAGE_END.store(0, Ordering::Release);
                MAPS_END.store(0, Ordering::Release);
                Err(why)
            }
        }
    }
}

/// The fault that was taken since the last [`Watch`] began, if one was.
pub(crate) fn taken() -> Option<Fault> {
    let kind = match KIND.load(Ordering::Acquire) {
        0 => return None,
        1 => FaultKind::Access,
        2 => FaultKind::Instruction,
        3 => FaultKind::Arithmetic,
        5 => FaultKind::Stack,
        _ => FaultKind::Other,
    };
    Some(Fault {
        kind,
        at: AT.load(Ordering::Acquire),
        made: MADE.load(Ordering::Acquire),
        address: HAS_ADDRESS
            .load(Ordering::Acquire)
            .then(|| ADDRESS.load(Ordering::Acquire)),
        stack: STACK.load(Ordering::Acquire),
        top: HAS_TOP
            .load(Ordering::Acquire)
            .then(|| TOP.load(Ordering::Acquire)),
    })
}

impl Drop for Watch {
    fn drop(&mut self) {
        IMAGE_END.store(0, Ordering::Release);
        MAPS_END.store(0, Ordering::Release);
    }
}

/// Where a thread whose fault [`note`] took goes on at `to` with its stack pointer at `sp`: in
/// the kernel's code, it goes there by the way that brings it to the interrupts that wait
/// ([`crate::interrupt::resume`]), unless `to` leaves the kernel.
fn going_on(to: u64, sp: u64) -> (u64, u64) {
    crate::interrupt::sight(to, sp, 2);
    if to != LEAVE.load(Ordering::Acquire) {
        if let Some(through) = crate::interrupt::resume(to, sp) {
            return through;
        }
    }
    (to, sp)
}

/// Whether `instruction` is the kernel's code, in its image or made as it ran.
#[cfg(windows)]
fn kernel_code(instruction: u64) -> bool {
    let within = |start: &AtomicU64, end: &AtomicU64| {
        (start.load(Ordering::Acquire)..end.load(Ordering::Acquire)).contains(&instruction)
    };
    within(&IMAGE_START, &IMAGE_END) || within(&MAPS_START, &MAPS_END)
}

/// Called by the host's handler. If `instruction` is the kernel's, the fault is written down
/// and the address to continue the thread at is returned. Unless the stack is `whole`, the host
/// wrote past its end to say so, and the kernel does not go on with what it lost there.
fn note(
    instruction: u64,
    stack: u64,
    mut kind: FaultKind,
    address: Option<u64>,
    whole: bool,
) -> Option<u64> {
    let within = |start: &AtomicU64, end: &AtomicU64| {
        let start = start.load(Ordering::Acquire);
        (start..end.load(Ordering::Acquire))
            .contains(&instruction)
            .then(|| instruction - start)
    };
    let (at, made) = match within(&IMAGE_START, &IMAGE_END) {
        Some(at) => (at, false),
        None => (within(&MAPS_START, &MAPS_END)?, true),
    };
    if matches!(kind, FaultKind::Access)
        && instruction >= MAY_START.load(Ordering::Acquire)
        && instruction < MAY_END.load(Ordering::Acquire)
    {
        if whole {
            return Some(GO_ON.load(Ordering::Acquire));
        }
        kind = FaultKind::Stack;
    }
    AT.store(at, Ordering::Release);
    MADE.store(made, Ordering::Release);
    ADDRESS.store(address.unwrap_or(0), Ordering::Release);
    HAS_ADDRESS.store(address.is_some(), Ordering::Release);
    let top = crate::interrupt::word(stack);
    STACK.store(stack, Ordering::Release);
    TOP.store(top.unwrap_or(0), Ordering::Release);
    HAS_TOP.store(top.is_some(), Ordering::Release);
    KIND.store(
        match kind {
            FaultKind::Access => 1,
            FaultKind::Instruction => 2,
            FaultKind::Arithmetic => 3,
            FaultKind::Other => 4,
            FaultKind::Stack => 5,
        },
        Ordering::Release,
    );
    Some(LEAVE.load(Ordering::Acquire))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr5_a_fault_at_the_highest_address_keeps_its_address() {
        IMAGE_START.store(0x1000, Ordering::Release);
        IMAGE_END.store(0x2000, Ordering::Release);
        KIND.store(0, Ordering::Release);
        note(0x1010, 0, FaultKind::Access, Some(u64::MAX), true);
        assert_eq!(taken().and_then(|fault| fault.address), Some(u64::MAX));
        note(0x1010, 0, FaultKind::Access, None, true);
        assert_eq!(taken().map(|fault| fault.address), Some(None));
        IMAGE_END.store(0, Ordering::Release);
    }
}
