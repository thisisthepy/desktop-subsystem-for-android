//! The graphics memory of a guest whose kernel is a program of this host: the renderer serves
//! the kernel's `graphics-memory` link (`dsa_host_core::graphics_link`) and takes the memory the
//! kernel lends on it into its reservations of the grants table, the release slots and the window
//! (`RendererGraphicsMemory::lent`), where it hands it to gfxstream.
//!
//! The kernel connects the first time a guest process opens its graphics memory device, and
//! lends the table's first unit on that connection; the renderer writes the table's header there,
//! hands the reservations to gfxstream, and says the table is ready. Each piece and each unit the
//! allocator grows comes on a connection of its own, as the kernel's pages: the guest maps those
//! same pages, so host-visible memory and gralloc buffers are there once and nothing copies them.
//! A piece the allocator drops is unmapped here and dropped there, so its memory goes back to the
//! host at once.

use std::ffi::{c_int, c_void};
use std::sync::{Arc, Mutex};

use dsa_host_core::graphics_link::{self, Backs, GraphicsLink, Unbacked};
use dsa_host_core::graphics_memory::{data_window, table_units_max};
use dsa_host_core::vsock_ports::device;
use dsa_transport::accept_wait::accept_until_stopped;
use dsa_transport::stream::StreamSocket;
use dsa_transport::{Stop, TransportError};
use dsx_gfx_sys::EntryPoints;
use dsx_kernel::links::lent::Pieces;
use dsx_kernel::links::SHARED_PIECE;
use dsx_memory::gather::CommittedOnTouch;
use dsx_memory::host_facts::{host::ComputerFacts, HostFacts};

use super::adapter::{GROW_COMMIT_REFUSED, GROW_DONE, GROW_FAILED};
use super::lent_graphics::RendererGraphicsMemory;
use super::log::renderer_log;
use crate::guest_address::{listening_again, pass_on};
use crate::guid::Guid;
use crate::pipe::PipeStream;

/// What the renderer holds of a guest kernel's graphics memory.
pub(super) struct KernelGraphics {
    entry: &'static EntryPoints,
    link: Arc<GraphicsLink<Pieces>>,
    /// The cap the user's settings put on what the window holds, in bytes (0 for none).
    cap: u64,
    /// Each table the kernel lent, kept: gfxstream may still hold memory it imported from one
    /// whose kernel connection ended, until the guest process that made it is cleaned up.
    tables: Mutex<Vec<Arc<Lent>>>,
}

/// What the renderer's callbacks get as their context: the reservations of one table the kernel
/// lent, and the link its pieces come on.
struct Lent {
    views: RendererGraphicsMemory,
    link: Arc<GraphicsLink<Pieces>>,
    /// The table's and the slots' reservations, where the kernel's pieces are committed as the
    /// renderer first touches them: an entry's page when it writes the entry.
    _touched: [CommittedOnTouch; 2],
}

