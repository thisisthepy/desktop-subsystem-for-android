//! What the Windows Hypervisor Platform's interface has for ARM64 processors alone, as the
//! Windows SDK's `WinHvPlatformDefs.h` (10.0.26100) declares it under `_ARM64_`.
//!
//! The `windows-sys` package describes the platform's types as an x86-64 processor has them:
//! its register names are those of x86-64, and its exit context has the x86-64 layout, which is
//! 48 bytes shorter than the ARM64 one. The calls themselves are the same, so this file holds
//! the names, values and layouts that differ, and the calls take them by pointer.

// The platform's constants keep the names its headers give them.
#![allow(non_upper_case_globals)]

/// `WHV_REGISTER_NAME`: a register, by the platform's number for it.
pub type Name = i32;

/// X0 to X28 follow X0; X29 and X30 are named FP and LR.
pub const WHvArm64RegisterX0: Name = 0x0002_0000;
pub const WHvArm64RegisterFp: Name = 0x0002_001D;
pub const WHvArm64RegisterLr: Name = 0x0002_001E;
pub const WHvArm64RegisterSpEl0: Name = 0x0002_0020;
pub const WHvArm64RegisterSpEl1: Name = 0x0002_0021;
pub const WHvArm64RegisterPc: Name = 0x0002_0022;
pub const WHvArm64RegisterPstate: Name = 0x0002_0023;
/// Q0 to Q31 follow Q0.
pub const WHvArm64RegisterQ0: Name = 0x0003_0000;

pub const WHvArm64RegisterSctlrEl1: Name = 0x0004_0002;
pub const WHvArm64RegisterCpacrEl1: Name = 0x0004_0004;
pub const WHvArm64RegisterTtbr0El1: Name = 0x0004_0005;
pub const WHvArm64RegisterTtbr1El1: Name = 0x0004_0006;
pub const WHvArm64RegisterTcrEl1: Name = 0x0004_0007;
pub const WHvArm64RegisterEsrEl1: Name = 0x0004_0008;
pub const WHvArm64RegisterFarEl1: Name = 0x0004_0009;
pub const WHvArm64RegisterMairEl1: Name = 0x0004_000B;
pub const WHvArm64RegisterVbarEl1: Name = 0x0004_000C;
pub const WHvArm64RegisterTpidrEl1: Name = 0x0004_000E;
pub const WHvArm64RegisterTpidrroEl0: Name = 0x0004_0010;
pub const WHvArm64RegisterTpidrEl0: Name = 0x0004_0011;
pub const WHvArm64RegisterFpcr: Name = 0x0004_0012;
pub const WHvArm64RegisterFpsr: Name = 0x0004_0013;
pub const WHvArm64RegisterSpsrEl1: Name = 0x0004_0014;
pub const WHvArm64RegisterElrEl1: Name = 0x0004_0015;
pub const WHvArm64RegisterApdAKeyHiEl1: Name = 0x0004_0026;
pub const WHvArm64RegisterApdAKeyLoEl1: Name = 0x0004_0027;
pub const WHvArm64RegisterApdBKeyHiEl1: Name = 0x0004_0028;
pub const WHvArm64RegisterApdBKeyLoEl1: Name = 0x0004_0029;
pub const WHvArm64RegisterApgAKeyHiEl1: Name = 0x0004_002A;
pub const WHvArm64RegisterApgAKeyLoEl1: Name = 0x0004_002B;
pub const WHvArm64RegisterApiAKeyHiEl1: Name = 0x0004_002C;
pub const WHvArm64RegisterApiAKeyLoEl1: Name = 0x0004_002D;
pub const WHvArm64RegisterApiBKeyHiEl1: Name = 0x0004_002E;
pub const WHvArm64RegisterApiBKeyLoEl1: Name = 0x0004_002F;
pub const WHvArm64RegisterZcrEl1: Name = 0x0004_0071;

/// The breakpoints' and watchpoints' registers, each by its number after the first.
pub const WHvArm64RegisterDbgbcr0El1: Name = 0x0005_0000;
pub const WHvArm64RegisterDbgwcr0El1: Name = 0x0005_0010;
pub const WHvArm64RegisterDbgbvr0El1: Name = 0x0005_0020;
pub const WHvArm64RegisterDbgwvr0El1: Name = 0x0005_0030;
pub const WHvArm64RegisterMdscrEl1: Name = 0x0005_004D;

pub const WHvArm64RegisterCntkctlEl1: Name = 0x0005_8008;
pub const WHvArm64RegisterCntvctEl0: Name = 0x0005_8011;

