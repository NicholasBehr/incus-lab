# Physical inventory only. The layout is shared with the VM test configuration.
import ../../modules/nixos/storage/zfs-layout.nix {
  nvmeIds = [
    "/dev/disk/by-id/nvme-CT2000P3PSSD8_2339E8794C2C"
    "/dev/disk/by-id/nvme-CT2000P3PSSD8_2414E8A3D454"
    "/dev/disk/by-id/nvme-CT2000P3PSSD8_2414E8A450A5"
    "/dev/disk/by-id/nvme-CT2000P3PSSD8_2436E98ABA2F"
  ];
  hddIds = [
    "/dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM0ZXRPT"
    "/dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM1879GT"
    "/dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM18T80T"
  ];
}
