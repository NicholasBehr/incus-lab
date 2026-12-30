{
  description = "incus-lab host configuration and validation";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    # Released applications that have not reached the stable OS package set yet.
    nixpkgs-apps.url = "github:NixOS/nixpkgs";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    pyproject-nix = {
      url = "github:pyproject-nix/pyproject.nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    uv2nix = {
      url = "github:pyproject-nix/uv2nix";
      inputs.pyproject-nix.follows = "pyproject-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    pyproject-build-systems = {
      url = "github:pyproject-nix/build-system-pkgs";
      inputs.pyproject-nix.follows = "pyproject-nix";
      inputs.uv2nix.follows = "uv2nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    lanzaboote = {
      url = "github:nix-community/lanzaboote/v1.2.0";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.follows = "rust-overlay";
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
      nixpkgs-apps,
      rust-overlay,
      lanzaboote,
      disko,
      impermanence,
      pyproject-nix,
      uv2nix,
      pyproject-build-systems,
    }:
    let
      system = "x86_64-linux";
      overlays = [
        rust-overlay.overlays.default
        (import ./lib/package-updates.nix {
          appPkgs = import nixpkgs-apps { inherit system; };
        })
      ];
      # Apply store maintenance consistently to hosts, service roots and labs.
      mkSystem =
        args:
        nixpkgs.lib.nixosSystem (
          args
          // {
            modules = [
              ./modules/nixos/nix-maintenance.nix
              { nixpkgs.overlays = overlays; }
            ]
            ++ args.modules;
          }
        );
      pkgs = import nixpkgs { inherit system overlays; };
      provisionDemo =
        target: (import nixpkgs { system = target; }).callPackage ./tests/provisioning/package.nix { };
      workstation =
        target: (import nixpkgs { system = target; }).callPackage ./packages/backup-admin/package.nix { };
      backupConsole =
        target:
        (workstation target).overrideAttrs (old: {
          meta = old.meta // {
            mainProgram = "backup";
          };
        });
      deployConsole =
        target:
        (workstation target).overrideAttrs (old: {
          meta = old.meta // {
            mainProgram = "deploy";
          };
        });
      mediaEnroll =
        target:
        ((import nixpkgs { system = target; }).callPackage ./packages/media-library/package.nix { })
        .overrideAttrs
          (_: {
            cargoBuildFlags = [
              "--bin"
              "media-enroll"
            ];
            cargoTestFlags = [
              "--bin"
              "media-enroll"
            ];
            meta.mainProgram = "media-enroll";
          });
      serviceManager = pkgs.callPackage ./packages/service-manager/package.nix { };
      backupPackage = pkgs.callPackage ./packages/backup-guests/package.nix { };
      serviceDeployPackage = pkgs.callPackage ./packages/deploy-guest/package.nix { };
      guestStatePackage = pkgs.callPackage ./packages/guest-state/package.nix { };
      guestHealthPackage = pkgs.callPackage ./packages/guest-health/package.nix { };
      mediaStoragePackage = pkgs.callPackage ./packages/media-storage/package.nix { };
      mediaLibraryPackage = pkgs.callPackage ./packages/media-library/package.nix { };
      serviceEnrollPackage = pkgs.callPackage ./packages/enroll-service/package.nix { };
      # Each package already builds and runs its tests as a separate check.
      clippyCheck =
        package:
        package.overrideAttrs (old: {
          name = "${old.pname}-clippy";
          nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ pkgs.rustToolchain ];
          buildPhase = ''
            cargo clippy --manifest-path ${
              if (old.buildAndTestSubdir or null) == null then old.cargoRoot else old.buildAndTestSubdir
            }/Cargo.toml --all-targets --locked --offline -- -D warnings
          '';
          doCheck = false;
          installPhase = "touch $out";
          postInstall = null;
        });
      immichPackage = pkgs.callPackage ./guests/immich/package.nix { };
      paperlessPackage = pkgs.callPackage ./guests/paperless/package.nix {
        inherit pyproject-nix uv2nix pyproject-build-systems;
      };
      t3codeServer = pkgs.callPackage ./guests/t3code/package.nix { };
      t3codeCodex = pkgs.callPackage ./guests/t3code/codex.nix { };
      t3codeSkills = {
        incus-observe = ./guests/t3code/skills/incus-observe;
        incus-test = ./guests/t3code/skills/incus-test;
        project-bootstrap = ./guests/t3code/skills/project-bootstrap;
      };
      t3code = mkSystem {
        inherit system;
        modules = [
          impermanence.nixosModules.impermanence
          (import ./guests/t3code { skills = t3codeSkills; })
        ];
      };
      mediaGuests =
        nixpkgs.lib.genAttrs [ "prowlarr" "radarr" "sonarr" "media-library" "recyclarr" "jellyfin" ]
          (
            name:
            mkSystem {
              inherit system;
              modules = [ (import (./guests + "/${name}")) ];
            }
          );
      immich = mkSystem {
        inherit system;
        modules = [ (import ./guests/immich { package = immichPackage; }) ];
      };
      paperless = mkSystem {
        inherit system;
        modules = [ (import ./guests/paperless { package = paperlessPackage; }) ];
      };
      nextcloud = mkSystem {
        inherit system;
        modules = [ ./guests/nextcloud ];
      };
      kafka = mkSystem {
        inherit system;
        modules = [ ./guests/kafka ];
      };
      homeAssistant = mkSystem {
        inherit system;
        modules = [ ./guests/home-assistant ];
      };
      storageTest = mkSystem {
        inherit system;
        modules = [
          disko.nixosModules.disko
          ./tests/vm-storage.nix
        ];
      };
      vmHost = hosts.incus-lab-vm;
      referenceContainer = mkSystem {
        inherit system;
        modules = [ ./examples/reference-container.nix ];
      };
      referenceVm = mkSystem {
        inherit system;
        modules = [ ./examples/reference-vm.nix ];
      };
      deploymentFixture = mkSystem {
        inherit system;
        modules = [ ./tests/deploy-guest-guest.nix ];
      };
      backupLab = mkSystem {
        inherit system;
        modules = [
          impermanence.nixosModules.impermanence
          ./tests/backup-lab-host.nix
        ];
      };
      hosts.gateway = mkSystem {
        inherit system;
        modules = [
          disko.nixosModules.disko
          ./hosts/gateway
        ];
      };
      gatewayTargets = {
        sda = hosts.gateway.config.system.build;
        vda =
          (hosts.gateway.extendModules {
            modules = [ ({ lib, ... }: { disko.devices.disk.system.device = lib.mkForce "/dev/vda"; }) ];
          }).config.system.build;
      };
      # Publish one closure and one installation medium per host type.
      # The incus-lab-vm configuration is an integration fixture.
      releaseHosts = {
        gateway = {
          targets = gatewayTargets;
          modules = [ ./hosts/gateway/platform.nix ];
        };
        incus-lab = {
          targets.physical = hosts.incus-lab.config.system.build;
          modules = [
            {
              boot.supportedFilesystems = [ "zfs" ];
              networking.hostId = "90e8c317";
              boot.zfs.forceImportRoot = false;
              environment.systemPackages = [
                pkgs.mkpasswd
                pkgs.sbctl
              ];
            }
          ];
        };
      };
      hostInstallers = builtins.mapAttrs (
        name: spec:
        mkSystem {
          inherit system;
          modules = spec.modules ++ [
            (import ./hosts/installer.nix {
              inherit name;
              inherit (spec) targets;
            })
          ];
        }
      ) releaseHosts;
      hostMedia = builtins.mapAttrs (_: installer: installer.config.system.build.isoImage) hostInstallers;
      gatewayTools = pkgs.callPackage ./packages/gateway-install { };
      # Only the deprecated Debian bootstrap adds automatic installation.
      gatewayRam = hostInstallers.gateway.extendModules {
        specialArgs = { inherit gatewayTools; };
        modules = [ ./hosts/gateway/ram.nix ];
      };
      hosts.incus-lab = mkSystem {
        inherit system;
        specialArgs = { inherit lanzaboote; };
        modules = [
          disko.nixosModules.disko
          impermanence.nixosModules.impermanence
          ./hosts/incus-lab
          lanzaboote.nixosModules.lanzaboote
        ];
      };
      # Keep the workshop implementation beside the bare-metal host it extends.
      hosts.incus-lab-vm = hosts.incus-lab.extendModules {
        modules = [ ./hosts/incus-lab/vm.nix ];
      };
    in
    {
      nixosConfigurations =
        hosts
        // mediaGuests
        // {
          backup-lab = backupLab;
          inherit
            t3code
            immich
            paperless
            nextcloud
            kafka
            ;
          home-assistant = homeAssistant;
        };
      nixosModules.nix-maintenance = ./modules/nixos/nix-maintenance.nix;

      lib.mkServiceDevices = import ./lib/service-devices.nix { inherit (nixpkgs) lib; };
      lib.mkMediaStorage = import ./lib/media-storage.nix;
      lib.t3codeDevices =
        { name, project }:
        (import ./lib/service-devices.nix { inherit (nixpkgs) lib; }) {
          inherit name project;
          type = "container";
        };

      # Guest checks follow the guest's configuration name, with optional suffixes.
      # Prefer the longest match when one guest name is a prefix of another.
      lib.ciCheckGroups =
        let
          inherit (nixpkgs) lib;
          guests = builtins.attrNames (removeAttrs self.nixosConfigurations (builtins.attrNames hosts)) ++ [
            "reference"
          ];
          hostGroups = map (name: "host-${name}") (builtins.attrNames hosts);
          prefixes = builtins.sort (a: b: builtins.stringLength a > builtins.stringLength b) (
            guests ++ hostGroups
          );
          checkNames = builtins.attrNames self.checks.${system};
          groupFor =
            name: lib.findFirst (guest: name == guest || lib.hasPrefix "${guest}-" name) "core" prefixes;
        in
        builtins.groupBy groupFor checkNames;

      # Compare build inputs before the workflow embeds the Git revision.
      lib.guestReleases = nixpkgs.lib.mapAttrs (
        kind: _:
        let
          packages = self.packages.${system};
        in
        {
          image = packages."${kind}-container-image".drvPath;
          metadata = packages."${kind}-container-metadata".drvPath;
          deployment = import (./guests + "/${kind}/deployment.nix");
        }
      ) (nixpkgs.lib.filterAttrs (_: type: type == "directory") (builtins.readDir ./guests));

      lib.ciHosts = builtins.mapAttrs (name: iso: {
        system = hosts.${name}.config.system.build.toplevel.outPath;
        iso = iso.outPath;
        profiles = builtins.mapAttrs (_: target: target.toplevel.outPath) releaseHosts.${name}.targets;
      }) hostMedia;

      lib.ciCheckOutputs = builtins.mapAttrs (
        _: check: map (output: check.${output}.outPath) check.outputs
      ) self.checks.${system};

      formatter.${system} = pkgs.nixfmt;
      packages.aarch64-linux.media-enroll = mediaEnroll "aarch64-linux";
      packages.aarch64-darwin.media-enroll = mediaEnroll "aarch64-darwin";
      packages.aarch64-linux.deploy = deployConsole "aarch64-linux";
      packages.aarch64-linux.backup = backupConsole "aarch64-linux";
      packages.aarch64-darwin.deploy = deployConsole "aarch64-darwin";
      packages.aarch64-darwin.backup = backupConsole "aarch64-darwin";
      packages.aarch64-linux.backup-admin = workstation "aarch64-linux";
      packages.aarch64-darwin.backup-admin = workstation "aarch64-darwin";
      packages.aarch64-darwin.provision-demo = provisionDemo "aarch64-darwin";
      packages.aarch64-linux.provision-demo = provisionDemo "aarch64-linux";
      packages.${system} = {
        provision-demo = provisionDemo system;
        provision-index = pkgs.callPackage ./packages/provision-index/package.nix { };
        # Deprecated local Debian bootstrap. CI publishes host media instead.
        gateway-install = pkgs.callPackage ./hosts/gateway/bundle.nix {
          inherit gatewayTools gatewayTargets;
          ram = gatewayRam.config;
        };
        deploy = deployConsole system;
        media-enroll = mediaEnroll system;
        backup = backupConsole system;
        backup-admin = workstation system;
        event-publisher = pkgs.callPackage ./packages/event-publisher/package.nix { };
        guest-changes = pkgs.writeShellApplication {
          name = "guest-changes";
          runtimeInputs = [
            pkgs.python3
            pkgs.git
            pkgs.gnutar
          ];
          text = ''
            exec python3 ${./tests/guest-releases.py} "$@"
          '';
        };
        disko = disko.packages.${system}.disko;
        inherit (pkgs) cachix sbctl;
        backup-guests = backupPackage;
        enroll-service = serviceEnrollPackage;
        guest-state = guestStatePackage;
        guest-health = guestHealthPackage;
        media-storage = mediaStoragePackage;
        deploy-guest = serviceDeployPackage;
        immich = immichPackage;
        immich-ml = immichPackage.machine-learning;
        immich-container-image = immich.config.system.build.tarball;
        immich-container-metadata = immich.config.system.build.metadata;
        paperless-ngx = paperlessPackage;
        paperless-container-image = paperless.config.system.build.tarball;
        paperless-container-metadata = paperless.config.system.build.metadata;
        kafka-container-image = kafka.config.system.build.tarball;
        kafka-container-metadata = kafka.config.system.build.metadata;
        nextcloud-container-image = nextcloud.config.system.build.tarball;
        nextcloud-container-metadata = nextcloud.config.system.build.metadata;
        home-assistant-container-image = homeAssistant.config.system.build.tarball;
        home-assistant-container-metadata = homeAssistant.config.system.build.metadata;
        t3code-server = t3codeServer;
        t3code-codex = t3codeCodex;
        t3code-container-image = t3code.config.system.build.tarball;
        t3code-container-metadata = t3code.config.system.build.metadata;
        reference-container-image = referenceContainer.config.system.build.tarball;
        reference-container-metadata = referenceContainer.config.system.build.metadata;
        reference-vm-image = referenceVm.config.system.build.repartImage;
        reference-vm-metadata = referenceVm.config.system.build.metadata;
        deployment-fixture-image = deploymentFixture.config.system.build.tarball;
        deployment-fixture-metadata = deploymentFixture.config.system.build.metadata;
        backup-lab-image = backupLab.config.system.build.repartImage;
        backup-lab-metadata = backupLab.config.system.build.metadata;
        incus-lab-vm-system = vmHost.config.system.build.toplevel;
        incus-lab-vm-uki = vmHost.config.system.build.uki;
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
      }
      // (nixpkgs.lib.mapAttrs' (name: iso: nixpkgs.lib.nameValuePair "${name}-iso" iso) hostMedia)
      // (nixpkgs.lib.concatMapAttrs (name: guest: {
        "${name}-container-image" = guest.config.system.build.tarball;
        "${name}-container-metadata" = guest.config.system.build.metadata;
      }) mediaGuests);

      devShells.${system}.default = pkgs.mkShellNoCC {
        packages = with pkgs; [
          nixfmt
          deadnix
          statix
          shellcheck
          rustToolchain
        ];
      };

      checks.${system} = {
        deployment-inventory = import ./tests/deployment-contract/ci.nix { inherit pkgs; };
        provisioning = self.packages.${system}.provision-demo;
        incus-lab-policy =
          assert import ./tests/incus-lab-policy.nix {
            host = hosts.incus-lab;
            inherit (nixpkgs) lib;
          };
          pkgs.runCommand "incus-lab-policy" { } "touch $out";
        backup-admin = self.packages.${system}.backup-admin;
        nix-gc = pkgs.runCommand "nix-gc-isolated" { nativeBuildInputs = [ pkgs.nix.out ]; } ''
          bash ${./tests/nix-gc.sh}
          touch "$out"
        '';
        nix-maintenance =
          assert import ./tests/nix-maintenance.nix {
            inherit (nixpkgs) lib;
            systems = [
              hosts.incus-lab
              vmHost
              t3code
              immich
              paperless
              nextcloud
              homeAssistant
              kafka
              referenceContainer
              referenceVm
              backupLab
              storageTest
            ];
          };
          pkgs.runCommand "nix-maintenance" { } "touch $out";
        immich = immich.config.system.build.toplevel;
        immich-guest =
          assert import ./tests/immich-guest.nix { guest = immich; };
          pkgs.runCommand "immich-guest" { } "touch $out";
        paperless = paperless.config.system.build.toplevel;
        paperless-guest =
          assert import ./tests/paperless-guest.nix {
            inherit (nixpkgs) lib;
            guest = paperless;
          };
          pkgs.runCommand "paperless-guest" { } "touch $out";
        nextcloud = nextcloud.config.system.build.toplevel;
        nextcloud-guest =
          assert import ./tests/nextcloud-guest.nix { guest = nextcloud; };
          pkgs.runCommand "nextcloud-guest" { } "touch $out";
        kafka = kafka.config.system.build.toplevel;
        kafka-guest =
          assert import ./tests/kafka-guest.nix { guest = kafka; };
          pkgs.runCommand "kafka-guest" { } "touch $out";
        home-assistant = homeAssistant.config.system.build.toplevel;
        home-assistant-guest =
          assert import ./tests/home-assistant-guest.nix {
            inherit (nixpkgs) lib;
            guest = homeAssistant;
            host = hosts.incus-lab;
          };
          pkgs.runCommand "home-assistant-guest" { } "touch $out";
        backup-guests = backupPackage;
        enroll-service = serviceEnrollPackage;
        guest-state = guestStatePackage;
        guest-health = guestHealthPackage;
        media-storage =
          assert import ./tests/media-storage.nix;
          mediaStoragePackage;
        deploy-guest = serviceDeployPackage;
        t3code-server = t3codeServer;
        t3code-codex = t3codeCodex;
        t3code-guest =
          assert import ./tests/t3code-guest.nix {
            inherit (nixpkgs) lib;
            guest = t3code;
          };
          pkgs.runCommand "t3code-guest" { } "touch $out";
        backup-guests-plan =
          pkgs.runCommand "backup-guests-plan"
            {
              nativeBuildInputs = [
                pkgs.jq
                pkgs.python3
              ];
            }
            ''
              bash ${./tests/backup-guests-plan.sh} ${backupPackage}/bin/backup-guests ${pkgs.libredirect}/lib/libredirect.so ${./tests/incus-fixture.py}
              touch "$out"
            '';
        rust-formatting =
          pkgs.runCommand "rust-formatting"
            {
              nativeBuildInputs = [
                pkgs.rustToolchain
              ];
            }
            ''
              cd ${import ./packages/service-manager/source.nix { inherit (pkgs) lib; }}
              cargo fmt --all --check
              cd ${./packages/provision-index}
              cargo fmt --check
              cd ${./tests/provisioning}
              cargo fmt --check
              cd ${./packages/guest-state}
              cargo fmt --check
              cd ${./packages/media-library}
              cargo fmt --check
              cd ${./packages/media-storage}
              cargo fmt --check
              cd ${./packages/guest-health}
              cargo fmt --check
              cd ${self.packages.${system}.event-publisher.src}/event-publisher
              cargo fmt --check
              rustfmt --edition 2021 --check ${./guests/nextcloud/relocate.rs}
              cd ${./guests/home-assistant/zigbee}
              cargo fmt --check
              cd ${./packages/enroll-service}
              cargo fmt --check
              touch "$out"
            '';
        backup-operator =
          pkgs.runCommand "backup-operator"
            {
              nativeBuildInputs = [
                pkgs.python3
                pkgs.age
                pkgs.openssh
              ];
            }
            ''
              python3 ${./tests/backup-operator.py} ${self.packages.${system}.backup-admin}/bin
              touch "$out"
            '';
        service-manager = serviceManager.overrideAttrs (_: {
          cargoCheckFeatures = [
            "host"
            "workstation"
          ];
        });
        service-manager-clippy = (clippyCheck serviceManager).overrideAttrs (old: {
          buildPhase =
            builtins.replaceStrings [ "--all-targets" ] [ "--all-targets --all-features" ]
              old.buildPhase;
        });
        rust-clippy = clippyCheck backupPackage;
        enroll-service-clippy = clippyCheck serviceEnrollPackage;
        guest-state-clippy = clippyCheck guestStatePackage;
        guest-health-clippy = clippyCheck guestHealthPackage;
        media-storage-clippy = clippyCheck mediaStoragePackage;
        media-library-worker = mediaLibraryPackage;
        media-library-clippy = clippyCheck mediaLibraryPackage;
        event-publisher = self.packages.${system}.event-publisher;
        event-publisher-clippy = (clippyCheck self.packages.${system}.event-publisher).overrideAttrs {
          outputs = [ "out" ];
        };
        deploy-guest-clippy = clippyCheck serviceDeployPackage;
        network-policy = import ./tests/network-policy.nix { inherit pkgs; };
        incus-management = import ./tests/incus-management.nix { inherit pkgs; };
        guest-persistence = import ./tests/guest-persistence.nix { inherit pkgs; };
        service-tailscale = import ./tests/service-tailscale.nix { inherit pkgs; };
        exclusive-virtiofs = import ./tests/exclusive-virtiofs.nix { inherit pkgs backupLab; };
        backup-timer =
          assert import ./tests/backup-timer.nix { inherit nixpkgs pkgs; };
          pkgs.runCommand "backup-timer" { } "touch $out";
        reference-container = referenceContainer.config.system.build.toplevel;
        reference-http = import ./tests/reference-http.nix { inherit pkgs; };
        reference-guests =
          assert import ./tests/reference-guests.nix {
            inherit (nixpkgs) lib;
            container = referenceContainer;
            vm = referenceVm;
          };
          pkgs.runCommand "reference-guests" { } "touch $out";
        workflows = pkgs.runCommand "workflow-analysis" { nativeBuildInputs = [ pkgs.actionlint ]; } ''
          actionlint ${self}/.github/workflows/*.yml
          touch "$out"
        '';
        storage-layout =
          assert import ./tests/storage-layout.nix { inherit (nixpkgs) lib; };
          pkgs.runCommand "storage-layout" { } "touch $out";
        service-devices =
          assert import ./tests/service-devices.nix { inherit (nixpkgs) lib; };
          pkgs.runCommand "service-devices" { } "touch $out";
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
          statix check --config ${self}/statix.toml ${self}
          touch "$out"
        '';
        shellcheck = pkgs.runCommand "shell-analysis" { nativeBuildInputs = [ pkgs.shellcheck ]; } ''
          shellcheck --shell=bash ${./modules/nixos/scripts/incus-tailscale.sh}
          shellcheck --shell=bash ${self}/tests/*.sh
          touch "$out"
        '';
      }
      // (nixpkgs.lib.mapAttrs (
        kind: guest:
        assert import ./tests/guest-health.nix { inherit guest kind; };
        guest.config.system.build.toplevel
      ) mediaGuests)
      // nixpkgs.lib.mapAttrs' (guest: _: {
        name = "${guest}-offline";
        value = import ./tests/guest-offline.nix {
          inherit pkgs guest;
          # PRs test the same payload before the release workflow adds the Git pin.
          release = pkgs.runCommand "${guest}-offline-inputs" { } ''
            mkdir -p "$out"
            ln -s ${
              self.packages.${system}."${guest}-container-image"
            }/tarball/rootfs.tar.xz "$out/rootfs.tar.xz"
            ln -s ${
              self.packages.${system}."${guest}-container-metadata"
            }/tarball/*.tar.xz "$out/metadata.tar.xz"
            cd "$out"
            sha256sum rootfs.tar.xz metadata.tar.xz > SHA256SUMS
          '';
        };
      }) self.lib.guestReleases
      // (nixpkgs.lib.mapAttrs' (name: iso: nixpkgs.lib.nameValuePair "host-${name}-iso" iso) hostMedia)
      // nixpkgs.lib.mapAttrs' (name: host: {
        name = "host-${name}";
        value = host.config.system.build.toplevel;
      }) hosts;
    };
}
