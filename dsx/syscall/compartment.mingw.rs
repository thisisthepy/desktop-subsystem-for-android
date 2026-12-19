//! A compartment on Windows: a partition of the Windows Hypervisor Platform. What a partition
//! and its processors are for, and when they come and go, is the same on every host
//! ([`crate::partition`]); this file holds the platform's calls.

// The platform's constants keep the names its headers give them.
#![allow(non_upper_case_globals)]

use crate::partition::{self, Left, Ran};
use crate::x86_64::{Reg, Value};
use crate::{Error, SyscallTrap};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::System::Hypervisor::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

fn check(call: &'static str, code: i32) -> Result<(), Error> {
    if code < 0 {
        Err(Error { call, code })
    } else {
        Ok(())
    }
}

/// The most virtual processors Windows gives a partition. A partition's processor count is
/// fixed before it is set up, and the 241st processor is refused with 0xC035000E whatever the
/// count says (measured on Windows 11 build 26300).
const MOST: u32 = 240;

const INVALID_OPCODE: u64 = 6;
/// The processor's exceptions, vectors 0 to 31, without the non-maskable interrupt (2).
const EXCEPTIONS: u64 = 0xFFFF_FFFB;
const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;

/// A partition of the Windows Hypervisor Platform.
pub struct Partition {
    handle: WHV_PARTITION_HANDLE,
}

// SAFETY: the handle is the platform's, which any thread may use.
unsafe impl Send for Partition {}
// SAFETY: as above; the platform orders the calls on one handle itself.
unsafe impl Sync for Partition {}

impl Partition {
    unsafe fn property<T>(
        &self,
        code: WHV_PARTITION_PROPERTY_CODE,
        value: &T,
    ) -> Result<(), Error> {
        check(
            "WHvSetPartitionProperty",
            WHvSetPartitionProperty(
                self.handle,
                code,
                (value as *const T).cast(),
                size_of::<T>() as u32,
            ),
        )
    }

    /// Answers the code's `cpuid` with what this host processor tells a host program, and
    /// moves the code past the instruction. The thread that runs the code is the one asking,
    /// so the values that differ from processor to processor are those of the processor the
    /// code runs on.
    fn answer_cpuid(
        &self,
        index: u32,
        leaf: u32,
        subleaf: u32,
        at: &WHV_VP_EXIT_CONTEXT,
    ) -> Result<(), Error> {
        let [eax, ebx, ecx, edx] = crate::compartment::host_cpuid(leaf, subleaf);
        // The low four bits are the length of the instruction that left.
        let length = u64::from(at._bitfield & 0xF);
        partition::Hypervisor::set(
            self,
            index,
            &[
                (Reg::Rax, Value::Word(eax.into())),
                (Reg::Rbx, Value::Word(ebx.into())),
                (Reg::Rcx, Value::Word(ecx.into())),
                (Reg::Rdx, Value::Word(edx.into())),
                (Reg::Rip, Value::Word(at.Rip + length)),
            ],
        )
    }

    /// Has the time stamp count from the host's, and not from zero. Otherwise a process whose
    /// partition was made again would see it go back.
    ///
    /// It is set on the first processor, and the partition's time starts before there is a
    /// second: the hypervisor has each one that is made from then on count with the first. Set
    /// on each of them, they would differ by what the calls take.
    fn set_time_stamp(&self) -> Result<(), Error> {
        // SAFETY: the instruction reads a counter and nothing else.
        let now = unsafe { core::arch::x86_64::_rdtsc() };
        let value = Aligned(WHV_REGISTER_VALUE { Reg64: now });
        // SAFETY: one name and one value, as the call is told.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(self.handle, 0, &WHvX64RegisterTsc, 1, &value.0)
        })?;
        // SAFETY: the call takes the partition's handle.
        check("WHvResumePartitionTime", unsafe {
            WHvResumePartitionTime(self.handle)
        })
    }
}

impl Drop for Partition {
    fn drop(&mut self) {
        // SAFETY: the handle is this partition's own and is not used again.
        unsafe {
            WHvDeletePartition(self.handle);
        }
    }
}

