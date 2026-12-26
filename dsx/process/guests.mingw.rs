//! The guest's processes on Windows: each is a run of the program that holds a compartment
//! ([`crate::kernel::Guest`]), and maps the pieces of the kernel's memory it is given one at a
//! time.

use super::{Begins, Guests, Host, Ready};
use crate::above::Above;
use crate::kernel::{Asked, Ends, Guest, Waiting};
use crate::named::{Program, Running};
use crate::start::KERNEL;
use dsx_base::heap;
use dsx_kernel::spaces::{KernelMaps, KernelPlace};
use dsx_memory::file::Held;
use dsx_memory::Pool;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// The Windows host: guest processes that are each a run of `program`.
pub struct ThisHost {
    /// The program that is the host process of a guest process.
    program: PathBuf,
    /// How many of them the kernel let go of are still there.
    ends: Arc<Ends>,
    asked: Asked,
    /// Where the kernel's memory is, when its code runs in the processes' compartments too: what each
    /// is told as it starts ([`crate::Start::kernel`]).
    kernel: OnceLock<[u64; 6]>,
    /// The kernel's own mappings, which it says once it runs.
    maps: OnceLock<KernelMaps>,
    /// What the kernel's processors sleep on ([`dsx_kernel::spaces::Spaces::kernel_rings`]).
    rings: OnceLock<Vec<usize>>,
    /// Whether the processes may be another child's once their program ended.
    empties: AtomicBool,
}

impl ThisHost {
    /// What a process is told as it starts of where the kernel's memory is.
    fn place(&self) -> [u64; KERNEL] {
        // Its code stays in the kernel's process on a computer where a compartment does not follow what
        // comes and goes in its process.
        #[cfg(target_arch = "x86_64")]
        if self.kernel.get().is_some() && !crate::follows::compartments_follow() {
            return [0; KERNEL];
        }
        let [base, len, a, b, c, d] = self.kernel.get().copied().unwrap_or_default();
        let maps = self.maps.get().copied().unwrap_or_default();
        [base, len, a, b, c, d, maps.start, maps.count, maps.tables]
    }

    fn rings(&self) -> &[usize] {
        self.rings.get().map_or(&[], Vec::as_slice)
    }
}

impl Host for ThisHost {
    type Process = Guest;

    fn start(
        &self,
        pool: &Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        // A compartment's process has no pages of the host's among the guest's, and the guest's
        // kernel makes its barriers.
        _begins: Begins,
        program: Option<&Program>,
    ) -> std::io::Result<Guest> {
        let start = |file: &Path, above: Option<&Above>| {
            Waiting::start(
                above,
                file,
                pool,
                &self.asked,
                self.place(),
                self.rings(),
                false,
            )?
            .empties(self.empties.load(Ordering::Relaxed))
            .begin(queue_at, queue_pages)
        };
        // Without the process it is to be a child of it would be shown apart from the others. It
        // is for the caller to say whether there may be another.
        if let Some((program, above)) = program.and_then(|it| Some((it, it.above.as_ref()?))) {
            return Ok(start(&program.file, Some(above))?.counted(&self.ends));
        }
        let own = program.and_then(|program| {
            // It may have been taken away since it was named, or be kept from starting by the
            // host's own rules. The process is as good without it.
            start(&program.file, None)
                .inspect_err(|why| {
                    eprintln!(
                        "a guest process runs from the program of every other, as {} did not \
                         start: {why}",
                        program.file.display()
                    )
                })
                .ok()
        });
        let guest = match own {
            Some(guest) => guest,
            None => start(&self.program, None)?,
        };
        Ok(guest.counted(&self.ends))
    }

    /// The way into the kernel is written for x86-64 alone.
    const RUNS_KERNEL: bool = cfg!(target_arch = "x86_64");

    fn kernel_inside(&self, place: &KernelPlace) -> bool {
        let (code, constants) = (&place.code, &place.constants);
        let ends = [code.start, code.end, constants.start, constants.end];
        let [a, b, c, d] = ends;
        let inside =
            Self::RUNS_KERNEL && (self.kernel.set([place.base, place.len, a, b, c, d])).is_ok();
        #[cfg(target_arch = "x86_64")]
        if inside {
            // The first process waits for the answer. Without this thread it would ask by itself.
            let _ = std::thread::Builder::new()
                .name("follows".into())
                .spawn(crate::follows::compartments_follow);
        }
        inside
    }

