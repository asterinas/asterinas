{
  stdenv,
  fetchFromGitHub,
  hostPlatform,
  libcap,
  pkgsBuildBuild,
  python3Minimal,
}:
stdenv.mkDerivation rec {
  pname = "ltp";
  version = "20260930-unstable-2026-12-11";
  src = fetchFromGitHub {
    owner = "linux-test-project";
    repo = "ltp";
    rev = "cad6177fa4557c2eefbc9c2bb554ded4d3fb8c02";
    hash = "sha256-JCsvbWKnJRPNsaxqNp3z0/3jaGApxBtDPB6yI/yQ2Pk=";
  };
  # Kirk is the official LTP tests executor.
  kirkSrc = fetchFromGitHub {
    owner = "linux-test-project";
    repo = "kirk";
    # Match the tools/kirk/kirk-src submodule in the current LTP revision.
    rev = "v4.2.0-fixed";
    hash = "sha256-0/73Ij1R6GZN8StCrUsY+3WT3XYph+fbByWNydUpD48=";
  };

  # Clear `CFLAGS` and `DEBUG_CFLAGS` to prevent `-g` from being automatically added.
  CFLAGS = "";
  DEBUG_CFLAGS = "";
  dontPatchShebangs = true;
  enableParallelBuilding = true;
  nativeBuildInputs = with pkgsBuildBuild; [
    automake
    autoconf
    libtool
    gnum4
    makeWrapper
    pkg-config
  ];
  buildInputs = [ libcap ];
  configurePhase = ''
    runHook preConfigure

    make autotools
    ./configure --host ${hostPlatform.system} --prefix=$out

    runHook postConfigure
  '';
  buildPhase = ''
    runHook preBuild

    make -C testcases/kernel
    make -C testcases/lib
    make -C runtest

    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall

    make -C testcases/kernel install
    make -C testcases/lib install
    make -C runtest install

    cp -r ${kirkSrc}/libkirk $out/libkirk
    install -m 00755 ${kirkSrc}/kirk $out/kirk
    substituteInPlace $out/kirk \
      --replace-fail '#!/usr/bin/env python3' '#!${python3Minimal}/bin/python3'
    echo "${version}" > $out/Version
    install -m 00755 $src/ver_linux $out/ver_linux
    install -m 00755 $src/IDcheck.sh $out/IDcheck.sh

    runHook postInstall
  '';
}
