//! Enters the kernel in a file and shows what it prints.
//!
//! `enter <kernel image> [command line]`. The process ends with the code the kernel halted
//! with, or with 3 when its code faulted, after saying where.

use std::io::Write;
use std::process::ExitCode;

#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux")
))]
fn main() -> ExitCode {
    use dsx_kernel::spaces::Recorded;
    use dsx_kernel::start::{run_image, Ended, Options};

    let mut arguments = std::env::args_os().skip(1);
    let Some(path) = arguments.next() else {
        eprintln!("usage: enter <kernel image> [command line]");
        return ExitCode::from(2);
    };
    let command_line = arguments
        .next()
        .map(|line| line.to_string_lossy().into_owned())
        .unwrap_or_default();
    // The image is read through the host's cache of its file, and its code stays there.
    let file = match dsx_memory::CodeFile::open(std::path::Path::new(&path)) {
        Ok(file) => file,
        Err(why) => {
            eprintln!("{}: {why}", path.to_string_lossy());
            return ExitCode::from(2);
        }
    };
    let options = Options {
        memory: 64 << 20,
        map_range: 1 << 30,
        // It is there to run programs, and none runs here.
        file_room: 0,
        memory_in: None,
        command_line,
        // As many processors as the host has, in all its groups, each a thread of this process.
        processors: dsx_kernel::processors::count(),
        folders: Vec::new(),
        offered: None,
        first_files: Vec::new(),
        links: Vec::new(),
        served: Vec::new(),
        localhost: None,
        keeps: None,
        listening: None,
        reaches: Vec::new(),
        on_fault: Some(|fault| {
            eprintln!("{fault}");
            std::process::exit(3)
        }),
        on_halt: None,
        last_lines: 0,
    };
    // Each piece is written through at once, so what the kernel said last is not lost if it
    // takes the process down.
    let mut show = |text: &[u8]| {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text);
        let _ = out.flush();
    };
    // No guest process runs here yet: the address spaces the kernel makes are kept as a
    // record, so the kernel goes on to where it enters its first program. It says how much the
    // table of who has a page takes, which the checks of its start read.
    let spaces = Recorded::with_owners();
    match run_image(&file, options, &mut show, &spaces) {
        Ok(Ended::Halted(code)) => ExitCode::from(code as u8),
        Ok(Ended::Faulted(fault)) => {
            eprintln!("{fault}");
            ExitCode::from(3)
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::from(2)
        }
    }
}

#[cfg(not(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux")
)))]
fn main() -> ExitCode {
    let _ = writeln!(
        std::io::stderr(),
        "entering the kernel is not written for this host"
    );
    ExitCode::from(2)
}
