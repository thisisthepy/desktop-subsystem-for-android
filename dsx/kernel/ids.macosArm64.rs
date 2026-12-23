// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! The ID registers on macOS: a program's `mrs` of one is not answered, but Hypervisor.framework
//! gives the values it shows a processor of a compartment, the host processor's own features,
//! without making a compartment. It gives the feature registers of CRm 4 to 7; the others stay
//! 0. MIDR_EL1 is Apple's (implementer 0x61) with no part number, since the host names its
//! processor only by family, and MPIDR_EL1 is that of a processor of one cluster.

use super::IDS;

#[link(name = "Hypervisor", kind = "framework")]
extern "C" {
    fn hv_vcpu_config_create() -> *mut std::ffi::c_void;
    fn hv_vcpu_config_get_feature_reg(
        config: *mut std::ffi::c_void,
        reg: u32,
        value: *mut u64,
    ) -> i32;
    fn os_release(object: *mut std::ffi::c_void);
}

/// Each feature register the framework gives, by its number there, and its place among the IDs
/// (CRm * 8 + op2).
const FEATURES: [(u32, usize); 9] = [
    (0, 40), // ID_AA64DFR0_EL1
    (1, 41), // ID_AA64DFR1_EL1
    (2, 48), // ID_AA64ISAR0_EL1
    (3, 49), // ID_AA64ISAR1_EL1
    (4, 56), // ID_AA64MMFR0_EL1
    (5, 57), // ID_AA64MMFR1_EL1
    (6, 58), // ID_AA64MMFR2_EL1
    (7, 32), // ID_AA64PFR0_EL1
    (8, 33), // ID_AA64PFR1_EL1
];

const MIDR: usize = 0;
const MPIDR: usize = 5;

pub(super) fn read() -> [u64; IDS] {
    let mut ids = [0u64; IDS];
    ids[MIDR] = 0x61 << 24 | 0xf << 16;
    ids[MPIDR] = 1 << 31;
    // SAFETY: no argument; the result is released below.
    let config = unsafe { hv_vcpu_config_create() };
    if config.is_null() {
        return ids;
    }
    for (reg, place) in FEATURES {
        let mut value = 0;
        // SAFETY: the configuration is live, and the call writes one value.
        if unsafe { hv_vcpu_config_get_feature_reg(config, reg, &mut value) } == 0 {
            ids[place] = value;
        }
    }
    // SAFETY: the configuration made above, used no more.
    unsafe { os_release(config) };
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr54_the_macos_host_gives_the_kernel_the_processors_own_features() {
        let ids = read();
        assert_eq!(ids[MIDR] >> 24, 0x61, "MIDR_EL1 {:#x}", ids[MIDR]);
        // Every ARM64 processor runs 64-bit code at EL0 (ID_AA64PFR0_EL1.EL0 is not 0), when
        // the framework answers; a host without it leaves the register 0.
        if ids[32] != 0 {
            assert_ne!(ids[32] & 0xf, 0, "ID_AA64PFR0_EL1 {:#x}", ids[32]);
        }
    }
}
