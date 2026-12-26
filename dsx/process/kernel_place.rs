//! Where the memory of the guest's kernel is, for the processes whose compartments run its code too:
//! the kernel says it as it starts, and each process is told as it starts.
//!
//! The kernel starts also on a computer that can make no compartment: its own work needs none. What
//! cannot start there is a program, so it is a program's start that fails, and says why.

use crate::hypervisor;
use crate::start::KERNEL;
use dsx_kernel::spaces::{KernelMaps, KernelPlace};
use dsx_syscall::inside::{Kernel, Maps};
use dsx_syscall::{Compartment, Error};
use std::sync::OnceLock;

/// Where the kernel's memory is, as far as the kernel said it.
#[derive(Default)]
pub(crate) struct Place {
    memory: OnceLock<KernelPlace>,
    maps: OnceLock<KernelMaps>,
    /// Why this computer makes no compartments, found as the kernel asked where its memory begins in them.
    no_compartments: OnceLock<String>,
}

impl Place {
    /// As [`dsx_kernel::spaces::Spaces::kernel_inside`].
    pub fn memory(&self, place: &KernelPlace) -> bool {
        self.memory.set(place.clone()).is_ok()
    }

    /// Whether the kernel's code is to run in the processes too.
    pub fn is_inside(&self) -> bool {
        self.memory.get().is_some()
    }

    /// Whether a process can be told everything there is to tell, for a host that makes some ahead.
    #[cfg(any(windows, test))]
    pub fn is_whole(&self) -> bool {
        !self.is_inside() || self.maps.get().is_some()
    }

    /// As [`dsx_kernel::spaces::Spaces::kernel_maps`].
    pub fn maps(&self, maps: &KernelMaps) -> Option<u64> {
        self.maps_at(maps, Compartment::place_for)
    }

    fn maps_at(
        &self,
        maps: &KernelMaps,
        place_for: impl FnOnce(Kernel) -> Result<Option<u64>, Error>,
    ) -> Option<u64> {
        let KernelPlace {
            base,
            len,
            code,
            constants,
        } = self.memory.get()?.clone();
        let at = place_for(Kernel {
            base,
            len,
            code,
            constants,
            maps: Some(Maps {
                start: maps.start,
                count: maps.count,
                tables: maps.tables,
            }),
        });
        match at {
            Ok(at) => {
                let at = at?;
                self.maps.set(*maps).is_ok().then_some(at)
            }
            // The kernel's tables name its memory by where it is here. No compartment is made that would
            // read them ([`Place::told`]), also when the host could make one later: it would be elsewhere.
            Err(why) => {
                let why = hypervisor::explain(&why);
                self.no_compartments.set(why).is_ok().then_some(base)
            }
        }
    }

    /// What a process is told as it starts ([`crate::Start::kernel`]). An error where none can start.
    pub fn told(&self) -> std::io::Result<[u64; KERNEL]> {
        if let Some(why) = self.no_compartments.get() {
            return Err(std::io::Error::other(why.as_str()));
        }
        let Some(place) = self.memory.get() else {
            return Ok([0; KERNEL]);
        };
        let (code, constants) = (&place.code, &place.constants);
        let maps = self.maps.get().copied().unwrap_or_default();
        Ok([
            place.base,
            place.len,
            code.start,
            code.end,
            constants.start,
            constants.end,
            maps.start,
            maps.count,
            maps.tables,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1_4000_0000;

    fn said() -> Place {
        let place = Place::default();
        assert!(place.is_whole(), "nothing is to be told");
        assert_eq!(place.told().unwrap(), [0; KERNEL]);
        assert!(place.memory(&KernelPlace {
            base: BASE,
            len: 1 << 30,
            code: 0..0x1000,
            constants: 0x1000..0x3000,
        }));
        assert!(place.is_inside() && !place.is_whole());
        place
    }

    const MAPS: KernelMaps = KernelMaps {
        start: 1 << 46,
        count: 4,
        tables: 0x8000,
    };

    #[test]
    fn x_fr33_a_process_is_told_where_the_kernel_is_once_it_said_so() {
        let place = said();
        let at = place.maps_at(&MAPS, |kernel| {
            assert_eq!((kernel.base, kernel.len), (BASE, 1 << 30));
            Ok(Some(7 << 30))
        });
        assert_eq!(at, Some(7 << 30));
        assert!(place.is_whole());
        let told = [BASE, 1 << 30, 0, 0x1000, 0x1000, 0x3000, 1 << 46, 4, 0x8000];
        assert_eq!(place.told().unwrap(), told);
    }

    #[test]
    fn x_fr33_a_kernel_starts_without_compartments_and_no_program_does() {
        let place = said();
        let failed = Error {
            call: "WHvCreatePartition",
            code: 0xC035_1000_u32 as i32,
        };
        let words = failed.to_string();
        let at = place.maps_at(&MAPS, |_| Err(failed));
        assert!(at.is_some_and(|at| at != 0), "the kernel goes on: {at:?}");
        assert!(!place.is_whole(), "no process is made ahead");
        let why = place.told().unwrap_err().to_string();
        // What is off where that is why, and what the host answered where it is not.
        assert_eq!(why, hypervisor::explain(&words));
    }

    #[test]
    fn x_fr33_too_few_addresses_are_told_from_no_compartments() {
        assert_eq!(said().maps_at(&MAPS, |_| Ok(None)), None);
    }
}
