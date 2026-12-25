# Development environments

This directory contains the Docker and Nix configurations for Asterinas development.

- [`docker/`](docker/) holds the Dockerfiles of the development images,
  with a README on building and publishing them.
- [`nix/`](nix/) holds the Nix development shell and its packages,
  with a README on maintaining them.
- [`install-aster-nix-pkg`](install-aster-nix-pkg) installs packages from the Nix flake.

The Docker images build on `asterinas/osdk-dev`.
That image also serves other OSDK-based kernels,
so its configuration stays in [osdk/tools/docker](../../osdk/tools/docker/README.md).

Both environments share QEMU, RustSBI, the vDSO files,
and common Rust tools (such as `cargo-binutils`, `mdbook`, and `typos`) from the Nix flake.
When you bump GRUB or edk2 in a Dockerfile, bump the matching Nix package as well.

In the OSDK Docker image, run the shared Rust tools by name,
not by a path under `/root/.cargo/bin`.
The preinstalled copies do not appear in `cargo install --list`,
and `cargo uninstall` cannot remove them.
If you install your own copy, it takes precedence until you uninstall it
(run `hash -r` or open a new shell if an existing Bash session cached the previous path).
The Nix shell prefers its own tools
but still finds other Cargo subcommands such as `cargo osdk`.
