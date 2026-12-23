//! The host's GPU, as the guest's processes reach it: its render nodes, and the buffers and
//! fences it shares as descriptors (dmabuf, sync files, sync objects).
//!
//! The guest's kernel shows each render node the host has at the same name (`/dev/dri/renderD*`),
//! and this process opens the host's node for each open of it. A guest process then talks to
//! the host's kernel itself: its device requests and its reads pass to the host's kernel on the
//! host's file, its maps of the GPU's memory are the host kernel's maps of that file, and the
//! requests that make or take a descriptor are carried out here, so a descriptor of the host's
//! is never given a number the guest's kernel did not. Each file and each shared object the
//! guest holds is one host file here, known by a number, and is closed when the guest closes it.
//!
//! The host says when an object is ready (a fence signalled, an event to read) by waking a
//! `poll`; one thread waits on the objects a guest process waits on, from the first such wait,
//! and nothing is read on a timer.
//!
//! How the host is asked is its own (`gpu.linux.rs`).

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

#[cfg(target_os = "linux")]
#[path = "gpu.linux.rs"]
mod host;
#[cfg(not(target_os = "linux"))]
mod host {
    //! Where the host's kernel carries out no call of a guest process, no guest process talks
    //! to its GPU this way: there are no nodes to show. On Windows and macOS the guest's Vulkan
    //! reaches the GPU by remoting instead: its graphics streams are links of the kernel to the
    //! host's renderer (the window manager's, on the Mac through MoltenVK), which runs them
    //! with the host's own driver.
    use std::fs::File;
    use std::io;

    pub(super) fn nodes() -> Vec<u32> {
        Vec::new()
    }

    pub(super) fn open(_minor: u32) -> io::Result<File> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn command(_file: &File, _command: u32, _argument: &mut [u8]) -> io::Result<i64> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn adopt(_fd: i32) -> Option<File> {
        None
    }

    pub(super) fn raw(_file: &File) -> i32 {
        -1
    }

    pub(super) fn seek(_file: &File, _offset: i64, _whence: u32) -> io::Result<i64> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn ready(_file: &File, _events: u32) -> u32 {
        0
    }

    pub(super) fn driver(_file: &File) -> Option<String> {
        None
    }

    pub(super) fn eventfd() -> io::Result<File> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn is_sync_file(_file: &File) -> bool {
        false
    }

    pub(super) fn facts(_minor: u32) -> io::Result<String> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) struct Waiter;

    impl Waiter {
        pub(super) fn new(_: Box<dyn Fn(u64) + Send + Sync>) -> io::Result<Self> {
            Err(io::ErrorKind::Unsupported.into())
        }

        pub(super) fn watch(&self, _object: u64, _file: &File, _events: u32) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }

        pub(super) fn forget(&self, _file: &File) {}
    }
}

/// `POLLIN`, `POLLPRI` and `POLLOUT`, which every host numbers as Linux does.
pub const READABLE: u32 = 0x1;
pub const URGENT: u32 = 0x2;
pub const WRITABLE: u32 = 0x4;

/// The most objects at once: a number is a descriptor's room in a request's argument, 31 bits.
const MOST: u64 = i32::MAX as u64;

/// The guest's open render nodes and shared objects, by number.
pub struct Gpu {
    objects: Mutex<Objects>,
    fired: Arc<dyn Fn() + Send + Sync>,
    news: Arc<Mutex<Vec<u64>>>,
    waiter: Mutex<Option<host::Waiter>>,
}

#[derive(Default)]
struct Objects {
    files: HashMap<u64, Arc<File>>,
    /// The driver of each open render node, where its requests carry fences' descriptors.
    drivers: HashMap<u64, &'static str>,
    next: u64,
}

