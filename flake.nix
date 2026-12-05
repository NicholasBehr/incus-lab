{
  description = "incus-lab host configuration and validation";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    # T3 v0.1.13 requires Codex >= 0.159; the OS pin ships 0.146.
    codexPkgs.url = "github:NixOS/nixpkgs/c555305170f8bdcc9d420912c04cdf3d6d61d08c";
    lanzaboote = {
      url = "github:nix-community/lanzaboote/v1.2.0";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    disko = {
      url = "github:nix-community/disko";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    impermanence = {
      url = "github:nix-community/impermanence";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      codexPkgs,
      lanzaboote,
      disko,
      impermanence,
    }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      storageTest = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          disko.nixosModules.disko
          ./tests/vm-storage.nix
        ];
      };
      vmHost = hosts.incus-lab.extendModules {
        modules = [ ./tests/vm-host.nix ];
      };
      t3Guest = nixpkgs.lib.nixosSystem {
        inherit system;
        specialArgs.codex = codexPkgs.legacyPackages.${system}.codex;
        modules = [
          ./guests/t3
          (
            {
              config,
              lib,
              pkgs,
              modulesPath,
              ...
            }:
            {
              imports = [ (modulesPath + "/virtualisation/incus-virtual-machine.nix") ];
              # The image installer copies the complete closure into an inner
              # tmpfs VM; its 1 GiB default is too small for T3 and Codex.
              system.build.qemuImage = lib.mkForce (
                import (modulesPath + "/../lib/make-disk-image.nix") {
                  inherit pkgs lib config;
                  partitionTableType = "efi";
                  format = "qcow2-compressed";
                  copyChannel = false;
                  memSize = 4096;
                  additionalSpace = "4G";
                }
              );
            }
          )
        ];
      };
      hosts.incus-lab = nixpkgs.lib.nixosSystem {
        inherit system;
        specialArgs = { inherit lanzaboote; };
        modules = [
          disko.nixosModules.disko
          impermanence.nixosModules.impermanence
          lanzaboote.nixosModules.lanzaboote
          ./hosts/incus-lab
        ];
      };
    in
    {
      nixosConfigurations = hosts // {
        t3 = t3Guest;
      };

      formatter.${system} = pkgs.nixfmt;
      packages.${system} = {
        disko = disko.packages.${system}.disko;
        inherit (pkgs) sbctl;
        vm-disko = storageTest.config.system.build.diskoScript;
        vm-system = vmHost.config.system.build.toplevel;
        vm-uki = vmHost.config.system.build.uki;
        vm-boot-tools = pkgs.symlinkJoin {
          name = "vm-boot-tools";
          paths = [
            pkgs.sbctl
            pkgs.sbsigntool
            pkgs.openssl
          ];
        };
        vm-efi-tools = pkgs.python3.withPackages (p: [
          p.pefile
          p.virt-firmware
        ]);
        t3-vm = pkgs.runCommand "t3-incus-image" { } ''
          mkdir -p "$out"
          ln -s ${t3Guest.config.system.build.qemuImage}/*.qcow2 "$out/root.qcow2"
          ln -s ${t3Guest.config.system.build.metadata}/tarball/*.tar.xz "$out/metadata.tar.xz"
        '';
      };

      devShells.${system}.default = pkgs.mkShellNoCC {
        packages = with pkgs; [
          nixfmt
          deadnix
          statix
          shellcheck
        ];
      };

      checks.${system} = {
        t3-vm = t3Guest.config.system.build.toplevel;
        network-policy = import ./tests/network-policy.nix { inherit pkgs; };
        incus-management = import ./tests/incus-management.nix { inherit pkgs; };
        workflows = pkgs.runCommand "workflow-analysis" { nativeBuildInputs = [ pkgs.actionlint ]; } ''
          actionlint ${self}/.github/workflows/*.yml
          touch "$out"
        '';
        storage-layout =
          assert import ./tests/storage-layout.nix { inherit (nixpkgs) lib; };
          pkgs.runCommand "storage-layout" { } "touch $out";
        formatting = pkgs.runCommand "nix-formatting" { nativeBuildInputs = [ pkgs.nixfmt ]; } ''
          cd ${self}
          find . -name '*.nix' -type f -exec nixfmt --check {} +
          touch "$out"
        '';
        deadnix = pkgs.runCommand "nix-dead-code" { nativeBuildInputs = [ pkgs.deadnix ]; } ''
          deadnix --fail ${self}
          touch "$out"
        '';
        statix = pkgs.runCommand "nix-static-analysis" { nativeBuildInputs = [ pkgs.statix ]; } ''
          statix check ${self}
          touch "$out"
        '';
        shellcheck = pkgs.runCommand "shell-analysis" { nativeBuildInputs = [ pkgs.shellcheck ]; } ''
          shellcheck --shell=bash ${./modules/nixos/scripts/incus-tailscale.sh}
          touch "$out"
        '';
      }
      // nixpkgs.lib.mapAttrs' (name: host: {
        name = "host-${name}";
        value = host.config.system.build.toplevel;
      }) hosts;
    };
}