impl KernelGraphics {
    /// Serves the `graphics-memory` link of the kernel process `kernel`, in the host's session
    /// `session`, for gfxstream behind `entry`; `cap` is the cap the user's settings put on what
    /// the window holds (0 for none). Its connections are taken on a thread of their own, each
    /// served on another, for as long as the renderer runs.
    pub(super) fn serve(
        entry: &'static EntryPoints,
        kernel: Guid,
        session: u32,
        cap: u64,
    ) -> Result<Arc<KernelGraphics>, String> {
        let graphics = Arc::new(KernelGraphics {
            entry,
            link: GraphicsLink::new(),
            cap,
            tables: Mutex::new(Vec::new()),
        });
        let serving = Arc::clone(&graphics);
        let mut listener = pass_on(kernel, session, device::GRAPHICS_MEMORY, move |handle| {
            let graphics = Arc::clone(&serving);
            let started = std::thread::Builder::new()
                .name("dsa-gfx-memory-link".into())
                .spawn(move || {
                    if let Err(why) = PipeStream::new(handle)
                        .map_err(|e| format!("the connection could not be read: {e}"))
                        .and_then(|pipe| graphics.connection(pipe))
                    {
                        renderer_log(
                            b'W',
                            &format!(
                                "graphics memory: the guest kernel's memory was not taken: {why}"
                            ),
                        );
                    }
                });
            if let Err(why) = started {
                renderer_log(
                    b'W',
                    &format!(
                        "graphics memory: a connection of the guest kernel's has no thread: {why}"
                    ),
                );
            }
        })
        .map_err(|e| format!("the guest kernel's graphics memory cannot be listened for: {e}"))?;
        std::thread::Builder::new()
            .name("dsa-gfx-memory-links".into())
            .spawn(move || {
                let failed = |error: &TransportError| {
                    renderer_log(
                        b'W',
                        &format!(
                            "graphics memory: the guest kernel's connections cannot be taken: \
                             {error}"
                        ),
                    )
                };
                // Nothing stops it before the process ends.
                let _ = accept_until_stopped(&mut *listener, &Stop::new(), failed, |_, _| {});
            })
            .map_err(|e| format!("the guest kernel's graphics memory has no thread: {e}"))?;
        // A renderer before this one went: the kernel hears that the link is there again, so the
        // next guest process that opens the device connects.
        if let Err(why) = listening_again(kernel, session, device::GRAPHICS_MEMORY) {
            renderer_log(
                b'W',
                &format!(
                    "graphics memory: the guest kernel is not told that its graphics memory is \
                     served: {why}"
                ),
            );
        }
        Ok(graphics)
    }

    /// Serves one of the kernel's connections: the first, which lends the table and carries
    /// the requests, until it ends; or one that lends a piece or a unit, which is handed to the
    /// request that waits for it.
    fn connection(&self, mut pipe: PipeStream) -> Result<(), String> {
        let (pieces, backs) =
            graphics_link::take(&mut pipe).map_err(|e| format!("its memory: {e}"))?;
        if backs != Backs::Table {
            self.link.came(backs, pieces);
            return Ok(());
        }
        let host_bytes = ComputerFacts
            .physical_memory_kb()
            .map_or(0, |kb| kb.saturating_mul(1024));
        let window = data_window(None, host_bytes)
            .ok_or_else(|| "the host's memory leaves no window for graphics memory".to_string())?;
        let views = RendererGraphicsMemory::lent(&window, pieces.into_placed(), SHARED_PIECE)
            .map_err(|e| format!("the grants table could not be mapped: {e}"))?;
        let (table, table_len) = views.table();
        let (slots, slots_len) = views.slots();
        let watch = |base: *mut u8, len: u64| {
            // SAFETY: the reservation holds the kernel's lent pieces where units are mapped and
            // placeholders elsewhere, and stays as long as `Lent`, which holds this.
            unsafe { CommittedOnTouch::new(base, len as usize, true) }
                .map_err(|e| format!("the grants table cannot be committed as it is used: {e}"))
        };
        let lent = Arc::new(Lent {
            _touched: [watch(table, table_len)?, watch(slots, slots_len)?],
            views,
            link: Arc::clone(&self.link),
        });
        let (start, window_len) = lent.views.window();
        // SAFETY: the views stay while `tables` holds them (never dropped while the renderer
        // runs), and the callbacks take them as their context.
        let code = unsafe {
            (self.entry.set_shared_graphics_memory)(
                table,
                table_len,
                slots,
                slots_len,
                1,
                start,
                window_len,
                self.cap,
                std::ptr::null(),
                std::ptr::null(),
                0,
                Some(grow_piece),
                Some(shrink_piece),
                Some(grow_table),
                Some(shrink_table),
                Arc::as_ptr(&lent) as *mut c_void,
            )
        };
        self.tables
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::clone(&lent));
        if code != 0 {
            // Not said ready: the kernel refuses the device, and the guest copies through the
            // stream.
            return Err(format!("gfxstream refused the grants table ({code})"));
        }
        let requests = pipe
            .try_clone()
            .map_err(|e| format!("the connection has no second handle: {e}"))?;
        let generation = self
            .link
            .open(Box::new(requests), window_len, table_units_max(&window))
            .map_err(|e| format!("the kernel was not told the table is ready: {e}"))?;
        renderer_log(
            b'W',
            &format!(
                "graphics memory: a window of {} MiB shared with the guest kernel, which lends \
                 each piece as apps allocate; host-visible memory goes there where the driver \
                 takes it, and is copied through the stream elsewhere",
                window_len >> 20
            ),
        );
        self.link.follow(&mut pipe, generation);
        renderer_log(
            b'W',
            "graphics memory: the guest kernel ended its graphics memory; what gfxstream holds of \
             it goes as the guest lets go",
        );
        Ok(())
    }
}