impl Gpu {
    /// The objects; `fired` is called, from the waiter, when an object watched is ready.
    pub fn new(fired: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            objects: Mutex::new(Objects {
                files: HashMap::new(),
                drivers: HashMap::new(),
                next: 1,
            }),
            fired: Arc::new(fired),
            news: Arc::new(Mutex::new(Vec::new())),
            waiter: Mutex::new(None),
        }
    }

    /// The minor numbers of the host's render nodes.
    pub fn nodes(&self) -> Vec<u32> {
        host::nodes()
    }

    fn keep(&self, file: File) -> io::Result<u64> {
        let mut objects = self.objects.lock().unwrap_or_else(PoisonError::into_inner);
        let start = objects.next;
        let mut number = start;
        while objects.files.contains_key(&number) {
            number = if number >= MOST { 1 } else { number + 1 };
            if number == start {
                return Err(io::Error::from_raw_os_error(24));
            }
        }
        objects.next = if number >= MOST { 1 } else { number + 1 };
        objects.files.insert(number, Arc::new(file));
        Ok(number)
    }

    /// The object `object`'s host file.
    pub fn file(&self, object: u64) -> Option<Arc<File>> {
        self.objects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .files
            .get(&object)
            .cloned()
    }

    /// Opens the host's render node `minor`, which the host has, by a number of its own.
    pub fn open(&self, minor: u32) -> io::Result<u64> {
        if !self.nodes().contains(&minor) {
            return Err(io::Error::from_raw_os_error(19));
        }
        let file = host::open(minor)?;
        let driver = host::driver(&file).and_then(|name| fences::driver(&name));
        let object = self.keep(file)?;
        if let Some(driver) = driver {
            self.objects
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .drivers
                .insert(object, driver);
        }
        Ok(object)
    }

    fn driver(&self, object: u64) -> Option<&'static str> {
        self.objects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drivers
            .get(&object)
            .copied()
    }

    /// The requests of the render node `object` whose arguments may hold descriptors of fences
    /// ([`Gpu::fences`]): its driver's own submissions.
    pub fn fenced(&self, object: u64) -> Vec<u32> {
        self.driver(object).map(fences::fenced).unwrap_or_default()
    }

    /// Where the request `command` on the render node `object`, with `argument`, holds the
    /// descriptors of fences, or `None` for a request that holds none.
    pub fn fences(&self, object: u64, command: u32, argument: &[u8]) -> Option<fences::Fences> {
        fences::fences(self.driver(object)?, command, argument)
    }

    /// A new eventfd of the host's, as an object: what a sync object signals for the guest.
    pub fn eventfd(&self) -> io::Result<u64> {
        self.keep(host::eventfd()?)
    }

    /// `file`, which a guest process's request made, as an object, when it is the fence the
    /// request makes (a sync file).
    pub fn adopt_fence(&self, file: File) -> io::Result<u64> {
        if !host::is_sync_file(&file) {
            return Err(io::Error::from_raw_os_error(9));
        }
        self.keep(file)
    }

    /// What the host says of the device behind its render node `minor`, as the guest's kernel
    /// shows it under `/sys/dev/char/226:<minor>/device`: a line `device <subsystem> <name>` for
    /// the device and each one it is part of that a program looks at, outermost first, and after
    /// each, `attr <name> <value>` for its files and `event <KEY>=<value>` for its uevent.
    pub fn facts(&self, minor: u32) -> io::Result<String> {
        if !self.nodes().contains(&minor) {
            return Err(io::Error::from_raw_os_error(19));
        }
        host::facts(minor)
    }

    /// Forgets the object `object`, and closes its host file once nothing uses it.
    pub fn close(&self, object: u64) {
        let file = {
            let mut objects = self.objects.lock().unwrap_or_else(PoisonError::into_inner);
            objects.drivers.remove(&object);
            objects.files.remove(&object)
        };
        if let (Some(file), Some(waiter)) = (
            file,
            self.waiter
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref(),
        ) {
            waiter.forget(&file);
        }
        self.news
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|fired| *fired != object);
    }

    /// Carries out the device request `command` on the object `object`, with `argument`, which
    /// it reads and writes. Where the request takes a descriptor, at byte `taken` of the
    /// argument, the argument has an object's number there, which becomes its host file's
    /// descriptor for the request; where it makes one, at byte `made`, the descriptor it made
    /// becomes an object, whose number the argument has there afterwards.
    pub fn command(
        &self,
        object: u64,
        command: u32,
        argument: &mut [u8],
        taken: Option<usize>,
        made: Option<usize>,
    ) -> io::Result<i64> {
        let file = self.file(object).ok_or(io::Error::from_raw_os_error(9))?;
        let length = argument.len();
        let field = |at: usize| -> io::Result<std::ops::Range<usize>> {
            if at.checked_add(4).is_some_and(|end| end <= length) {
                Ok(at..at + 4)
            } else {
                Err(io::Error::from_raw_os_error(22))
            }
        };
        // The file whose descriptor the request takes is held until it returns.
        let mut _held = None;
        if let Some(at) = taken {
            let range = field(at)?;
            let number = i32::from_ne_bytes(argument[range.clone()].try_into().expect("4 bytes"));
            let given = u64::try_from(number)
                .ok()
                .and_then(|number| self.file(number))
                .ok_or(io::Error::from_raw_os_error(9))?;
            argument[range].copy_from_slice(&host::raw(&given).to_ne_bytes());
            _held = Some(given);
        }
        let made_range = made.map(field).transpose()?;
        let result = host::command(&file, command, argument)?;
        if let Some(range) = made_range {
            let fd = i32::from_ne_bytes(argument[range.clone()].try_into().expect("4 bytes"));
            let made = host::adopt(fd).ok_or(io::Error::from_raw_os_error(9))?;
            let number = self.keep(made)?;
            argument[range].copy_from_slice(&(number as i32).to_ne_bytes());
        }
        Ok(result)
    }

    /// Moves the position in the object's host file, as `lseek`.
    pub fn seek(&self, object: u64, offset: i64, whence: u32) -> io::Result<i64> {
        let file = self.file(object).ok_or(io::Error::from_raw_os_error(9))?;
        host::seek(&file, offset, whence)
    }

    /// What of `events` the object is ready for now; with `watch`, the waiter also says once
    /// when it is ready for one of them.
    pub fn ready(&self, object: u64, events: u32, watch: bool) -> u32 {
        let Some(file) = self.file(object) else {
            return 0;
        };
        let now = host::ready(&file, events);
        if now != 0 || !watch {
            return now;
        }
        let mut waiter = self.waiter.lock().unwrap_or_else(PoisonError::into_inner);
        if waiter.is_none() {
            let news = Arc::clone(&self.news);
            let fired = Arc::clone(&self.fired);
            *waiter = host::Waiter::new(Box::new(move |object| {
                let mut news = news.lock().unwrap_or_else(PoisonError::into_inner);
                let first = news.is_empty();
                if !news.contains(&object) {
                    news.push(object);
                }
                drop(news);
                if first {
                    fired();
                }
            }))
            .ok();
        }
        if let Some(waiter) = waiter.as_ref() {
            let _ = waiter.watch(object, &file, events);
        }
        drop(waiter);
        // Ready between the look and the watch: the watch fires as well, which costs a look.
        host::ready(&file, events)
    }

    /// Writes the objects that became ready since the last call into `into`. How many; those
    /// left over come with the next call.
    pub fn news(&self, into: &mut [u64]) -> usize {
        let mut news = self.news.lock().unwrap_or_else(PoisonError::into_inner);
        let count = news.len().min(into.len());
        for (place, object) in into.iter_mut().zip(news.drain(..count)) {
            *place = object;
        }
        count
    }
}

