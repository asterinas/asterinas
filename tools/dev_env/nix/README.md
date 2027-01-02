# Maintaining the Nix Development Environment

This document is for developers who edit the Nix files in this directory.
If you only want to use the shell, read
[Using Nix for Development](../../../book/src/kernel/nix-development.md) instead.

## File organization

- The root [`flake.nix`](../../../flake.nix) declares the inputs
  and exports the development shells, boot-stack packages, vDSO files,
  and the shared package set (`legacyPackages`) for `x86_64-linux` and `aarch64-linux`.
- [`overlay.nix`](overlay.nix) assembles the Rust toolchain, the vDSO source,
  and the project-specific packages into a nixpkgs overlay.
- [`devshell.nix`](devshell.nix) selects the host tools
  and sets the environment variables of the shell.
- [`packages/`](packages/) contains the definitions of QEMU, GRUB, OVMF, and RustSBI.
- The test suites are packaged under [`test/initramfs/nix`](../../../test/initramfs/nix), not here.
  The shell only provides the `nix` command that the existing Make targets use to build them.

The definitions under `packages/` select the QEMU, GRUB, OVMF, and RustSBI versions used for development
and adjust nixpkgs' patches and build settings where needed.
Comments in each package definition explain its deviations from nixpkgs.

The shell sets `GRUB_MKRESCUE` to its packaged GRUB executable
so that the `iso` and `nixos` targets do not depend on `/usr/bin/grub-mkrescue`.
It also sets `RUSTSBI_DIR` to the directory containing `rustsbi-prototyper-dynamic.bin`,
unless the caller already set it.

The host-side clients of the network benchmarks come from
[`test/initramfs/nix`](../../../test/initramfs/nix/default.nix),
the definitions that the Docker image installs with `make install_host_pkgs`.

## Dependency versions

The Rust toolchain is read from [`rust-toolchain.toml`](../../../rust-toolchain.toml),
and the shell adds `rust-analyzer` from the same nightly.
RustSBI uses the `rust-toolchain.toml` in its pinned upstream source.
Read each toolchain from its source file rather than duplicating the version in Nix expressions.

The GRUB version and the edk2 release used to build OVMF follow the
[OSDK Dockerfile](../../../osdk/tools/docker/Dockerfile).
When you bump one of these dependencies in that Dockerfile,
bump its Nix counterpart in the same change.
Nothing in CI compares the two yet, so a Dockerfile-only bump passes unnoticed.
Until such a check exists, verify the pins by hand.
If you do not have Nix installed,
update the version or revision, set the `hash` to an empty string,
and let the [Test Nix flake workflow](../../../.github/workflows/test_nix_flake.yml) run.
That first run is expected to fail with a hash mismatch.
The error prints the real hash after `got:`, so copy that value into the file.
The workflow then rebuilds the packages and boots the kernel from them.

QEMU ([`packages/qemu.nix`](packages/qemu.nix)), RustSBI ([`packages/rustsbi.nix`](packages/rustsbi.nix)), and the vDSO files (`asterinas-vdso` in [`overlay.nix`](overlay.nix)) are shared with the Docker images.
Update the version or revision and hash in Nix, verify with `nix build .#qemu`, `nix build .#rustsbi`, or `nix build .#vdso`,
and rebuild the Docker image chain.

To update the main nixpkgs source, run `nix flake update nixpkgs` from the repository root,
either on a host with Nix installed or inside the project development container.
The development shell and Make-based builds both read this source from `flake.lock`.
Review the lock diff, then run the validation commands below.
If Nix reports that `nix-command` or `flakes` is disabled,
add `--extra-experimental-features 'nix-command flakes'` to the command.

The development Docker images bake in the `flake.lock` revision of `nixpkgs` at build time
instead of configuring `nix-channel` subscriptions.
Updating `flake.lock` does not change the revision pinned in published Docker images,
so rebuild the Docker image chain to pick up the new revision.
The "Check nixpkgs source" step in the
[Test Nix flake workflow](../../../.github/workflows/test_nix_flake.yml)
fails if [`distro/nixpkgs.nix`](../../../distro/nixpkgs.nix) resolves to a different source than the flake.