    fn kernel_rings(&self, rings: &[usize]) -> bool {
        self.kernel.get().is_some() && self.rings.set(rings.to_vec()).is_ok()
    }

    #[cfg(target_arch = "x86_64")]
    fn kernel_maps(&self, maps: &KernelMaps) -> Option<u64> {
        let &[base, len, a, b, c, d] = self.kernel.get()?;
        let at = dsx_syscall::Compartment::place_for(dsx_syscall::inside::Kernel {
            base,
            len,
            code: a..b,
            constants: c..d,
            maps: Some(dsx_syscall::inside::Maps {
                start: maps.start,
                count: maps.count,
                tables: maps.tables,
            }),
        })?;
        self.maps.set(*maps).is_ok().then_some(at)
    }

    /// A process takes this host 17 ms from its creation to its first processor, measured on a desktop
    /// PC with Windows 11, and a thread less than 0.1 ms.
    const MAKES_AHEAD: bool = true;

    fn ahead(
        &self,
        pool: &Arc<Pool>,
        running: Option<Arc<Running>>,
    ) -> std::io::Result<Ready<Guest>> {
        // It gets its compartment ready at once, which leads to all that the kernel has.
        if self.kernel.get().is_some() && self.maps.get().is_none() {
            return Err(std::io::Error::other(
                "the kernel did not say yet where its own mappings are",
            ));
        }
        let program = running.as_ref().map(|running| &running.program);
        let file = program.map_or(self.program.as_path(), |it| &it.file);
        let above = program.and_then(|it| it.above.as_deref());
        let waiting = Waiting::start(
            above,
            file,
            pool,
            &self.asked,
            self.place(),
            self.rings(),
            true,
        )?
        .empties(self.empties.load(Ordering::Relaxed));
        // Also one that nobody takes runs from the program until it ended.
        waiting.keep(Box::new(running));
        let ends = self.ends.clone();
        Ok(Box::new(move |queue_at, queue_pages, _begins| {
            Ok(waiting.begin(queue_at, queue_pages)?.counted(&ends))
        }))
    }

    fn processes_empty(&self) {
        self.empties.store(true, Ordering::Relaxed);
    }

    fn leaving(&self) -> bool {
        self.ends.leaving()
    }

    fn on_ended(&self, ended: Box<dyn Fn() + Send + Sync>) {
        self.ends.tell(ended);
    }

    fn on_asked(&self, asked: Box<dyn Fn() + Send + Sync>) {
        let _ = self.asked.set(asked);
    }

    fn file_at(pool: &Pool, at: u64) -> Option<(u32, u64)> {
        pool.file_at(at)
    }

    const TELLS_HELD: bool = true;

    const HOLDS_FILES_TO_ITS_END: bool = true;

    fn held(pool: &Pool) -> Vec<Held> {
        let mut held = pool.held_files();
        held.extend(pool.held_pieces());
        held
    }

    fn rest(pool: &Pool) {
        if let Err(why) = pool.rest_code() {
            eprintln!("the kernel's process keeps the pages of its image: {why}");
        }
        let before = heap::committed();
        heap::give_back();
        eprintln!(
            "the kernel's process gave back what it did not use: its heap has {} KiB, and had {} KiB",
            heap::committed() >> 10,
            before >> 10
        );
        #[cfg(feature = "settle-dump")]
        eprintln!("{}", crate::heap_sites::say());
    }

    fn pieces(pool: &Pool) -> Vec<u64> {
        pool.pieces()
    }

    fn shut(pool: &Pool, at: u64, len: u64, shut: bool) -> std::io::Result<()> {
        pool.shut(at, len, shut)
    }
}

impl Guests<ThisHost> {
    /// Guest processes that are each a run of `program`.
    pub fn new(program: PathBuf) -> Self {
        // What the process has for its guest is asked for from here on.
        #[cfg(feature = "settle-dump")]
        crate::heap_sites::start();
        Self::with_host(ThisHost {
            program,
            ends: Arc::default(),
            asked: Asked::default(),
            kernel: OnceLock::new(),
            maps: OnceLock::new(),
            rings: OnceLock::new(),
            empties: AtomicBool::new(false),
        })
    }
}
