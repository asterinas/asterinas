{
  stdenvNoCC,
  pkgsBuildBuild,
  initramfs,
  ext4Features,
}:
stdenvNoCC.mkDerivation {
  name = "rootfs-image";
  inherit ext4Features;
  nativeBuildInputs = with pkgsBuildBuild; [ e2fsprogs ];
  buildCommand = ''
    truncate -s 256M "$out"
    mkfs.ext4 -b 4096 -I 256 -O "$ext4Features" -d ${initramfs} -F "$out"
  '';
}
