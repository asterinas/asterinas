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
  version = "20260529";
  src = fetchFromGitHub {
    owner = "linux-test-project";
    repo = "ltp";
    rev = "${version}";
    hash = "sha256-h4cIK0sDbyGiGwvba3jkJ+W28oNzvQAfGu1RbGAFljA=";
  };
  # Backport upstream LTP commit 78e6353fdff6 (merged 2026-10-05, after the
  # 20260930 release) so `epoll_wait04` scales its 1 ms threshold with
  # `LTP_TIMEOUT_MUL`. Remove this patch and guard once LTP is updated past
  # 20260930.
  patches =
    if
      builtins.elem version [
        "20260529"
        "20260930"
      ]
    then
      [ ./0001-epoll_wait04-Use-tst_multiply_timeout.patch ]
    else
      throw (
        "LTP ${version} should already include upstream commit 78e6353fdff6 "
        + "(epoll_wait04: Use tst_multiply_timeout()); remove "
        + "0001-epoll_wait04-Use-tst_multiply_timeout.patch and this guard."
      );
  # Kirk is the official LTP tests executor.
  kirkSrc = fetchFromGitHub {
    owner = "linux-test-project";
    repo = "kirk";
    # Pinned to version v4.1.0, which is the exact version of the kirk
    # submodule specified by the LTP 20260529 release.
    rev = "v4.1.0";
    hash = "sha256-W/6sxdqNACs0yI+g8BLYFdqPzJXA1VHYbUN/YL7kuJE=";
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
    install -m 00444 $src/VERSION $out/Version
    install -m 00755 $src/ver_linux $out/ver_linux
    install -m 00755 $src/IDcheck.sh $out/IDcheck.sh

    runHook postInstall
  '';
}
