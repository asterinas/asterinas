{ pkgs, ... }:
let
  codex-archive = ../../../../target/codex/codex-nextest-archive.tar.zst;
  has-codex-archive = builtins.pathExists codex-archive;

  codex-source = pkgs.fetchurl {
    inherit (import ./codex/source.nix) url hash;
  };

  codex-test-files = pkgs.runCommand "codex-test-files-0.166.0" { } ''
    mkdir -p "$out/archive" "$out/src"
    ${pkgs.zstd}/bin/zstd -dc "${codex-archive}" \
      | ${pkgs.gnutar}/bin/tar -x -C "$out/archive"
    ${pkgs.gnutar}/bin/tar -xzf "${codex-source}" -C "$out/src" --strip-components=1
    cat > "$out/nextest.toml" <<'EOF'
    [store]
    dir = "/tmp/codex-nextest-store"
    EOF
  '';
in
{
  environment.systemPackages =
    with pkgs;
    [
      cargo
      cargo-nextest
      python3
      libcap
      alsa-lib
      openssl
      ripgrep
      bubblewrap
    ]
    ++ pkgs.lib.optionals has-codex-archive [ codex-test-files ];

  system.activationScripts = pkgs.lib.optionalAttrs has-codex-archive {
    codexTests = ''
      mkdir -p /opt
      ln -sfT ${codex-test-files} /opt/codex-tests
    '';
  };
}
