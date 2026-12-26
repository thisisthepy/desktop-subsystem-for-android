//! The kernel's program as a subsystem ships it under its own names: which program of a guest
//! process it starts.
#![cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]

use dsx_kernel::links::Keeper;
use dsx_process::programs::{usage, Command, Kernel};
use std::ffi::OsString;
use std::path::Path;

const SUBSYSTEM: Kernel<'static> = Kernel {
    name: "sub-kernel",
    version: "1.2.3",
    guest_program: "sub-process",
};

fn given(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

#[test]
fn fr48_the_kernel_starts_the_guest_program_it_is_given() {
    let elsewhere = std::env::temp_dir()
        .join("programs")
        .join("sub-process.bin");
    let command = Command::parse(given(&[
        "--memory",
        "96",
        "--guest-program",
        elsewhere.to_str().unwrap(),
        "--power-button",
        "--orders",
        "vmlinux",
        "console=hvc0",
    ]))
    .expect("the options are the program's");
    assert_eq!(command.guest_program.as_deref(), Some(elsewhere.as_path()));
    assert_eq!(command.guest_program(&SUBSYSTEM).unwrap(), elsewhere);
    assert_eq!(command.memory, 96);
    assert!(command.power_button);
    assert!(command.orders);
    assert_eq!(command.image, "vmlinux");
    assert_eq!(command.rest, given(&["console=hvc0"]));
}

#[test]
fn fr48_a_relative_guest_program_is_taken_from_where_the_kernel_was_started() {
    let command = Command::parse(given(&["--guest-program", "sub-process", "vmlinux"])).unwrap();
    let path = command.guest_program.unwrap();
    assert!(path.is_absolute(), "{}", path.display());
    assert_eq!(path, std::env::current_dir().unwrap().join("sub-process"));
}

#[test]
fn x_fr1_the_kernel_is_given_the_addresses_that_are_asked_for() {
    let range = |options: &[&str]| {
        let words = [options, &["image"]].concat();
        Command::parse(given(&words)).map(|command| command.map_range)
    };
    assert_eq!(range(&[]), Some(1024));
    assert_eq!(range(&["--map-range", "49152"]), Some(49152));
    assert_eq!(range(&["--map-range", "0"]), None);
}

#[test]
fn fr29_the_kernel_is_told_who_offers_the_folders() {
    for (option, keeper) in [
        ("--offered", Keeper::User),
        ("--service-offered", Keeper::Service),
    ] {
        let command = Command::parse(given(&[option, "place", "vmlinux"])).unwrap();
        assert_eq!(command.offered, Some(("place".to_owned(), keeper)));
    }
    assert!(Command::parse(given(&["vmlinux"]))
        .unwrap()
        .offered
        .is_none());
}

/// Unless it is told whose program the service is, that is the host's own.
#[cfg(windows)]
#[test]
fn l_fr20_the_kernel_is_told_which_users_program_the_service_is() {
    let user = |words: &[&str]| {
        let command = Command::parse(given(words)).unwrap();
        command.names.service_user
    };
    assert_eq!(user(&["vmlinux"]), None);
    assert_eq!(
        user(&["--service-user", "S-1-5-21-1", "vmlinux"]).as_deref(),
        Some("S-1-5-21-1")
    );
    assert!(Command::parse(given(&["--service-user", "", "vmlinux"])).is_none());
}

#[test]
fn fr48_without_a_guest_program_the_kernel_takes_the_subsystems_one_beside_itself() {
    let command = Command::parse(given(&["vmlinux"])).unwrap();
    assert_eq!(command.guest_program, None);
    let own = std::env::current_exe().unwrap();
    let beside = command.guest_program(&SUBSYSTEM).unwrap();
    assert_eq!(beside.parent(), own.parent());
    assert_eq!(
        beside.file_name().unwrap(),
        format!("sub-process{}", std::env::consts::EXE_SUFFIX).as_str()
    );
    assert_eq!(
        SUBSYSTEM.guest_program(Path::new("folder/sub-kernel")),
        Path::new("folder").join(format!("sub-process{}", std::env::consts::EXE_SUFFIX))
    );
}

#[test]
fn fr48_a_guest_program_option_without_a_path_is_not_the_programs() {
    assert!(Command::parse(given(&["--guest-program"])).is_none());
    assert!(Command::parse(given(&["--guest-program", "", "vmlinux"])).is_none());
    let line = usage(SUBSYSTEM.name);
    assert!(line.starts_with("usage: sub-kernel "), "{line}");
    assert!(line.contains("[--guest-program <path>]"), "{line}");
}

#[test]
fn fr21_the_kernel_is_given_the_guests_sockets_that_host_programs_reach() {
    let command = Command::parse(given(&[
        "--reach",
        "place=/dev/socket/logdr,drops,service",
        "vmlinux",
    ]))
    .expect("the options are the program's");
    let reaches: Vec<String> = command.reaches.iter().map(|r| r.argument()).collect();
    assert_eq!(reaches, ["place=/dev/socket/logdr,drops,service"]);
    // No path from the guest's root, and no place at all.
    assert!(Command::parse(given(&["--reach", "place=logdr", "vmlinux"])).is_none());
    assert!(Command::parse(given(&["--reach", "vmlinux"])).is_none());
}