/// The registers that make up a thread, and those that a new processor needs to run one. The
/// debug registers go with the thread too: a debugger's breakpoints are the thread's own.
const REGISTERS: [WHV_REGISTER_NAME; 35] = [
    WHvX64RegisterCr0,
    WHvX64RegisterCr3,
    WHvX64RegisterCr4,
    WHvX64RegisterEfer,
    WHvX64RegisterXCr0,
    WHvX64RegisterStar,
    WHvX64RegisterLstar,
    WHvX64RegisterSfmask,
    WHvX64RegisterCs,
    WHvX64RegisterSs,
    WHvX64RegisterFs,
    WHvX64RegisterGs,
    WHvX64RegisterRax,
    WHvX64RegisterRcx,
    WHvX64RegisterRdx,
    WHvX64RegisterRbx,
    WHvX64RegisterRsp,
    WHvX64RegisterRbp,
    WHvX64RegisterRsi,
    WHvX64RegisterRdi,
    WHvX64RegisterR8,
    WHvX64RegisterR9,
    WHvX64RegisterR10,
    WHvX64RegisterR11,
    WHvX64RegisterR12,
    WHvX64RegisterR13,
    WHvX64RegisterR14,
    WHvX64RegisterR15,
    WHvX64RegisterRip,
    WHvX64RegisterRflags,
    WHvX64RegisterDr0,
    WHvX64RegisterDr1,
    WHvX64RegisterDr2,
    WHvX64RegisterDr3,
    WHvX64RegisterDr7,
];

/// The hypervisor's library reads and writes them as 16-byte aligned data, which the type's own
/// alignment (8) does not promise.
#[repr(C, align(16))]
struct Saved([WHV_REGISTER_VALUE; REGISTERS.len()]);

/// One value, aligned as [`Saved`].
#[repr(C, align(16))]
struct Aligned(WHV_REGISTER_VALUE);

/// A thread's registers, as the hypervisor gives them.
pub struct Registers {
    values: Saved,
    area: Vec<u8>,
}

// SAFETY: plain values, which any thread may read and write.
unsafe impl Send for Registers {}

// SAFETY: the partition runs code only in the memory it is given.
unsafe impl partition::Hypervisor for Partition {
    type Saved = Registers;

    fn available() -> bool {
        let mut present = 0i32;
        let mut written = 0u32;
        // SAFETY: the buffer is the four bytes the capability takes.
        let code = unsafe {
            WHvGetCapability(
                WHvCapabilityCodeHypervisorPresent,
                (&mut present as *mut i32).cast(),
                size_of::<i32>() as u32,
                &mut written,
            )
        };
        code >= 0 && present != 0
    }

    fn most() -> u32 {
        MOST
    }

    fn new(trap: SyscallTrap) -> Result<Self, Error> {
        let mut handle: WHV_PARTITION_HANDLE = 0;
        // SAFETY: the calls take the handle and plain values that live across each call.
        unsafe {
            check("WHvCreatePartition", WHvCreatePartition(&mut handle))?;
            let made = Partition { handle };
            made.property(WHvPartitionPropertyCodeProcessorCount, &MOST)?;
            // Every exception leaves the compartment: there is no handler inside it. Bit 2 of
            // the extended exits asks for that, for the exceptions the bitmap names. The
            // invalid opcode exception must be among them when `syscall` is left undefined.
            let mut can_exit = 0u64;
            let mut written = 0u32;
            check(
                "WHvGetCapability",
                WHvGetCapability(
                    WHvCapabilityCodeExceptionExitBitmap,
                    (&mut can_exit as *mut u64).cast(),
                    size_of::<u64>() as u32,
                    &mut written,
                ),
            )?;
            let exceptions = can_exit & EXCEPTIONS;
            if trap == SyscallTrap::Undefined && exceptions & (1 << INVALID_OPCODE) == 0 {
                return Err(Error {
                    call: "WHvGetCapability",
                    code: E_NOTIMPL,
                });
            }
            // Bit 0 asks for `cpuid` to leave the compartment, so the code gets the host
            // processor's own answers rather than the hypervisor's.
            made.property(WHvPartitionPropertyCodeExtendedVmExits, &5u64)?;
            made.property(WHvPartitionPropertyCodeExceptionExitBitmap, &exceptions)?;
            check("WHvSetupPartition", WHvSetupPartition(handle))?;
            Ok(made)
        }
    }

