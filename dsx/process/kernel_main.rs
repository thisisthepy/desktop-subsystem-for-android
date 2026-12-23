//! The kernel's process: enters the kernel in a file and runs the guest's processes.
//!
//! `<kernel program> [--inside <container>] [--guest-program <path>] [--folder <name>=<path>]...
//! [--link <name>=<place>]... [--service-link <name>=<place>]...
//! [--link-memory <name>=<read|write>]... [--reach <place>=<path>[,drops][,service]]...
//! [--memory <MiB>] [--power-button]
//! [--first-files <archive>] [<the devices' names>]... [--disk-key <disk>]...
//! <kernel image> [command line]`. The process ends with the code the kernel halted with, or
//! with 3 when its code faulted, after saying where. Each subsystem ships this program under its
//! own name ([`crate::programs::kernel`]).
//!
//! `--guest-program` names the program of a guest process, which the kernel starts for each of
//! the guest's processes. Without it, that is the subsystem's guest program beside this one
//! ([`crate::programs::Kernel::guest_program`]).
//!
//! `--folder` gives the kernel a folder of the host, which it mounts by that name
//! (`mount -t hosted <name> <where>`).
//!
//! `--link` gives the guest a program of the host to connect to by that name: the one that
//! answers at that place (a named pipe on Windows, a Unix socket on Linux). The place has to
//! belong to this program's user, and with `--service-link` to the host's own service: one that
//! somebody else made there is closed again and the guest has no connection. The program can say
//! whenever it begins to listen, also after it started again, and the guest's programs that wait
//! for it are woken (`dsx_kernel::links::listening_again`). A connection that finds the program's
//! queue full waits for room, as one waits for a busy pipe on Windows: on Linux the program keeps
//! what `listening_again` gives while it listens and says over it when it has room again
//! (`Listening::has_room`).
//!
//! `--link-memory` says that the program given by that name (with `--link` or `--service-link`)
//! takes the memory a program of the guest makes for its connection, for reading alone or for
//! writing too: it is given those pieces of memory and nothing else (`dsx_kernel::links::lent`).
//! `--reach` lets this program's user and the host's service connect to the guest's Unix socket at
//! `path` through this process: the kernel connects each connection that comes to `place` (a
//! named pipe of this process's on Windows, by its name under `\\.\pipe\LOCAL\`; a Unix socket at
//! that path on Linux) to that socket itself, and nothing stands between the two
//! (`dsx_kernel::links::Reach`). With `,drops`, a connection to a socket that keeps its messages
//! apart drops the oldest messages rather than hold the guest's program back, once what waits for
//! the host is full, and tells the host how many. With `,service`, only the host's service may
//! connect, which hands the connection on to whom it may; this program's user cannot.
//!
//! `--memory` says how much memory the kernel has, 64 MiB when it is not given. The host computer
//! gives a page when it is first used. `--first-files` names an archive of the guest's first
//! files, which the kernel unpacks before it starts its first program.
//!
//! `--disk-key` says that the kernel's writable disk of that name is encrypted, and that its key
//! is the next 32 bytes of this program's input, before anything else there: the first disk's
//! first, in the order the options are given. Whoever starts this program writes them into the
//! pipe it gives it, so the key is never in a file or on a command line. The kernel takes it as
//! it adds the disk, and this process forgets it then.
//!
//! With `--power-button` the end of this program's input is the machine's power button: the
//! kernel is asked to power off, which ends the guest's programs and writes what is not on its
//! disks yet.
//!
//! The guest's sound, microphone, video codecs, cameras and sensors are this program's own: the
//! guest reaches them as `audio`, `video`, `camera` and `sensors`, and this program uses the
//! host's devices for them while a connection wants them (`devices.rs`). What the host shows of
//! them is named with options of each host's own (`kernel_main.mingw.rs`,
//! `kernel_main.linux.rs`): what the log calls the guest, the guest's sound in the host's mixer,
//! and where the host's services that follow each app's sound are.
//!
//! With `--inside` it starts itself again in the host's container of that name, which lets
//! the kernel and its guest processes read the folders of this program, of the guest program
//! and of the image, read and write the folders given with `--folder`, and reach nothing else of
//! the user's. It waits for that run and ends with its code.
//!
//! Whoever measures the guest's memory asks this process, each host its own way, and it answers
//! with one line on its error output: how much of the kernel's memory no guest process maps,
//! which is the kernel's own, and how much guest processes share. With the private memory of
//! each guest process, that is all the guest uses, each page counted once.

