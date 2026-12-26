//! What the kernel's code and a program reach in a compartment that has the addresses of the kernel's
//! memory attached, while pieces of it come and go there.
//!
//! One test, as a process holds one compartment at a time. Needs a computer whose hypervisor can be
//! used; without one there is nothing to check here and it says so and passes.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_memory::{Access, Attach, Pool, PAGE, VIEW};
use dsx_syscall::door::Door;
use dsx_syscall::inside::Kernel;
use dsx_syscall::x86_64::{Reg, Value};
use dsx_syscall::{Compartment, Exit, Pages, Thread};
use std::sync::Arc;
use std::time::Duration;

const PROGRAM_AT: u64 = 0x40_0000;
/// Where in the program it calls the kernel, reads and writes at the address in `rax`.
const CALLS: u64 = 0;
const READS: u64 = 4;
const WRITES: u64 = 9;
/// `ud2`, which the program is at when it is done.
const DONE: Exit = Exit::Fault { vector: 6 };

/// Has the thread go to `from` of the program with `address` in `rax`.
fn goes(thread: &mut Thread, from: u64, address: u64) {
    thread
        .set(&[
            (Reg::Rip, Value::Word(PROGRAM_AT + from)),
            (Reg::Rax, Value::Word(address)),
        ])
        .unwrap();
}

#[test]
fn x_fr33_only_the_kernels_code_reaches_a_piece_and_only_while_its_process_has_it() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    assert_eq!(dsx_process::follows::compartments_follow(), Ok(()));

    // Two ranges of 2 MiB, with the code at the start of the first.
    let (code, data, near, far) = (0, VIEW, 7 * VIEW, 40 * VIEW);
    let pool = Pool::create(64 * VIEW).unwrap();
    pool.commit(0, pool.len()).unwrap();
    // The call's number is the address to read, and its result what is there.
    // mov rax, [rdi + 120]; mov rax, [rax]; mov [rdi + 80], rax; ret
    let kernel_code = [
        0x48, 0x8B, 0x47, 0x78, 0x48, 0x8B, 0x00, 0x48, 0x89, 0x47, 0x50, 0xC3,
    ];
    pool.write(code, &kernel_code).unwrap();
    for piece in 1..64 {
        pool.write(piece * VIEW, &(0xA000 + piece).to_le_bytes())
            .unwrap();
    }
    let there = Arc::new(Pool::open(pool.len()).unwrap());
    let base = there.address(0);
    // syscall; ud2; mov rax, [rax]; ud2; mov [rax], rax; ud2
    let program = [
        0x0F, 0x05, 0x0F, 0x0B, 0x48, 0x8B, 0x00, 0x0F, 0x0B, 0x48, 0x89, 0x00, 0x0F, 0x0B,
    ];
    let mut text = Pages::new(program.len());
    text.bytes_mut()[..program.len()].copy_from_slice(&program);
    let kernel = Kernel {
        base: base as u64,
        len: pool.len(),
        code: code..code + PAGE,
        constants: 0..0,
        maps: None,
    };
    let Some(compartment) = Compartment::resting_with(kernel).unwrap() else {
        eprintln!("skipped: this processor has too few addresses");
        return;
    };
    let (memory, len) = (text.bytes_mut().as_mut_ptr(), text.len());
    // SAFETY: the pages outlive the compartment.
    unsafe { compartment.attach(PROGRAM_AT, memory, len, Access::READ_EXECUTE) }.unwrap();
    // SAFETY: the view of the pool outlives the compartment.
    let attach = |at| unsafe { compartment.attach_kernel_around(at, base) }.unwrap();
    for at in [code, data] {
        pool.give_beside(&there, at).unwrap();
        attach(at);
    }
    assert!(compartment.has_kernel(near) && !compartment.has_kernel(far));
    let door = Door {
        stack: base as u64 + data + 0x2008,
        state: base as u64 + data + 0x3000,
        enter: base as u64 + code,
    };
    let mut thread = compartment.thread(PROGRAM_AT, 0x60_0000).unwrap();
    thread.open(door).unwrap();
    let mut thread = Some(thread);

    let address = |at: u64| base as u64 + at;
    // The program reaches nothing of the kernel's, whether a piece is there or not.
    let refused = |thread: &mut Thread, at: u64| {
        for (from, write) in [(READS, false), (WRITES, true)] {
            goes(thread, from, address(at));
            let refused = Exit::Memory {
                address: address(at),
                write,
                execute: false,
            };
            assert_eq!(thread.run().unwrap(), refused);
        }
    };
    for at in [near, far, near] {
        let its = thread.as_mut().unwrap();
        refused(its, at);
        // The kernel's code leaves for a piece that did not come, and for none that others have.
        goes(its, CALLS, address(at));
        assert_eq!(its.run().unwrap(), Exit::KernelMemory { from: at });
        pool.give_beside(&there, at).unwrap();
        if !compartment.has_kernel(at) {
            assert_eq!(at, far);
            assert_eq!(its.run().unwrap(), Exit::KernelMemory { from: at });
            attach(at);
        }
        assert_eq!(its.run().unwrap(), DONE);
        assert_eq!(its.get(&[Reg::Rax]).unwrap(), [0xA000 + at / VIEW]);
        refused(its, at);
        let beside = at + VIEW;
        goes(its, CALLS, address(beside));
        assert_eq!(its.run().unwrap(), Exit::KernelMemory { from: beside });
        pool.give_beside(&there, beside).unwrap();
        assert_eq!(its.run().unwrap(), DONE, "it came with its addresses");
        there.take(beside).unwrap();
        there.take(at).unwrap();
        goes(its, CALLS, address(at));
        assert_eq!(its.run().unwrap(), Exit::KernelMemory { from: at });
        pool.give_beside(&there, at).unwrap();
        assert_eq!(its.run().unwrap(), DONE);
        there.take(at).unwrap();
    }

    // Another memory at the same address, as after the kernel freed a piece.
    let its = thread.as_mut().unwrap();
    for turn in 0..200u64 {
        pool.give_back(near, VIEW).unwrap();
        pool.commit(near, VIEW).unwrap();
        pool.write(near, &(0xB000 + turn).to_le_bytes()).unwrap();
        goes(its, CALLS, address(near));
        assert_eq!(its.run().unwrap(), Exit::KernelMemory { from: near });
        pool.give_beside(&there, near).unwrap();
        assert_eq!(its.run().unwrap(), DONE);
        assert_eq!(its.get(&[Reg::Rax]).unwrap(), [0xB000 + turn]);
        there.take(near).unwrap();
    }

    // The addresses are there again after a rest, with the pieces that the process has now.
    drop(thread.take());
    pool.give_beside(&there, near).unwrap();
    assert!(compartment.rest(Duration::ZERO).unwrap());
    let mut thread = compartment.thread(PROGRAM_AT, 0x60_0000).unwrap();
    thread.open(door).unwrap();
    goes(&mut thread, CALLS, address(near));
    assert_eq!(thread.run().unwrap(), DONE);
    // What is let go of goes with its view, and its neighbours' addresses stay.
    let gone = dsx_memory::Memory {
        base: there.address(near),
        len: VIEW,
        write: true,
    };
    Attach::release(&compartment, gone).unwrap();
    there.take(near).unwrap();
    assert!(compartment.has_kernel(near));
    goes(&mut thread, CALLS, address(near));
    assert_eq!(thread.run().unwrap(), Exit::KernelMemory { from: near });
}