    unsafe fn map(&self, at: u64, memory: *mut u8, len: u64, write: bool) -> Result<(), Error> {
        // What the code may do with each page is in the page tables.
        let mut flags = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute;
        if write {
            flags |= WHvMapGpaRangeFlagWrite;
        }
        // SAFETY: the caller keeps the memory valid until it is detached.
        check("WHvMapGpaRange", unsafe {
            WHvMapGpaRange(self.handle, memory as *const c_void, at, len, flags)
        })
    }

    fn unmap(&self, at: u64, len: u64) -> Result<(), Error> {
        // SAFETY: the call takes plain values.
        check("WHvUnmapGpaRange", unsafe {
            WHvUnmapGpaRange(self.handle, at, len)
        })
    }

    /// Otherwise the hypervisor takes up each page when the code first touches it, which takes
    /// about 12 us a page; here it takes less than 1 us (measured on Windows 11 build 26300).
    ///
    /// Pages the host wrote to its disk are left for the code's touch: it may never come.
    fn populate(&self, at: u64, len: u64, write: bool) {
        const AVOID_HARD_FAULTS: u32 = 1 << 1;
        static ADVISE: OnceLock<Option<Advise>> = OnceLock::new();
        let advise = ADVISE.get_or_init(|| {
            let found = platform_call("WHvAdviseGpaRange\0").ok()?;
            // SAFETY: the call has this signature in the platform's header.
            Some(unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Advise>(found)
            })
        });
        let Some(advise) = advise else { return };
        let range = WHV_MEMORY_RANGE_ENTRY {
            GuestAddress: at,
            SizeInBytes: len,
        };
        let how = WHV_ADVISE_GPA_RANGE_POPULATE {
            Flags: WHV_ADVISE_GPA_RANGE_POPULATE_FLAGS {
                AsUINT32: AVOID_HARD_FAULTS,
            },
            AccessType: if write {
                WHvMemoryAccessWrite
            } else {
                WHvMemoryAccessRead
            },
        };
        // SAFETY: the range and the buffer live across the call, which takes their sizes.
        unsafe {
            advise(
                self.handle,
                &range,
                1,
                WHvAdviseGpaRangeCodePopulate,
                (&how as *const WHV_ADVISE_GPA_RANGE_POPULATE).cast(),
                size_of::<WHV_ADVISE_GPA_RANGE_POPULATE>() as u32,
            );
        }
    }

    fn make(&self, index: u32) -> Result<(), Error> {
        // SAFETY: the call takes plain values.
        check("WHvCreateVirtualProcessor", unsafe {
            WHvCreateVirtualProcessor(self.handle, index, 0)
        })?;
        if index == 0 {
            self.set_time_stamp()?;
        }
        Ok(())
    }

    fn cancel(&self, index: u32) -> Result<(), Error> {
        // SAFETY: the call takes plain values, and the processor exists.
        check("WHvCancelRunVirtualProcessor", unsafe {
            WHvCancelRunVirtualProcessor(self.handle, index, 0)
        })
    }

    fn save(&self, index: u32) -> Result<Registers, Error> {
        let mut values = Saved([WHV_REGISTER_VALUE::default(); REGISTERS.len()]);
        // SAFETY: both arrays have as many entries as the call is told.
        check("WHvGetVirtualProcessorRegisters", unsafe {
            WHvGetVirtualProcessorRegisters(
                self.handle,
                index,
                REGISTERS.as_ptr(),
                REGISTERS.len() as u32,
                values.0.as_mut_ptr(),
            )
        })?;
        let mut area = self.area(index)?;
        area.shrink_to_fit();
        Ok(Registers { values, area })
    }

    fn put(&self, index: u32, saved: &Registers) -> Result<(), Error> {
        // Before the area: they say which parts of it there are.
        // SAFETY: both arrays have as many entries as the call is told.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(
                self.handle,
                index,
                REGISTERS.as_ptr(),
                REGISTERS.len() as u32,
                saved.values.0.as_ptr(),
            )
        })?;
        self.set_area(index, &saved.area)
    }

    fn run(&self, index: u32) -> Result<Ran, Error> {
        let mut context = WHV_RUN_VP_EXIT_CONTEXT::default();
        // SAFETY: the buffer is the exit context the call fills, of the size given.
        check("WHvRunVirtualProcessor", unsafe {
            WHvRunVirtualProcessor(
                self.handle,
                index,
                (&mut context as *mut WHV_RUN_VP_EXIT_CONTEXT).cast(),
                size_of::<WHV_RUN_VP_EXIT_CONTEXT>() as u32,
            )
        })?;
        let at = context.VpContext.Rip;
        // SAFETY: each arm reads the member of the union its exit reason fills.
        Ok(unsafe {
            match context.ExitReason {
                WHvRunVpExitReasonX64Cpuid => {
                    let asked = &context.Anonymous.CpuidAccess;
                    let (leaf, subleaf) = (asked.Rax as u32, asked.Rcx as u32);
                    self.answer_cpuid(index, leaf, subleaf, &context.VpContext)?;
                    Ran::Again
                }
                // The page tables lead to a page the host has nothing for (any more). The
                // code's own address is known on Intel's processors only.
                WHvRunVpExitReasonMemoryAccess => Ran::Memory {
                    at: context.Anonymous.MemoryAccess.Gpa,
                    reason: context.ExitReason,
                },
                WHvRunVpExitReasonCanceled => Ran::Canceled { at },
                WHvRunVpExitReasonX64Halt => Ran::Left(Left::Halted { at }),
                WHvRunVpExitReasonException => {
                    let exception = &context.Anonymous.VpException;
                    Ran::Left(Left::Exception {
                        vector: exception.ExceptionType,
                        at,
                        instruction: [exception.InstructionBytes[0], exception.InstructionBytes[1]],
                        code: exception.ErrorCode,
                        address: exception.ExceptionParameter,
                    })
                }
                reason => Ran::Left(Left::Broken { reason }),
            }
        })
    }

    fn get(&self, index: u32, registers: &[Reg]) -> Result<Vec<u64>, Error> {
        assert!(registers.len() <= MOST_AT_ONCE);
        let mut names = [0 as WHV_REGISTER_NAME; MOST_AT_ONCE];
        for (slot, register) in names.iter_mut().zip(registers) {
            *slot = name(*register);
        }
        let mut values = Values::new();
        // SAFETY: both arrays hold at least `registers.len()` entries.
        check("WHvGetVirtualProcessorRegisters", unsafe {
            WHvGetVirtualProcessorRegisters(
                self.handle,
                index,
                names.as_ptr(),
                registers.len() as u32,
                values.0.as_mut_ptr(),
            )
        })?;
        // SAFETY: a base is read from the segment register it is part of; the general, control
        // and model specific registers are 64-bit values.
        Ok(values.0[..registers.len()]
            .iter()
            .zip(registers)
            .map(|(value, register)| unsafe {
                if is_base(*register) {
                    value.Segment.Base
                } else {
                    value.Reg64
                }
            })
            .collect())
    }

    fn set(&self, index: u32, registers: &[(Reg, Value)]) -> Result<(), Error> {
        assert!(registers.len() <= MOST_AT_ONCE);
        let mut names = [0 as WHV_REGISTER_NAME; MOST_AT_ONCE];
        let mut values = Values::new();
        for (at, (register, value)) in registers.iter().enumerate() {
            names[at] = name(*register);
            match value {
                Value::Word(base) if is_base(*register) => {
                    let mut held = WHV_X64_SEGMENT_REGISTER {
                        Base: *base,
                        Limit: 0xFFFF_FFFF,
                        Selector: 0,
                        ..Default::default()
                    };
                    held.Anonymous.Attributes = BASE_ATTRIBUTES;
                    values.0[at].Segment = held;
                }
                Value::Word(word) => values.0[at].Reg64 = *word,
                Value::Segment(segment) => {
                    let mut held = WHV_X64_SEGMENT_REGISTER {
                        Base: 0,
                        Limit: 0xFFFF_FFFF,
                        Selector: segment.selector,
                        ..Default::default()
                    };
                    held.Anonymous.Attributes = segment.attributes;
                    values.0[at].Segment = held;
                }
            }
        }
        // SAFETY: both arrays hold at least `registers.len()` entries.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(
                self.handle,
                index,
                names.as_ptr(),
                registers.len() as u32,
                values.0.as_ptr(),
            )
        })
    }

    fn area(&self, index: u32) -> Result<Vec<u8>, Error> {
        // Longer than any processor's area: the largest, with AVX-512 and the tile registers,
        // is below 12 KiB.
        let mut area = vec![0u8; 16384];
        let mut written = 0u32;
        let call = platform_call("WHvGetVirtualProcessorXsaveState\0")?;
        // SAFETY: this is the signature the platform documents for the call.
        let call: GetArea = unsafe { std::mem::transmute(call) };
        // SAFETY: the buffer is as long as the call is told.
        check("WHvGetVirtualProcessorXsaveState", unsafe {
            call(
                self.handle,
                index,
                area.as_mut_ptr().cast(),
                area.len() as u32,
                &mut written,
            )
        })?;
        area.truncate(written as usize);
        Ok(area)
    }

    fn set_area(&self, index: u32, area: &[u8]) -> Result<(), Error> {
        let call = platform_call("WHvSetVirtualProcessorXsaveState\0")?;
        // SAFETY: this is the signature the platform documents for the call.
        let call: SetArea = unsafe { std::mem::transmute(call) };
        // SAFETY: the buffer is as long as the call is told.
        check("WHvSetVirtualProcessorXsaveState", unsafe {
            call(self.handle, index, area.as_ptr().cast(), area.len() as u32)
        })
    }
}