/// The ID registers, which the partition has once for all its processors: they are read with
/// [`WHV_ANY_VP`] in place of a processor's index.
pub const WHvArm64RegisterIdMidrEl1: Name = 0x0002_2000;
pub const WHvArm64RegisterIdAa64Pfr0El1: Name = 0x0002_2020;
pub const WHvArm64RegisterIdAa64Pfr1El1: Name = 0x0002_2021;
pub const WHvArm64RegisterIdAa64Dfr0El1: Name = 0x0002_2028;
pub const WHvArm64RegisterIdAa64Dfr1El1: Name = 0x0002_2029;
pub const WHvArm64RegisterIdAa64Isar0El1: Name = 0x0002_2030;
pub const WHvArm64RegisterIdAa64Isar1El1: Name = 0x0002_2031;
pub const WHvArm64RegisterIdAa64Isar2El1: Name = 0x0002_2032;
pub const WHvArm64RegisterIdAa64Mmfr0El1: Name = 0x0002_2038;
pub const WHvArm64RegisterIdAa64Mmfr1El1: Name = 0x0002_2039;
pub const WHvArm64RegisterIdAa64Mmfr2El1: Name = 0x0002_203A;

/// The index that names the partition rather than one of its processors.
pub const WHV_ANY_VP: u32 = 0xFFFF_FFFF;

/// `WHV_REGISTER_VALUE`: 16 bytes, which the platform reads and writes as 16-byte aligned data.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub struct Value(pub [u64; 2]);

/// `WHV_RUN_VP_EXIT_REASON` of an ARM64 processor.
pub const WHvRunVpExitReasonUnmappedGpa: u32 = 0x8000_0000;
pub const WHvRunVpExitReasonGpaIntercept: u32 = 0x8000_0001;
pub const WHvRunVpExitReasonHypercall: u32 = 0x8000_0050;
pub const WHvRunVpExitReasonCanceled: u32 = 0xFFFF_FFFF;

/// `WHV_INTERCEPT_MESSAGE_HEADER` of an ARM64 processor.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InterceptHeader {
    pub vp_index: u32,
    pub instruction_length: u8,
    pub intercept_access_type: u8,
    pub execution_state: u16,
    pub pc: u64,
    pub cpsr: u64,
}

/// `WHV_MEMORY_ACCESS_CONTEXT` of an ARM64 processor.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemoryAccess {
    pub header: InterceptHeader,
    pub reserved0: u32,
    pub instruction_byte_count: u8,
    /// `WHV_MEMORY_ACCESS_INFO`: bit 0 says that `gva` holds the code's address.
    pub access_info: u8,
    pub reserved1: u16,
    pub instruction_bytes: [u8; 4],
    pub reserved2: u32,
    pub gva: u64,
    pub gpa: u64,
    /// The abort's syndrome, as ESR_EL2 holds it.
    pub syndrome: u64,
}

/// `WHV_ARM64_HYPERCALL_CONTEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Hypercall {
    pub header: InterceptHeader,
    /// The immediate of the `hvc` instruction.
    pub immediate: u16,
    pub reserved1: u16,
    pub reserved2: u32,
    pub x: [u64; 18],
}

/// What the union of the exit context holds, by the exit's reason.
#[repr(C)]
#[derive(Clone, Copy)]
pub union Detail {
    pub memory_access: MemoryAccess,
    pub hypercall: Hypercall,
    pub header: InterceptHeader,
    pub words: [u64; 32],
}

/// `WHV_RUN_VP_EXIT_CONTEXT` of an ARM64 processor: what `WHvRunVirtualProcessor` writes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExitContext {
    pub exit_reason: u32,
    pub reserved: u32,
    pub reserved1: u64,
    pub detail: Detail,
}

impl Default for ExitContext {
    fn default() -> Self {
        ExitContext {
            exit_reason: 0,
            reserved: 0,
            reserved1: 0,
            detail: Detail { words: [0; 32] },
        }
    }
}

const _: () = assert!(size_of::<InterceptHeader>() == 24);
const _: () = assert!(size_of::<MemoryAccess>() == 64);
const _: () = assert!(size_of::<Hypercall>() == 176);
const _: () = assert!(size_of::<ExitContext>() == 272);

/// `WHV_CAPABILITY_CODE` values.
pub const WHvCapabilityCodeHypervisorPresent: i32 = 0x0000_0000;
pub const WHvCapabilityCodeExtendedVmExits: i32 = 0x0000_0002;
pub const WHvCapabilityCodePhysicalAddressWidth: i32 = 0x0000_100A;

/// `WHV_PARTITION_PROPERTY_CODE` values.
pub const WHvPartitionPropertyCodeExtendedVmExits: i32 = 0x0000_0001;
pub const WHvPartitionPropertyCodeProcessorCount: i32 = 0x0000_1FFF;

/// `WHV_EXTENDED_VM_EXITS`: an `hvc` of the code leaves the partition for its host
/// (`WHvRunVpExitReasonHypercall`).
pub const HYPERCALL_EXIT: u64 = 1 << 5;

/// `WHV_VIRTUAL_PROCESSOR_STATE_TYPE` of a processor's SVE registers.
pub const WHvVirtualProcessorStateTypeSveState: i32 = 0x8000_0007_u32 as i32;

/// `WHV_ARM64_VP_STATE_SVE`: the head of a processor's SVE state. Z0 to Z31, P0 to P15 and FFR
/// follow at `register_data_offset`, as a signal's frame holds them.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SveHead {
    pub version: u16,
    pub register_data_offset: u16,
    pub vector_length: u32,
    pub reserved0: u64,
}

const _: () = assert!(size_of::<SveHead>() == 16);
