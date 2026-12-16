# Install the bare-metal host

This runbook takes the ASRock Rack W680D4U-2L2T/G5 from the NixOS installer
through verified Secure Boot and tailnet access. Use KVM through the first
Tailscale enrollment, then use SSH for the remaining shell commands.

**Disko erases all seven configured disks.** For an existing installation,
start with [host recovery](host-operations.md#recover-the-host). Before a full
reinstall, secure independent copies of the host signing keys, the Git revision
and the Borg recovery record. Keep installer media and KVM available through
the final boot.

## 1. Boot the installer and check the inventory

In firmware, disable Secure Boot. Choose **USB Device: UEFI OS (AMI Virtual
CDROM0 1.00)** for the current x86_64 NixOS installer attached via virtual media.

```sh
sudo -i
export NIX_CONFIG="experimental-features = nix-command flakes"
git clone https://github.com/NicholasBehr/incus-lab.git /tmp/incus-lab
cd /tmp/incus-lab
```

Select the reviewed Git revision. Compare serials and by-id links against
[the disk inventory](../hosts/incus-lab/disk-inventory.nix). Confirm each of the
four NVMe disks and three HDDs maps to a distinct intended device. Compare
required drivers with the [hardware baseline](../hosts/incus-lab/hardware-configuration.nix)
and verify local prefixes against [the network policy](networking.md).
Configure the [tailnet policy](tailscale.md), including Tailscale SSH for
`admin`, MagicDNS and HTTPS certificates.

```sh
lsblk -o NAME,SIZE,MODEL,SERIAL
ls -l /dev/disk/by-id
nixos-generate-config --show-hardware-config
```

Stop if the hardware or disk identity differs from the reviewed configuration.

## 2. Partition, prepare credentials and install

Type these commands in order. Check each result before continuing. The explicit
`path:` reference works with installer Nix versions whose Git reader rejects
SHA-256 repositories.

```sh
nix run path:$PWD#disko -- --mode destroy,format,mount --flake path:$PWD#incus-lab
findmnt -R /mnt
bash hosts/incus-lab/prepare-install.sh &&
nixos-install --flake path:$PWD#incus-lab --no-root-passwd
```

Disko must mount the target root, `/nix`, `/persist` and all four ESPs below
`/mnt`. The [preparation script](../hosts/incus-lab/prepare-install.sh) checks
those mounts and `fast/host/root@blank`, prompts twice for the local `admin`
password in the installer. It saves the yescrypt hash to
`/mnt/persist/secrets/admin-password` only after both entries match and
prints **Administrator password verified.** A retry prompts you to verify the
saved hash. If verification fails, stay in the installer and retry. If you
need to choose a new password, move the existing hash aside and rerun
preparation. The `admin` password works at the console and for sudo. Root's
password is locked.

The script also creates the key bundle in `/mnt/persist/secureboot` using
the pinned sbctl package. If restoring the old host keys, place the complete
protected bundle there before running the script.

After a successful install, confirm four loaders and healthy pools:

```sh
ls /mnt/boot*/EFI/BOOT/BOOTX64.EFI
zpool status -x
```

Unmount and export cleanly. If any command fails, resolve the busy mount or
pool before rebooting.

```sh
umount -R /mnt && zpool export bulk && zpool export fast && reboot
```

## 3. First NVMe boot and SSH handoff

Keep Secure Boot off. Boot **NVME: UEFI OS (CT2000P3PSSD8)** and log in through
KVM as `admin`. If ZFS fails to import, see
[installer-media recovery](host-operations.md#recover-the-host).

```sh
sudo enroll-service enroll tailscale
```

Open the authorization URL and approve `tag:incus-host` if required. Check
that the machine is named `incus-lab` without a collision suffix and key
expiry is disabled. Then run `sudo reboot`. From an authorized tailnet client,
continue with `ssh admin@incus-lab` or use the full MagicDNS name. Keep KVM
available for firmware setup.

## 4. Enroll the host keys and enable Secure Boot

Before changing firmware, back up the PK, KEK and db private keys and
certificates and the sbctl GUID from the root-only `/persist/secureboot` in a
protected 1Password attachment. Record public certificate fingerprints and
test access to the backup. Keep these keys out of Git, the Nix store and CI,
and keep the production VM signing keypair in a separate backup. The host's
disks are unencrypted, so physical disk access exposes the on-disk signing keys.

1. In firmware, choose **Security → Secure Boot → Key Management** and delete
   **Platform Key (PK) only**. Save and boot the host. Leave dbx intact. The
   firmware's **Clear Secure Boot keys** action also clears dbx.
2. Over SSH, check that `sbctl status` shows **Setup Mode enabled** and record
   the dbx size. The efivarfs file must be larger than its four-byte header.

   ```sh
   sudo sbctl status
   stat -c '%s %n' /sys/firmware/efi/efivars/dbx-*
   ```

3. On this board, KEK and db needed their Linux immutable flags cleared before
   enrollment. Apply the command only to those two variables.

   ```sh
   sudo nix shell nixpkgs#e2fsprogs -c chattr -i \
     /sys/firmware/efi/efivars/KEK-* /sys/firmware/efi/efivars/db-*
   sudo sbctl enroll-keys --microsoft --firmware-builtin
   ls /sys/firmware/efi/efivars/PK-*
   stat -c '%s %n' /sys/firmware/efi/efivars/dbx-*
   ```

   Confirm enrollment succeeded, PK exists and dbx remains populated.
   Verify each ESP is mounted and each fallback loader reports **is signed**.

   ```sh
   for esp in /boot /boot1 /boot2 /boot3; do
     findmnt -M "$esp" &&
       sudo sbctl --disable-landlock verify "$esp/EFI/BOOT/BOOTX64.EFI"
   done
   ```

   Reboot and check that Setup Mode is disabled.
4. In firmware, set **Secure Boot** to **Enabled**. Keep **Secure Boot Mode**
   on **Custom** and **Factory Key Provision** disabled to preserve the
   enrolled keys. Save and boot the NVMe again.

## 5. Verify enforcement and finish setup

```sh
sudo bootctl status
sudo sbctl status
stat -c '%s %n' /sys/firmware/efi/efivars/dbx-*
sudo zpool status -x
sudo incus storage list
```

- `bootctl status` must report **Secure Boot: enabled (user)**. `sbctl status`
  must show **Secure Boot enabled** and **Setup Mode disabled**.
  [Lanzaboote enrollment guide](https://github.com/nix-community/lanzaboote/blob/v1.2.0/docs/getting-started/enable-secure-boot.md)
- Confirm the dbx file still contains a revocation list. In a broad
  `sudo sbctl verify`, standalone Lanzaboote kernel payloads can appear unsigned
  because the signed EFI stub verifies their hashes.
  [Lanzaboote verification guide](https://github.com/nix-community/lanzaboote/blob/v1.2.0/docs/getting-started/prepare-your-system.md)
- Check that both Incus storage pools are present. Create a test marker under
  `/root` and a persistent marker in `/home/admin`, reboot, and verify only the
  latter remains. Confirm the tailnet identity survives the reboot.
- Test firmware fallback from each ESP and with one NVMe absent during a
  planned maintenance window. Power off before removing a drive.

Finish [Incus management access](tailscale.md#incus-management) and check the
[network acceptance steps](networking.md#acceptance). Enroll Borg before
relying on service backups and GitHub before artifact imports. See
[backup setup](backup.md#credential-enrollment) and
[guest deployment](deployment.md#prepare-the-host-once).