#[cfg_attr(windows, path = "kernel_main.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "kernel_main.linux.rs")]
#[cfg_attr(target_os = "macos", path = "kernel_main.macos.rs")]
mod host;

use crate::devices::{self, Names};
use crate::programs::Kernel;
use dsx_kernel::links::{Keeper, Program, Reach};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// What the kernel's program was started with.
pub struct Command {
    /// The host's container to run in, with `--inside`.
    pub inside: Option<OsString>,
    /// The program of a guest process, with `--guest-program`, as an absolute path.
    pub guest_program: Option<PathBuf>,
    /// The host's folders the kernel mounts, by name.
    pub folders: Vec<(String, PathBuf)>,
    /// The host's programs the guest connects to.
    pub links: Vec<Program>,
    /// The guest's sockets that programs of the host connect to.
    pub reaches: Vec<Reach>,
    /// The kernel's memory, in MiB.
    pub memory: usize,
    pub power_button: bool,
    /// The archive of the guest's first files.
    pub first_files: Option<OsString>,
    /// The encrypted disks, whose keys come on the input in this order.
    pub disk_keys: Vec<String>,
    /// What the devices show the user.
    pub names: Names,
    /// The kernel's image.
    pub image: OsString,
    /// What follows the image: the kernel's command line.
    pub rest: Vec<OsString>,
}

impl Command {
    /// Reads the options in `given`, which leaves out the program's own name. `None` when they
    /// are not the program's options; the usage line ([`usage`]) says what they are.
    pub fn parse(given: impl IntoIterator<Item = OsString>) -> Option<Command> {
        let mut arguments = given.into_iter();
        let mut lent = Vec::new();
        let mut command = Command {
            inside: None,
            guest_program: None,
            folders: Vec::new(),
            links: Vec::new(),
            reaches: Vec::new(),
            memory: 64,
            power_button: false,
            first_files: None,
            disk_keys: Vec::new(),
            names: host::names(),
            image: OsString::new(),
            rest: Vec::new(),
        };
        command.image = loop {
            let next = arguments.next();
            let known = match next.as_deref().and_then(|next| next.to_str()) {
                Some("--inside") => arguments.next().map(|name| command.inside = Some(name)),
                Some("--guest-program") => arguments
                    .next()
                    .filter(|path| !path.is_empty())
                    .and_then(|path| std::path::absolute(path).ok())
                    .map(|path| command.guest_program = Some(path)),
                Some("--memory") => arguments
                    .next()
                    .and_then(|size| size.to_str()?.parse().ok())
                    .filter(|size| (1..=1 << 20).contains(size))
                    .map(|size| command.memory = size),
                Some("--power-button") => {
                    command.power_button = true;
                    Some(())
                }
                Some("--first-files") => arguments
                    .next()
                    .map(|file| command.first_files = Some(file)),
                Some("--disk-key") => arguments
                    .next()
                    .and_then(|name| name.into_string().ok())
                    .filter(|name| (1..32).contains(&name.len()) && !name.contains(['/', '=']))
                    .map(|name| command.disk_keys.push(name)),
                Some(option) if host::NAME_OPTIONS.contains(&option) => arguments
                    .next()
                    .and_then(|value| host::name_option(&mut command.names, option, value)),
                Some(kind @ ("--link" | "--service-link")) => arguments
                    .next()
                    .as_deref()
                    .and_then(|link| link.to_str()?.split_once('='))
                    .filter(|(name, _)| (1..=64).contains(&name.len()) && !name.contains('/'))
                    .map(|(name, place)| {
                        command.links.push(Program {
                            name: name.to_owned(),
                            place: place.to_owned(),
                            keeper: match kind {
                                "--service-link" => Keeper::Service,
                                _ => Keeper::User,
                            },
                            memory: None,
                        })
                    }),
                Some("--link-memory") => arguments
                    .next()
                    .as_deref()
                    .and_then(|given| given.to_str()?.split_once('='))
                    .and_then(|(name, access)| {
                        let access = dsx_kernel::links::lent::Access::parse(access)?;
                        lent.push((name.to_owned(), access));
                        Some(())
                    }),
                Some("--reach") => arguments
                    .next()
                    .as_deref()
                    .and_then(|reach| Reach::from_argument(reach.to_str()?))
                    .map(|reach| command.reaches.push(reach)),
                Some("--folder") => arguments
                    .next()
                    .as_deref()
                    .and_then(|folder| folder.to_str()?.split_once('='))
                    .and_then(|(name, path)| {
                        let path = std::path::absolute(path).ok()?;
                        command.folders.push((name.to_owned(), path));
                        Some(())
                    }),
                _ => match next {
                    Some(path) => break path,
                    None => None,
                },
            };
            known?;
        };
        command.rest = arguments.collect();
        // Each program that takes memory is one the host gives.
        for (name, access) in lent {
            let program = command
                .links
                .iter_mut()
                .find(|program| program.name == name)?;
            program.memory = Some(access);
        }
        Some(command)
    }

