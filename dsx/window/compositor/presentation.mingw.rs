//! Showing a task's frame texture in its window as it is, through the Composition Swapchain
//! API, with no copy into a swapchain of the window's own.
//!
//! The window manager makes a DirectComposition surface handle for the window's frame, which
//! the window host shows in its visual tree as it shows a swapchain's. A presentation manager
//! on the window manager's device presents to that surface: each of the task's frame textures
//! is added once as a presentation buffer (`AddBufferFromResource`), and a frame is shown by
//! setting its texture as the surface's buffer, cut to the frame's region, and presenting. The
//! host's compositor then reads the texture itself. It holds a texture until a later present
//! replaces it on the screen; the buffer's available event says when it lets go, and the
//! renderer writes only textures it has let go of ([`super::gpu::SharedTexture::is_free`]).
//!
//! The device must support it (`IsPresentationSupported`, Windows 10 1903 and later on
//! drivers that offer it). Where it does not, or a texture cannot be added, the window manager
//! copies the frame into a swapchain as before.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT};
use windows::Win32::Graphics::CompositionSwapchain::{
    CreatePresentationFactory, ICompositionFramePresentStatistics, IPresentationBuffer,
    IPresentationFactory, IPresentationManager, IPresentationSurface,
    PresentStatisticsKind_CompositionFrame,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateSurfaceHandle, DCompositionGetStatistics, COMPOSITIONOBJECT_READ,
    COMPOSITIONOBJECT_WRITE, COMPOSITION_FRAME_STATS,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE;

use super::gpu::{Devices, SharedTexture};

fn failed(what: &str, error: windows::core::Error) -> String {
    format!("{what}: {error}")
}

/// When the host's compositor showed one of the surface's presents: the present's ID and the
/// performance counter at the vertical blank its composition frame was made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShownAt {
    pub present_id: u64,
    pub target_qpc: i64,
}

/// A task window's frame surface and the presentation manager that presents the task's
/// textures to it.
pub struct FrameSurface {
    manager: IPresentationManager,
    surface: IPresentationSurface,
    /// The surface handle, closed after the surface is let go of.
    handle: HANDLE,
    /// Each texture added as a buffer, by its address, with the texture it was added for. A
    /// texture that is gone has its buffer let go of at the next present.
    buffers: HashMap<usize, (Weak<SharedTexture>, IPresentationBuffer)>,
    /// The region and alpha mode last set on the surface.
    region: Option<(u32, u32)>,
    alpha: Option<DXGI_ALPHA_MODE>,
    /// The texture now on the surface.
    current: Option<Weak<SharedTexture>>,
}

// SAFETY: the presentation objects are used only by the thread that holds the window's entry
// in its link's map, under that map's lock.
unsafe impl Send for FrameSurface {}

impl Drop for FrameSurface {
    fn drop(&mut self) {
        for (texture, _) in self.buffers.values() {
            if let Some(texture) = texture.upgrade() {
                texture.set_shown_buffer(None);
            }
        }
        self.buffers.clear();
        // SAFETY: a handle this surface created, closed once, after its objects.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

impl FrameSurface {
    /// A presentation manager on `devices` and a surface for a new surface handle, or why
    /// there is none (the device does not support the API).
    ///
    /// # Safety
    ///
    /// Plain COM calls on `devices`, which the caller keeps alive.
    pub unsafe fn new(devices: &Devices) -> Result<FrameSurface, String> {
        let factory: IPresentationFactory = CreatePresentationFactory(&devices.device)
            .map_err(|e| failed("reaching the Composition Swapchain API", e))?;
        if factory.IsPresentationSupported() == 0 {
            return Err("the GPU's driver does not support the Composition Swapchain API".into());
        }
        let manager = factory
            .CreatePresentationManager()
            .map_err(|e| failed("creating a presentation manager", e))?;
        let handle = DCompositionCreateSurfaceHandle(
            (COMPOSITIONOBJECT_READ | COMPOSITIONOBJECT_WRITE) as u32,
            None,
        )
        .map_err(|e| failed("creating a task window's surface handle", e))?;
        let surface = match manager.CreatePresentationSurface(handle) {
            Ok(surface) => surface,
            Err(error) => {
                let _ = CloseHandle(handle);
                return Err(failed("creating a presentation surface", error));
            }
        };
        // Which composition frame showed each present, read with the frame's answer
        // ([`FrameSurface::shown`]). Without it the window has no frame statistics, as a
        // swapchain that gives none.
        let _ = manager.EnablePresentStatisticsKind(PresentStatisticsKind_CompositionFrame, 1);
        Ok(FrameSurface {
            manager,
            surface,
            handle,
            buffers: HashMap::new(),
            region: None,
            alpha: None,
            current: None,
        })
    }

    /// The surface handle the window host shows.
    pub fn handle(&self) -> HANDLE {
        self.handle
    }

    /// The buffer of `texture`, added now if it was not.
    unsafe fn buffer(
        &mut self,
        texture: &Arc<SharedTexture>,
    ) -> Result<IPresentationBuffer, String> {
        let key = Arc::as_ptr(texture) as usize;
        if let Some((weak, buffer)) = self.buffers.get(&key) {
            if weak
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, texture))
            {
                return Ok(buffer.clone());
            }
        }
        let buffer = self
            .manager
            .AddBufferFromResource(texture.texture())
            .map_err(|e| failed("adding a task's texture as a presentation buffer", e))?;
        self.buffers
            .insert(key, (Arc::downgrade(texture), buffer.clone()));
        Ok(buffer)
    }