`--override-input` changes only what the flake sees.
Make-based builds read `flake.lock` directly,
so update the lock itself to test a nixpkgs change across all entry points.

The OSDK Docker image and the development shell share the versions of
`cargo-binutils`, `cargo-expand`, `cargo-udeps`, `lychee`, `mdbook`, `mdbook-mermaid`, and `typos`,
while maintaining their own tool lists.
Unpinned tools follow the main `nixpkgs` input.
To pin a host tool for both environments, override it in `pkgsFor` in [`flake.nix`](../../../flake.nix);
keep the override out of `overlays.default` so it does not affect external users of the overlay,
and remove the override to follow the main input again.
Rebuild the Docker image chain after adding, changing, or removing a pin.

Both environments pin `typos` to 1.39.0 through the `nixpkgs-typos` input,
because the newer version in the main `nixpkgs` input reports false positives
on valid repository identifiers (such as `msg_controllen` and `CMO`).
To update `typos`, change the `nixpkgs-typos` revision in [`flake.nix`](../../../flake.nix)
and run `nix flake update nixpkgs-typos`.
Once the main input's `typos` passes on this repository (either upstream or via `.typos.toml`),
remove `nixpkgs-typos` and its `typos` override in `pkgsFor` and run `nix flake lock`.

The shell omits klint, because no build or check target invokes it.

## Docker builds

The [OSDK Docker image](../../../osdk/tools/docker/Dockerfile) installs Nix with flakes enabled,
copies the flake files into `/usr/local/share/aster-nix`,
and links [`install-aster-nix-pkg`](../install-aster-nix-pkg) into `/usr/local/bin`.
Downstream Dockerfiles and container shells can run
`install-aster-nix-pkg [--gc] <package> <dest>`
to install packages accepted by `nix build .#<package>`
(such as `qemu`, `vdso`, or `cargo-binutils`) from that image copy;
packages that depend on repository files omitted from the image
(such as `gvisor-syscall-tests`) are unavailable.
The script pins each output under `/nix/var/nix/gcroots/` and links `<dest>` to it
without modifying `PATH`;
for CLI tools, link `<dest>/bin/*` into `/usr/local/bin` as the OSDK Dockerfile does.

The [prebuilt Nix packages Docker image](../docker/prebuilt-nix-packages/Dockerfile)
pins the locked `nixpkgs` source at `/nix/var/nix/gcroots/aster-nixpkgs`
and configures `nix-path` in `/etc/nix/nix.conf` for `<nixpkgs>` lookups.

Preserve those named roots under `/nix/var/nix/gcroots/`
when changing cleanup steps in the prebuilt Nix packages Docker image,
which removes automatic roots before building the test packages.
Do not run garbage collection after the final `initramfs_pkgs` build
or in downstream Dockerfiles.
That build leaves unrooted dependencies such as `stdenvNoCC` in the store for CI.

## Validation

From the repository root, evaluate every exported system without touching the lock file:

```bash
nix flake check --no-build --all-systems --no-update-lock-file
```

When you change a package definition, build the boot-stack packages:

```bash
nix build .#qemu .#grub .#ovmf .#rustsbi
```

Then reproduce the CI checks, which run the shell with a stripped-down host environment:

```bash
nix develop --ignore-environment --keep HOME --command make check
nix develop --ignore-environment --keep HOME --command make run_kernel AUTO_TEST=boot
```

CI runs the two commands above on an ARM64 runner as well,
with `ENABLE_KVM=0` because the x86-64 kernel runs under TCG there.

To check the formatting of the Nix files alone, pass their paths to the shared formatter script:

```bash
./tools/nixfmt.sh --check flake.nix tools/dev_env/nix
```
