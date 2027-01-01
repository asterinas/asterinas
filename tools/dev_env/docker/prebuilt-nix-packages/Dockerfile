# SPDX-License-Identifier: MPL-2.0

# This Docker image adds Nix utilities and prebuilt test packages on top of
# the OSDK development Docker image.

ARG BASE_VERSION
FROM asterinas/osdk-dev:${BASE_VERSION} AS build-base

SHELL ["/bin/bash", "-c"]

ARG DEBIAN_FRONTEND=noninteractive

COPY flake.lock /tmp/asterinas/
COPY distro/nixpkgs.nix /tmp/asterinas/distro/nixpkgs.nix

# Pin the `nixpkgs` source locked by `flake.lock` and install Nix utilities.
#
# - The named `aster-nixpkgs` root keeps the source alive for `<nixpkgs>` lookups across garbage collection.
# - Turning off `keep-derivations` for this single GC drops build-only `.drv` files from the layer.
RUN --mount=type=cache,target=/root/.cache/nix \
    nixpkgs_path="$(nix-instantiate --eval --strict --raw --read-write-mode --expr \
        'toString (import /tmp/asterinas/distro/nixpkgs.nix {}).path')" \
    && ln -sfn "${nixpkgs_path}" /nix/var/nix/gcroots/aster-nixpkgs \
    && printf 'nix-path = nixpkgs=%s\n' "${nixpkgs_path}" >> /etc/nix/nix.conf \
    # Install Nix utilities
    && nix-env -f /tmp/asterinas/distro/nixpkgs.nix -iA nixfmt nixos-install-tools cachix \
    && rm -f /nix/var/nix/gcroots/auto/* \
    && nix-collect-garbage -d --option keep-derivations false

#= Build Nix packages ======================================================

COPY test/initramfs /tmp/asterinas/test/initramfs
COPY flake.nix /tmp/asterinas/
WORKDIR /tmp/asterinas/test/initramfs

# Build aarch64 packages
RUN --mount=type=cache,target=/root/.cache/nix \
    make aarch64_pkgs VERBOSE=0 \
    && make nix_gc

# Build riscv64 packages
RUN --mount=type=cache,target=/root/.cache/nix \
    make riscv64_pkgs VERBOSE=0 \
    && make nix_gc

# Build loongarch64 packages
RUN make loongarch64_pkgs VERBOSE=0 \
    && make nix_gc

# Build x86_64 packages
RUN --mount=type=cache,target=/root/.cache/nix \
    make x86_64_pkgs VERBOSE=0 \
    && make nix_gc

# Install host required packages
RUN --mount=type=cache,target=/root/.cache/nix \
    make install_host_pkgs \
    && make nix_gc

# Build initramfs packages to accelerate CI workflows
#
# It could also cache `stdenvNoCC`, a fundamental and predefined build environment.
# Therefore, `make nix_gc` MUST NOT be run after this.
RUN --mount=type=cache,target=/root/.cache/nix \
    make initramfs_pkgs VERBOSE=0

# Clean source files
RUN rm -rf /tmp/asterinas

VOLUME [ "/root/asterinas" ]

WORKDIR /root/asterinas