/// The drivers whose own submissions take or make a fence as a descriptor in their argument,
/// as each driver's header in Linux's `include/uapi/drm` has them. Every other driver of a render
/// node that Mesa drives (xe, panfrost, panthor, v3d, vc4, lima, nouveau, radeon, powervr, asahi)
/// passes its fences as sync objects, by handle, and a handle means the same in every process.
pub mod fences {
    /// Where a request's argument holds descriptors of fences.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Fences {
        /// The request has no pointer into the caller's memory: the guest's kernel carries it
        /// out on the host from its own process.
        pub here: bool,
        /// The byte of a fence's descriptor that the request takes.
        pub taken: Option<usize>,
        /// The byte where the request writes the descriptor of the fence it makes.
        pub made: Option<usize>,
        /// Where the request writes it instead through a pointer: the byte of the pointer in
        /// the argument, and the byte of the descriptor in what it points at.
        pub made_through: Option<(usize, usize)>,
    }

    /// What says that a field holds a descriptor.
    #[derive(Clone, Copy)]
    enum When {
        /// Any of these bits of the 32-bit flags at this byte.
        Bits(usize, u32),
        /// The 32-bit word at this byte is one of these.
        Is(usize, &'static [u32]),
    }

    impl When {
        fn holds(self, argument: &[u8]) -> bool {
            let word = |at: usize| {
                argument.get(at..at + 4).map_or(0, |bytes| {
                    u32::from_ne_bytes(bytes.try_into().expect("4 bytes"))
                })
            };
            match self {
                When::Bits(at, bits) => word(at) & bits != 0,
                When::Is(at, values) => values.contains(&word(at)),
            }
        }
    }

    enum Made {
        None,
        At(When, usize),
        Through(When, usize, usize),
    }

    struct Fenced {
        driver: &'static str,
        command: u32,
        here: bool,
        taken: Option<(When, usize)>,
        made: Made,
    }

    /// A DRM request's number, as `DRM_IOW` and `DRM_IOWR` make it for a driver's own request
    /// `number` (after `DRM_COMMAND_BASE`).
    pub(crate) const fn drm(write_back: bool, number: u32, size: u32) -> u32 {
        let direction = if write_back { 3 } else { 1 };
        direction << 30 | size << 16 | (b'd' as u32) << 8 | (0x40 + number)
    }

    const I915_FENCE_IN: u32 = 1 << 16;
    const I915_FENCE_OUT: u32 = 1 << 17;
    const I915_FENCE_SUBMIT: u32 = 1 << 20;

    const TABLE: &[Fenced] = &[
        // DRM_IOCTL_I915_GEM_EXECBUFFER2 and its _WR: the in-fence in the low half of rsvd2,
        // the out-fence in its high half.
        Fenced {
            driver: "i915",
            command: drm(false, 0x29, 64),
            here: false,
            taken: Some((When::Bits(40, I915_FENCE_IN | I915_FENCE_SUBMIT), 56)),
            made: Made::None,
        },
        Fenced {
            driver: "i915",
            command: drm(true, 0x29, 64),
            here: false,
            taken: Some((When::Bits(40, I915_FENCE_IN | I915_FENCE_SUBMIT), 56)),
            made: Made::At(When::Bits(40, I915_FENCE_OUT), 60),
        },
        // DRM_IOCTL_MSM_GEM_SUBMIT: fence_fd, in with MSM_SUBMIT_FENCE_FD_IN, out with _OUT.
        Fenced {
            driver: "msm",
            command: drm(true, 0x06, 72),
            here: false,
            taken: Some((When::Bits(0, 0x4000_0000), 32)),
            made: Made::At(When::Bits(0, 0x2000_0000), 32),
        },
        // DRM_IOCTL_MSM_VM_BIND: fence_fd, in with MSM_VM_BIND_FENCE_FD_IN, out with _OUT.
        Fenced {
            driver: "msm",
            command: drm(true, 0x0d, 88),
            here: false,
            taken: Some((When::Bits(0, 1), 8)),
            made: Made::At(When::Bits(0, 2), 8),
        },
        // DRM_IOCTL_ETNAVIV_GEM_SUBMIT: fence_fd, with ETNA_SUBMIT_FENCE_FD_IN and _OUT.
        Fenced {
            driver: "etnaviv",
            command: drm(true, 0x06, 72),
            here: false,
            taken: Some((When::Bits(48, 2), 52)),
            made: Made::At(When::Bits(48, 4), 52),
        },
        // DRM_IOCTL_VIRTGPU_EXECBUFFER: fence_fd, with VIRTGPU_EXECBUF_FENCE_FD_IN and _OUT.
        Fenced {
            driver: "virtio_gpu",
            command: drm(true, 0x02, 64),
            here: false,
            taken: Some((When::Bits(0, 1), 28)),
            made: Made::At(When::Bits(0, 2), 28),
        },
        // DRM_IOCTL_VMW_EXECBUF, version 2: imported_fence_fd with
        // DRM_VMW_EXECBUF_FLAG_IMPORT_FENCE_FD; with _EXPORT_FENCE_FD the fence's descriptor
        // goes to the fd of the struct drm_vmw_fence_rep that fence_rep points at.
        Fenced {
            driver: "vmwgfx",
            command: drm(false, 0x0c, 40),
            here: false,
            taken: Some((When::Bits(28, 1), 36)),
            made: Made::Through(When::Bits(28, 2), 16, 16),
        },
        // DRM_IOCTL_AMDGPU_FENCE_TO_HANDLE: with AMDGPU_FENCE_TO_HANDLE_GET_SYNCOBJ_FD or
        // _GET_SYNC_FILE_FD, the handle it answers is a descriptor. Its argument holds no
        // pointer.
        Fenced {
            driver: "amdgpu",
            command: drm(true, 0x14, 32),
            here: true,
            taken: None,
            made: Made::At(When::Is(24, &[1, 2]), 0),
        },
    ];

    /// The driver named `name` (as DRM_IOCTL_VERSION says it) when its requests carry fences'
    /// descriptors.
    pub fn driver(name: &str) -> Option<&'static str> {
        TABLE
            .iter()
            .find(|fenced| fenced.driver == name)
            .map(|fenced| fenced.driver)
    }

    /// The requests of `driver` that may carry them.
    pub fn fenced(driver: &str) -> Vec<u32> {
        TABLE
            .iter()
            .filter(|fenced| fenced.driver == driver)
            .map(|fenced| fenced.command)
            .collect()
    }

    /// Where the request `command` of `driver`, with `argument`, holds them. A request of the
    /// table is never passed as it stands, so it is `Some` whatever its flags say.
    pub fn fences(driver: &str, command: u32, argument: &[u8]) -> Option<Fences> {
        let fenced = TABLE
            .iter()
            .find(|fenced| fenced.driver == driver && fenced.command == command)?;
        let mut fences = Fences {
            here: fenced.here,
            ..Fences::default()
        };
        if let Some((when, at)) = fenced.taken {
            fences.taken = when.holds(argument).then_some(at);
        }
        match fenced.made {
            Made::None => {}
            Made::At(when, at) => fences.made = when.holds(argument).then_some(at),
            Made::Through(when, pointer, field) => {
                fences.made_through = when.holds(argument).then_some((pointer, field));
            }
        }
        Some(fences)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr49_a_submission_names_its_fences_by_its_drivers_flags() {
        // DRM_IOCTL_MSM_GEM_SUBMIT and DRM_IOCTL_ETNAVIV_GEM_SUBMIT have the same number: the
        // driver tells them apart.
        assert_eq!(fences::drm(true, 0x06, 72), 0xc048_6446);
        let mut submit = [0u8; 72];
        submit[0..4].copy_from_slice(&0x6000_0000u32.to_ne_bytes());
        let msm = fences::fences("msm", 0xc048_6446, &submit).unwrap();
        assert_eq!((msm.taken, msm.made, msm.here), (Some(32), Some(32), false));
        let etnaviv = fences::fences("etnaviv", 0xc048_6446, &submit).unwrap();
        assert_eq!((etnaviv.taken, etnaviv.made), (None, None));
        assert!(fences::fences("panfrost", 0xc048_6446, &submit).is_none());
        // i915's out-fence comes only from the request that writes its argument back.
        let mut execbuffer = [0u8; 64];
        execbuffer[40..44].copy_from_slice(&(1u32 << 17 | 1 << 16).to_ne_bytes());
        let written = fences::fences("i915", fences::drm(true, 0x29, 64), &execbuffer).unwrap();
        assert_eq!((written.taken, written.made), (Some(56), Some(60)));
        let read = fences::fences("i915", fences::drm(false, 0x29, 64), &execbuffer).unwrap();
        assert_eq!((read.taken, read.made), (Some(56), None));
        // vmwgfx writes its out-fence through fence_rep.
        let mut execbuf = [0u8; 40];
        execbuf[28..32].copy_from_slice(&2u32.to_ne_bytes());
        let vmw = fences::fences("vmwgfx", fences::drm(false, 0x0c, 40), &execbuf).unwrap();
        assert_eq!(vmw.made_through, Some((16, 16)));
    }

    #[test]
    fn fr49_amdgpus_fence_descriptor_is_made_by_the_kernels_process() {
        let command = fences::drm(true, 0x14, 32);
        let mut argument = [0u8; 32];
        let handle = fences::fences("amdgpu", command, &argument).unwrap();
        assert_eq!((handle.here, handle.made), (true, None));
        argument[24..28].copy_from_slice(&2u32.to_ne_bytes());
        let file = fences::fences("amdgpu", command, &argument).unwrap();
        assert_eq!((file.here, file.made), (true, Some(0)));
        assert_eq!(fences::fenced("amdgpu"), vec![command]);
        assert!(fences::driver("xe").is_none());
    }

    #[test]
    fn fr49_an_object_unknown_to_the_host_is_a_bad_descriptor() {
        let gpu = Gpu::new(|| {});
        let mut argument = [0u8; 12];
        let error = gpu.command(7, 0, &mut argument, None, None).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(9));
        assert_eq!(gpu.ready(7, READABLE, true), 0);
        gpu.close(7);
    }

    #[test]
    fn fr49_a_node_the_host_does_not_have_is_not_opened() {
        let gpu = Gpu::new(|| {});
        assert!(gpu.open(u32::MAX).is_err());
    }

    #[test]
    fn fr49_each_ready_object_is_told_once() {
        let gpu = Gpu::new(|| {});
        gpu.news.lock().unwrap().extend([5, 6]);
        let mut into = [0; 4];
        assert_eq!(gpu.news(&mut into), 2);
        assert_eq!(&into[..2], &[5, 6]);
        assert_eq!(gpu.news(&mut into), 0);
    }
}
