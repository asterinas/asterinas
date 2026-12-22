{
  lib,
  pkgs,
  stdenvNoCC,
  writeClosure,
  busybox,
  benchmark,
  conformance,
  regression,
  dnsServer,
}:
let
  boot_hello = builtins.path { path = ./../src/boot_hello.sh; };
  init = builtins.path { path = ./../src/init; };
  etc = lib.fileset.toSource {
    root = ./../etc;
    fileset = ./../etc;
  };
  resolv_conf = pkgs.callPackage ./resolv_conf.nix { dnsServer = dnsServer; };
  # LTP's squashfs01 test builds a squashfs image inside the guest, so the guest
  # needs mksquashfs. Only the LTP suite pays for it.
  squashfs_tools =
    if conformance != null && conformance.testSuite == "ltp" then pkgs.squashfsTools else null;
  # Whether the initramfs should include evtest, a common tool to debug input devices (`/dev/input/eventX`)
  is_evtest_included = false;

  all_pkgs = [
    busybox
    etc
    resolv_conf
  ]
  ++ lib.optionals (benchmark != null) [ benchmark.package ]
  ++ lib.optionals (conformance != null) [ conformance.package ]
  ++ lib.optionals (squashfs_tools != null) [ squashfs_tools ]
  ++ lib.optionals (regression != null) [ regression.package ]
  ++ lib.optionals is_evtest_included [ pkgs.evtest ];
in
stdenvNoCC.mkDerivation {
  name = "initramfs";
  buildCommand = ''
    mkdir -p $out/{dev,etc,root,usr,opt,tmp,var,proc,sys}
    mkdir -p $out/{benchmark,test,ext2,exfat,nvme}
    mkdir -p $out/usr/{bin,sbin,lib,lib64,local}
    ln -sfn usr/bin $out/bin
    ln -sfn usr/sbin $out/sbin
    ln -sfn usr/lib $out/lib
    ln -sfn usr/lib64 $out/lib64
    ${lib.optionalString (squashfs_tools != null) ''
      cp ${squashfs_tools}/bin/mksquashfs $out/bin/
    ''}
    cp -r ${busybox}/bin/* $out/bin/
    ${lib.optionalString is_evtest_included ''
      cp -r ${pkgs.evtest}/bin/* $out/bin/
    ''}

    cp ${boot_hello} $out/test/boot_hello.sh
    cp ${init} $out/init

    cp -r ${etc}/* $out/etc/

    cp ${resolv_conf}/resolv.conf $out/etc/

    ${lib.optionalString (regression != null) ''
      cp -r ${regression.package}/* $out/test/
    ''}

    ${lib.optionalString (benchmark != null) ''
      cp -r "${benchmark.package}"/* $out/benchmark/
    ''}

    ${lib.optionalString (conformance != null) ''
      cp -r "${conformance.package}"/* $out/
    ''}

    # Use `writeClosure` to retrieve all dependencies of the specified packages.
    # This will generate a text file containing the complete closure of the packages,
    # including the packages themselves.
    # The output of `writeClosure` is equivalent to `nix-store -q --requisites`.
    mkdir -p $out/nix/store
    pkg_path=${lib.strings.concatStringsSep ":" all_pkgs}
    while IFS= read -r dep_path; do
      if [[ "$pkg_path" == *"$dep_path"* ]]; then
        continue
      fi
      cp -r $dep_path $out/nix/store/
    done < ${writeClosure all_pkgs}
  '';
}