    /// Shows the frame in the top-left `region` pixels of `texture`. `alpha` is how the
    /// texture's alpha is read. Returns the present's ID.
    ///
    /// # Safety
    ///
    /// `texture` was made on the devices this surface's manager was made on.
    pub unsafe fn present(
        &mut self,
        texture: &Arc<SharedTexture>,
        region: (u32, u32),
        alpha: DXGI_ALPHA_MODE,
    ) -> Result<u64, String> {
        // Buffers of textures that are gone (a new size, a closed window) go now, so their
        // memory is not kept.
        self.buffers.retain(|_, (weak, _)| weak.strong_count() > 0);
        let buffer = self.buffer(texture)?;
        self.surface
            .SetBuffer(&buffer)
            .map_err(|e| failed("setting a task window's frame", e))?;
        if self.region != Some(region) {
            let rect = RECT {
                left: 0,
                top: 0,
                right: region.0.max(1) as i32,
                bottom: region.1.max(1) as i32,
            };
            self.surface
                .SetSourceRect(&rect)
                .map_err(|e| failed("setting the region a task window shows", e))?;
            self.region = Some(region);
        }
        if self.alpha != Some(alpha) {
            self.surface
                .SetAlphaMode(alpha)
                .map_err(|e| failed("setting how a task window's frame is blended", e))?;
            self.alpha = Some(alpha);
        }
        let id = self.manager.GetNextPresentId();
        self.manager
            .Present()
            .map_err(|e| failed("presenting a task window's frame", e))?;
        // From now on the texture is not written until the compositor lets it go.
        texture.set_shown_buffer(Some(buffer));
        self.current = Some(Arc::downgrade(texture));
        Ok(id)
    }

    /// The newest present the host's compositor has shown, among the statistics that came
    /// since the last call, or `None` when none came. Reads only what the compositor already
    /// queued; it never waits.
    ///
    /// # Safety
    ///
    /// Plain COM calls on this surface's manager.
    pub unsafe fn shown(&mut self) -> Option<ShownAt> {
        let mut newest = None;
        while let Ok(statistics) = self.manager.GetNextPresentStatistics() {
            let Ok(frame) = statistics.cast::<ICompositionFramePresentStatistics>() else {
                continue;
            };
            let mut stats = COMPOSITION_FRAME_STATS::default();
            if DCompositionGetStatistics(frame.GetCompositionFrameId(), &mut stats, 0, None, None)
                .is_err()
            {
                continue;
            }
            newest = Some(ShownAt {
                present_id: frame.GetPresentId(),
                target_qpc: stats.targetTime as i64,
            });
        }
        newest
    }

    /// The texture on the surface now, while it is there.
    pub fn current(&self) -> Option<Arc<SharedTexture>> {
        self.current.as_ref().and_then(Weak::upgrade)
    }

    /// The region last shown.
    pub fn region(&self) -> Option<(u32, u32)> {
        self.region
    }
}
