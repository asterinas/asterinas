# SPDX-License-Identifier: MPL-2.0

# This Docker image adds Nix utilities and prebuilt test packages on top of
# the OSDK development Docker image.

ARG BASE_VERSION
FROM asterinas/osdk-dev:${BASE_VERSION} AS build-base

SHELL ["/bin/bash", "-c"]

ARG DEBIAN_FRONTEND=noninteractive

# Install Nix utilities.
RUN nix-env -iA nixpkgs.nixfmt \
    && nix-env -iA nixpkgs.nixos-install-tools \
    && nix-env -iA cachix -f https://cachix.org/api/v1/install \
    && rm -f /nix/var/nix/gcroots/auto/* \
    && nix-collect-garbage -d

#= Build Nix packages ======================================================

COPY test/initramfs /tmp/asterinas/test/initramfs
COPY distro/nixpkgs.nix /tmp/asterinas/distro/nixpkgs.nix
COPY flake.nix flake.lock /tmp/asterinas/
WORKDIR /tmp/asterinas/test/initramfs

# Build aarch64 packages
RUN make aarch64_pkgs VERBOSE=0 \
    && make nix_gc

# Build riscv64 packages
RUN make riscv64_pkgs VERBOSE=0 \
    && make nix_gc

# Build loongarch64 packages
RUN make loongarch64_pkgs VERBOSE=0 \
    && make nix_gc

# Build x86_64 packages
RUN make x86_64_pkgs VERBOSE=0 \
    && make nix_gc

# Install host required packages
RUN make install_host_pkgs \
    && make nix_gc

# Build initramfs packages to accelerate CI workflows
#
# It could also cache `stdenvNoCC`, a fundamental and predefined build environment.
# Therefore, `make nix_gc` MUST NOT be run after this.
RUN make initramfs_pkgs VERBOSE=0

# Clean source files
RUN rm -rf /tmp/asterinas

VOLUME [ "/root/asterinas" ]

WORKDIR /root/asterinas
