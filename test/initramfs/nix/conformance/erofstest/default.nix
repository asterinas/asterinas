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

  erofsUtils = (pkgs.erofs-utils.override { fuseSupport = false; }).overrideAttrs (old: {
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
    ];

  sbinDeps = with pkgs; [
    util-linux
  ];

  runtimePath =
    lib.makeBinPath runtimeDeps
    + ":"
    + lib.concatMapStringsSep ":" (package: "${package}/sbin") sbinDeps
    + ":/bin:/usr/bin:/sbin:/usr/sbin";

  entryScript = if hostPreparation then "prepare.sh" else "run_erofstest.sh";
in
stdenvNoCC.mkDerivation {
  name = if hostPreparation then "erofstest-conformance-host" else "erofstest-conformance";

  buildCommand = ''
    mkdir -p $out/erofstest/upstream
    ${
      if hostPreparation then
        ''
          cp -r ${erofsSource}/. $out/erofstest/upstream/
        ''
      else
        ''
          cp -r ${erofsSource}/tests ${erofsSource}/LICENSES $out/erofstest/upstream/
          cp ${erofsSource}/COPYING $out/erofstest/upstream/
        ''
    }
    chmod -R u+w $out/erofstest
    find $out/erofstest -name '*.orig' -delete

    install -Dm755 ${erofsUtils}/libexec/fssum $out/erofstest/bin/fssum
    ${lib.optionalString hostPreparation ''
      cp -r ${erofsUtils}/bin/. $out/erofstest/bin/
    ''}

    for script in common.sh phase.sh ${entryScript}; do
      cp ${conformanceSrc}/erofstest/$script $out/erofstest/
    done
    substituteInPlace $out/erofstest/common.sh \
      --replace-fail '__RUNTIME_PATH__' '${runtimePath}'
    chmod +x $out/erofstest/${entryScript}
    cp ${conformanceSrc}/erofstest/run.list $out/erofstest/
  '';
}