fn name(register: Reg) -> WHV_REGISTER_NAME {
    match register {
        Reg::Rax => WHvX64RegisterRax,
        Reg::Rcx => WHvX64RegisterRcx,
        Reg::Rdx => WHvX64RegisterRdx,
        Reg::Rbx => WHvX64RegisterRbx,
        Reg::Rsp => WHvX64RegisterRsp,
        Reg::Rbp => WHvX64RegisterRbp,
        Reg::Rsi => WHvX64RegisterRsi,
        Reg::Rdi => WHvX64RegisterRdi,
        Reg::R8 => WHvX64RegisterR8,
        Reg::R9 => WHvX64RegisterR9,
        Reg::R10 => WHvX64RegisterR10,
        Reg::R11 => WHvX64RegisterR11,
        Reg::R12 => WHvX64RegisterR12,
        Reg::R13 => WHvX64RegisterR13,
        Reg::R14 => WHvX64RegisterR14,
        Reg::R15 => WHvX64RegisterR15,
        Reg::Rip => WHvX64RegisterRip,
        Reg::Rflags => WHvX64RegisterRflags,
        Reg::Cr0 => WHvX64RegisterCr0,
        Reg::Cr3 => WHvX64RegisterCr3,
        Reg::Cr4 => WHvX64RegisterCr4,
        Reg::Efer => WHvX64RegisterEfer,
        Reg::Star => WHvX64RegisterStar,
        Reg::Lstar => WHvX64RegisterLstar,
        Reg::Sfmask => WHvX64RegisterSfmask,
        Reg::Cs => WHvX64RegisterCs,
        Reg::Ss => WHvX64RegisterSs,
        // The hypervisor keeps a base inside its segment register.
        Reg::FsBase => WHvX64RegisterFs,
        Reg::GsBase => WHvX64RegisterGs,
        Reg::Xcr0 => WHvX64RegisterXCr0,
        Reg::Dr0 => WHvX64RegisterDr0,
        Reg::Dr1 => WHvX64RegisterDr1,
        Reg::Dr2 => WHvX64RegisterDr2,
        Reg::Dr3 => WHvX64RegisterDr3,
        Reg::Dr6 => WHvX64RegisterDr6,
        Reg::Dr7 => WHvX64RegisterDr7,
    }
}