/// Asks the kernel to back the piece at `offset` and maps what it lends into the window. Called
/// by gfxstream's allocator on the thread of the allocation that needs it, with no lock of the
/// allocator held; it waits for the kernel's answer.
///
/// # Safety
/// `context` is the `Lent` handed over with this function.
unsafe extern "C" fn grow_piece(context: *mut c_void, offset: u64, length: u64) -> c_int {
    // SAFETY: as the caller promises; the views outlive every call.
    let lent = unsafe { &*(context as *const Lent) };
    match lent.link.grow_piece(offset, length) {
        Ok(parts) => {
            let parts = (parts.into_iter())
                .map(|(at, _, pieces)| (at, pieces.into_placed()))
                .collect();
            match lent
                .views
                .map_lent_piece(offset, length, parts, SHARED_PIECE)
            {
                Ok(()) => GROW_DONE,
                Err(why) => {
                    lent.link.drop_piece(offset);
                    renderer_log(
                        b'W',
                        &format!(
                            "graphics memory: a piece the guest kernel lent could not be mapped \
                             ({why}); it is copied through the stream"
                        ),
                    );
                    GROW_FAILED
                }
            }
        }
        // The kernel could not make the memory: the host would not give it.
        Err(Unbacked::Refused) => GROW_COMMIT_REFUSED,
        Err(Unbacked::Gone) => GROW_FAILED,
    }
}

/// Unmaps the piece at `offset`, and with `tell` has the kernel drop it, so its memory goes back
/// to the host.
///
/// # Safety
/// `context` is the `Lent` handed over with this function.
unsafe extern "C" fn shrink_piece(context: *mut c_void, offset: u64, tell: c_int) {
    // SAFETY: as the caller promises.
    let lent = unsafe { &*(context as *const Lent) };
    lent.views.unmap_piece(offset);
    if tell != 0 {
        lent.link.drop_piece(offset);
    }
}

/// Asks the kernel to back the table's unit `unit` and maps what it lends into the table's and
/// the slots' reservations.
///
/// # Safety
/// `context` is the `Lent` handed over with this function.
unsafe extern "C" fn grow_table(context: *mut c_void, unit: u64) -> c_int {
    // SAFETY: as the caller promises; the views outlive every call.
    let lent = unsafe { &*(context as *const Lent) };
    match lent.link.grow_unit(unit) {
        Ok(pieces) => match lent
            .views
            .map_lent_unit(unit, pieces.into_placed(), SHARED_PIECE)
        {
            Ok(()) => GROW_DONE,
            Err(why) => {
                lent.link.drop_unit(unit);
                renderer_log(
                    b'W',
                    &format!(
                        "graphics memory: a unit of the grants table the guest kernel lent could \
                         not be mapped: {why}"
                    ),
                );
                GROW_FAILED
            }
        },
        Err(Unbacked::Refused) => GROW_COMMIT_REFUSED,
        Err(Unbacked::Gone) => GROW_FAILED,
    }
}

/// Unmaps the table's unit `unit`, and with `tell` has the kernel drop it.
///
/// # Safety
/// `context` is the `Lent` handed over with this function.
unsafe extern "C" fn shrink_table(context: *mut c_void, unit: u64, tell: c_int) {
    // SAFETY: as the caller promises.
    let lent = unsafe { &*(context as *const Lent) };
    lent.views.unmap_table_unit(unit);
    if tell != 0 {
        lent.link.drop_unit(unit);
    }
}
