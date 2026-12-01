# Host Secure Boot and recovery

The host uses Lanzaboote to sign the bootloader and boot generations. It installs
on all four ESPs and refuses an update if any ESP is not mounted from its
expected device. Each ESP remains independently bootable, subject to firmware
behavior. The firmware must independently be configured to trust the host public
keys and enforce Secure Boot; building this configuration does not enroll keys.

## Keys and backups

Use a dedicated host key hierarchy, separate from the production VM signing
keypair. Back up the production VM private key and certificate in 1Password
separately from the host key hierarchy. Disposable test VMs use temporary test
keys generated for each test; those keys do not need a long-term backup.
The host key bundle lives in `/persist/secureboot` and must not enter Git, the
Nix store, build artifacts or CI logs. Maintain a protected offline backup of
all PK, KEK and db private keys, certificates and the sbctl GUID; 1Password can
store a protected backup, subject to your account's recovery policy. Routine
host signing needs access to the db private key. Keep enrollment keys protected
and do not put host keys in CI. Back up the public certificates and record their
fingerprints and the recovery procedure separately. Test recovery before relying
on the backup. This host has no disk encryption.

For a new installation, prepare keys in the installer **after** Disko mounts
`/mnt/persist` and before `nixos-install`. Use sbctl from the pinned NixOS
package set and a temporary root-only configuration pointing `keydir` to
`/mnt/persist/secureboot/keys` and `guid` to `/mnt/persist/secureboot/GUID`.
Run `sbctl --config <temporary-config> create-keys`; keep the configuration and
keys private. Verify the resulting `keys/db/db.key` and `keys/db/db.pem` exist
before continuing. Do not regenerate keys on an installed host. Once the host
configuration is active, Lanzaboote supplies sbctl's configuration for the
persistent bundle.

Initial installation can proceed with Secure Boot disabled. After the signed
boot chain and its backups have been verified, use the machine's UEFI setup and
sbctl enrollment procedure to enroll the host public keys and enable Secure
Boot. Preserve vendor keys required for firmware and Option ROMs, and retain
and update the dbx revocation database. These firmware-specific steps must be
performed at the physical machine with recovery media available. Verify
`bootctl status` reports Secure Boot enabled and `sbctl verify` reports the
boot artifacts signed. Test all four ESPs and a missing-disk boot on actual
hardware. Firmware enrollment and physical fallback are not automated by CI.

See the upstream [Lanzaboote setup](https://github.com/nix-community/lanzaboote/blob/v1.2.0/docs/getting-started/prepare-your-system.md)
and [enrollment guide](https://github.com/nix-community/lanzaboote/blob/v1.2.0/docs/getting-started/enable-secure-boot.md).
