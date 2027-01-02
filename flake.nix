# SPDX-License-Identifier: MPL-2.0
{
  description = "Asterinas development environment";

  nixConfig = {
    extra-substituters = [
      "https://aster-nixos-release.cachix.org"
      "https://aster-nixos-dev.cachix.org"
    ];
    extra-trusted-public-keys = [
      "aster-nixos-release.cachix.org-1:xB6U/f5ck5vGDJZ04kPp3zGpZ4Nro9X4+TSSMAETVFE="
      "aster-nixos-dev.cachix.org-1:xrCbE2flfliFTQCY/2HeJoT2tCO+5kMTZeLIUH9lnIA="
    ];
  };

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    # Nixpkgs revision providing `typos` 1.39.0.
    nixpkgs-typos.url = "github:NixOS/nixpkgs/c5ae371f1a6a7fd27823bc500d9390b38c05fa55";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-typos,
      rust-overlay,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      # Override pinned host tools in `pkgsFor` (not `overlays.default`) so both
      # `devShells` and `nix build .#<tool>` resolve the same package set without
      # changing external overlay consumers.
      pkgsFor = nixpkgs.lib.genAttrs systems (
        system:
        import nixpkgs {
          inherit system;
          overlays = [
            self.overlays.default
            (_: _: {
              # Pin `typos` to 1.39.0 because the newer version in `nixpkgs` reports
              # false positives on valid repo identifiers (such as `msg_controllen` and `CMO`).
              typos = nixpkgs-typos.legacyPackages.${system}.typos;
            })
          ];
        }
      );
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f pkgsFor.${system});
    in
    {
      # rust-overlay is composed in so the overlay is usable on its own.
      overlays.default = nixpkgs.lib.composeExtensions (import rust-overlay) (
        import ./tools/dev_env/nix/overlay.nix
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.callPackage ./tools/dev_env/nix/devshell.nix { };
      });

      packages = forAllSystems (pkgs: {
        qemu = pkgs.asterinas-qemu;
        grub = pkgs.asterinas-grub;
        ovmf = pkgs.asterinas-ovmf;
        rustsbi = pkgs.asterinas-rustsbi;
        vdso = pkgs.asterinas-vdso;

        gvisor-syscall-tests = pkgs.pkgsCross.gnu64.callPackage ./test/initramfs/nix/conformance/gvisor { };
      });

      # Expose the shared package set so `nix build .#<tool>` (used by the OSDK image)
      # resolves tools from the same pinned set as `devShells`.
      legacyPackages = pkgsFor;
    };
}