    /// The program of a guest process: the one `--guest-program` named, or `program`'s guest
    /// program beside this one.
    pub fn guest_program(&self, program: &Kernel<'_>) -> std::io::Result<PathBuf> {
        match &self.guest_program {
            Some(path) => Ok(path.clone()),
            None => Ok(program.guest_program(&std::env::current_exe()?)),
        }
    }
}

/// The usage line of the kernel's program called `name`.
pub fn usage(name: &str) -> String {
    format!(
        "usage: {name} [--inside <container>] [--guest-program <path>] \
         [--folder <name>=<path>]... [--link <name>=<place>]... \
         [--service-link <name>=<place>]... [--link-memory <name>=<read|write>]... \
         [--reach <place>=<path>[,drops][,service]]... [--memory <MiB>] [--power-button] \
         [--first-files <archive>] {} [--disk-key <disk>]... <kernel image> [command line]",
        host::NAME_USAGE
    )
}

/// Files of the host the kernel's process reads besides its own.
struct Reads<'a> {
    /// The program of a guest process.
    guest_program: &'a Path,
    /// The archive of the guest's first files.
    first_files: Option<&'a Path>,
    /// What the devices read of the host's ([`host::read_by_devices`]).
    devices: Option<&'a Path>,
    /// Where the host's program that says which app each output plays answers.
    app_audio: Option<&'a str>,
}