fn is_base(register: Reg) -> bool {
    matches!(register, Reg::FsBase | Reg::GsBase)
}

/// What FS and GS hold beside their base: no selector, and a data segment's attributes, as
/// 64-bit user code has them. Only the base means anything to 64-bit code.
const BASE_ATTRIBUTES: u16 = 0xC0F3;

/// The most registers one call reads or writes.
const MOST_AT_ONCE: usize = 32;

/// The values of one call. The hypervisor's library reads and writes them as 16-byte aligned
/// data, which the type's own alignment (8) does not promise: without this an optimised build
/// faults inside the call whenever the array lands on an odd multiple of 8.
#[repr(C, align(16))]
struct Values([WHV_REGISTER_VALUE; MOST_AT_ONCE]);

impl Values {
    fn new() -> Self {
        Values([WHV_REGISTER_VALUE::default(); MOST_AT_ONCE])
    }
}

/// The hypervisor platform's call `name` (a C string), found when it is used.
///
/// The two calls for the XSAVE area are not imported like the rest: the hypervisor platform
/// of a computer with another kind of processor does not have them, and a program that
/// imports a call its library lacks does not start at all, even to say that it cannot run.
fn platform_call(name: &'static str) -> Result<unsafe extern "system" fn() -> isize, Error> {
    // SAFETY: both names end in a zero byte; the library is loaded, since this program
    // imports its other calls.
    let found = unsafe {
        GetProcAddress(
            GetModuleHandleA(c"WinHvPlatform.dll".as_ptr().cast()),
            name.as_ptr(),
        )
    };
    found.ok_or(Error {
        call: name.trim_end_matches('\0'),
        code: NO_SUCH_CALL,
    })
}

