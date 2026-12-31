{ pkgs, ... }:
let
  codex-archive = ../../../../target/codex/codex-nextest-archive.tar.zst;
  has-codex-archive = builtins.pathExists codex-archive;

  codex-release = import ./codex/source.nix;
  codex-source = pkgs.fetchurl { inherit (codex-release) url hash; };

  codex-test-files = pkgs.runCommand "codex-test-files-${codex-release.version}" { } ''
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
      git
      tmux
    ]
    ++ pkgs.lib.optionals has-codex-archive [ codex-test-files ];

  system.activationScripts = pkgs.lib.optionalAttrs has-codex-archive {
    codexTests = ''
      rm -rf /opt/codex-tests
      mkdir -p /opt/codex-tests
      ln -sfT ${codex-test-files}/archive /opt/codex-tests/archive
      ln -sfT ${codex-test-files}/nextest.toml /opt/codex-tests/nextest.toml
      # Tests create temp dirs under the source tree, so it must be writable.
      cp -rT --no-preserve=mode ${codex-test-files}/src /opt/codex-tests/src
    '';
  };
}