fn inside(
    name: &str,
    machine: &[String],
    shared: &[(String, PathBuf)],
    links: (&[Program], &[Reach]),
    reads: Reads<'_>,
    image: &Path,
    rest: &[String],
) -> std::io::Result<u32> {
    let Reads {
        guest_program,
        first_files,
        devices,
        app_audio,
    } = reads;
    // The programs of the host the guest reaches, and the guest's sockets they reach.
    let (links, reaches) = links;
    use crate::contain::Container;

    let own = std::env::current_exe()?;
    let image = std::path::absolute(image)?;
    let first_files = first_files.map(std::path::absolute).transpose()?;
    let mut read: Vec<_> = [
        Some(own.as_path()),
        Some(guest_program),
        Some(image.as_path()),
        first_files.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(Path::parent)
    .chain(devices)
    .collect();
    // Each folder once: what is let in is taken back the same number of times.
    read.sort();
    read.dedup();
    let programs = read.into_iter();
    let shared_paths = shared.iter().map(|(_, path)| path.as_path());
    let folders: Vec<_> = programs.clone().chain(shared_paths.clone()).collect();
    let container = Container::open(name)?;
    // The run inside starts the same guest program, wherever it is.
    let mut arguments = vec![
        "--guest-program".to_owned(),
        guest_program.to_string_lossy().into_owned(),
    ];
    for (name, path) in shared {
        arguments.push("--folder".to_owned());
        arguments.push(format!("{name}={}", path.display()));
    }
    for program in links {
        arguments.push(match program.keeper {
            Keeper::User => "--link".to_owned(),
            Keeper::Service => "--service-link".to_owned(),
        });
        arguments.push(format!("{}={}", program.name, program.place));
        if let Some(access) = program.memory {
            arguments.push("--link-memory".to_owned());
            arguments.push(format!("{}={}", program.name, access.name()));
        }
    }
    for reach in reaches {
        arguments.push("--reach".to_owned());
        arguments.push(reach.argument());
    }
    if let Some(files) = &first_files {
        arguments.push("--first-files".to_owned());
        arguments.push(files.to_string_lossy().into_owned());
    }
    arguments.extend_from_slice(machine);
    arguments.push(image.to_string_lossy().into_owned());
    arguments.extend_from_slice(rest);
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let ended = programs
        .clone()
        .try_for_each(|folder| container.admit(folder))
        .and_then(|()| {
            shared_paths
                .clone()
                .try_for_each(|folder| container.admit_writing(folder))
        })
        .and_then(|()| host::let_connect(&container, links, app_audio))
        .and_then(|()| {
            host::while_inside(&container, || container.start(&own, &arguments)?.wait())
        });
    // The folders and the host are left as they were, however the run went.
    let dismissed: std::io::Result<Vec<()>> = folders
        .iter()
        .map(|folder| container.dismiss(folder))
        .collect();
    let removed = Container::remove(name);
    let ended = ended?;
    dismissed?;
    removed?;
    Ok(ended)
}

/// Where this process and each guest process show memory they share, for the host's count of
/// each such page once: this process says its own, and each guest process its own when asked.
fn memory_views(guests: &crate::guests::Guests) -> dsx_protocol::host_api::types::MemoryViews {
    use crate::memory_views::said;
    use dsx_protocol::host_api::types::{MemoryViews, ProcessMemoryViews};
    let mut processes = vec![said(std::process::id(), dsx_kernel::start::memory_views())];
    for (pid, answer) in guests.views() {
        processes.push(match answer {
            Ok(views) => said(pid, dsx_memory::views::joined(views)),
            Err(why) => ProcessMemoryViews {
                pid,
                views: Vec::new(),
                unanswered: why.to_string(),
            },
        });
    }
    MemoryViews { processes }
}

/// The whole life of the kernel's process that `program` names.
pub fn run(program: &Kernel<'_>) -> ExitCode {
    use crate::guests::Guests;
    use dsx_kernel::start::{run_image, Ended, Options};
    use std::io::Write;

    let given: Vec<OsString> = std::env::args_os().skip(1).collect();
    // The video decoders and the cameras may ask a child of this program what this computer has.
    if let Some(answer) = host::child_answer(&given) {
        print!("{answer}");
        return ExitCode::SUCCESS;
    }
    // Before any thread: each one this process makes keeps the host's settings of this one.
    host::prepare();
    let Some(command) = Command::parse(given) else {
        eprintln!("{}", usage(program.name));
        return ExitCode::from(2);
    };
    let guest_program = match command.guest_program(program) {
        Ok(path) => path,
        Err(why) => {
            eprintln!("this program cannot find itself: {why}");
            return ExitCode::from(2);
        }
    };
    let Command {
        inside: container,
        folders,
        links,
        reaches,
        memory,
        power_button,
        first_files,
        disk_keys,
        names,
        image: path,
        rest,
        ..
    } = command;
    if let Some(name) = container {
        let rest: Vec<String> = rest
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let mut machine = vec!["--memory".to_owned(), memory.to_string()];
        if power_button {
            machine.push("--power-button".to_owned());
        }
        machine.extend(host::name_arguments(&names));
        // The program in the container reads the keys from the input, which it is given.
        for disk in &disk_keys {
            machine.extend(["--disk-key".to_owned(), disk.clone()]);
        }
        return match inside(
            &name.to_string_lossy(),
            &machine,
            &folders,
            (&links, &reaches),
            Reads {
                guest_program: &guest_program,
                first_files: first_files.as_deref().map(Path::new),
                devices: host::read_by_devices(&names),
                app_audio: names.app_audio.as_deref(),
            },
            path.as_ref(),
            &rest,
        ) {
            Ok(code) => ExitCode::from(code as u8),
            Err(why) => {
                eprintln!("the kernel could not be run in the container: {why}");
                ExitCode::from(2)
            }
        };
    }
    let command_line = rest
        .first()
        .map(|line| line.to_string_lossy().into_owned())
        .unwrap_or_default();
    let read = |path: &std::ffi::OsStr| {
        std::fs::read(path).map_err(|why| format!("{}: {why}", path.to_string_lossy()))
    };
    let files = first_files.as_deref().map_or(Ok(Vec::new()), read);
    // The image is read through the host's cache of its file, and its code stays there.
    let image = dsx_memory::CodeFile::open(Path::new(&path))
        .map_err(|why| format!("{}: {why}", path.to_string_lossy()));
    let (file, first_files) = match (image, files) {
        (Ok(file), Ok(files)) => (file, files),
        (Err(why), _) | (_, Err(why)) => {
            eprintln!("{why}");
            return ExitCode::from(2);
        }
    };
    // The keys come first on the input, before anything typed for the console.
    for disk in &disk_keys {
        use std::io::Read;
        let mut key = [0u8; dsx_kernel::start::DISK_KEY];
        if let Err(why) = std::io::stdin().lock().read_exact(&mut key) {
            eprintln!("the key of the disk {disk} did not come on the input: {why}");
            return ExitCode::from(2);
        }
        dsx_kernel::start::give_disk_key(disk, key);
        key.fill(0);
    }
    let devices = devices::Devices::new();
    let options = Options {
        memory: memory << 20,
        map_range: 1 << 30,
        // The kernel's records of so many pages take a quarter of the range above.
        file_room: 16 << 30,
        command_line,
        // As many processors as the host has, in all its groups, each a thread of this process.
        processors: dsx_kernel::processors::count(),
        folders,
        links,
        served: devices.served(),
        own_addresses: host::own_addresses(),
        reaches,
        first_files,
        // Its other processors may wait for ever for the one that is gone.
        on_fault: Some(|fault| {
            eprintln!("{fault}");
            std::process::exit(3)
        }),
    };
    // Each piece is written through at once, so what the kernel said last is not lost if it
    // takes the process down.
    let mut show = |text: &[u8]| {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text);
        let _ = out.flush();
    };
    // What is typed for this process goes to the kernel's console, as it comes. The thread
    // waits in the read and ends with the input; the process does not wait for it.
    std::thread::Builder::new()
        .name("kernel console input".into())
        .spawn(move || {
            use std::io::Read;
            let mut bytes = [0u8; 256];
            while let Ok(read @ 1..) = std::io::stdin().lock().read(&mut bytes) {
                dsx_kernel::start::give_input(&bytes[..read]);
            }
            if power_button {
                dsx_kernel::start::ask_power_off();
            }
        })
        .ok();
    let build = format!("{} {}", program.name, program.version);
    let views_place = host::memory_views_place(&names);
    devices.serve(&build, names);
    // The guests live as long as the process, as does what tells of their memory.
    let guests: &'static Guests = Box::leak(Box::new(Guests::new(guest_program)));
    host::answer_memory_views(views_place, build, Box::new(move || memory_views(guests)));
    host::tell_memory_when_asked(Box::new(move || {
        let held = guests.memory();
        eprintln!(
            "memory: the kernel's own {} KiB, shared with guest processes {} KiB, \
             in pieces of one guest process alone (its own) {} KiB",
            held.alone >> 10,
            held.shared >> 10,
            held.own >> 10
        );
    }));
    match run_image(&file, options, &mut show, guests) {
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
