# Shared dependency pins

Every host, service container and test guest uses the same NixOS 26.11 input and
package overlay. `flake.lock` fixes all inputs to exact revisions. The separate
`nixpkgs-apps` snapshot supplies released GitHub CLI, Tailscale, Redis and Home Assistant
packages that are newer than the stable OS collection, including their matching
dependencies. `lib/package-updates.nix` applies these selections everywhere.

| Component | Version |
| --- | --- |
| T3 Code | 0.1.16 |
| Codex CLI | 0.177.4 |
| Home Assistant | 2026.12.2 |
| Paperless-ngx | 3.6.0 |
| PostgreSQL | 19.0 |
| Redis | 8.12.2 |
| Apache Tika | 4.3.0 |
| Gotenberg | 9.13.1 |
| Tailscale | 1.106.5 |
| GitHub CLI | 2.107.0 |
| Git | 2.56.1 |
| Go | 1.27.5 |
| Rust | 1.100.1 |
| Incus | 7.7.0 |
| Borg | 1.4.5 |
| ZFS | 2.4.5 |

Rust uses the shared rust-overlay input. `rustToolchain` supplies the developer
tools, and `serviceRustPlatform` builds this repository's Rust CLIs. Nixpkgs' own
Rust packages retain their coordinated toolchain and cache compatibility. Go's
patch release and Gotenberg's source/vendor hashes are selected in the overlay.
T3, Codex, Tika and Paperless releases have explicit source hashes in their guest
package definitions. Paperless retains the release's exact Python lockfile.

To refresh, update the flake inputs, check upstream stable releases, then adjust
explicit versions and hashes. Evaluate and build affected guest assertions,
application packages and images separately. The shared container image builder
streams each closure through single-threaded xz to fit the development guest's
memory budget. Build large targets sequentially with one job and one core.