/// `ERROR_PROC_NOT_FOUND` as a result code.
const NO_SUCH_CALL: i32 = 0x8007_007Fu32 as i32;

type Advise = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    *const WHV_MEMORY_RANGE_ENTRY,
    u32,
    WHV_ADVISE_GPA_RANGE_CODE,
    *const c_void,
    u32,
) -> windows_sys::core::HRESULT;
type GetArea = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    u32,
    *mut c_void,
    u32,
    *mut u32,
) -> windows_sys::core::HRESULT;
type SetArea = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    u32,
    *const c_void,
    u32,
) -> windows_sys::core::HRESULT;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::partition::Hypervisor;
    use crate::{Access, Exit, Pages};

    /// How often the thread stopped because the hypervisor had no page for what its code
    /// touched, whether the hypervisor then found the page or the host was told.
    fn pages_missed(thread: &crate::Thread) -> u64 {
        let mut counters = WHV_PROCESSOR_INTERCEPT_COUNTERS::default();
        let mut written = 0u32;
        let held = thread.host().sit().unwrap();
        // SAFETY: the buffer is the structure this set of counters fills.
        let code = unsafe {
            WHvGetVirtualProcessorCounters(
                held.partition().hypervisor.handle,
                held.index,
                WHvProcessorCounterSetIntercepts,
                (&mut counters as *mut WHV_PROCESSOR_INTERCEPT_COUNTERS).cast(),
                size_of::<WHV_PROCESSOR_INTERCEPT_COUNTERS>() as u32,
                &mut written,
            )
        };
        assert!(code >= 0, "counters: {code:#x}");
        counters.NestedPageFaultIntercepts.Count
    }

    #[test]
    fn fr48_attached_pages_are_ready_before_the_code_touches_them() {
        const CODE_AT: u64 = 0x40_0000;
        const DATA_AT: u64 = 0x60_0000;
        const PAGES: u64 = 16;
        // again: or byte [rsi], 1; add rsi, 0x1000; dec ecx; jnz again; syscall
        const TOUCHES: &[u8] = &[
            0x80, 0x0E, 0x01, 0x48, 0x81, 0xC6, 0, 0x10, 0, 0, 0xFF, 0xC9, 0x75, 0xF2, 0x0F, 0x05,
        ];
        if !Partition::available() {
            eprintln!("skipped: this computer's hypervisor is off");
            return;
        }
        let compartment = crate::Compartment::new(SyscallTrap::Target).unwrap();
        let mut text = Pages::new(TOUCHES.len());
        text.bytes_mut()[..TOUCHES.len()].copy_from_slice(TOUCHES);
        let mut data = Pages::new((PAGES << 12) as usize);
        // The host has every page in its memory, as it does when a kernel maps one.
        data.bytes_mut().fill(2);
        let mut thread = compartment.thread(CODE_AT, DATA_AT).unwrap();
        // SAFETY: both allocations outlive the thread's last run.
        unsafe {
            for (at, pages, access) in [
                (CODE_AT, &mut text, Access::READ_EXECUTE),
                (DATA_AT, &mut data, Access::READ_WRITE),
            ] {
                let len = pages.len();
                compartment
                    .attach(at, pages.bytes_mut().as_mut_ptr(), len, access)
                    .unwrap();
            }
        }
        let mut missed = [0; 2];
        for missed in &mut missed {
            thread
                .set(&[
                    (Reg::Rip, Value::Word(CODE_AT)),
                    (Reg::Rsi, Value::Word(DATA_AT)),
                    (Reg::Rcx, Value::Word(PAGES)),
                ])
                .unwrap();
            let before = pages_missed(&thread);
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            *missed = pages_missed(&thread) - before;
        }
        assert!(missed[0] < PAGES, "missed {missed:?}");
    }
}
