# The kernel for macOS

macOS on Apple silicon maps memory in pages of 16 KiB, and never lets memory be written and run
at once. The guest keeps pages of 4 KiB, so every Android program runs as on any ARM64 Linux.
Only the kernel's own mappings change: each is made of whole 16 KiB blocks, physically contiguous
and aligned, so the host can show it.

- `arch/hosted` does its part under `CONFIG_HOSTED_GRANULE_16K` (`macos.config`): vmalloc's
  smallest unit, the records of the pages (vmemmap) in blocks, BPF's code in whole host pages, and
  the code freed after the start in a part of the image of its own.
- The patches here make the rest of the kernel map memory in such blocks. `build.sh` applies them
  to a checkout of its own (`src-macos`) when `DSX_KERNEL_HOST=macos`, so the kernels of the other
  hosts are built from the unchanged source, byte for byte as before.

| Patch | What it changes |
|---|---|
| `0001` | vmalloc and vmap: areas start on the block and are whole blocks; pages are mapped a block at a time, and a caller with scattered pages is refused (it copies instead). |
| `0002` | percpu-vm: a chunk's pages are allocated and mapped a block at a time. |
| `0003` | BPF's ring buffer: its pages are allocated in blocks. |
| `0004` | The dma-buf system heap: its smallest order is the block. |
| `0005` | FUSE's directory reply is read from a buffer of its own instead of a mapping of scattered pages. |
| `0006` | EROFS decompresses through buffers of its own where it mapped scattered pages. |
| `0007` | drm shmem: objects are whole blocks. |

They apply to the revision in `../revision`.