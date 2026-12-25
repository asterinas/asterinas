# SPDX-License-Identifier: MPL-2.0

{
  lib,
  stdenvNoCC,
  pkgs,
  conformanceSrc,
  hostPreparation ? false,
}:

let
  erofsRevision = "aaa2ee970b59b1f95533f558037cc5b4be66d01c";

  erofsSource = pkgs.applyPatches {
    name = "erofs-utils-experimental-tests";
    src = pkgs.fetchFromGitHub {
      owner = "erofs";
      repo = "erofs-utils";
      rev = erofsRevision;
      hash = "sha256-XVC506elhyX/6E/zrNzrDnbsIiq7Jg+Qel//A5gwzOs=";
    };
    patches = [
      ./block-device-adaptations.patch
      ./external-fssum.patch
      ./host-prepare-phases.patch
    ];
  };

  erofsUtils = (pkgs.erofs-utils.override { fuseSupport = hostPreparation; }).overrideAttrs (old: {
    version = "1.9.4-g${builtins.substring 0 8 erofsRevision}";
    src = erofsSource;
    postInstall = (old.postInstall or "") + ''
      install -Dm755 tests/src/fssum $out/libexec/fssum
    '';
  });

  runtimeDeps =
    with pkgs;
    [
      coreutils
      gnutar
      bash
      gnugrep
      gnused
      gawk
      util-linux
      attr
    ]
    ++ lib.optionals hostPreparation [
      findutils
      fuse
    ];

  sbinDeps = with pkgs; [
    util-linux
  ];

  runtimePath =
    lib.makeBinPath runtimeDeps
    + ":"
    + lib.concatMapStringsSep ":" (package: "${package}/sbin") sbinDeps
    + ":/bin:/usr/bin:/sbin:/usr/sbin";

  entryScript = if hostPreparation then "prepare.sh" else "run_erofs.sh";
in
stdenvNoCC.mkDerivation {
  name = if hostPreparation then "erofs-conformance-host" else "erofs-conformance";

  buildCommand = ''
    mkdir -p $out/erofs/upstream
    ${
      if hostPreparation then
        ''
          cp -r ${erofsSource}/. $out/erofs/upstream/
        ''
      else
        ''
          cp -r ${erofsSource}/tests ${erofsSource}/LICENSES $out/erofs/upstream/
          cp ${erofsSource}/COPYING $out/erofs/upstream/
        ''
    }
    chmod -R u+w $out/erofs
    find $out/erofs -name '*.orig' -delete

    install -Dm755 ${erofsUtils}/libexec/fssum $out/erofs/bin/fssum
    ${lib.optionalString hostPreparation ''
      cp -r ${erofsUtils}/bin/. $out/erofs/bin/
    ''}

    for script in common.sh phase.sh ${entryScript}; do
      cp ${conformanceSrc}/erofs/$script $out/erofs/
    done
    substituteInPlace $out/erofs/common.sh \
      --replace-fail '__RUNTIME_PATH__' '${runtimePath}'
    chmod +x $out/erofs/${entryScript}
    cp ${conformanceSrc}/erofs/run.list $out/erofs/
  '';
}
