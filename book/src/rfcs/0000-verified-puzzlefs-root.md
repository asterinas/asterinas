# RFC-0000: Verified read-only block roots for Asterinas

* Status: Draft
* Pull request: https://github.com/asterinas/asterinas/pull/4509
* Date submitted: 2026-12-16

## Summary

Add an optional read-only block filesystem for appliances that boot Asterinas
from a pinned disk image. The prototype mounts a `PZFS_BLK v1` image as the
guest root. A digest supplied by the trusted launcher authenticates the
manifest, which records the expected SHA-256 digest for every data chunk.

## Motivation

A microVM appliance can install a fixed set of executables, libraries and
configuration on a read-only device and keep writable application state on a
separate filesystem. The guest can then load files on demand and reject a
substituted disk or corrupt executable block. A deterministic packer also lets
operators compare images built from the same directory tree.

## Design

The prototype adds a filesystem type in the safe Rust VFS, a shared
allocator-backed format crate in `kernel/libs` and a userspace packer. The
guest selects it with `rootfstype=puzzlefs ro`. The launcher supplies the
manifest digest with `puzzlefs_sha256=`. Trust starts with the kernel and its
launch configuration. The downstream driver also has an unpinned mode for
detecting accidental corruption. Verified deployments supply a pin through
a trusted channel.

The on-disk format has a fixed 64-byte superblock, a canonical table of
numbered inodes and directory entries, and aligned data chunks. The format
supports regular files, directories and symbolic links. The validator checks
metadata ranges, extent coverage, alias consistency and directory topology.
The mount code hashes the encoded manifest before decoding it. A read hashes
the whole chunk before returning bytes and can reuse a bounded cache of
verified chunks. The reference packer normalizes ownership, modes and
timestamps and shares the physical ranges of duplicate chunks.

The filesystem is read-only. The design leaves writable state to an existing
filesystem such as ext2. The driver can be reviewed independently from
changes to syscall filtering, networking and the VirtIO block queue.

## Drawbacks, alternatives and open questions

- Asterinas would own a disk format, a packer and a VFS driver. The expected
  compatibility lifetime of the format should be decided before stabilization.
- An initramfs is a simpler option for small appliances that can load all root
  files at boot. A generic verified block layer would be useful for several
  filesystem types and would give maintainers a different abstraction to
  review. A separate [SquashFS proposal][squashfs] discusses an interoperable
  read-only format for Asterinas roots.
- The reference prototype uses a boot-wide pin. A mount-specific trust
  parameter may be a better fit if multiple verified volumes are needed.
- The OCI container format used by the [upstream PuzzleFS project][oci]
  differs from this linear block format. Naming, how the filesystem is
  enabled, and whether to require a manifest pin for root mounts are open for
  discussion.

## Prototype and verification

The downstream implementation has a [public patch][patch] and
[verification notes][verification]. The Firecracker results used upstream
commit `44ea402b8c98` with the downstream appliance patches. The test booted
the image read-only and rejected a changed executable chunk, a substituted
image and a corrupt manifest. The packer produced identical bytes on repeat
from a fixed input tree.

On upstream base `529e2f8c57e1`, the standalone filesystem patch applies
without the downstream seccomp or VirtIO changes. Thirteen format tests and
three packer tests passed on x86-64 Linux. The format tests include
differential checks of 16,581,375 three-inode graph cases and 28,224 layout
cases against the validator. Kani 0.68.0 verified all six bounded harnesses on the
rebased source, covering the superblock, extent and slice bounds, and
the fixed three-inode model. A guest boot with the rebased code remains
unverified.

The [reference branch][reference] is available for source review. The
[downstream flake][flake] and [Firecracker test runner][runner] describe
how the appliance exercises the image.

[squashfs]: https://github.com/asterinas/asterinas/issues/3647
[oci]: https://github.com/project-machine/puzzlefs#inspecting-a-puzzlefs-image
[patch]: https://github.com/bayfitt/private-reader/blob/a1f5be6c64c89965a3d33322bcf2920e682055da/reader-control-hardening/asterinas-puzzlefs.patch
[verification]: https://github.com/bayfitt/private-reader/blob/a1f5be6c64c89965a3d33322bcf2920e682055da/docs/verification.md
[reference]: https://github.com/bayfitt/asterinas/tree/415d10bcf2aa40a04ba34335a35e3ca22230d770
[flake]: https://github.com/bayfitt/private-reader/blob/a1f5be6c64c89965a3d33322bcf2920e682055da/headscale_mini/flake.nix
[runner]: https://github.com/bayfitt/private-reader/blob/a1f5be6c64c89965a3d33322bcf2920e682055da/headscale_mini/tests/asterinas/puzzle-boot.py
