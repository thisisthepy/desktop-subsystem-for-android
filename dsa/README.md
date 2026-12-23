# dsa

This folder holds only the code of the VM structure: what runs Android in its own lightweight
virtual machine, which the next structure (the guest's real kernel as a host program) has no
use for. The Windows host has no VM any more; the Linux and macOS hosts still run Android in
one. What only DSA needs otherwise is in `subsystems/dsa/`, and the code every subsystem
shares is in `dsx/`.

| Folder | Language | What it holds |
|---|---|---|
| `kernel/` | config, shell | The guest kernel of the VM: its configuration, with binder built in, the patches it takes and its build |
| `host/vm/` | Rust | `dsa-host-vm`: what the host does only for the VM, on every host: the boot plan, the boot files, the bootconfig, the idle VM trim, the VM's memory sizing and growth, the user's disk and its VHDX, verified boot, the raw copies of the image's disks and the user's raw disk that crosvm and Apple's Virtualization framework attach, and the release tool (`dsa-release`) |
| `host/vm/linux/` | Rust | `dsa-host-vm-linux`: the VM on Linux: crosvm under KVM and its control socket, the launcher, the VM's network (passt, macvtap), its console, what it boots from an image folder and each user's disk, its vsock ports, and its processors' pace and working set. The Linux host (`subsystems/dsa/host/platform/linux/`) re-exports each module under its old name |
| `host/vm/macos/` | Rust | `dsa-host-vm-macos`: the VM on macOS: the VM on Apple's Virtualization framework and its launcher, what it is made of and its kernel command line, the user's disk, the region it shares for printing, its vsock connections and its working set. The macOS host (`subsystems/dsa/host/platform/macos/`) re-exports each module under its old name |

The host's crates, which used to be here, are in `subsystems/dsa/host/`. They form one Rust
workspace with the guest's crates and the crates in `host/vm/`, `subsystems/dsa/Cargo.toml`. Build and test them from that
folder:

```
cd subsystems/dsa
cargo test --workspace
```
